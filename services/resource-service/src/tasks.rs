//! Task kind (M5.1). The API resolves the catalog image (or the deployment
//! `BuildKit` image), frozen input artifacts, placement and egress into a
//! trusted `TaskPlan`; the worker applies policy → CA → transfer Secret →
//! suspended Kueue Job. Kueue alone admits; a Job whose Kueue requests exceed
//! every usable `ClusterQueue` quota is refused at create. Tasks always run in gVisor
//! (`labweaver-task`); GPU tasks are refused because nvproxy fails on the P40.
use crate::{
    Error,
    api::{ApiState, authorized},
    catalog_import::{Download, Upload},
    container::{self, CoreError, ResourceRef},
    controllers::{ObservedStatus, ProjectionUpdate},
    identity::Actor,
    kubevirt::{self, ResourceContext},
    network,
    profile::{self, NodeFacts},
    store::finish,
    task::{
        self, BUILD_OUTPUT, BUILDKIT_CONFIG_KEY, InputArtifact, RUNSC_LABEL, TaskBindings,
        TaskCancelProgress, TaskClient, TaskPhase, TaskPlan, TaskResources, TaskSpec,
    },
    vm,
    worker::Worker,
};
use artifact_store::{ImmutableObjectStore, MAX_TRANSFER_LIFETIME_SECONDS};
use axum::{
    Extension,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreateResource, EgressMode, ResourceKind, ResourceObservation, TaskClass, TaskResourceSpec,
};
use http::StatusCode;
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::{
    Api, ResourceExt,
    api::{ListParams, LogParams},
    core::DynamicObject,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uuid::Uuid;

pub const GPU_UNAVAILABLE: &str = "GPU tasks are unavailable on this platform: the gVisor GPU proxy fails on the P40; use a GPU container or VM";
const EGRESS_DIRECT: &str = "labweaver.io/egress-direct";
/// Presigned transfer URLs live 2 h; re-sign well before expiry until terminal.
const TRANSFER_REFRESH_SECONDS: i64 = 30 * 60;
/// Native kinds whose watch events re-project the owning task row.
pub const PROJECTED_KINDS: [&str; 3] = ["Job", "Workload", "Pod"];

/// `resource_locations.plan` of a task: trusted plan plus worker-only progress.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub plan: TaskPlan,
    pub egress_policy: String,
    pub class: TaskClass,
    #[serde(default)]
    pub image_name: Option<String>,
    #[serde(default)]
    pub cancel_requested: bool,
    /// Outputs published (or the task failed); nothing further to do.
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub built_image_id: Option<Uuid>,
    #[serde(default)]
    pub publish_failure: Option<String>,
    /// Unix seconds of the last transfer Secret signing.
    #[serde(default)]
    pub transfer_signed_at: Option<i64>,
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 96
        && std::path::Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Pure request checks. GPU is refused first, whatever else the spec says.
pub fn check_spec(spec: &TaskResourceSpec) -> Result<(), Error> {
    if spec.gpu.is_some() {
        return Err(Error::capability(GPU_UNAVAILABLE));
    }
    let mut paths = BTreeSet::new();
    if !profile::valid_quantity(&spec.cpu, false)
        || !profile::valid_quantity(&spec.memory, true)
        || !(1..=86400).contains(&spec.timeout_seconds)
        || spec
            .node_group
            .as_deref()
            .is_some_and(|g| !contracts::names::node_group(g))
        || spec.input_artifacts.len() > 64
        || !spec
            .input_artifacts
            .iter()
            .all(|input| relative(&input.path) && paths.insert(input.path.as_str()))
        || spec.output_paths.len() > 16
        || !spec.output_paths.iter().all(|path| relative(path))
        || !spec.env.keys().all(|name| container::valid_env_name(name))
        || spec.env.values().map(String::len).sum::<usize>() > container::ENV_VALUE_BUDGET
        || spec.argv.iter().any(|arg| arg.contains('\0'))
    {
        return Err(Error::invalid(
            "Task needs cpu/memory quantities, timeoutSeconds 1..86400, a valid node group, at most 64 unique relative input paths, 16 relative output paths and valid env names",
        ));
    }
    let valid = match spec.class {
        TaskClass::Batch => {
            spec.image_id.is_some() && !spec.argv.is_empty() && spec.image_name.is_none()
        }
        TaskClass::Build => {
            spec.image_id.is_none()
                && spec.argv.is_empty()
                && spec.output_paths.is_empty()
                && spec
                    .image_name
                    .as_deref()
                    .is_some_and(contracts::names::dns_label)
                && spec
                    .input_artifacts
                    .iter()
                    .any(|input| input.path == "Containerfile")
        }
    };
    if !valid {
        return Err(Error::invalid(
            "batch tasks need imageId and argv; build tasks need a Containerfile input and imageName, without imageId, argv or outputPaths",
        ));
    }
    Ok(())
}

/// gVisor-verified nodes of the group; public egress also needs direct egress.
pub fn placement(
    nodes: &[NodeFacts],
    node_group: Option<&str>,
    egress_direct: bool,
) -> Result<BTreeMap<String, String>, Error> {
    let label = |node: &NodeFacts, key: &str, value: &str| {
        node.labels.get(key).map(String::as_str) == Some(value)
    };
    let candidates: Vec<&NodeFacts> = nodes
        .iter()
        .filter(|node| {
            node.ready
                && label(node, RUNSC_LABEL, "true")
                && node_group.is_none_or(|g| label(node, crate::nodes::GROUP_LABEL, g))
        })
        .collect();
    if candidates.is_empty() {
        return Err(
            Error::capability("No ready gVisor-verified node in the requested node group")
                .with_field("nodeGroup", "no ready gVisor node in this group"),
        );
    }
    if egress_direct
        && !candidates
            .iter()
            .any(|node| label(node, EGRESS_DIRECT, "true"))
    {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "egress_unavailable",
            "No direct-egress node in the node group for this egress policy",
        )
        .with_field("egressPolicy", "no direct-egress node in the node group"));
    }
    let mut selector = BTreeMap::from([(RUNSC_LABEL.to_owned(), "true".to_owned())]);
    if let Some(group) = node_group {
        selector.insert(crate::nodes::GROUP_LABEL.into(), group.into());
    }
    if egress_direct {
        selector.insert(EGRESS_DIRECT.into(), "true".into());
    }
    Ok(selector)
}

