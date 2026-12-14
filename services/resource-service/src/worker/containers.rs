use super::*;
fn quota_rejection(event: &Event, uid: &str) -> bool {
    event.involved_object.uid.as_deref() == Some(uid)
        && event.involved_object.kind.as_deref() == Some("StatefulSet")
        && event.reason.as_deref() == Some("FailedCreate")
        && event.message.as_deref().is_some_and(|message| message.contains("exceeded quota"))
}
pub(crate) fn check_quota(quota: &ResourceQuota, pod: &Value, disk_gib: u32) -> Result<(), Error> {
    use crate::nodes::milli;
    let Some(status) = &quota.status else { return Ok(()) };
    let (Some(hard), Some(used)) = (&status.hard, &status.used) else { return Ok(()) };
    for (key, limit) in hard {
        let Some((scope, resource)) = key.split_once('.') else { continue };
        if !matches!(scope, "requests" | "limits") {
            continue;
        }
        let requested = if key == "requests.storage" {
            u128::from(disk_gib) * (1 << 30) * 1000
        } else {
            let quantity = |item: &Value| {
                item["resources"][scope][resource].as_str().and_then(milli).unwrap_or(0)
            };
            // Init containers run one at a time, before all regular containers.
            let regular = pod["containers"].as_array().into_iter().flatten().map(quantity).sum::<u128>();
            let init = pod["initContainers"].as_array().into_iter().flatten().map(quantity).max().unwrap_or(0);
            regular.max(init)
        };
        if requested == 0 {
            continue;
        }
        let current = used.get(key).map_or("0", |value| value.0.as_str());
        if let (Some(cap), Some(in_use)) = (milli(&limit.0), milli(current))
            && in_use.saturating_add(requested) > cap
        {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "quota_exceeded",
                format!("Project quota {key} would be exceeded ({current} used, {} allowed)", limit.0),
            ));
        }
    }
    Ok(())
}
#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn quota_charges_maximum_of_init_and_regular_and_includes_disk_and_gpu() -> Result<(), Error> {
        let quota: ResourceQuota = serde_json::from_value(json!({"status":{
            "hard":{"requests.cpu":"1","requests.storage":"10Gi","requests.nvidia.com/gpu":"1"},
            "used":{"requests.cpu":"500m","requests.storage":"5120Mi","requests.nvidia.com/gpu":"0"}
        }}))?;
        let mut pod = json!({
            "containers":[{"resources":{"requests":{"cpu":"0.4","nvidia.com/gpu":"1"}}}],
            "initContainers":[{"resources":{"requests":{"cpu":"500m"}}}]
        });
        check_quota(&quota, &pod, 5)?;
        let disk = check_quota(&quota, &pod, 6).expect_err("PVC exceeds remaining capacity");
        assert_eq!(disk.code, "quota_exceeded");
        assert!(disk.detail.contains("requests.storage"));
        pod["containers"][0]["resources"]["requests"]["nvidia.com/gpu"] = json!("2");
        let gpu = check_quota(&quota, &pod, 5).expect_err("GPU exhausted");
        assert!(gpu.detail.contains("nvidia.com/gpu"));
        pod["containers"][0]["resources"]["requests"]["nvidia.com/gpu"] = json!("1");
        pod["initContainers"][0]["resources"]["requests"]["cpu"] = json!("501m");
        let init = check_quota(&quota, &pod, 5).expect_err("init exceeds remaining CPU");
        assert!(init.detail.contains("requests.cpu"));
        Ok(())
    }

    #[test]
    fn only_this_controller_quota_rejection_fails_creation() {
        let mut event = Event::default();
        event.involved_object.kind = Some("StatefulSet".into());
        event.involved_object.uid = Some("controller".into());
        event.reason = Some("FailedCreate".into());
        event.message = Some("pods are forbidden: exceeded quota: project, requested: cpu=1".into());
        assert!(quota_rejection(&event, "controller"));
        assert!(!quota_rejection(&event, "replacement"));
        event.message = Some("waiting for a volume".into());
        assert!(!quota_rejection(&event, "controller"));
        event.reason = Some("FailedScheduling".into());
        event.message = Some("Insufficient cpu".into());
        assert!(!quota_rejection(&event, "controller"));
        assert_eq!(
            crate::kubernetes_rejection(403, "exceeded quota: project", "create", time::Duration::ZERO),
            Some((http::StatusCode::CONFLICT, "quota_exceeded")),
        );
        assert!(crate::kubernetes_rejection(403, "RBAC not yet available", "create", time::Duration::ZERO).is_none());
    }
}
impl Worker {
    pub(super) async fn apply_native(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        request: &Value,
        plan: &mut ContainerPlan,
        target: &ResourceRef,
    ) -> Result<(), Error> {
        let client = ContainerClient::new(self.kube.clone());
        let actual = client.observe(target).await?.ok_or_else(Error::not_found)?;
        let progress: Value =
            sqlx::query_scalar("SELECT progress FROM resource.operations WHERE operation_id=$1")
                .bind(operation)
                .fetch_one(&self.store.pool)
                .await?;
        if let Some(applied) = progress.get("applied") {
            if &Self::fingerprint(&actual)? != applied {
                return Err(Error::conflict(
                    "Native spec changed after this operation applied; preview again",
                ));
            }
            let stopped = actual.data["spec"]["replicas"].as_i64() == Some(0);
            if !stopped && actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1 {
                return Ok(());
            }
            let mut tx = self.store.pool.begin().await?;
            sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2 WHERE resource_id=$1")
                .bind(id)
                .bind(if stopped { "stopped" } else { "ready" })
                .execute(&mut *tx)
                .await?;
            finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
            tx.commit().await?;
            return Ok(());
        }
        let mut manifest = if action == "manifest" {
            serde_json::from_value(request["manifest"].clone())?
        } else {
            let spec: contracts::resource::ContainerResourceSpec =
                serde_json::from_value(request["spec"].clone())?;
            let env_changed = plan.spec.env != spec.env;
            plan.spec = container::ContainerSpec {
                desktop: spec.desktop,
                env: spec.env,
                ports: spec.ports,
            };
            if env_changed {
                plan.env_revision += 1;
                let env = self.container_env(plan).await?;
                client.apply_env_secret(plan, &env).await?;
            }
            let mut rendered = container::render_container(plan)?;
            rendered.data["spec"]["replicas"] = actual.data["spec"]["replicas"].clone();
            rendered
        };
        if manifest.data["spec"]["replicas"] != actual.data["spec"]["replicas"] {
            return Err(Error::invalid("Use start or stop to change replicas"));
        }
        let updated = container::validate_manifest(plan, &manifest)?;
        let before = request
            .get("beforeFingerprint")
            .ok_or_else(|| Error::conflict("Native operation has no acceptance spec identity"))?;
        let actual_identity = Self::fingerprint(&actual)?;
        let intended =
            container::validate_manifest(&updated, &actual).is_ok_and(|p| p.spec == updated.spec);
        let applied = if actual_identity != *before && intended {
            actual
        } else {
            if actual_identity != *before {
                return Err(Error::conflict("Native spec changed before apply"));
            }
            let rv = if action == "manifest" {
                request["resourceVersion"]
                    .as_str()
                    .ok_or_else(|| Error::invalid("resourceVersion required"))?
                    .to_owned()
            } else {
                actual
                    .resource_version()
                    .ok_or_else(|| Error::conflict("Native resourceVersion missing"))?
            };
            manifest.metadata.resource_version = Some(rv.clone());
            client.manifest_put(target, plan, &manifest, &rv).await?
        };
        let marker = Self::fingerprint(&applied)?;
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.operations SET progress=jsonb_set(progress,'{applied}',$2),claim_until=NULL WHERE operation_id=$1").bind(operation).bind(marker).execute(&mut *tx).await?;
        sqlx::query("UPDATE resource.resource_locations SET plan=$2,spec=jsonb_set(jsonb_set(spec,'{env}',$3),'{ports}',$4),revision=revision+1 WHERE resource_id=$1").bind(id).bind(serde_json::to_value(&updated)?).bind(sqlx::types::Json(&updated.spec.env)).bind(sqlx::types::Json(&updated.spec.ports)).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
impl Worker {
    pub(super) async fn create_container(
        &self,
        operation: Uuid,
        id: Uuid,
        client: &ContainerClient,
    ) -> Result<(), Error> {
        let row =
            sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
                .bind(id)
                .fetch_one(&self.store.pool)
                .await?;
        let mut plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
        let Some(annotations) = crate::networks::container_annotations(self, &plan).await? else {
            return Ok(());
        };
        if annotations != plan.network_annotations {
            plan.network_annotations = annotations;
            sqlx::query("UPDATE resource.resource_locations SET plan=$2 WHERE resource_id=$1")
                .bind(id)
                .bind(serde_json::to_value(&plan)?)
                .execute(&self.store.pool)
                .await?;
        }
        let mut refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        // The StatefulSet is always last. While waiting for it, do not rebuild
        // secrets or re-apply every project and session object on each tick.
        if !refs.iter().any(|r| r.kind == "StatefulSet") {
            let env = self.container_env(&plan).await?;
            let (egress, egress_revision) =
                crate::egress::definition(&self.store.pool, &plan.profile.egress_policy).await?;
            if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1")
                    .bind(id)
                    .bind(egress_revision)
                    .execute(&self.store.pool)
                    .await?;
            }
            let objects = container::plan_create(
                &plan,
                &self.facts,
                &self.endpoints,
                &self.platform.model_endpoints,
                &egress,
                &env,
            )?;
            if refs.is_empty() {
                let compute = objects.last().ok_or_else(|| Error::conflict("Compute missing"))?;
                self.admit_project_quota(&plan, &compute.data["spec"]["template"]["spec"]).await?;
            }
            for object in objects {
                let recorded = refs.iter().find(|r| {
                    r.kind == object.types.as_ref().map_or("", |t| t.kind.as_str())
                        && r.name == object.name_any()
                });
                let target = client
                    .apply_create_step(&plan, &object, recorded.map(|r| r.uid.as_str()))
                    .await?;
                if recorded.is_none() {
                    refs.push(target);
                    self.save_refs(id, &refs).await?;
                    if plan.access_machine() {
                        return Ok(());
                    }
                }
            }
        }
        let target = refs
            .iter()
            .find(|r| r.kind == "StatefulSet")
            .ok_or_else(|| Error::conflict("Compute reference missing"))?;
        let actual = client
            .observe(target)
            .await?
            .ok_or_else(|| Error::conflict("Compute disappeared during creation"))?;
        let template = &actual.data["spec"]["template"];
        if !plan.access_machine() && container::has_project_access(template) {
            client.reapply_owned(&plan, container::render_container(&plan)?).await?;
            return Ok(());
        }
        if actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1 {
            self.check_pod_admission(target).await?;
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        let changed = sqlx::query("UPDATE resource.resource_locations SET lifecycle='ready',uid=$2,name=$3,namespace=$4,api_version=$5 WHERE resource_id=$1 AND lifecycle='creating'").bind(id).bind(&target.uid).bind(&target.name).bind(&target.namespace).bind(&target.api_version).execute(&mut *tx).await?;
        if changed.rows_affected() == 0 {
            return Ok(());
        }
        // The create itself is the authoritative readiness evidence; the
        // informer projection can miss the fresh namespace's first event.
        sqlx::query("UPDATE resource.resource_projection SET status='ready',last_observed_at=now() WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        finish(&mut tx, operation, &json!({"resourceId":id})).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn admit_project_quota(&self, plan: &ContainerPlan, pod: &Value) -> Result<(), Error> {
        let quotas: Api<ResourceQuota> = Api::namespaced(self.kube.clone(), &plan.namespace());
        if let Some(quota) = quotas.get_opt("project").await.map_err(container::CoreError::from)? {
            check_quota(&quota, pod, plan.profile.disk_gib)?;
        }
        Ok(())
    }
    /// Concurrent creates may all pass preflight. A StatefulSet can then be
    /// admitted but have its Pod refused. A Pod that exists (even Pending)
    /// has already passed admission and must never be counted a second time.
    pub(super) async fn check_pod_admission(&self, target: &ResourceRef) -> Result<(), Error> {
        let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &target.namespace);
        let name = format!("{}-0", target.name);
        if pods.get_opt(&name).await.map_err(container::CoreError::from)?.is_some() {
            return Ok(());
        }
        let events: Api<Event> = Api::namespaced(self.kube.clone(), &target.namespace);
        let selector = format!("involvedObject.uid={},reason=FailedCreate", target.uid);
        let events = events
            .list(&ListParams::default().fields(&selector))
            .await
            .map_err(container::CoreError::from)?;
        if events.items.iter().any(|event| quota_rejection(event, &target.uid))
            && pods.get_opt(&name).await.map_err(container::CoreError::from)?.is_none()
        {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "quota_exceeded",
                "Project resource quota rejected the container Pod; free capacity or raise the project limit",
            ));
        }
        Ok(())
    }
    async fn container_env(
        &self,
        plan: &ContainerPlan,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        let row =
            sqlx::query("SELECT key_id,payload FROM resource.secret_env WHERE resource_id=$1")
                .bind(plan.resource_id)
                .fetch_optional(&self.store.pool)
                .await?;
        let secret = match row {
            Some(row) => self.secrets.decrypt(
                plan.resource_id,
                &auth::EncryptedValue {
                    key_id: row.try_get("key_id")?,
                    payload: row.try_get("payload")?,
                },
            )?,
            None => std::collections::BTreeMap::new(),
        };
        crate::secret::merge(&plan.spec.env, secret)
    }
}
