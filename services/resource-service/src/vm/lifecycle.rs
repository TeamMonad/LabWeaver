use super::*;
#[must_use]
pub fn context(stage: container::Stage, resource: &Resource) -> ResourceContext {
    ResourceContext {
        resource_id: resource.resource_id,
        cluster_id: resource.cluster_id,
        stage,
        owner: container::ResourceOwner {
            project_id: resource.project_id,
            owner_service: resource.owner.owner_service,
            owner_id: resource.owner.owner_id,
        },
        in_course_window: false,
    }
}
pub fn policy(
    worker: &Worker,
    context: &ResourceContext,
    egress: &EgressDefinition,
) -> Result<DynamicObject, Error> {
    let mut policy = network::vm_policy(
        context.stage,
        context.owner.project_id,
        context.resource_id,
        &worker.facts,
        &worker.endpoints,
        &worker.platform.model_endpoints,
        egress,
    )?;
    policy.metadata.labels = Some(context.labels());
    Ok(policy)
}
pub async fn reapply_owned(
    worker: &Worker,
    context: &ResourceContext,
    mut object: DynamicObject,
) -> Result<(), Error> {
    let types = object
        .types
        .as_ref()
        .ok_or_else(|| Error::invalid("GVK absent"))?;
    let api: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &context.namespace(),
        &network::api_resource(&types.api_version, &types.kind),
    );
    let existing = api
        .get_opt(&object.name_any())
        .await
        .map_err(CoreError::from)?
        .ok_or(CoreError::IdentityChanged)?;
    if !context
        .labels()
        .iter()
        .all(|(k, v)| existing.labels().get(k) == Some(v))
    {
        return Err(CoreError::IdentityChanged.into());
    }
    object.metadata.uid = existing.uid();
    api.patch(
        &object.name_any(),
        &kube::api::PatchParams::apply(container::SPEC_MANAGER).force(),
        &kube::api::Patch::Apply(&object),
    )
    .await
    .map_err(CoreError::from)?;
    Ok(())
}
pub fn find<'a>(refs: &'a [ResourceRef], kind: &str) -> Result<&'a ResourceRef, Error> {
    refs.iter()
        .find(|r| r.kind == kind)
        .ok_or_else(|| Error::conflict(format!("{kind} reference missing")))
}
pub async fn load(worker: &Worker, id: Uuid) -> Result<(Value, Vec<ResourceRef>), Error> {
    let row = sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
        .bind(id)
        .fetch_one(&worker.store.pool)
        .await?;
    Ok((
        row.try_get("plan")?,
        serde_json::from_value(row.try_get("refs")?)?,
    ))
}
pub async fn create_next(
    worker: &Worker,
    context: &ResourceContext,
    objects: &[DynamicObject],
    refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    for object in objects {
        let kind = object.types.as_ref().map_or("", |t| t.kind.as_str());
        let recorded = refs
            .iter()
            .find(|r| r.kind == kind && r.name == object.name_any());
        let target = kubevirt::create_owned(
            &worker.kube,
            context,
            object,
            recorded.map(|r| r.uid.as_str()),
        )
        .await?;
        if recorded.is_none() {
            refs.push(target);
            worker.save_refs(context.resource_id, refs).await?;
            return Ok(false);
        }
    }
    Ok(true)
}
pub async fn complete_create(
    worker: &Worker,
    operation: Uuid,
    primary: &ResourceRef,
    lifecycle: &str,
) -> Result<(), Error> {
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2,uid=$3,name=$4,namespace=$5,api_version=$6 WHERE resource_id=$1 AND lifecycle='creating'")
        .bind(primary.resource_id)
        .bind(lifecycle)
        .bind(&primary.uid)
        .bind(&primary.name)
        .bind(&primary.namespace)
        .bind(&primary.api_version)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE resource.resource_projection SET status=$2,last_observed_at=now() WHERE resource_id=$1")
        .bind(primary.resource_id)
        .bind(lifecycle)
        .execute(&mut *tx)
        .await?;
    finish(
        &mut tx,
        operation,
        &json!({"resourceId":primary.resource_id}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
pub async fn record_egress_revision(
    worker: &Worker,
    id: Uuid,
    refs: &[ResourceRef],
    revision: i64,
) -> Result<(), Error> {
    if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
        sqlx::query(
            "UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1",
        )
        .bind(id)
        .bind(revision)
        .execute(&worker.store.pool)
        .await?;
    }
    Ok(())
}
pub(super) fn condition<'a>(object: &'a Value, kind: &str, status: &str) -> Option<&'a Value> {
    object["status"]["conditions"].as_array()?.iter()
        .find(|c| c["type"] == kind && c["status"] == status)
}