/// Authorizes a task create and returns `(plan, storage)` for acceptance.
#[allow(clippy::too_many_lines, reason = "one linear authorization sequence")]
pub async fn authorize_create(
    s: &ApiState,
    id: Uuid,
    body: &CreateResource,
) -> Result<(Value, Value), Error> {
    let spec: TaskResourceSpec = serde_json::from_value(body.spec.clone())?;
    check_spec(&spec)?;
    let pool = &s.store.pool;
    let image = match (spec.class, spec.image_id) {
        (TaskClass::Batch, Some(image_id)) => {
            let unusable = || {
                Error::unprocessable(
                    "invalid_argument",
                    "Image is not a ready container image visible to this project",
                )
                .with_field("imageId", "not a ready container image of this project")
            };
            let row = sqlx::query(
                "SELECT kind,status,project_id,digest FROM resource.images WHERE id=$1",
            )
            .bind(image_id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(unusable)?;
            if row.try_get::<String, _>("kind")? != "container"
                || row.try_get::<String, _>("status")? != "ready"
                || row
                    .try_get::<Option<Uuid>, _>("project_id")?
                    .is_some_and(|owner| owner != body.project_id)
            {
                return Err(unusable());
            }
            row.try_get::<Option<String>, _>("digest")?
                .ok_or_else(unusable)?
        }
        (TaskClass::Build, None) => s.platform.buildkit_image.clone().ok_or_else(|| {
            Error::capability("Image builds are not configured in this deployment")
                .with_field("taskClass", "build tasks are not available")
        })?,
        _ => {
            return Err(Error::invalid("Task class and imageId disagree")
                .with_field("imageId", "batch tasks need an imageId, build tasks none"));
        }
    };
    let (egress, egress_revision) = profile::egress_mode(pool, &spec.egress_policy)
        .await?
        .ok_or_else(|| {
            Error::unprocessable("invalid_argument", "Egress policy does not exist")
                .with_field("egressPolicy", "unknown egress policy")
        })?;
    let (limits, _) =
        crate::limits::effective(pool, &s.platform.project_defaults, body.project_id).await?;
    let exceeds = |a: Option<u64>, b: Option<u64>| a.zip(b).is_none_or(|(a, b)| a > b);
    if exceeds(
        profile::cpu_millis(&spec.cpu),
        profile::cpu_millis(&limits.cpu),
    ) || exceeds(
        profile::memory_bytes(&spec.memory),
        profile::memory_bytes(&limits.memory),
    ) {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "quota_exceeded",
            "Task cpu/memory exceed the project limits",
        )
        .with_field("cpu", "cpu or memory exceeds the project limits"));
    }
    let mut inputs = Vec::with_capacity(spec.input_artifacts.len());
    for input in &spec.input_artifacts {
        let row = sqlx::query("SELECT project_id,size,sha256 FROM resource.artifacts WHERE id=$1 AND state='ready' AND expires_at>now() AND object_version IS NOT NULL")
            .bind(input.artifact_id)
            .fetch_optional(pool)
            .await?
            .filter(|row| row.try_get::<Uuid, _>("project_id").ok() == Some(body.project_id))
            .ok_or_else(Error::not_found)?;
        inputs.push(InputArtifact {
            artifact_id: input.artifact_id,
            path: input.path.clone(),
            size: u64::try_from(row.try_get::<i64, _>("size")?)
                .map_err(|_| Error::invalid("Invalid artifact size"))?,
            sha256: row.try_get("sha256")?,
        });
    }
    let nodes: Vec<NodeFacts> = Api::<Node>::all(s.worker.kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(CoreError::from)?
        .items
        .iter()
        .map(NodeFacts::from_node)
        .collect();
    let node_selector = placement(
        &nodes,
        spec.node_group.as_deref(),
        egress != EgressMode::None,
    )?;
    let context = ResourceContext {
        resource_id: id,
        cluster_id: body.cluster_id,
        stage: s.worker.stage,
        owner: container::ResourceOwner {
            project_id: body.project_id,
            owner_service: body.owner.owner_service,
            owner_id: body.owner.owner_id,
        },
    };
    let name = context.name();
    let build = spec.class == TaskClass::Build;
    let plan = TaskPlan {
        context,
        spec: TaskSpec {
            image: image.clone(),
            argv: spec.argv.clone(),
            env: spec.env.clone(),
            resources: TaskResources {
                cpu: spec.cpu.clone(),
                memory: spec.memory.clone(),
            },
            timeout_seconds: spec.timeout_seconds,
            input_artifacts: inputs,
            output_paths: if build {
                vec![BUILD_OUTPUT.into()]
            } else {
                spec.output_paths.clone()
            },
            queue: if build { "build" } else { "batch" }.into(),
            evaluation: None,
        },
        bindings: TaskBindings {
            task_io_image: s.platform.task_io_image.clone(),
            transfer_secret: format!("{name}-transfer"),
            experiment_authorized: false,
            build_authorized: build,
            ca_bundle_config_map: s
                .platform
                .transfer_ca_file
                .as_ref()
                .map(|_| format!("{name}-ca")),
            node_selector,
        },
    };
    let job = if build {
        task::render_build(&plan, &image)?
    } else {
        plan.render()?
    };
    crate::queues::check_admissible(&s.worker, spec.node_group.as_deref(), &job).await?;
    crate::queues::check_project_quota(&s.worker, body.project_id, &job).await?;
    let record = TaskRecord {
        plan,
        egress_policy: spec.egress_policy.clone(),
        class: spec.class,
        image_name: spec.image_name.clone(),
        cancel_requested: false,
        settled: false,
        built_image_id: None,
        publish_failure: None,
        transfer_signed_at: None,
    };
    Ok((
        serde_json::to_value(record)?,
        json!({"egressPolicy":spec.egress_policy,"egressPolicyRevision":egress_revision}),
    ))
}

