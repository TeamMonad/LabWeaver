use super::*;
/// The PriorityClass reservation holds run under: above ordinary users but below
/// a classroom window, and never preempting anything.
const RESERVATION_HOLD_PRIORITY_CLASS: &str = "lw-reservation-hold";
/// How long before a reservation window its holds must already be scheduled.
const RESERVATION_HOLD_LEAD_SECONDS: i64 = 600;
pub(super) async fn enqueue_idle_stops(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
    idle_seconds: i64,
) -> Result<u64, Error> {
    let operations: Vec<Uuid> = ids.iter().map(|_| Uuid::now_v7()).collect();
    let stopped = sqlx::query(
        "INSERT INTO resource.operations(operation_id,project_id,actor,client_id,object_id,action,status,request,actor_issuer)
         SELECT picked.operation_id,l.project_id,'resource-worker','labweaver-resource',l.resource_id,'stop','accepted',
                '{\"idleStop\":true}'::jsonb,'labweaver'
         FROM unnest($1::uuid[],$2::uuid[]) AS picked(resource_id,operation_id)
         JOIN resource.resource_locations l ON l.resource_id=picked.resource_id
         LEFT JOIN resource.activity a ON a.resource_id=picked.resource_id
         WHERE l.lifecycle='ready'
           AND greatest(a.last_interactive_at,a.last_flow_at,l.created_at)<now()-make_interval(secs=>$3::bigint)
           AND NOT EXISTS(SELECT FROM resource.operations o JOIN resource.resource_locations m ON m.resource_id=o.object_id
              WHERE m.owner_id=l.owner_id AND m.course_id=l.course_id AND o.status IN ('accepted','running'))",
    )
    .bind(ids)
    .bind(&operations)
    .bind(idle_seconds)
    .execute(&mut **tx)
    .await?;
    Ok(stopped.rows_affected())
}

/// A label selector alone cannot establish ownership. Only reconcile the
/// deterministic Deployment and its corresponding hold template; a student
/// workload, wrong-stage object or replacement must never be adopted.
fn owned_hold(stage: container::Stage, deployment: &Deployment) -> Option<Uuid> {
    let meta = &deployment.metadata;
    if meta.deletion_timestamp.is_some()
        || meta.uid.as_deref().is_none_or(str::is_empty)
        || meta.resource_version.as_deref().is_none_or(str::is_empty)
        || meta.namespace.as_deref()? != format!("lw-{}-reservations", stage.as_str())
        || meta.owner_references.as_ref().is_some_and(|owners| !owners.is_empty())
    {
        return None;
    }
    let labels = meta.labels.as_ref()?;
    let id = labels.get("labweaver.io/reservation-id")?;
    let reservation: Uuid = id.parse().ok()?;
    let name = format!("hold-{}", reservation.simple());
    let spec = deployment.spec.as_ref()?;
    let template = spec.template.metadata.as_ref()?.labels.as_ref()?;
    let pod = spec.template.spec.as_ref()?;
    if meta.name.as_deref()? != name
        || id != &reservation.to_string()
        || spec.selector.match_labels.as_ref()?.get("labweaver.io/reservation-id")? != id
        || pod.priority_class_name.as_deref()? != RESERVATION_HOLD_PRIORITY_CLASS
        || !matches!(pod.containers.as_slice(), [container] if container.name == "hold")
    {
        return None;
    }
    for labels in [labels, template] {
        if labels.get("labweaver.io/stage")? != stage.as_str()
            || labels.get("labweaver.io/reservation-id")? != id
            || labels.get("app.kubernetes.io/name")? != RESERVATION_HOLD_PRIORITY_CLASS
            || labels.get("app.kubernetes.io/instance")? != &name
        {
            return None;
        }
    }
    Some(reservation)
}
#[cfg(test)]
#[test]
fn reservation_cleanup_excludes_replacements_and_other_deployments() {
    let id = Uuid::from_u128(12);
    let name = format!("hold-{}", id.simple());
    let labels = json!({
        "labweaver.io/stage":"test",
        "labweaver.io/reservation-id":id,
        "app.kubernetes.io/name":"lw-reservation-hold",
        "app.kubernetes.io/instance":name
    });
    let manifest = json!({
        "apiVersion":"apps/v1","kind":"Deployment",
        "metadata":{"uid":"hold-uid","resourceVersion":"5","name":name,
                    "namespace":"lw-test-reservations","labels":labels},
        "spec":{"selector":{"matchLabels":{"labweaver.io/reservation-id":id}},
                "template":{"metadata":{"labels":labels},
                    "spec":{"priorityClassName":"lw-reservation-hold","containers":[{"name":"hold"}]}}}
    });
    let native: Deployment = serde_json::from_value(manifest.clone()).unwrap();
    assert_eq!(owned_hold(container::Stage::Test, &native), Some(id));
    assert_eq!(owned_hold(container::Stage::Prod, &native), None);
    for (path, value) in [
        ("/metadata/namespace", json!("lw-test-students")),
        ("/metadata/name", json!("another-deployment")),
        ("/metadata/uid", Value::Null),
        ("/metadata/resourceVersion", Value::Null),
        ("/metadata/labels/labweaver.io~1stage", json!("prod")),
        ("/metadata/labels/labweaver.io~1reservation-id", json!(Uuid::from_u128(13))),
        ("/spec/selector/matchLabels/labweaver.io~1reservation-id", json!(Uuid::from_u128(13))),
        ("/spec/template/spec/containers/0/name", json!("runtime")),
        ("/spec/template/spec/priorityClassName", json!("lw-course-window")),
    ] {
        let mut other = manifest.clone();
        *other.pointer_mut(path).unwrap() = value;
        let other = serde_json::from_value(other).unwrap();
        assert_eq!(owned_hold(container::Stage::Test, &other), None, "{path}");
    }
}