// KubeVirt's printable Running is the hypervisor power state. The VM
// controller can still be reporting the previous VMI while its replacement
// is scheduling. Never infer readiness from that stale summary or from IPs.
pub(super) fn ready(vm: &DynamicObject, vmi: Option<&DynamicObject>) -> bool {
    let Some(vmi) = vmi else { return false };
    vm.metadata.deletion_timestamp.is_none()
        && vm.data["spec"]["runStrategy"] != "Halted"
        && vm.data["status"]["printableStatus"] == "Running"
        && vm.data["status"]["ready"] == true
        && condition(&vm.data, "Failure", "True").is_none()
        && vmi.metadata.deletion_timestamp.is_none()
        && vmi.data["status"]["phase"] == "Running"
        && condition(&vmi.data, "Ready", "True").is_some()
        && condition(&vmi.data, "Synchronized", "False").is_none()
        && condition(&vmi.data, "Paused", "True").is_none()
}
async fn ensure_credentials(worker: &Worker, plan: &VmPlan) -> Result<(), Error> {
    if plan.agent_user().is_some() {
        crate::keys::ensure_vm_keys(
            &worker.store.pool,
            &worker.kube,
            &plan.context.namespace(),
            plan.context.owner.project_id,
        ).await?;
    }
    Ok(())
}
pub async fn create(worker: &Worker, operation: Uuid, id: Uuid) -> Result<(), Error> {
    let (plan, mut refs) = load(worker, id).await?;
    let mut record: VmRecord = serde_json::from_value(plan)?;
    crate::vm_probe::check_start(&worker.platform, &record.plan)?;
    if !refs.iter().any(|r| r.kind == "VirtualMachine") {
        if !crate::networks::subnets_ready(worker, &subnet_attachments(&record.plan)).await? {
            return Ok(());
        }
        // Keep the interfaces in the VM and its already-created NoCloud seed
        // identical. Later link changes are applied together at next start.
        if !refs.iter().any(|r| r.kind == "Secret") {
            let links = crate::networks::link_attachments(worker, id).await?;
            if record.plan.bindings.routing_sample.is_some() && !links.is_empty() {
                return Err(Error::forbidden());
            }
            if links != record.links {
                record.links = links;
                save_record(worker, id, &record).await?;
            }
        }
        let mut plan = effective(&record);
        crate::networks::apply_vm_access(worker, id, &mut plan).await?;
        let access_policy = if plan.bindings.routing_sample.is_some() {
            let mut offline = policy(worker, &plan.context, &EgressDefinition::none())?;
            offline.data["spec"]["egress"] = json!([]);
            offline
        } else {
            let (egress, revision) =
                crate::egress::definition(&worker.store.pool, &record.egress_policy).await?;
            record_egress_revision(worker, id, &refs, revision).await?;
            policy(worker, &plan.context, &egress)?
        };
        let prerequisites = [access_policy, plan.render_system_disk()?];
        if !create_next(worker, &plan.context, &prerequisites, &mut refs).await? {
            return Ok(());
        }
        let seeded = if plan.bindings.routing_sample.is_some() {
            crate::vm_probe::prepare_seed(worker, &plan, &mut refs).await?
        } else {
            create_next(worker, &plan.context, &[plan.render_cloud_init()?], &mut refs).await?
        };
        if seeded {
            ensure_credentials(worker, &plan).await?;
            create_next(worker, &plan.context, &[plan.render_vm()?], &mut refs).await?;
        }
        return Ok(());
    }
    let client = VmClient::new(worker.kube.clone());
    let disk = client
        .observe(find(&refs, "DataVolume")?)
        .await?
        .ok_or_else(|| Error::conflict("System disk disappeared during creation"))?;
    let disk_phase = disk.data["status"]["phase"].as_str().unwrap_or_default();
    if disk_phase == "Failed" {
        return Err(Error::unprocessable(
            "resource_creation_failed",
            "System disk clone failed",
        ));
    }
    let vm = find(&refs, "VirtualMachine")?;
    let lifecycle = if record.start {
        let actual = client
            .observe(vm)
            .await?
            .ok_or_else(|| Error::conflict("VM disappeared during creation"))?;
        if actual.data["spec"]["runStrategy"] == "Halted" {
            client.set_running(vm, true).await?;
            return Ok(());
        }
        if !ready(&actual, client.vmi(vm).await?.as_ref()) {
            return Ok(());
        }
        "ready"
    } else {
        if !matches!(
            disk_phase,
            "Succeeded" | "WaitForFirstConsumer" | "PendingPopulation"
        ) {
            return Ok(());
        }
        "stopped"
    };
    complete_create(worker, operation, vm, lifecycle).await
}
pub async fn run_state(
    worker: &Worker,
    operation: Uuid,
    id: Uuid,
    running: bool,
) -> Result<(), Error> {
    let (stored, mut refs) = load(worker, id).await?;
    let vm = find(&refs, "VirtualMachine")?;
    let client = VmClient::new(worker.kube.clone());
    let actual = client.observe(vm).await?.ok_or_else(Error::not_found)?;
    let desired = if running { "RerunOnFailure" } else { "Halted" };
    if actual.data["spec"]["runStrategy"] != desired {
        if running {
            let mut record: VmRecord = serde_json::from_value(stored)?;
            crate::vm_probe::check_start(&worker.platform, &record.plan)?;
            ensure_credentials(worker, &record.plan).await?;
            let links = crate::networks::link_attachments(worker, id).await?;
            if record.plan.bindings.routing_sample.is_some() && !links.is_empty() {
                return Err(Error::forbidden());
            }
            let priority = container::priority_class(worker.stage, record.plan.context.in_course_window);
            if links != record.links || actual.data["spec"]["template"]["spec"]["priorityClassName"] != priority {
                record.links = links;
                let mut plan = effective(&record);
                crate::networks::apply_vm_access(worker, id, &mut plan).await?;
                if plan.bindings.routing_sample.is_none() {
                    let seed = plan.render_cloud_init()?;
                    if let Some(target) = refs.iter().find(|r| r.kind == "Secret") {
                        kubevirt::observe(&worker.kube, target).await?.ok_or(CoreError::IdentityChanged)?;
                        reapply_owned(worker, &plan.context, seed).await?;
                    } else {
                        // Older VMs used inline cloud-init, without a seed Secret.
                        create_next(worker, &plan.context, &[seed], &mut refs).await?;
                    }
                }
                reapply_owned(worker, &plan.context, plan.render_vm()?).await?;
                save_record(worker, id, &record).await?;
            }
        }
        client.set_running(find(&refs, "VirtualMachine")?, running).await?;
        return Ok(());
    }
    let vmi = client.vmi(vm).await?;
    let done = if running {
        ready(&actual, vmi.as_ref())
    } else {
        vmi.is_none()
    };
    if !done {
        return Ok(());
    }
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query(
        "UPDATE resource.resource_locations SET lifecycle=$2,revision=revision+1 WHERE resource_id=$1",
    )
    .bind(id)
    .bind(if running { "ready" } else { "stopped" })
    .execute(&mut *tx)
    .await?;
    finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn capture_named(
    worker: &Worker,
    context: &ResourceContext,
    refs: &mut Vec<ResourceRef>,
    expected: &[(&str, &str, String)],
) -> Result<bool, Error> {
    let namespace = context.namespace();
    for (api_version, kind, name) in expected {
        if refs.iter().any(|r| r.kind == *kind && r.name == *name) {
            continue;
        }
        let api: Api<DynamicObject> = Api::namespaced_with(
            worker.kube.clone(),
            &namespace,
            &network::api_resource(api_version, kind),
        );
        if let Some(actual) = api.get_opt(name).await.map_err(CoreError::from)? {
            if !context
                .labels()
                .iter()
                .all(|(k, v)| actual.labels().get(k) == Some(v))
            {
                return Err(Error::conflict("Cleanup owner changed"));
            }
            refs.push(ResourceRef {
                resource_id: context.resource_id,
                cluster_id: context.cluster_id,
                api_version: (*api_version).into(),
                kind: (*kind).into(),
                namespace: namespace.clone(),
                name: actual.name_any(),
                uid: actual.uid().ok_or(CoreError::IdentityChanged)?,
            });
            worker.save_refs(context.resource_id, refs).await?;
            return Ok(true);
        }
    }
    Ok(false)
}
pub async fn delete(
    worker: &Worker,
    resource: &Resource,
    refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    let context = context(worker.stage, resource);
    let name = context.name();
    let expected = [
        ("kubevirt.io/v1", "VirtualMachine", name.clone()),
        (
            "cdi.kubevirt.io/v1beta1",
            "DataVolume",
            format!("{name}-system"),
        ),
        ("v1", "Secret", kubevirt::cloud_init_name(&context)),
        ("v1", "Secret", crate::vm_probe::trust_name(context.resource_id)),
        ("cilium.io/v2", "CiliumNetworkPolicy", name),
    ];
    if capture_named(worker, &context, refs, &expected).await? {
        return Ok(false);
    }
    if let Some(vm) = refs.iter().find(|r| r.kind == "VirtualMachine") {
        if !kubevirt::delete_observed(&worker.kube, vm).await? {
            return Ok(false);
        }
        if VmClient::new(worker.kube.clone()).vmi(vm).await?.is_some() {
            return Ok(false);
        }
    }
    for kind in ["Secret", "DataVolume", "CiliumNetworkPolicy"] {
        for target in refs.iter().filter(|r| r.kind == kind) {
            if !kubevirt::delete_observed(&worker.kube, target).await? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
