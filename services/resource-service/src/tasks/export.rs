//! Export is a real, metered Task. Its operation stays running until a verified
//! immutable object version and the operation result commit together.
use super::*;
use crate::{api, identity::Access, kubevirt::VmClient};
use contracts::resource::{Resource, ResourceStatus, VolumeBacking, VolumeResourceSpec};
use http::HeaderMap;
use kube::api::{Patch, PatchParams, PostParams};
use sqlx::{Postgres, Transaction};

const ROUTE: &str = "/api/v1/resources/{id}/export";
const OFFLINE: &str =
    "Save your work, shut down the guest normally and stop the machine before exporting";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source {
    machine: Uuid,
    volume: Option<Uuid>,
    claim: String,
    uid: String,
    pv: String,
    pv_uid: String,
    scratch_gib: u64,
    disk: bool,
}

fn mount(r: &Resource) -> Result<Option<Uuid>, Error> {
    if !matches!(
        r.owner.owner_service,
        OwnerService::Project | OwnerService::Workspace
    ) || crate::pi::is_agent(r) || crate::vm_probe::protected(r)
    {
        return Err(Error::forbidden());
    }
    match r.kind {
        ResourceKind::Vm => Ok(None),
        ResourceKind::Container => {
            let spec = contracts::resource::ContainerResourceSpec::deserialize(&r.spec)?;
            workspace_mount(&spec.volumes)
        }
        _ => Err(Error::conflict(
            "Only containers and virtual machines can be exported",
        )),
    }
}

fn workspace_mount(volumes: &[contracts::resource::VolumeMount]) -> Result<Option<Uuid>, Error> {
    match volumes {
        [] => Ok(None),
        [v] if v.mount_path == "/workspace" && v.sub_path.is_none() => Ok(Some(v.resource_id)),
        _ => Err(Error::conflict(
            "Export supports only an entire local /workspace directory",
        )),
    }
}

async fn live(
    worker: &Worker,
    r: &Resource,
    kind: &str,
    name: &str,
) -> Result<DynamicObject, Error> {
    let target = vm::find(&r.references, kind)?;
    let context = vm::context(worker.stage, r);
    if target.namespace != context.namespace()
        || target.name != name
        || target.resource_id != r.resource_id
        || target.cluster_id != worker.cluster_id
    {
        return Err(CoreError::IdentityChanged.into());
    }
    let actual = kubevirt::observe(&worker.kube, target)
        .await?
        .ok_or(CoreError::IdentityChanged)?;
    if actual.metadata.deletion_timestamp.is_some()
        || actual.labels().get("labweaver.io/resource-id") != Some(&r.resource_id.to_string())
    {
        return Err(CoreError::IdentityChanged.into());
    }
    Ok(actual)
}