impl Worker {
    fn reservations_namespace(&self) -> String {
        format!("lw-{}-reservations", self.stage.as_str())
    }

    /// Keep one hold Deployment per approved reservation: `count` pause Pods from
    /// ten minutes before the window until it ends. Holds only take capacity that
    /// is already free because every LabWeaver PriorityClass has
    /// `preemptionPolicy: Never`; nothing here evicts a running workload.
    pub(super) async fn reservations_tick(&self) -> Result<(), Error> {
        let api: Api<Deployment> = Api::namespaced(self.kube.clone(), &self.reservations_namespace());
        let selector = format!(
            "labweaver.io/stage={},app.kubernetes.io/name={},labweaver.io/reservation-id",
            self.stage.as_str(), RESERVATION_HOLD_PRIORITY_CLASS,
        );
        let mut holds = std::collections::BTreeMap::new();
        for deployment in api.list(&ListParams::default().labels(&selector))
            .await.map_err(container::CoreError::from)?.items
        {
            if let Some(id) = owned_hold(self.stage, &deployment) {
                holds.insert(id, deployment);
            }
        }
        let present: Vec<_> = holds.keys().copied().collect();
        // Never enumerate cancellation history or delete by exclusion: the
        // reservation row must exist and match a verified native hold.
        let rows = sqlx::query(
            "SELECT r.id,r.course_id,r.weekday_mask,r.start_time,r.end_time,r.timezone,
                    r.template_version_id,r.count,r.node_group,
                    (r.status IN ('approved','active') AND c.archived_at IS NULL) AS enabled
             FROM resource.reservations r JOIN experiment.courses c ON c.id=r.course_id
             WHERE (r.status IN ('approved','active') AND c.archived_at IS NULL) OR r.id=ANY($1)
             ORDER BY r.id",
        )
        .bind(&present)
        .fetch_all(&self.store.pool)
        .await?;
        let now = time::OffsetDateTime::now_utc();
        let mut desired = Vec::new();
        for row in &rows {
            let id: Uuid = row.try_get("id")?;
            if row.try_get::<bool, _>("enabled")? && crate::pools::window_active(
                row.try_get("weekday_mask")?,
                row.try_get("start_time")?,
                row.try_get("end_time")?,
                now.to_offset(crate::pools::reservation_offset(row.try_get("timezone")?)),
                RESERVATION_HOLD_LEAD_SECONDS,
            ) {
                desired.push((id, row));
                continue;
            }
            if let Some(existing) = holds.remove(&id) {
                let params = DeleteParams {
                    preconditions: Some(Preconditions {
                        uid: existing.metadata.uid,
                        resource_version: existing.metadata.resource_version,
                    }),
                    propagation_policy: Some(PropagationPolicy::Foreground),
                    ..DeleteParams::default()
                };
                let name = format!("hold-{}", id.simple());
                match api.delete(&name, &params).await {
                    Ok(_) => tracing::info!(event = "resource.reservation.hold_deleted", reservation_id = %id),
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(_) => tracing::warn!(event = "resource.reservation.hold_delete_failed", reservation_id = %id),
                }
            }
        }
        if self.platform.reservation_hold_pause.is_empty() {
            if !desired.is_empty() {
                tracing::warn!(event = "resource.reservation.image_unconfigured");
            }
            return Ok(());
        }
        for (id, row) in desired {
            let name = format!("hold-{}", id.simple());
            let requests = match self
                .template_requests(row.try_get("template_version_id")?, row.try_get("course_id")?)
                .await
            {
                Ok(Some(requests)) => requests,
                Ok(None) => {
                    tracing::warn!(
                        event = "resource.reservation.template_unavailable",
                        reservation_id = %id
                    );
                    continue;
                }
                Err(error) => {
                    tracing::warn!(
                        event = "resource.reservation.template_unavailable",
                        reservation_id = %id,
                        diagnostic_code = error.code
                    );
                    continue;
                }
            };
            // A desired replica count, not a decrement per attempt: retries,
            // multiple machines and worker failover cannot double-spend a hold.
            let occupied: i32 = sqlx::query_scalar(
                "SELECT count(DISTINCT l.owner_id)::int FROM resource.resource_locations l
                 JOIN workspace.classroom_origins w ON w.workspace_id=l.owner_id
                 LEFT JOIN resource.start_queue q USING(resource_id)
                 WHERE l.course_id=$1 AND w.template_version_id=$2
                 AND (l.lifecycle='ready' OR q.admitted_at IS NOT NULL)",
            ).bind(row.try_get::<Uuid,_>("course_id")?).bind(row.try_get::<Uuid,_>("template_version_id")?)
                .fetch_one(&self.store.pool).await?;
            let replicas = (row.try_get::<i32,_>("count")? - occupied).max(0);
            let object = self.hold_deployment(
                id,
                replicas,
                row.try_get::<String, _>("node_group")?.as_str(),
                &requests,
            )?;
            match holds.get(&id) {
                Some(existing) => {
                    let current = existing.spec.as_ref().and_then(|spec| spec.replicas);
                    let applied = existing
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.template.spec.as_ref())
                        .and_then(|spec| spec.containers.first())
                        .and_then(|container| container.resources.as_ref())
                        .and_then(|resources| resources.requests.as_ref());
                    let wanted = object
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.template.spec.as_ref())
                        .and_then(|spec| spec.containers.first())
                        .and_then(|container| container.resources.as_ref())
                        .and_then(|resources| resources.requests.as_ref());
                    let rescale = current != Some(replicas);
                    if rescale || applied != wanted {
                        let mut patch = json!({
                            "metadata":{"uid":existing.metadata.uid,"resourceVersion":existing.metadata.resource_version},
                            "spec":{"template":object.spec.as_ref().map(|spec| &spec.template)},
                        });
                        if rescale {
                            patch["spec"]["replicas"] = json!(replicas);
                        }
                        if api.patch(&name, &PatchParams::default(), &Patch::Merge(patch)).await.is_err() {
                            tracing::warn!(event = "resource.reservation.hold_patch_failed", reservation_id = %id);
                            continue;
                        }
                        tracing::info!(
                            event = "resource.reservation.hold_patched",
                            reservation_id = %id,
                            replicas
                        );
                    }
                }
                None => {
                    // A name collision is not permission to adopt or replace
                    // an unrelated Deployment. Observe it again on the next tick.
                    if api.create(&PostParams::default(), &object).await.is_err() {
                        tracing::warn!(event = "resource.reservation.hold_create_failed", reservation_id = %id);
                        continue;
                    }
                    tracing::info!(
                        event = "resource.reservation.hold_created",
                        reservation_id = %id,
                        replicas
                    );
                }
            }
        }
        Ok(())
    }

    fn hold_deployment(
        &self,
        reservation: Uuid,
        replicas: i32,
        node_group: &str,
        requests: &std::collections::BTreeMap<String, String>,
    ) -> Result<k8s_openapi::api::apps::v1::Deployment, Error> {
        let id = reservation.to_string();
        let name = format!("hold-{}", reservation.simple());
        let mut labels = std::collections::BTreeMap::from([
            ("labweaver.io/stage".to_owned(), self.stage.as_str().to_owned()),
            ("labweaver.io/reservation-id".to_owned(), id.clone()),
            ("app.kubernetes.io/name".to_owned(), "lw-reservation-hold".to_owned()),
        ]);
        labels.insert("app.kubernetes.io/instance".to_owned(), name.clone());
        let pod_labels = k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
            labels: Some(labels.clone()),
            ..Default::default()
        };
        let mut pod_spec = k8s_openapi::api::core::v1::PodSpec {
            runtime_class_name: Some(container::USER_RUNTIME_CLASS.to_owned()),
            priority_class_name: Some(RESERVATION_HOLD_PRIORITY_CLASS.to_owned()),
            host_users: Some(false),
            automount_service_account_token: Some(false),
            enable_service_links: Some(false),
            security_context: Some(k8s_openapi::api::core::v1::PodSecurityContext {
                run_as_user: Some(1000),
                run_as_group: Some(1000),
                fs_group: Some(1000),
                seccomp_profile: Some(k8s_openapi::api::core::v1::SeccompProfile {
                    type_: "RuntimeDefault".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            containers: vec![k8s_openapi::api::core::v1::Container {
                name: "hold".to_owned(),
                image: Some(self.platform.reservation_hold_pause.clone()),
                security_context: Some(k8s_openapi::api::core::v1::SecurityContext {
                    allow_privilege_escalation: Some(false),
                    capabilities: Some(k8s_openapi::api::core::v1::Capabilities {
                        drop: Some(vec!["ALL".to_owned()]),
                        ..Default::default()
                    }),
                    run_as_user: Some(1000),
                    run_as_group: Some(1000),
                    ..Default::default()
                }),
                resources: Some(k8s_openapi::api::core::v1::ResourceRequirements {
                    limits: Some(requests.iter().filter(|(name, _)| name.contains('/'))
                        .map(|(name, value)| (name.clone(),
                            k8s_openapi::apimachinery::pkg::api::resource::Quantity(value.clone())))
                        .collect()),
                    requests: Some(
                        requests
                            .iter()
                            .map(|(name, quantity)| {
                                (
                                    name.clone(),
                                    k8s_openapi::apimachinery::pkg::api::resource::Quantity(
                                        quantity.clone(),
                                    ),
                                )
                            })
                            .collect(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        if !node_group.is_empty() {
            pod_spec.node_selector = Some(std::collections::BTreeMap::from([(
                crate::nodes::GROUP_LABEL.to_owned(),
                node_group.to_owned(),
            )]));
        }
        Ok(Deployment {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name),
                namespace: Some(self.reservations_namespace()),
                labels: Some(labels),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::apps::v1::DeploymentSpec {
                replicas: Some(replicas),
                selector: k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector {
                    match_labels: Some(std::collections::BTreeMap::from([(
                        "labweaver.io/reservation-id".to_owned(),
                        id,
                    )])),
                    ..Default::default()
                },
                template: k8s_openapi::api::core::v1::PodTemplateSpec {
                    metadata: Some(pod_labels),
                    spec: Some(pod_spec),
                },
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// Requests of one workspace built from a template: the sum of the container,
    /// VM and Task specs. Templates live in the workspace schema, which Resource
    /// may only read; a missing table or template skips the reservation.
    async fn template_requests(
        &self,
        template_version_id: Uuid,
        course_id: Uuid,
    ) -> Result<Option<std::collections::BTreeMap<String, String>>, Error> {
        let resources: Option<Value> = sqlx::query_scalar(
            "SELECT resources FROM workspace.template_versions WHERE id=$1 AND
             (visibility='platform' OR (visibility='course' AND owner_id=$2))",
        )
        .bind(template_version_id)
        .bind(course_id)
        .fetch_optional(&self.store.pool)
        .await
        .map_err(|_| Error::unavailable("Reservation template versions are unreadable"))?;
        let Some(resources) = resources else {
            return Ok(None);
        };
        let Some(items) = resources.as_array() else {
            return Err(Error::invalid("Reservation template resources are not a list"));
        };
        let mut cpu_milli = 0_i64;
        let mut memory_bytes = 0_i64;
        let mut ephemeral_bytes = 0_i64;
        let mut gpu = 0_i64;
        let mut shared_gpu = 0_i64;
        for item in items {
            let Some(spec) = item.get("spec") else {
                continue;
            };
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
            if !matches!(kind, "container" | "vm") {
                continue;
            }
            let profile = spec.get("profile");
            if let Some(cpu) = profile
                .and_then(|profile| profile.get("cpu"))
                .or_else(|| spec.get("cpu"))
            {
                cpu_milli += match cpu {
                    Value::String(value) => crate::pools::cpu_milli(value)?,
                    Value::Number(number) => {
                        let value = number
                            .as_f64()
                            .filter(|value| value.is_finite() && *value >= 0.0)
                            .ok_or_else(|| Error::invalid("Invalid template CPU"))?;
                        (value * 1000.0).round() as i64
                    }
                    _ => return Err(Error::invalid("Invalid template CPU")),
                };
            }
            if let Some(memory) = profile
                .and_then(|profile| profile.get("memory"))
                .or_else(|| spec.get("memory"))
            {
                let memory = memory.as_str()
                    .ok_or_else(|| Error::invalid("Invalid template memory"))?;
                let effective;
                let request = if kind == "container" && spec["desktop"] == true {
                    effective = crate::profile::desktop_memory(memory)?;
                    &effective
                } else {
                    memory
                };
                memory_bytes = memory_bytes.checked_add(crate::pools::memory_bytes(request)?)
                    .ok_or_else(|| Error::invalid("Reservation memory exceeds supported range"))?;
            }
            // Containers are rendered with a fixed ephemeral-storage request; VM
            // disks are PVCs and Tasks request none, so only containers add here.
            if kind == "container" {
                ephemeral_bytes += crate::pools::memory_bytes(container::EPHEMERAL_LIMIT)?;
            }
            let gpu_request = profile
                .and_then(|profile| profile.get("gpu"))
                .or_else(|| spec.get("gpu"));
            if let Some(gpu_request) = gpu_request {
                let count = gpu_request.get("count").and_then(Value::as_u64).unwrap_or(0);
                if kind != "vm"
                    && gpu_request.get("mode").and_then(Value::as_str) == Some("time_slice")
                {
                    shared_gpu += 1;
                } else {
                    gpu += i64::try_from(count).unwrap_or(0);
                }
            }
        }
        if cpu_milli == 0 && memory_bytes == 0 {
            return Ok(None);
        }
        let mut requests = std::collections::BTreeMap::from([
            ("cpu".to_owned(), format!("{cpu_milli}m")),
            ("memory".to_owned(), memory_bytes.to_string()),
        ]);
        if ephemeral_bytes > 0 {
            requests.insert("ephemeral-storage".to_owned(), ephemeral_bytes.to_string());
        }
        if gpu > 0 {
            requests.insert("nvidia.com/gpu".to_owned(), gpu.to_string());
        }
        if shared_gpu > 0 {
            requests.insert("nvidia.com/gpu.shared".to_owned(), shared_gpu.to_string());
        }
        Ok(Some(requests))
    }

    /// Stop a course student environment that has had no interactive use and no
    /// experiment-network flow for the configured window, and whose average CPU over
    /// that window stayed under 5%. Missing monitoring data never stops anything.
    /// The stop is enqueued as a real operation so it runs through the same pipeline
    /// as a user-requested stop and leaves the same record.
    pub(super) async fn idle_stop_tick(&self) -> Result<(), Error> {
        let idle_seconds: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT value::text::bigint FROM platform.site_settings WHERE key='course_idle_seconds'),3600)",
        )
        .fetch_one(&self.store.pool)
        .await?;
        if idle_seconds <= 0 { return Ok(()); }
        let candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT l.owner_id FROM resource.resource_locations l
             LEFT JOIN resource.activity a USING(resource_id)
             WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2)
               AND l.course_id IS NOT NULL AND l.lifecycle='ready'
             GROUP BY l.owner_id HAVING max(greatest(a.last_interactive_at,a.last_flow_at,l.created_at))
               < now()-make_interval(secs=>$3::bigint) ORDER BY l.owner_id",
        ).bind(self.cluster_id).bind(self.project_scope).bind(idle_seconds).fetch_all(&self.store.pool).await?;
        for owner in candidates {
            let machines = sqlx::query(
                "SELECT resource_id,kind,project_id FROM resource.resource_locations
                 WHERE owner_id=$1 AND course_id IS NOT NULL AND lifecycle='ready' ORDER BY resource_id",
            ).bind(owner).fetch_all(&self.store.pool).await?;
            let mut ids = Vec::new();
            for row in &machines {
                let id: Uuid = row.try_get("resource_id")?;
                let namespace = network::namespace_name(self.stage, row.try_get("project_id")?);
                let name = format!("r-{}", id.simple());
                let cpu = self.average_cpu(row.try_get("kind")?, &namespace, &name, idle_seconds).await?;
                if !cpu.is_some_and(|value| (0.0..0.05).contains(&value)) { break; }
                ids.push(id);
            }
            if ids.len()!=machines.len() || ids.is_empty() { continue; }
            let mut tx = self.store.pool.begin().await?;
            sqlx::query("SELECT resource_id FROM resource.resource_locations WHERE resource_id=ANY($1)
                         ORDER BY resource_id FOR UPDATE").bind(&ids).execute(&mut *tx).await?;
            let stopped = enqueue_idle_stops(&mut tx, &ids, idle_seconds).await?;
            if stopped == u64::try_from(ids.len()).unwrap_or(u64::MAX) {
                tx.commit().await?;
            }
        }
        Ok(())
    }

    /// The average CPU of a resource's runtime container over the idle window, or
    /// `None` when Prometheus has no sample for it.
    async fn average_cpu(
        &self,
        kind: &str,
        namespace: &str,
        name: &str,
        idle_seconds: i64,
    ) -> Result<Option<f64>, Error> {
        let window = format!("{}m", (idle_seconds / 60).max(1));
        let promql = if kind == "vm" {
            // A VM's launcher Pod carries the guest's CPU under the compute container.
            format!(
                "avg_over_time(sum(rate(container_cpu_usage_seconds_total{{namespace=\"{namespace}\",pod=~\"virt-launcher-{name}-.*\",container=\"compute\"}}[2m]))[{window}:1m])"
            )
        } else {
            format!(
                "avg_over_time(sum(rate(container_cpu_usage_seconds_total{{namespace=\"{namespace}\",pod=\"{name}-0\",container=\"runtime\"}}[2m]))[{window}:1m])"
            )
        };
        Ok(crate::prometheus::fresh_scalar(&self.prometheus, &promql).await)
    }

    pub(super) async fn governance_tick(&self, vm_policies_converged: &mut bool) {
        if !*vm_policies_converged {
            match self.converge_vm_policies().await {
                Ok(()) => *vm_policies_converged = true,
                Err(e) => tracing::error!(
                    event = "resource.vm.policy_converge.failed",
                    diagnostic_code = e.code
                ),
            }
        }
        if let Err(e) = self.recompile_egress().await {
            tracing::error!(
                event = "resource.egress.recompile.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::limits::reprovision(self).await {
            tracing::error!(
                event = "resource.limits.reprovision.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::queues::converge(self).await {
            tracing::error!(
                event = "resource.queue.converge.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::tasks::tick(self).await {
            tracing::error!(
                event = "resource.task.tick.failed",
                diagnostic_code = e.code
            );
        }
    }
    async fn recompile_egress(&self) -> Result<(), Error> {
        let rows = sqlx::query("SELECT l.resource_id,l.kind,l.plan,l.refs,p.mode,p.tcp_ports,p.rules,p.revision FROM resource.resource_locations l JOIN resource.egress_policies p ON p.name=l.egress_policy WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND l.kind IN ('container','vm','task') AND l.lifecycle IN ('creating','ready','stopped') AND l.egress_policy_revision<p.revision ORDER BY l.resource_id LIMIT 50")
            .bind(self.cluster_id)
            .bind(self.project_scope)
            .fetch_all(&self.store.pool)
            .await?;
        let client = ContainerClient::new(self.kube.clone());
        for row in rows {
            let id: Uuid = row.try_get("resource_id")?;
            let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
            if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                continue;
            }
            let (definition, revision) = crate::egress::definition_row(&row)?;
            if row.try_get::<String, _>("kind")? == "container" {
                let plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
                let policy = network::sandbox_policy(
                    plan.stage,
                    plan.owner.project_id,
                    plan.resource_id,
                    &self.facts,
                    &self.endpoints,
                    &self.platform.model_endpoints,
                    &definition,
                    plan.profile.docker_mode != contracts::resource::DockerMode::None,
                )?;
                client.reapply_owned(&plan, policy).await?;
            } else if row.try_get::<String, _>("kind")? == "task" {
                let record: crate::tasks::TaskRecord =
                    serde_json::from_value(row.try_get("plan")?)?;
                let policy = crate::tasks::policy(self, &record, &definition)?;
                crate::vm::reapply_owned(self, &record.plan.context, policy).await?;
            } else {
                let resource = self.scoped_resource(id).await?;
                let context = crate::vm::context(self.stage, &resource);
                let policy = crate::vm::policy(self, &context, &definition)?;
                crate::vm::reapply_owned(self, &context, policy).await?;
            }
            sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1 AND egress_policy_revision<$2")
                .bind(id)
                .bind(revision)
                .execute(&self.store.pool)
                .await?;
        }
        Ok(())
    }
    async fn converge_vm_policies(&self) -> Result<(), Error> {
        let rows = sqlx::query("SELECT l.resource_id,l.refs,p.mode,p.tcp_ports,p.rules,p.revision FROM resource.resource_locations l JOIN resource.egress_policies p ON p.name=l.egress_policy WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND l.kind='vm' AND l.lifecycle IN ('creating','ready','stopped') ORDER BY l.resource_id")
            .bind(self.cluster_id)
            .bind(self.project_scope)
            .fetch_all(&self.store.pool)
            .await?;
        for row in rows {
            let id: Uuid = row.try_get("resource_id")?;
            let applied = async {
                let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
                if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                    return Ok(());
                }
                let (definition, revision) = crate::egress::definition_row(&row)?;
                let resource = self.scoped_resource(id).await?;
                let context = crate::vm::context(self.stage, &resource);
                let policy = crate::vm::policy(self, &context, &definition)?;
                crate::vm::reapply_owned(self, &context, policy).await?;
                sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1 AND egress_policy_revision<$2")
                    .bind(id)
                    .bind(revision)
                    .execute(&self.store.pool)
                    .await?;
                Ok::<(), Error>(())
            }
            .await;
            if let Err(e) = applied {
                tracing::error!(
                    event = "resource.vm.policy_reapply.failed",
                    resource_id = %id,
                    diagnostic_code = e.code
                );
            }
        }
        Ok(())
    }
}