fn output_key(worker: &Worker, id: Uuid, index: usize) -> Result<String, Error> {
    worker
        .artifacts
        .scoped_key(&format!("tasks/{}/{index}", id.simple()))
        .map_err(crate::object_store)
}
/// Build tasks also reach the stage Docker Hub mirror. Every task reaches the S3
/// transfer endpoint: its `inputs`/`results` containers move the attempt's
/// artifacts through presigned URLs, whatever the user egress policy is.
pub fn policy(
    worker: &Worker,
    record: &TaskRecord,
    egress: &network::EgressDefinition,
) -> Result<DynamicObject, Error> {
    let context = &record.plan.context;
    let mut policy = network::sandbox_policy(
        context.stage,
        context.owner.project_id,
        context.resource_id,
        &worker.facts,
        &worker.endpoints,
        egress,
        record.class == TaskClass::Build,
    )?;
    policy.data["spec"]["egress"]
        .as_array_mut()
        .ok_or_else(|| Error::invalid("Task policy has no egress list"))?
        .push(network::transfer_egress(
            &worker.platform.transfer_endpoint,
        )?);
    policy.metadata.labels = Some(context.labels());
    Ok(policy)
}
async fn ca_config_map(worker: &Worker, plan: &TaskPlan) -> Result<Option<DynamicObject>, Error> {
    let (Some(path), Some(name)) = (
        &worker.platform.transfer_ca_file,
        &plan.bindings.ca_bundle_config_map,
    ) else {
        return Ok(None);
    };
    let pem = tokio::fs::read_to_string(path).await?;
    Ok(Some(network::dynamic(
        "v1",
        "ConfigMap",
        json!({"metadata":plan.context.metadata(name),"data":{"ca.crt":pem}}),
    )?))
}
/// Attempt-scoped presigned input GETs and output PUTs; never credentials.
async fn transfer_secret(worker: &Worker, record: &TaskRecord) -> Result<DynamicObject, Error> {
    let plan = &record.plan;
    let at = crate::now()?;
    let mut inputs = Vec::with_capacity(plan.spec.input_artifacts.len());
    for input in &plan.spec.input_artifacts {
        let row = sqlx::query("SELECT object_key,object_version FROM resource.artifacts WHERE id=$1 AND project_id=$2 AND state='ready'")
            .bind(input.artifact_id)
            .bind(plan.context.owner.project_id)
            .fetch_optional(&worker.store.pool)
            .await?
            .ok_or_else(|| {
                Error::unprocessable("invalid_argument", "An input artifact expired or was removed")
            })?;
        let version: Option<String> = row.try_get("object_version")?;
        let version = version.ok_or_else(|| Error::conflict("Input artifact not frozen"))?;
        let signed = worker
            .artifacts
            .presign_transfer_download(
                &row.try_get::<String, _>("object_key")?,
                &version,
                MAX_TRANSFER_LIFETIME_SECONDS,
                at,
            )
            .await
            .map_err(crate::object_store)?;
        inputs.push(Download {
            path: input.path.clone(),
            url: signed.url,
            size: input.size,
            sha256: input.sha256.clone(),
            redirect_hosts: vec![],
        });
    }
    let mut outputs = Vec::with_capacity(plan.spec.output_paths.len());
    for (index, path) in plan.spec.output_paths.iter().enumerate() {
        let signed = worker
            .artifacts
            .presign_transfer_upload(
                &output_key(worker, plan.context.resource_id, index)?,
                MAX_TRANSFER_LIFETIME_SECONDS,
                at,
            )
            .await
            .map_err(crate::object_store)?;
        outputs.push(Upload {
            path: path.clone(),
            url: signed.url,
            max_bytes: worker.artifacts.max_object_bytes(),
        });
    }
    let mut data = json!({"inputs.json":serde_json::to_string(&inputs)?,"outputs.json":serde_json::to_string(&outputs)?});
    if record.class == TaskClass::Build {
        data[BUILDKIT_CONFIG_KEY] = json!(task::buildkit_config(&worker.platform.docker_mirror));
    }
    Ok(network::dynamic(
        "v1",
        "Secret",
        json!({"metadata":plan.context.metadata(&plan.bindings.transfer_secret),"type":"Opaque","stringData":data}),
    )?)
}
fn job(record: &TaskRecord) -> Result<DynamicObject, Error> {
    Ok(match record.class {
        TaskClass::Batch => record.plan.render()?,
        TaskClass::Build => task::render_build(&record.plan, &record.plan.spec.image)?,
    })
}
async fn mark_signed(worker: &Worker, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE resource.resource_locations SET plan=plan||jsonb_build_object('transferSignedAt',$2::bigint) WHERE resource_id=$1")
        .bind(id)
        .bind(time::OffsetDateTime::now_utc().unix_timestamp())
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
async fn merge_plan(worker: &Worker, id: Uuid, patch: Value) -> Result<(), Error> {
    sqlx::query("UPDATE resource.resource_locations SET plan=plan||$2::jsonb WHERE resource_id=$1")
        .bind(id)
        .bind(patch)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}

pub async fn create(worker: &Worker, operation: Uuid, id: Uuid) -> Result<(), Error> {
    let (plan, mut refs) = vm::load(worker, id).await?;
    let record: TaskRecord = serde_json::from_value(plan)?;
    let context = &record.plan.context;
    let (egress, revision) =
        crate::egress::definition(&worker.store.pool, &record.egress_policy).await?;
    vm::record_egress_revision(worker, id, &refs, revision).await?;
    let mut objects = vec![policy(worker, &record, &egress)?];
    if let Some(ca) = ca_config_map(worker, &record.plan).await? {
        objects.push(ca);
    }
    objects.push(transfer_secret(worker, &record).await?);
    objects.push(job(&record)?);
    if !vm::create_next(worker, context, &objects, &mut refs).await? {
        return Ok(());
    }
    mark_signed(worker, id).await?;
    vm::complete_create(worker, operation, vm::find(&refs, "Job")?, "ready").await
}

async fn pods(worker: &Worker, job: &ResourceRef) -> Result<Vec<DynamicObject>, Error> {
    let api: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &job.namespace,
        &network::api_resource("v1", "Pod"),
    );
    Ok(api
        .list(
            &ListParams::default()
                .labels(&format!("batch.kubernetes.io/controller-uid={}", job.uid)),
        )
        .await
        .map_err(CoreError::from)?
        .items)
}