async fn source(worker: &Worker, r: &Resource) -> Result<Source, Error> {
    let volume = mount(r)?;
    if r.status != ResourceStatus::Stopped {
        return Err(Error::conflict(OFFLINE));
    }
    let ctx = vm::context(worker.stage, r);
    let name = ctx.name();
    let disk = r.kind == ResourceKind::Vm;
    let pvc = if disk {
        let machine = live(worker, r, "VirtualMachine", &name).await?;
        let claim = format!("{name}-system");
        if machine.data["spec"]["runStrategy"] != "Halted"
            || !machine.data["spec"]["template"]["spec"]["volumes"]
                .as_array()
                .is_some_and(|v| {
                    v.iter()
                        .any(|item| item["name"] == "system" && item["dataVolume"]["name"] == claim)
                })
            || VmClient::new(worker.kube.clone())
                .vmi(vm::find(&r.references, "VirtualMachine")?)
                .await?
                .is_some()
        {
            return Err(Error::conflict(OFFLINE));
        }
        let dv = live(worker, r, "DataVolume", &claim).await?;
        let api = Api::<DynamicObject>::namespaced_with(
            worker.kube.clone(),
            &ctx.namespace(),
            &network::api_resource("v1", "PersistentVolumeClaim"),
        );
        let pvc = api.get(&claim).await.map_err(CoreError::from)?;
        if dv.data["status"]["phase"] != "Succeeded"
            || !pvc.owner_references().iter().any(|o| {
                o.controller == Some(true)
                    && o.kind == "DataVolume"
                    && o.name == claim
                    && Some(&o.uid) == dv.metadata.uid.as_ref()
            })
        {
            return Err(CoreError::IdentityChanged.into());
        }
        pvc
    } else {
        let sts = live(worker, r, "StatefulSet", &name).await?;
        if sts.data["spec"]["replicas"] != 0 {
            return Err(Error::conflict(OFFLINE));
        }
        let pvc = if let Some(id) = volume {
            let v = worker.store.resource(id).await?;
            if v.project_id != r.project_id
                || v.cluster_id != r.cluster_id
                || v.kind != ResourceKind::Volume
                || !matches!(
                    v.owner.owner_service,
                    OwnerService::Project | OwnerService::Workspace
                )
                || v.status != ResourceStatus::Ready
            {
                return Err(Error::forbidden());
            }
            let spec = VolumeResourceSpec::deserialize(&v.spec)?;
            if !spec.shared || spec.private || spec.backing != VolumeBacking::Local {
                return Err(Error::forbidden());
            }
            live(
                worker,
                &v,
                "PersistentVolumeClaim",
                &format!("r-{}", id.simple()),
            )
            .await?
        } else {
            live(worker, r, "PersistentVolumeClaim", &name).await?
        };
        let pod = &sts.data["spec"]["template"]["spec"];
        let expected = if volume.is_some() {
            Value::Null
        } else {
            json!("workspace")
        };
        let mounts = pod["containers"][0]["volumeMounts"]
            .as_array()
            .ok_or(CoreError::IdentityChanged)?;
        let mut workspace = mounts.iter().filter(|m| {
            m["mountPath"]
                .as_str()
                .is_some_and(|p| p == "/workspace" || p.starts_with("/workspace/"))
        });
        let bound = workspace.next().ok_or(CoreError::IdentityChanged)?;
        if workspace.next().is_some()
            || bound["mountPath"] != "/workspace"
            || bound["subPath"] != expected
            || !bound["subPathExpr"].is_null()
            || !pod["volumes"].as_array().is_some_and(|vs| {
                vs.iter().any(|v| {
                    v["name"] == bound["name"]
                        && v["persistentVolumeClaim"]["claimName"] == pvc.name_any()
                })
            })
        {
            return Err(CoreError::IdentityChanged.into());
        }
        pvc
    };
    if pvc.metadata.deletion_timestamp.is_some()
        || pvc.data["status"]["phase"] != "Bound"
        || pvc.data["spec"]["volumeMode"] != "Filesystem"
    {
        return Err(Error::conflict("Export requires a bound filesystem PVC"));
    }
    let claim = pvc.name_any();
    let pods = Api::<Pod>::namespaced(worker.kube.clone(), &ctx.namespace())
        .list(&ListParams::default())
        .await
        .map_err(CoreError::from)?;
    if pods.items.iter().any(|p| {
        p.spec
            .as_ref()
            .and_then(|s| s.volumes.as_ref())
            .is_some_and(|vs| {
                vs.iter().any(|v| {
                    v.persistent_volume_claim
                        .as_ref()
                        .is_some_and(|pvc| pvc.claim_name == claim && pvc.read_only != Some(true))
                })
            })
    }) {
        return Err(Error::conflict(
            "Stop all writers of the volume before exporting",
        ));
    }
    let uid = pvc.uid().ok_or(CoreError::IdentityChanged)?;
    let pv = pvc.data["spec"]["volumeName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(CoreError::IdentityChanged)?;
    let bound = Api::<DynamicObject>::all_with(
        worker.kube.clone(),
        &network::api_resource("v1", "PersistentVolume"),
    )
    .get(pv)
    .await
    .map_err(CoreError::from)?;
    let reference = &bound.data["spec"]["claimRef"];
    if bound.metadata.deletion_timestamp.is_some()
        || reference["uid"] != uid
        || reference["namespace"] != ctx.namespace()
        || reference["name"] != claim
    {
        return Err(CoreError::IdentityChanged.into());
    }
    // Bound scratch by the PVC's physical capacity plus format overhead.
    // The transfer and converter independently cap the artifact at 50 GiB.
    let capacity = pvc.data["status"]["capacity"]["storage"]
        .as_str()
        .and_then(profile::memory_bytes)
        .ok_or_else(|| Error::conflict("Cannot determine export volume capacity"))?;
    Ok(Source {
        scratch_gib: capacity.div_ceil(1 << 30).min(50) + 1,
        machine: r.resource_id,
        volume,
        claim,
        disk,
        uid,
        pv: pv.into(),
        pv_uid: bound.uid().ok_or(CoreError::IdentityChanged)?,
    })
}

pub(crate) async fn accept(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    if a.service
        .as_ref()
        .is_some_and(|client| !s.gateway_clients.contains(client))
        || a.continuation.is_some()
        || a.mapped_project.is_some()
        || a.workspace_client().is_some()
    {
        return Err(Error::forbidden());
    }
    let r = authorized(&s, &a, id, Access::Mutate, false).await?;
    let params = json!({"id":id});
    let key = api::key(&h)?;
    if let Some(old) = s
        .store
        .replay(&a, key, "POST", ROUTE, &params, &Value::Null, "export")
        .await?
    {
        return api::response(old);
    }
    if r.cluster_id != s.worker.cluster_id {
        return Err(Error::conflict("No worker for selected cluster"));
    }
    let input = source(&s.worker, &r).await?;
    let limit = s.worker.artifacts.max_object_bytes().min(50 << 30);
    let (kind, path) = if input.disk {
        ("system", "system.qcow2")
    } else {
        ("workspace", "workspace.tar.gz")
    };
    let task_id = Uuid::now_v7();
    let spec = TaskSpec {
        image: s.platform.task_io_image.clone(),
        argv: vec![
            "/usr/local/bin/lw-task-io".into(),
            "export".into(),
            kind.into(),
            limit.to_string(),
        ],
        env: BTreeMap::new(),
        resources: contracts::experiment::TaskResources {
            cpu: "1".into(),
            memory: "512Mi".into(),
            gpu: None,
        },
        timeout_seconds: 3600,
        input_artifacts: Vec::new(),
        output_paths: vec![path.into()],
        queue: "batch".into(),
        evaluation: None,
    };
    let body = CreateResource {
        project_id: r.project_id,
        cluster_id: r.cluster_id,
        kind: ResourceKind::Task,
        owner: contracts::resource::ResourceOwner {
            project_id: r.project_id,
            owner_service: OwnerService::Project,
            owner_id: r.project_id,
        },
        spec: json!({"class":"batch","cpu":spec.resources.cpu,"memory":spec.resources.memory,"timeoutSeconds":spec.timeout_seconds,"egressPolicy":"offline","outputPaths":spec.output_paths}),
    };
    let (mut plan, mut request) = plan_task(
        &s,
        task_id,
        &body,
        AuthorizedTask {
            spec,
            class: TaskClass::Batch,
            image_name: None,
            node_group: None,
            egress_policy: "offline".into(),
            materials: None,
        },
        Some(&input),
        None,
    )
    .await?;
    api::admit_credits(
        &s.worker,
        r.billing_project_id,
        "task",
        &body.spec,
        crate::billing::gpu::Placement::New(&plan),
    )
    .await?;
    plan["export"] = json!(input);
    // Export has a fixed offline policy, not a user-editable policy binding.
    request
        .as_object_mut()
        .ok_or(CoreError::IdentityChanged)?
        .remove("egressPolicy");
    request["create"] = json!(body);
    request["plan"] = plan;
    request["billingProjectId"] = json!(r.billing_project_id);
    request["revision"] = json!(r.revision);
    api::response(
        s.store
            .accept(
                &a,
                key,
                "POST",
                ROUTE,
                &params,
                &Value::Null,
                task_id,
                r.project_id,
                "export",
                &request,
                202,
                Value::Null,
            )
            .await?,
    )
}

// All contenders take the machine lock first. Volume attach takes FOR SHARE;
// export takes FOR UPDATE, then uses a fresh snapshot to inspect pending work.
pub(crate) async fn exclude(tx: &mut Transaction<'_, Postgres>, ids: &[Uuid]) -> Result<(), Error> {
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM resource.operations WHERE action='export' AND status IN ('accepted','running') AND (object_id=ANY($1) OR (request#>>'{plan,export,machine}')::uuid=ANY($1) OR (request#>>'{plan,export,volume}')::uuid=ANY($1)))")
        .bind(ids).fetch_one(&mut **tx).await? { return Err(Error::conflict("A resource export is in progress")); }
    Ok(())
}

pub(crate) async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    action: &str,
    request: Option<&Value>,
) -> Result<sqlx::postgres::PgRow, Error> {
    let row = sqlx::query("SELECT lifecycle,revision,kind,spec FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE")
        .bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    exclude(tx, &[id]).await?;
    let Some(req) = request else {
        let kind: String = row.try_get("kind")?;
        if matches!(action, "start" | "update" | "manifest")
            && matches!(kind.as_str(), "container" | "vm")
        {
            crate::store::lock_shared_mounts(
                tx,
                serde_json::from_value(json!(kind))?,
                &row.try_get("spec")?,
            )
            .await?;
        }
        return Ok(row);
    };
    let input = Source::deserialize(&req["plan"]["export"])?;
    if row.try_get::<String, _>("lifecycle")? != "stopped"
        || Some(row.try_get::<i64, _>("revision")?) != req["revision"].as_i64()
    {
        return Err(Error::conflict(OFFLINE));
    }
    if let Some(volume) = input.volume {
        let status: String = sqlx::query_scalar(
            "SELECT lifecycle FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE",
        )
        .bind(volume)
        .fetch_one(&mut **tx)
        .await?;
        if status != "ready" {
            return Err(Error::conflict("Shared volume is not ready"));
        }
        exclude(tx, &[volume]).await?;
    }
    let blocked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM resource.resource_locations l WHERE project_id=$1 AND lifecycle<>'deleted' AND (resource_id=$2 OR ($3::uuid IS NOT NULL AND kind IN ('vm','container') AND (spec->'volumes' @> $4 OR spec->'dataVolumes' @> $4 OR spec->'sharedDirectories' @> $4))) AND (lifecycle<>'stopped' OR EXISTS(SELECT FROM resource.operations WHERE object_id=l.resource_id AND status IN ('accepted','running'))))")
        .bind(serde_json::from_value::<Uuid>(req["create"]["projectId"].clone())?).bind(id).bind(input.volume).bind(json!([{"resourceId":input.volume}])).fetch_one(&mut **tx).await?;
    if blocked {
        return Err(Error::conflict(
            "Stop all machines using this workspace and wait for pending operations",
        ));
    }
    Ok(row)
}

pub(super) fn render(record: &TaskRecord, input: &Source) -> Result<DynamicObject, Error> {
    let mut job = record.plan.render()?;
    let spec = &mut job.data["spec"]["template"]["spec"];
    // Even a lost POST response cannot launch an unrecorded reader.
    spec["schedulingGates"] = json!([{"name":"labweaver.io/export-verified"}]);
    spec["volumes"]
        .as_array_mut()
        .ok_or(CoreError::IdentityChanged)?
        .push(json!({
            "name":"source","persistentVolumeClaim":{"claimName":input.claim,"readOnly":true}
        }));
    let mut mount = json!({"name":"source","mountPath":"/source","readOnly":true});
    if !input.disk && input.volume.is_none() {
        mount["subPath"] = json!("workspace");
    }
    let scratch = format!("{}Gi", input.scratch_gib);
    let work = spec["volumes"]
        .as_array_mut()
        .and_then(|vs| vs.iter_mut().find(|v| v["name"] == "work"))
        .ok_or(CoreError::IdentityChanged)?;
    work["emptyDir"]["sizeLimit"] = json!(scratch);
    let main = &mut spec["containers"][0];
    main["resources"]["requests"]["ephemeral-storage"] = json!(scratch);
    main["resources"]["limits"]["ephemeral-storage"] = json!(scratch);
    main["volumeMounts"]
        .as_array_mut()
        .ok_or(CoreError::IdentityChanged)?
        .push(mount);
    // CDI uses qemu (107) for filesystem-mode disks. The collector stays
    // unprivileged and has no source mount; the converter never sees PUT URLs.
    if input.disk {
        main["securityContext"]["runAsUser"] = json!(107);
    }
    Ok(job)
}

fn same_spec(actual: &Value, expected: &Value) -> bool {
    for field in [
        "runtimeClassName",
        "automountServiceAccountToken",
        "enableServiceLinks",
        "restartPolicy",
    ] {
        if actual[field] != expected[field] {
            return false;
        }
    }
    if actual["securityContext"] != expected["securityContext"]
        || actual["hostNetwork"] == true
        || actual["hostPID"] == true
        || actual["hostIPC"] == true
        || actual["ephemeralContainers"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return false;
    }
    for field in ["initContainers", "containers"] {
        let (Some(a), Some(b)) = (actual[field].as_array(), expected[field].as_array()) else {
            return false;
        };
        if a.len() != b.len()
            || !a.iter().zip(b).all(|(a, b)| {
                [
                    "name",
                    "image",
                    "command",
                    "args",
                    "workingDir",
                    "securityContext",
                    "volumeMounts",
                    "env",
                    "envFrom",
                    "lifecycle",
                ]
                .iter()
                .all(|&k| a[k] == b[k] || (a[k].is_null() && b[k] == json!([])))
            })
        {
            return false;
        }
    }
    let (Some(a), Some(b)) = (actual["volumes"].as_array(), expected["volumes"].as_array()) else {
        return false;
    };
    a.len() == b.len()
        && b.iter().all(|v| {
            a.iter().any(|x| {
                let mut x = x.clone();
                if x["configMap"]["defaultMode"] == 420
                    && let Some(map) = x["configMap"].as_object_mut()
                {
                    map.remove("defaultMode");
                }
                x == *v
            })
        })
}

fn check_pod(job: &ResourceRef, pod: &DynamicObject, spec: &Value) -> Result<(), Error> {
    if pod.namespace().as_deref() != Some(&job.namespace)
        || pod.uid().is_none()
        || !pod.owner_references().iter().any(|o| {
            o.controller == Some(true) && o.kind == "Job" && o.name == job.name && o.uid == job.uid
        })
        || pod.labels().get("labweaver.io/resource-id") != Some(&job.resource_id.to_string())
        || !same_spec(&pod.data["spec"], spec)
    {
        return Err(CoreError::IdentityChanged.into());
    }
    Ok(())
}

// Use POST only. Never adopt a same-named object by label, including on
// collision or after a lost create response. Cleanup uses only recorded UIDs.
async fn provision(
    worker: &Worker,
    record: &TaskRecord,
    refs: &mut Vec<ResourceRef>,
    job: DynamicObject,
) -> Result<(), Error> {
    let context = &record.plan.context;
    let offline = network::EgressDefinition::none();
    let mut policy = network::sandbox_policy(
        context.stage,
        context.owner.project_id,
        context.resource_id,
        &worker.facts,
        &[],
        &worker.platform.model_endpoints,
        &offline,
        false,
    )?;
    policy.data["spec"]["egress"]
        .as_array_mut()
        .ok_or(CoreError::IdentityChanged)?
        .push(network::transfer_egress(
            &worker.platform.transfer_endpoint,
        )?);
    policy.metadata.labels = Some(context.labels());
    let mut objects = vec![policy];
    if let Some(ca) = ca_config_map(worker, &record.plan).await? {
        objects.push(ca);
    }
    objects.push(transfer_secret(worker, record).await?);
    objects.push(job);
    for object in objects {
        let ty = object.types.as_ref().ok_or(CoreError::IdentityChanged)?;
        if let Some(target) = refs.iter().find(|r| r.kind == ty.kind) {
            kubevirt::observe(&worker.kube, target)
                .await?
                .ok_or(CoreError::IdentityChanged)?;
            continue;
        }
        let api = Api::<DynamicObject>::namespaced_with(
            worker.kube.clone(),
            &context.namespace(),
            &network::api_resource(&ty.api_version, &ty.kind),
        );
        let created = match api.create(&PostParams::default(), &object).await {
            Err(kube::Error::Api(error)) if error.code == 409 => {
                return Err(Error::conflict("An export object name is already occupied"));
            }
            result => result.map_err(CoreError::from)?,
        };
        refs.push(ResourceRef {
            resource_id: context.resource_id,
            cluster_id: context.cluster_id,
            api_version: ty.api_version.clone(),
            kind: ty.kind.clone(),
            namespace: context.namespace(),
            name: object.name_any(),
            uid: created.uid().ok_or(CoreError::IdentityChanged)?,
        });
        worker.save_refs(context.resource_id, refs).await?;
    }
    Ok(())
}

async fn release_gate(
    worker: &Worker,
    record: &TaskRecord,
    refs: &[ResourceRef],
    pod: &DynamicObject,
    plan: &Value,
) -> Result<bool, Error> {
    let uid = pod.uid().ok_or(CoreError::IdentityChanged)?;
    if !plan["exportPod"].is_null() && plan["exportPod"] != uid {
        return Err(CoreError::IdentityChanged.into());
    }
    let gates = &pod.data["spec"]["schedulingGates"];
    if gates.is_null() || gates == &json!([]) {
        if plan["exportPod"] != uid {
            return Err(CoreError::IdentityChanged.into());
        }
        return Ok(false);
    }
    if gates != &json!([{"name":"labweaver.io/export-verified"}])
        || pod.data["spec"]["nodeName"].is_string()
    {
        return Err(CoreError::IdentityChanged.into());
    }
    for target in refs {
        let actual = kubevirt::observe(&worker.kube, target)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        if actual.metadata.deletion_timestamp.is_some()
            || !record
                .plan
                .context
                .labels()
                .iter()
                .all(|(k, v)| actual.labels().get(k) == Some(v))
        {
            return Err(CoreError::IdentityChanged.into());
        }
    }
    let updated = sqlx::query("UPDATE resource.resource_locations SET plan=plan||jsonb_build_object('exportPod',$2::text) WHERE resource_id=$1 AND lifecycle='creating' AND NOT (plan ? 'exportFailure') AND (plan->>'exportPod' IS NULL OR plan->>'exportPod'=$2)")
        .bind(record.plan.context.resource_id).bind(&uid).execute(&worker.store.pool).await?;
    if updated.rows_affected() != 1 {
        return Err(CoreError::IdentityChanged.into());
    }
    let api = Api::<Pod>::namespaced(worker.kube.clone(), &record.plan.context.namespace());
    let patch = json!({"metadata":{"uid":uid,"resourceVersion":pod.resource_version().ok_or(CoreError::IdentityChanged)?},"spec":{"schedulingGates":[]}});
    api.patch(
        &pod.name_any(),
        &PatchParams::default(),
        &Patch::Merge(patch),
    )
    .await
    .map_err(CoreError::from)?;
    Ok(true)
}

pub(crate) async fn advance(
    worker: &Worker,
    operation: Uuid,
    task: &Resource,
    request: &Value,
) -> Result<(), Error> {
    let id = task.resource_id;
    let (plan, mut refs) = vm::load(worker, id).await?;
    if let Some(detail) = plan["exportFailure"].as_str() {
        return Err(Error::conflict(detail.to_owned()));
    }
    if time::OffsetDateTime::now_utc() - task.created_at.get() > time::Duration::minutes(90) {
        return Err(Error::conflict(
            "Export queue or transfer deadline exceeded",
        ));
    }
    let input = Source::deserialize(&plan["export"])?;
    let record = TaskRecord::deserialize(&plan)?;
    let verify_source = async || {
        let machine = worker.store.resource(input.machine).await?;
        if machine.project_id != task.project_id
            || machine.cluster_id != task.cluster_id
            || request["revision"] != machine.revision
            || source(worker, &machine).await? != input
        {
            return Err(Error::from(CoreError::IdentityChanged));
        }
        Ok(())
    };
    let expected = render(&record, &input)?;
    if !refs.iter().any(|r| r.kind == "Job") {
        verify_source().await?;
        provision(worker, &record, &mut refs, expected).await?;
        return Ok(());
    }
    let target = vm::find(&refs, "Job")?;
    let job = kubevirt::observe(&worker.kube, target)
        .await?
        .ok_or(CoreError::IdentityChanged)?;
    let spec = &expected.data["spec"]["template"]["spec"];
    let template = &job.data["spec"]["template"]["spec"];
    if template["schedulingGates"] != spec["schedulingGates"] || !same_spec(template, spec) {
        return Err(CoreError::IdentityChanged.into());
    }
    let pods = pods(worker, target).await?;
    if pods.len() > 1 {
        return Err(Error::conflict("Unexpected export pod replacement"));
    }
    if let Some(pod) = pods.first() {
        check_pod(target, pod, spec)?;
        if pod.data["spec"]["schedulingGates"]
            .as_array()
            .is_some_and(|gates| !gates.is_empty())
        {
            verify_source().await?;
        }
        if release_gate(worker, &record, &refs, pod, &plan).await? {
            return Ok(());
        }
    }
    match task::observe_task(&job, None, &pods, false).phase {
        TaskPhase::Failed => {
            return Err(Error::conflict(
                "Export failed: check source size, permissions, links and task limits",
            ));
        }
        TaskPhase::Succeeded => (),
        _ => return Ok(()),
    }
    verify_source().await?;
    let pod = pods.first().ok_or(CoreError::IdentityChanged)?;
    if pod.data["status"]["phase"] != "Succeeded"
        || !pod.data["status"]["containerStatuses"]
            .as_array()
            .is_some_and(|statuses| {
                statuses
                    .iter()
                    .any(|s| s["name"] == "task" && s["state"]["terminated"]["exitCode"] == 0)
            })
    {
        return Err(CoreError::IdentityChanged.into());
    }
    let receipts = task::output_receipts(&record.plan, &job, pod)?;
    let [receipt] = receipts.as_slice() else {
        return Err(CoreError::IdentityChanged.into());
    };
    if receipt.size == 0 || receipt.size > worker.artifacts.max_object_bytes().min(50 << 30) {
        return Err(Error::conflict("Export exceeds artifact size limit"));
    }
    let key = output_key(worker, id, 0)?;
    let (version, media) = verified_output(worker, &key, receipt, false).await?;
    crate::billing::before_release(worker, id).await;
    let artifact = Uuid::now_v7();
    let mut tx = worker.store.pool.begin().await?;
    let active = sqlx::query_scalar::<_,Uuid>("SELECT operation_id FROM resource.operations o JOIN resource.resource_locations l ON l.resource_id=o.object_id WHERE operation_id=$1 AND claim_owner=$2 AND status='running' AND NOT (l.plan ? 'exportFailure') FOR UPDATE OF o,l")
        .bind(operation).bind(&worker.holder).fetch_optional(&mut *tx).await?;
    if active.is_none() {
        return Ok(());
    }
    sqlx::query("INSERT INTO resource.artifacts(id,project_id,source_resource_id,name,media_type,size,sha256,object_key,created_at,expires_at,state,object_version,operation_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,now(),now()+interval '7 days','ready',$9,$10)")
        .bind(artifact).bind(task.project_id).bind(id).bind(&receipt.path).bind(media).bind(i64::try_from(receipt.size).map_err(|_|Error::invalid("Export too large"))?).bind(&receipt.sha256).bind(key).bind(version).bind(operation).execute(&mut *tx).await?;
    sqlx::query("UPDATE resource.resource_locations SET lifecycle='ready',uid=$2,name=$3,namespace=$4,api_version=$5,plan=plan||'{\"settled\":true}'::jsonb WHERE resource_id=$1")
        .bind(id).bind(&target.uid).bind(&target.name).bind(&target.namespace).bind(&target.api_version).execute(&mut *tx).await?;
    finish(
        &mut tx,
        operation,
        &json!({"artifactId":artifact,"resourceId":input.machine,"taskId":id}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// Preserve the source lock while a failed/timed-out Job can still read it.
// Resume cleanup rather than reprovisioning if leadership changes mid-delete.
pub(crate) async fn abort(
    worker: &Worker,
    id: Uuid,
    operation: Uuid,
    error: &Error,
) -> Result<bool, Error> {
    let (plan, refs) = vm::load(worker, id).await?;
    if plan["settled"] == true {
        return Ok(false);
    }
    if plan.get("exportFailure").is_none() {
        let marked = sqlx::query("UPDATE resource.resource_locations l SET plan=plan||$4 FROM resource.operations o \
            WHERE l.resource_id=$1 AND o.object_id=l.resource_id AND o.operation_id=$2 AND o.claim_owner=$3 \
            AND o.status='running' AND l.lifecycle='creating' AND l.plan->>'settled'='false'")
            .bind(id).bind(operation).bind(&worker.holder).bind(json!({"exportFailure":error.detail}))
            .execute(&worker.store.pool).await?;
        if marked.rows_affected() != 1 {
            return Ok(false);
        }
        crate::billing::before_release(worker, id).await;
    }
    for kind in ["Job", "Secret", "ConfigMap", "CiliumNetworkPolicy"] {
        let Some(target) = refs.iter().find(|r| r.kind == kind) else {
            continue;
        };
        match kubevirt::delete_observed(&worker.kube, target).await {
            Ok(false) => return Ok(false),
            Ok(true) | Err(CoreError::IdentityChanged) => (),
            Err(e) => return Err(e.into()),
        }
        if kind == "Job"
            && pods(worker, target).await?.iter().any(|pod| {
                pod.owner_references()
                    .iter()
                    .any(|r| r.controller == Some(true) && r.uid == target.uid)
            })
        {
            return Ok(false);
        }
    }
    if refs.iter().any(|r| r.kind == "Job") {
        worker
            .artifacts
            .delete_all_versions(&output_key(worker, id, 0)?)
            .await
            .map_err(crate::object_store)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_never_substitutes_private_root_for_mounted_content() {
        let mut v = contracts::resource::VolumeMount {
            resource_id: Uuid::from_u128(1),
            mount_path: "/workspace".into(),
            sub_path: None,
            read_only: false,
        };
        assert_eq!(
            workspace_mount(std::slice::from_ref(&v)).unwrap(),
            Some(v.resource_id)
        );
        assert!(workspace_mount(&[v.clone(), v.clone()]).is_err());
        v.sub_path = Some("member".into());
        assert!(workspace_mount(std::slice::from_ref(&v)).is_err());
        v.sub_path = None;
        for path in ["/workspace/data", crate::pi::PRIVATE] {
            v.mount_path = path.into();
            assert!(workspace_mount(std::slice::from_ref(&v)).is_err());
        }
    }

    #[test]
    fn export_rejects_replaced_source_and_injected_sidecar() {
        let spec = json!({"runtimeClassName":"labweaver-task","automountServiceAccountToken":false,
            "enableServiceLinks":false,"restartPolicy":"Never","initContainers":[],
            "containers":[{"name":"task","image":"trusted","command":["export"],"env":[],
                "volumeMounts":[{"name":"source","mountPath":"/source","readOnly":true}]}],
            "volumes":[{"name":"source","persistentVolumeClaim":{"claimName":"authorized","readOnly":true}}]});
        let mut live = spec.clone();
        live["containers"][0].as_object_mut().unwrap().remove("env");
        assert!(same_spec(&live, &spec));
        for path in [
            "/volumes/0/persistentVolumeClaim/claimName",
            "/containers/0/command/0",
            "/containers/0/image",
            "/runtimeClassName",
        ] {
            let mut altered = live.clone();
            *altered.pointer_mut(path).unwrap() = json!("other");
            assert!(!same_spec(&altered, &spec));
        }
        live["containers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"unexpected"}));
        assert!(!same_spec(&live, &spec));
    }
}