fn phase_text(phase: &TaskPhase) -> Result<String, Error> {
    crate::store::enum_text(phase)
}
/// Public status of a task phase; the exact phase is in `observation.phase`.
#[must_use]
pub const fn task_status(phase: &TaskPhase) -> &'static str {
    match phase {
        TaskPhase::Queued | TaskPhase::Admitted => "creating",
        TaskPhase::Running | TaskPhase::Cancelling => "ready",
        TaskPhase::Succeeded | TaskPhase::Cancelled => "stopped",
        TaskPhase::Failed => "failed",
    }
}
fn public_conditions(conditions: &[Value]) -> Value {
    Value::Array(
        conditions
            .iter()
            .map(|c| json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":c["message"]}))
            .collect(),
    )
}

/// Recomposes the task row from its Job, Workload and Pods on any of their events.
pub async fn project(worker: &Worker, update: &ProjectionUpdate) -> Result<(), Error> {
    let id = update.resource.resource_id;
    let Some(row) = sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1 AND kind='task' AND cluster_id=$2")
        .bind(id)
        .bind(worker.cluster_id)
        .fetch_optional(&worker.store.pool)
        .await?
    else {
        return Ok(());
    };
    if update.status == ObservedStatus::Unknown {
        if update.resource.kind == "Job" {
            sqlx::query(
                "UPDATE resource.resource_projection SET status='unknown' WHERE resource_id=$1",
            )
            .bind(id)
            .execute(&worker.store.pool)
            .await?;
        }
        return Ok(());
    }
    let record: TaskRecord = serde_json::from_value(row.try_get("plan")?)?;
    let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
    let Some(job_ref) = refs.iter().find(|r| r.kind == "Job") else {
        return Ok(());
    };
    let client = TaskClient::new(worker.kube.clone());
    let Some(job) = client.observe(job_ref).await? else {
        if record.cancel_requested {
            write_projection(
                worker,
                id,
                &TaskPhase::Cancelled,
                None,
                json!([]),
                None,
                None,
            )
            .await?;
        }
        return Ok(());
    };
    let workloads = client.workloads(job_ref).await?;
    let pods = pods(worker, job_ref).await?;
    let observed = task::observe_task(&job, workloads.first(), &pods, record.cancel_requested);
    let message = record
        .publish_failure
        .clone()
        .or_else(|| {
            record
                .built_image_id
                .map(|image| format!("Built image {image}"))
        })
        .or(observed.message);
    let observation = ResourceObservation {
        phase: Some(phase_text(&observed.phase)?),
        reason: observed.reason,
        message,
        node_name: pods
            .iter()
            .find_map(|pod| pod.data["spec"]["nodeName"].as_str().map(str::to_owned)),
        ip_addresses: Vec::new(),
    };
    write_projection(
        worker,
        id,
        &observed.phase,
        Some(&job),
        public_conditions(&observed.conditions),
        Some(observation),
        Some(&job_ref.uid),
    )
    .await
}
async fn write_projection(
    worker: &Worker,
    id: Uuid,
    phase: &TaskPhase,
    job: Option<&DynamicObject>,
    conditions: Value,
    observation: Option<ResourceObservation>,
    uid: Option<&str>,
) -> Result<(), Error> {
    let observation = match observation {
        Some(observation) => observation,
        None => ResourceObservation {
            phase: Some(phase_text(phase)?),
            ..ResourceObservation::default()
        },
    };
    sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=now(),resource_version=COALESCE($4,p.resource_version),native_config=COALESCE($5,p.native_config),observation=$6 FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='task' AND l.cluster_id=$7 AND ($8::text IS NULL OR l.uid IS NULL OR l.uid=$8)")
        .bind(id)
        .bind(task_status(phase))
        .bind(conditions)
        .bind(job.and_then(ResourceExt::resource_version))
        .bind(job.map(serde_json::to_value).transpose()?)
        .bind(serde_json::to_value(observation)?)
        .bind(worker.cluster_id)
        .bind(uid)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}

/// `POST /stop`: Job (foreground) → Workloads → Pods gone, then `cancelled`.
pub async fn cancel(worker: &Worker, operation: Uuid, id: Uuid) -> Result<(), Error> {
    let (plan, refs) = vm::load(worker, id).await?;
    let record: TaskRecord = serde_json::from_value(plan)?;
    let job = vm::find(&refs, "Job")?.clone();
    let progress: Value =
        sqlx::query_scalar("SELECT progress FROM resource.operations WHERE operation_id=$1")
            .bind(operation)
            .fetch_one(&worker.store.pool)
            .await?;
    let client = TaskClient::new(worker.kube.clone());
    let state: TaskCancelProgress = if let Some(saved) = progress.get("cancel") {
        serde_json::from_value(saved.clone())?
    } else {
        if !record.cancel_requested
            && let Some(actual) = client.observe(&job).await?
            && matches!(
                task::observe_task(&actual, None, &[], false).phase,
                TaskPhase::Succeeded | TaskPhase::Failed
            )
        {
            return Err(Error::conflict("Task already finished"));
        }
        merge_plan(worker, id, json!({"cancelRequested":true})).await?;
        let mut workloads = Vec::new();
        for workload in client.workloads(&job).await? {
            workloads.push(ResourceRef {
                resource_id: id,
                cluster_id: job.cluster_id,
                api_version: "kueue.x-k8s.io/v1beta2".into(),
                kind: "Workload".into(),
                namespace: job.namespace.clone(),
                name: workload.name_any(),
                uid: workload.uid().ok_or(CoreError::IdentityChanged)?,
            });
        }
        TaskCancelProgress {
            job,
            job_gone: false,
            workloads,
            next_workload: 0,
            pods_gone: false,
        }
    };
    let next = client.advance_cancel(&state).await?;
    if next.phase() != TaskPhase::Cancelled {
        sqlx::query(
            "UPDATE resource.operations SET progress=progress||$2::jsonb WHERE operation_id=$1",
        )
        .bind(operation)
        .bind(json!({"cancel":next}))
        .execute(&worker.store.pool)
        .await?;
        return Ok(());
    }
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query("UPDATE resource.resource_locations SET lifecycle='stopped',revision=revision+1 WHERE resource_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE resource.resource_projection SET status='stopped',observation=$2,last_observed_at=now() WHERE resource_id=$1")
        .bind(id)
        .bind(json!({"phase":"cancelled","reason":null,"message":null,"nodeName":null,"ipAddresses":[]}))
        .execute(&mut *tx)
        .await?;
    finish(
        &mut tx,
        operation,
        &json!({"resourceId":id,"phase":"cancelled"}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// DELETE guard: a succeeded task whose outputs the worker tick has not yet
/// published (`settled`) would lose them, since deletion removes unsettled
/// staged outputs. Same selection as `tick`, restricted to succeeded tasks with
/// outputs; failed, cancelled, running and output-less tasks stay deletable.
pub async fn ensure_outputs_settled(pool: &sqlx::PgPool, id: Uuid) -> Result<(), Error> {
    let publishing: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.resource_locations l JOIN resource.resource_projection p USING(resource_id) WHERE l.resource_id=$1 AND l.kind='task' AND l.lifecycle='ready' AND COALESCE((l.plan->>'settled')::boolean,false)=false AND COALESCE((l.plan->>'cancelRequested')::boolean,false)=false AND p.observation->>'phase'='succeeded' AND jsonb_array_length(COALESCE(l.plan->'plan'->'spec'->'outputPaths','[]'::jsonb))>0)")
        .bind(id)
        .fetch_one(pool)
        .await?;
    if publishing {
        let detail = "Task outputs are still being published; retry shortly";
        return Err(Error::new(StatusCode::CONFLICT, "conflict", detail)
            .with_references([("taskOutputs".to_owned(), detail.to_owned())]));
    }
    Ok(())
}

/// Deletes Job (and its Pods) → transfer Secret → CA → policy; `true` once all are gone.
pub async fn delete(
    worker: &Worker,
    resource: &contracts::resource::Resource,
    refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    let context = vm::context(worker.stage, resource);
    let name = context.name();
    let expected = [
        ("batch/v1", "Job", name.clone()),
        ("v1", "Secret", format!("{name}-transfer")),
        ("v1", "ConfigMap", format!("{name}-ca")),
        ("cilium.io/v2", "CiliumNetworkPolicy", name),
    ];
    if vm::capture_named(worker, &context, refs, &expected).await? {
        return Ok(false);
    }
    if let Some(job) = refs.iter().find(|r| r.kind == "Job") {
        if !kubevirt::delete_observed(&worker.kube, job).await? {
            return Ok(false);
        }
        if !pods(worker, job).await?.is_empty() {
            return Ok(false);
        }
    }
    for kind in ["Secret", "ConfigMap", "CiliumNetworkPolicy"] {
        if let Some(target) = refs.iter().find(|r| r.kind == kind)
            && !kubevirt::delete_observed(&worker.kube, target).await?
        {
            return Ok(false);
        }
    }
    let (plan, _) = vm::load(worker, resource.resource_id).await?;
    let record: TaskRecord = serde_json::from_value(plan)?;
    if !record.settled || record.class == TaskClass::Build {
        // Unpublished staged outputs; published batch outputs are artifacts now.
        for index in 0..record.plan.spec.output_paths.len() {
            worker
                .artifacts
                .delete_all_versions(&output_key(worker, resource.resource_id, index)?)
                .await
                .map_err(crate::object_store)?;
        }
    }
    Ok(true)
}

/// Five-second convergence: re-sign transfer URLs of live tasks and publish
/// outputs of succeeded ones.
pub async fn tick(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query("SELECT resource_id,plan,refs FROM resource.resource_locations WHERE cluster_id=$1 AND ($2::uuid IS NULL OR project_id=$2) AND kind='task' AND lifecycle='ready' AND COALESCE((plan->>'settled')::boolean,false)=false AND COALESCE((plan->>'cancelRequested')::boolean,false)=false ORDER BY resource_id LIMIT 20")
        .bind(worker.cluster_id)
        .bind(worker.project_scope)
        .fetch_all(&worker.store.pool)
        .await?;
    for row in rows {
        let id: Uuid = row.try_get("resource_id")?;
        let record: TaskRecord = serde_json::from_value(row.try_get("plan")?)?;
        let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        if let Err(error) = settle(worker, id, &record, &refs).await {
            tracing::error!(
                event = "resource.task.settle.failed",
                diagnostic_code = error.code
            );
        }
    }
    Ok(())
}
async fn settle(
    worker: &Worker,
    id: Uuid,
    record: &TaskRecord,
    refs: &[ResourceRef],
) -> Result<(), Error> {
    let Some(job_ref) = refs.iter().find(|r| r.kind == "Job") else {
        return Ok(());
    };
    let Some(job) = TaskClient::new(worker.kube.clone())
        .observe(job_ref)
        .await?
    else {
        return Ok(());
    };
    let pods = pods(worker, job_ref).await?;
    match task::observe_task(&job, None, &pods, false).phase {
        TaskPhase::Succeeded => {
            let outcome = match pods
                .iter()
                .find_map(|pod| task::output_receipts(&record.plan, &job, pod).ok())
            {
                Some(receipts) => publish(worker, id, record, &receipts).await,
                None => Err(Error::unprocessable(
                    "protocol_failed",
                    "Task output receipts are missing",
                )),
            };
            let failure = match outcome {
                Ok(()) => None,
                Err(error) if error.status.is_server_error() => return Err(error),
                Err(error) => Some(format!("{}: {}", error.code, error.detail)),
            };
            merge_plan(worker, id, json!({"settled":true,"publishFailure":failure})).await
        }
        TaskPhase::Failed => merge_plan(worker, id, json!({"settled":true})).await,
        _ => {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            if record
                .transfer_signed_at
                .is_none_or(|at| now - at >= TRANSFER_REFRESH_SECONDS)
            {
                let secret = transfer_secret(worker, record).await?;
                vm::reapply_owned(worker, &record.plan.context, secret).await?;
                mark_signed(worker, id).await?;
            }
            Ok(())
        }
    }
}
/// Verifies one staged output against its receipt; returns `(version, media type)`.
async fn verified_output(
    worker: &Worker,
    key: &str,
    receipt: &task::OutputReceipt,
) -> Result<(String, String), Error> {
    let (version, size, media) = worker
        .artifacts
        .head_current(key)
        .await
        .map_err(crate::object_store)?;
    let media = if media.trim().is_empty() {
        "application/octet-stream".to_owned()
    } else {
        media
    };
    if size != receipt.size {
        return Err(Error::unprocessable(
            "protocol_failed",
            "Staged output size differs from its receipt",
        ));
    }
    let reference = contracts::ArtifactRef {
        artifact_id: contracts::ArtifactId::new(),
        store_binding: worker.artifacts.binding().into(),
        object_version: version.clone(),
        size_bytes: size,
        media_type: media.clone(),
    };
    let verified = worker
        .artifacts
        .read_verified_file(key, &reference)
        .await
        .map_err(crate::object_store)?;
    if verified.sha256() != receipt.sha256 {
        return Err(Error::unprocessable(
            "protocol_failed",
            "Staged output hash differs from its receipt",
        ));
    }
    Ok((version, media))
}
async fn publish(
    worker: &Worker,
    id: Uuid,
    record: &TaskRecord,
    receipts: &[task::OutputReceipt],
) -> Result<(), Error> {
    let project = record.plan.context.owner.project_id;
    if record.class == TaskClass::Build {
        return publish_build(worker, id, record, &receipts[0]).await;
    }
    for (index, receipt) in receipts.iter().enumerate() {
        let key = output_key(worker, id, index)?;
        let (version, media) = verified_output(worker, &key, receipt).await?;
        sqlx::query("INSERT INTO resource.artifacts(id,project_id,source_resource_id,name,media_type,size,sha256,object_key,created_at,expires_at,state,object_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,now(),now()+interval '7 days','ready',$9) ON CONFLICT (object_key) DO NOTHING")
            .bind(Uuid::now_v7())
            .bind(project)
            .bind(id)
            .bind(&receipt.path)
            .bind(media)
            .bind(i64::try_from(receipt.size).map_err(|_| Error::invalid("Output too large"))?)
            .bind(&receipt.sha256)
            .bind(&key)
            .bind(version)
            .execute(&worker.store.pool)
            .await?;
    }
    Ok(())
}
/// Pushes the verified OCI layout to Harbor and registers a project image that
/// the catalog then selftests. Registry credentials stay in the worker.
async fn publish_build(
    worker: &Worker,
    id: Uuid,
    record: &TaskRecord,
    receipt: &task::OutputReceipt,
) -> Result<(), Error> {
    let project = record.plan.context.owner.project_id;
    let name = record
        .image_name
        .as_deref()
        .ok_or_else(|| Error::invalid("Build image name missing"))?;
    let image_id = if let Some(image_id) = record.built_image_id {
        image_id
    } else {
        let image_id = Uuid::now_v7();
        merge_plan(worker, id, json!({"builtImageId":image_id})).await?;
        image_id
    };
    let key = output_key(worker, id, 0)?;
    let (version, _) = verified_output(worker, &key, receipt).await?;
    let url = worker
        .artifacts
        .presign_transfer_download(&key, &version, 600, crate::now()?)
        .await
        .map_err(crate::object_store)?
        .url;
    let directory = tempfile::tempdir_in(&worker.staging)?;
    let path = directory.path().join("layout.tar");
    let (_keep, stop) = tokio::sync::watch::channel(false);
    crate::images::verify_disk_download(
        &worker.outbound_http,
        &url,
        receipt.size,
        &receipt.sha256,
        &path,
        stop.clone(),
    )
    .await
    .map_err(crate::catalog::image_error)?;
    let harbor = crate::catalog::harbor_client(&worker.platform)
        .map_err(|_| Error::unavailable("Harbor credentials unavailable"))?;
    let harbor_project = worker
        .platform
        .harbor
        .catalog_repository
        .split('/')
        .next()
        .unwrap_or_default();
    let target = crate::images::RegistryLocation {
        base: worker.platform.harbor.base.clone(),
        repository: format!("{harbor_project}/projects/{}/{name}", project.simple()),
    };
    let reference = crate::images::publish_oci_layout(&harbor, &target, &path, stop)
        .await
        .map_err(crate::catalog::image_error)?;
    sqlx::query("INSERT INTO resource.images(id,name,kind,source,project_id,status,digest,size_bytes,created_by,import_state) VALUES($1,$2,'container',$3,$4,'verifying',$5,$6,$7,'{\"step\":\"selftest\"}') ON CONFLICT (id) DO NOTHING")
        .bind(image_id)
        .bind(name)
        .bind(json!({"harbor":{"reference":reference}}))
        .bind(project)
        .bind(&reference)
        .bind(i64::try_from(receipt.size).unwrap_or(i64::MAX))
        .bind(json!({"kind":"task","resourceId":id}))
        .execute(&worker.store.pool)
        .await?;
    worker
        .artifacts
        .delete_all_versions(&key)
        .await
        .map_err(crate::object_store)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogsQuery {
    tail_lines: Option<i64>,
}
/// `GET /api/v1/resources/{id}/logs`: the task container's log tail (viewer-readable).
pub async fn logs(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(q): Query<LogsQuery>,
) -> Result<Response, Error> {
    let resource = authorized(&s, &a, id, crate::identity::Access::View, false).await?;
    if resource.kind != ResourceKind::Task {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "execution_unsupported",
            "Logs are available only for task resources",
        ));
    }
    let tail = q.tail_lines.unwrap_or(200);
    if !(1..=5000).contains(&tail) {
        return Err(Error::invalid("tailLines must be 1..5000"));
    }
    let job = resource
        .references
        .iter()
        .find(|r| r.kind == "Job")
        .ok_or_else(|| Error::conflict("Task Job does not exist yet"))?;
    let pod = pods(&s.worker, job)
        .await?
        .into_iter()
        .filter(|pod| {
            pod.data
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .is_some_and(|statuses| {
                    statuses.iter().any(|status| {
                        status["name"] == "task"
                            && (status["state"]["running"].is_object()
                                || status["state"]["terminated"].is_object())
                    })
                })
        })
        .max_by_key(|pod| pod.metadata.creation_timestamp.clone())
        .ok_or_else(|| Error::conflict("Task container has not started"))?;
    let api: Api<Pod> = Api::namespaced(s.worker.kube.clone(), &job.namespace);
    let text = api
        .logs(
            &pod.name_any(),
            &LogParams {
                container: Some("task".into()),
                tail_lines: Some(tail),
                limit_bytes: Some(1 << 20),
                ..LogParams::default()
            },
        )
        .await
        .map_err(CoreError::from)?;
    Ok((
        [(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        text,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec() -> TaskResourceSpec {
        TaskResourceSpec {
            image_id: Some(Uuid::now_v7()),
            image_name: None,
            argv: vec!["true".into()],
            env: BTreeMap::new(),
            cpu: "1".into(),
            memory: "1Gi".into(),
            gpu: None,
            timeout_seconds: 60,
            input_artifacts: vec![],
            output_paths: vec!["out.txt".into()],
            node_group: None,
            egress_policy: "offline".into(),
            class: TaskClass::Batch,
        }
    }
    #[test]
    fn gpu_tasks_are_409_capability_unavailable() {
        let mut gpu = spec();
        gpu.gpu = Some(contracts::resource::GpuRequest {
            mode: contracts::resource::GpuShareMode::Exclusive,
            count: 1,
        });
        let error = check_spec(&gpu).err();
        assert_eq!(
            error
                .as_ref()
                .map(|e| (e.status, e.code.as_str(), e.detail.as_str())),
            Some((
                StatusCode::CONFLICT,
                "capability_unavailable",
                GPU_UNAVAILABLE
            ))
        );
        assert!(check_spec(&spec()).is_ok());
    }
    #[test]
    fn spec_rules_reject_escapes_and_class_mismatch() {
        let mut escape = spec();
        escape.output_paths = vec!["../x".into()];
        assert!(check_spec(&escape).is_err());
        let mut reserved = spec();
        reserved.env.insert("LW_X".into(), "1".into());
        assert!(check_spec(&reserved).is_err());
        let mut long = spec();
        long.timeout_seconds = 86401;
        assert!(check_spec(&long).is_err());
        let mut build = spec();
        build.class = TaskClass::Build;
        assert!(check_spec(&build).is_err());
        build.image_id = None;
        build.argv.clear();
        build.output_paths.clear();
        build.image_name = Some("app".into());
        build.input_artifacts = vec![contracts::resource::TaskInputArtifact {
            artifact_id: Uuid::now_v7(),
            path: "Containerfile".into(),
        }];
        assert!(check_spec(&build).is_ok());
    }
    #[test]
    fn placement_pins_runsc_group_and_egress() -> Result<(), Error> {
        let node = |labels: &[(&str, &str)]| NodeFacts {
            ready: true,
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            allocatable: BTreeMap::new(),
        };
        let nodes = [
            node(&[
                (RUNSC_LABEL, "true"),
                (crate::nodes::GROUP_LABEL, "general"),
            ]),
            node(&[(crate::nodes::GROUP_LABEL, "cpu-a")]),
        ];
        let selector = placement(&nodes, Some("general"), false)?;
        assert_eq!(selector.get(RUNSC_LABEL).map(String::as_str), Some("true"));
        assert!(
            placement(&nodes, Some("cpu-a"), false)
                .is_err_and(|e| e.code == "capability_unavailable")
        );
        assert!(
            placement(&nodes, Some("general"), true).is_err_and(|e| e.code == "egress_unavailable")
        );
        Ok(())
    }
    #[test]
    fn cancel_and_phase_status_mapping() {
        assert_eq!(task_status(&TaskPhase::Queued), "creating");
        assert_eq!(task_status(&TaskPhase::Cancelled), "stopped");
        assert_eq!(task_status(&TaskPhase::Failed), "failed");
    }
}
