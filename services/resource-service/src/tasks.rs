use crate::{
    Error,
    api::{ApiState, authorized},
    catalog_import::{Download, Upload},
    container::{self, CoreError, ResourceRef},
    controllers::{ObservedStatus, ProjectionUpdate},
    identity::{Actor, fact_id},
    kubevirt::{self, ResourceContext},
    network,
    profile::{self, NodeFacts},
    store::finish,
    task::{
        self, BUILD_OUTPUT, BUILDKIT_CONFIG_KEY, InputArtifact, PrivateMaterials, RUNSC_LABEL,
        TaskBindings, TaskCancelProgress, TaskClient, TaskPhase, TaskPlan, TaskSpec,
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
    CreateResource, EgressMode, ImageKind, OwnerService, ResourceKind, ResourceObservation, TaskClass,
    TaskResourceSpec,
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
const TRANSFER_REFRESH_SECONDS: i64 = 30 * 60;
pub(crate) const MAX_RESULT_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(test)]
mod evaluation_tests;
pub(crate) mod export;
pub const PROJECTED_KINDS: [&str; 3] = ["Job", "Workload", "Pod"];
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
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub built_image_id: Option<Uuid>,
    #[serde(default)]
    pub publish_failure: Option<String>,
    #[serde(default)]
    pub transfer_signed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) probe: Option<crate::vm_probe::Target>,
}
fn relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 96
        && std::path::Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}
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
struct AuthorizedTask {
    spec: TaskSpec,
    class: TaskClass,
    image_name: Option<String>,
    node_group: Option<String>,
    egress_policy: String,
    materials: Option<PrivateMaterials>,
}

// Never treat the result of another evaluation as an ordinary input, even if
// the requesting student owns the project and knows the artifact UUID.
async fn input_rows(
    pool: &sqlx::PgPool,
    project: Uuid,
    ids: &[Uuid],
) -> Result<Vec<sqlx::postgres::PgRow>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT a.id,a.name,a.size,a.sha256,a.source_resource_id,a.object_key,a.object_version,l.owner_id,l.owner_service, \
         o.request->>'experimentSubmissionId' AS submission \
         FROM unnest($1::uuid[]) WITH ORDINALITY AS i(id,n) \
         JOIN resource.artifacts a ON a.id=i.id \
         JOIN resource.resource_locations l ON l.resource_id=a.source_resource_id AND l.project_id=a.project_id \
         LEFT JOIN resource.operations o ON o.operation_id=a.operation_id \
         WHERE a.project_id=$2 AND a.state='ready' AND a.expires_at>now() AND a.object_version IS NOT NULL \
         AND o.action IS DISTINCT FROM 'export' \
         AND NOT (l.kind='task' AND l.owner_service='experiment') ORDER BY i.n",
    )
    .bind(ids)
    .bind(project)
    .fetch_all(pool)
    .await?;
    if rows.len() != ids.len() {
        return Err(Error::not_found());
    }
    Ok(rows)
}
fn input_artifact(row: &sqlx::postgres::PgRow, path: String) -> Result<InputArtifact, Error> {
    Ok(InputArtifact {
        artifact_id: row.try_get("id")?,
        path,
        size: u64::try_from(row.try_get::<i64, _>("size")?)
            .map_err(|_| Error::invalid("Invalid artifact size"))?,
        sha256: row.try_get("sha256")?,
    })
}
fn approved_grader(
    images: &[crate::settings::BuiltinImage],
    spec: &TaskSpec,
    materials: &[InputArtifact],
) -> Result<(), Error> {
    let approved = images.iter().find(|image| {
        image.kind == ImageKind::Container
            && matches!(image.name.as_str(), "grader-reference" | "grader-templates")
            && image.reference == spec.image
    });
    let Some(image) = approved else {
        return Err(Error::unprocessable(
            "invalid_argument",
            "Grader digest is not approved in this deployment; publish a release with an approved image",
        ));
    };
    // The argv is executed as root by the trusted supervisor. Approving the
    // image alone must not authorize a shell, python -c or a student script.
    let valid = match image.name.as_str() {
        "grader-reference" => {
            (spec.argv == ["python3", "/opt/lw-grader.py"]
                || spec.argv == ["python3", "/opt/lw-grader.py", "main.c"]
                || spec.argv == ["python3", "/opt/lw-grader.py", "main.cpp"])
                && (materials.is_empty()
                    || matches!(materials, [file] if file.path == "cases.json"))
        }
        "grader-templates" => {
            spec.argv == ["python3", "/opt/lw-probe.py"]
                && spec.output_paths == ["result.json"]
                && materials.is_empty()
                && matches!(spec.input_artifacts.as_slice(), [file] if file.path == "report.txt")
        }
        _ => false,
    };
    if !valid || !spec.env.is_empty() {
        return Err(Error::invalid("Unapproved grader command, environment or private materials"));
    }
    Ok(())
}
async fn evaluation_spec(
    s: &ApiState,
    actor: &Actor,
    body: &CreateResource,
) -> Result<AuthorizedTask, Error> {
    let facts = s.identity.experiment_operation(actor).ok_or_else(Error::forbidden)?;
    let intent = &facts["intent"];
    let spec = TaskSpec::deserialize(&body.spec)?;
    let evaluation = spec.evaluation.as_ref().ok_or_else(Error::forbidden)?;
    if !matches!(facts["action"].as_str(), Some("experimentEvaluate" | "experimentRegrade"))
        || fact_id(&facts["objectId"])? != evaluation.attempt_id
        || body.owner.owner_id != evaluation.attempt_id
        || fact_id(&facts["projectId"])? != body.project_id
    {
        return Err(Error::forbidden());
    }
    if spec.resources.gpu.is_some() {
        return Err(Error::capability(GPU_UNAVAILABLE));
    }
    if !(1..=100).contains(&spec.input_artifacts.len()) || evaluation.materials.len() > 1 {
        return Err(Error::invalid("Invalid submission or grader material count"));
    }
    let source = fact_id(&intent["resourceId"])?;
    let submission = fact_id(&intent["submissionId"])?.to_string();
    let ids: Vec<_> = spec.input_artifacts.iter().map(|i| i.artifact_id).collect();
    let rows = input_rows(&s.store.pool, body.project_id, &ids).await?;
    for (row, input) in rows.iter().zip(&spec.input_artifacts) {
        if row.try_get::<Uuid, _>("source_resource_id")? != source
            || row.try_get::<Option<&str>, _>("submission")? != Some(submission.as_str())
            || row.try_get::<&str, _>("name")? != input.path
            || row.try_get::<&str, _>("sha256")? != input.sha256
            || u64::try_from(row.try_get::<i64, _>("size")?).ok() != Some(input.size)
        {
            return Err(Error::not_found());
        }
    }
    // The lab's project is derived by Experiment at release authorization,
    // not provided by a student, the submission, or the public Task API.
    let materials = if evaluation.materials.is_empty() {
        None
    } else {
        let project_id = fact_id(&intent["materialProjectId"])?;
        let files = input_rows(&s.store.pool, project_id, &evaluation.materials)
            .await?
            .iter()
            .map(|row| input_artifact(row, row.try_get("name")?))
            .collect::<Result<_, Error>>()?;
        Some(PrivateMaterials { project_id, files })
    };
    approved_grader(
        &s.platform.builtin_images,
        &spec,
        materials.as_ref().map_or(&[], |m| m.files.as_slice()),
    )?;
    Ok(AuthorizedTask {
        spec,
        class: TaskClass::Batch,
        image_name: None,
        node_group: None,
        egress_policy: "offline".into(),
        materials,
    })
}
async fn ordinary_spec(s: &ApiState, actor: &Actor, body: &CreateResource) -> Result<AuthorizedTask, Error> {
    let spec = TaskResourceSpec::deserialize(&body.spec)?;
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
    let build = spec.class == TaskClass::Build;
    let ids: Vec<_> = spec.input_artifacts.iter().map(|i| i.artifact_id).collect();
    let rows = input_rows(pool, body.project_id, &ids).await?;
    if actor.client_id.starts_with("lw-workspace-") {
        for row in &rows {
            if row.try_get::<String, _>("owner_service")? != "workspace"
                || row.try_get::<Uuid, _>("owner_id")? != body.owner.owner_id
            {
                return Err(Error::not_found());
            }
        }
    }
    let inputs = rows.iter().zip(spec.input_artifacts)
        .map(|(row, input)| input_artifact(row, input.path))
        .collect::<Result<_, _>>()?;
    Ok(AuthorizedTask {
        spec: TaskSpec {
            image,
            argv: spec.argv,
            env: spec.env,
            resources: contracts::experiment::TaskResources {
                cpu: spec.cpu,
                memory: spec.memory,
                gpu: None,
            },
            timeout_seconds: spec.timeout_seconds,
            input_artifacts: inputs,
            output_paths: if build { vec![BUILD_OUTPUT.into()] } else { spec.output_paths },
            queue: if build { "build" } else { "batch" }.into(),
            evaluation: None,
        },
        class: spec.class,
        image_name: spec.image_name,
        node_group: spec.node_group,
        egress_policy: spec.egress_policy,
        materials: None,
    })
}
pub async fn authorize_create(
    s: &ApiState,
    actor: &Actor,
    id: Uuid,
    body: &CreateResource,
) -> Result<(Value, Value), Error> {
    let experiment = body.owner.owner_service == OwnerService::Experiment;
    let task = if experiment {
        evaluation_spec(s, actor, body).await?
    } else {
        ordinary_spec(s, actor, body).await?
    };
    let probe = if experiment && task.spec.argv == crate::vm_probe::ARGV {
        Some(crate::vm_probe::authorize(s, actor, body, &task.spec).await
            .map_err(|_| crate::vm_probe::invalid())?)
    } else {
        None
    };
    plan_task(s, id, body, task, None, probe).await
}

async fn plan_task(
    s: &ApiState, id: Uuid, body: &CreateResource, task: AuthorizedTask,
    export: Option<&export::Source>,
    probe: Option<crate::vm_probe::Target>,
) -> Result<(Value, Value), Error> {
    let experiment = body.owner.owner_service == OwnerService::Experiment;
    let AuthorizedTask { spec, class, image_name, node_group, egress_policy, materials } = task;
    let pool = &s.store.pool;
    let (egress, egress_revision) = profile::egress_mode(pool, &egress_policy)
        .await?
        .ok_or_else(|| {
            Error::unprocessable("invalid_argument", "Egress policy does not exist")
                .with_field("egressPolicy", "unknown egress policy")
        })?;
    if experiment && egress != EgressMode::None {
        return Err(Error::capability("Evaluation requires an offline egress policy"));
    }
    let (limits, _) =
        crate::limits::effective(pool, &s.platform.project_defaults, body.project_id).await?;
    let exceeds = |a: Option<u64>, b: Option<u64>| a.zip(b).is_none_or(|(a, b)| a > b);
    if exceeds(
        profile::cpu_millis(&spec.resources.cpu),
        profile::cpu_millis(&limits.cpu),
    ) || exceeds(
        profile::memory_bytes(&spec.resources.memory),
        profile::memory_bytes(&limits.memory),
    ) {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "quota_exceeded",
            "Task cpu/memory exceed the project limits",
        )
        .with_field("cpu", "cpu or memory exceeds the project limits"));
    }
    let nodes: Vec<NodeFacts> = Api::<Node>::all(s.worker.kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(CoreError::from)?
        .items
        .iter()
        .map(NodeFacts::from_node)
        .collect();
    let node_selector = placement(&nodes, node_group.as_deref(), egress != EgressMode::None)?;
    let context = ResourceContext {
        resource_id: id,
        cluster_id: body.cluster_id,
        stage: s.worker.stage,
        owner: container::ResourceOwner {
            project_id: body.project_id,
            owner_service: body.owner.owner_service,
            owner_id: body.owner.owner_id,
        },
        // A Task is one-shot work, not a student environment, so a classroom
        // reservation never raises its class to the course window.
        in_course_window: false,
    };
    let name = context.name();
    let plan = TaskPlan {
        context,
        spec,
        bindings: TaskBindings {
            task_io_image: s.platform.task_io_image.clone(),
            transfer_secret: format!("{name}-transfer"),
            experiment_authorized: experiment,
            materials,
            build_authorized: class == TaskClass::Build,
            ca_bundle_config_map: s
                .platform
                .transfer_ca_file
                .as_ref()
                .map(|_| format!("{name}-ca")),
            node_selector,
        },
    };
    let record = TaskRecord {
        plan,
        egress_policy,
        class,
        image_name,
        cancel_requested: false,
        settled: false,
        built_image_id: None,
        publish_failure: None,
        transfer_signed_at: None,
        probe,
    };
    let job = match export {
        Some(input) => export::render(&record, input)?,
        None => job(&record)?,
    };
    crate::queues::check_admissible(&s.worker, node_group.as_deref(), &job).await?;
    crate::queues::check_project_quota(&s.worker, body.project_id, &job).await?;
    // The verifier has its own short-lived policy, not a mutable egress binding.
    let storage = if record.probe.is_some() {
        json!({})
    } else {
        json!({"egressPolicy":record.egress_policy,"egressPolicyRevision":egress_revision})
    };
    Ok((serde_json::to_value(&record)?, storage))
}
fn output_key(worker: &Worker, id: Uuid, index: usize) -> Result<String, Error> {
    worker
        .artifacts
        .scoped_key(&format!("tasks/{}/{index}", id.simple()))
        .map_err(crate::object_store)
}
pub fn policy(
    worker: &Worker,
    record: &TaskRecord,
    egress: &network::EgressDefinition,
) -> Result<DynamicObject, Error> {
    let context = &record.plan.context;
    if let Some(target) = &record.probe {
        return crate::vm_probe::policy(context, target);
    }
    let evaluation = record.plan.spec.evaluation.is_some();
    let offline = network::EgressDefinition::none();
    let mut policy = network::sandbox_policy(
        context.stage,
        context.owner.project_id,
        context.resource_id,
        &worker.facts,
        if evaluation { &[] } else { &worker.endpoints },
        &worker.platform.model_endpoints,
        if evaluation { &offline } else { egress },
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
async fn downloads(
    worker: &Worker,
    project: Uuid,
    files: &[InputArtifact],
    at: contracts::UtcTimestamp,
) -> Result<Vec<Download>, Error> {
    let ids: Vec<_> = files.iter().map(|i| i.artifact_id).collect();
    let rows = input_rows(&worker.store.pool, project, &ids).await?;
    let mut inputs = Vec::with_capacity(files.len());
    for (row, input) in rows.iter().zip(files) {
        let version: &str = row.try_get("object_version")?;
        let signed = worker
            .artifacts
            .presign_transfer_download(
                row.try_get("object_key")?,
                version,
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
    Ok(inputs)
}
async fn transfer_secret(worker: &Worker, record: &TaskRecord) -> Result<DynamicObject, Error> {
    let plan = &record.plan;
    let at = crate::now()?;
    let inputs = downloads(worker, plan.context.owner.project_id, &plan.spec.input_artifacts, at).await?;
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
            max_bytes: if plan.spec.evaluation.is_some() {
                MAX_RESULT_BYTES.min(worker.artifacts.max_object_bytes())
            } else {
                worker.artifacts.max_object_bytes()
            },
        });
    }
    let mut data = json!({"inputs.json":serde_json::to_string(&inputs)?,"outputs.json":serde_json::to_string(&outputs)?});
    if let Some(materials) = &plan.bindings.materials {
        let files = downloads(worker, materials.project_id, &materials.files, at).await?;
        data["materials.json"] = json!(serde_json::to_string(&files)?);
    }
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
    if let Some(target) = &record.probe {
        return crate::vm_probe::render(record, target);
    }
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
    if let Some(target) = &record.probe {
        match crate::vm_probe::create(worker, &record, target, &mut refs).await {
            Ok(true) => return vm::complete_create(worker, operation, vm::find(&refs, "Job")?, "ready").await,
            Ok(false) => return Ok(()),
            Err(_) => {
                crate::vm_probe::abort(worker, &record, &mut refs).await?;
                return Err(crate::vm_probe::invalid());
            }
        }
    }
    if record.plan.spec.evaluation.is_some() && record.plan.spec.argv == crate::vm_probe::ARGV {
        return Err(crate::vm_probe::invalid());
    }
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
    let record: TaskRecord = serde_json::from_value(row.try_get("plan")?)?;
    let evaluation = record.plan.spec.evaluation.is_some();
    if evaluation && (record.settled || record.cancel_requested) {
        return Ok(());
    }
    if update.status == ObservedStatus::Unknown {
        if update.resource.kind == "Job" && !evaluation {
            sqlx::query(
                "UPDATE resource.resource_projection SET status='unknown' WHERE resource_id=$1",
            )
            .bind(id)
            .execute(&worker.store.pool)
            .await?;
        }
        return Ok(());
    }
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
    if evaluation && matches!(observed.phase, TaskPhase::Succeeded | TaskPhase::Failed) {
        // Job Complete precedes version, digest and protocol checks. Only the
        // settlement transaction may expose a terminal evaluation to Experiment.
        return write_projection(
            worker,
            id,
            &TaskPhase::Running,
            None,
            json!([]),
            Some(ResourceObservation {
                phase: Some("running".into()),
                reason: Some("Finalizing".into()),
                ..ResourceObservation::default()
            }),
            Some(&job_ref.uid),
        )
        .await;
    }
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
    sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=now(),resource_version=COALESCE($4,p.resource_version),native_config=COALESCE($5,p.native_config),observation=$6 FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='task' AND l.cluster_id=$7 AND ($8::text IS NULL OR l.uid IS NULL OR l.uid=$8) AND (l.owner_service<>'experiment' OR COALESCE(p.observation->>'phase','') NOT IN ('succeeded','failed','cancelled'))")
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
    if record.probe.is_some() {
        crate::vm_probe::cleanup(worker, &refs).await?;
    }
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query("UPDATE resource.resource_locations SET lifecycle='stopped',revision=revision+1 WHERE resource_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE resource.resource_projection SET status='stopped',observation=$2,last_observed_at=now() WHERE resource_id=$1")
        .bind(id)
        .bind(json!({"phase":"cancelled","reason":"Cancelled","message":null,"nodeName":null,"ipAddresses":[]}))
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
    let (plan, _) = vm::load(worker, resource.resource_id).await?;
    // Never adopt or clean up an unrecorded name collision on an export.
    if plan.get("export").is_none() && vm::capture_named(worker, &context, refs, &expected).await? {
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
    let record: TaskRecord = serde_json::from_value(plan)?;
    if !record.settled || record.class == TaskClass::Build {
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
pub async fn tick(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query("SELECT l.resource_id,l.plan,l.refs FROM resource.resource_locations l JOIN resource.resource_projection p USING(resource_id) WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND l.kind='task' AND l.lifecycle='ready' AND COALESCE((l.plan->>'settled')::boolean,false)=false AND COALESCE((l.plan->>'cancelRequested')::boolean,false)=false ORDER BY (l.plan ? 'probe') DESC,COALESCE(p.observation->>'reason'='Finalizing',false) DESC,l.resource_id LIMIT 20")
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
fn evaluation_failure(job: &DynamicObject, pods: &[DynamicObject]) -> &'static str {
    let mut failed = false;
    let mut invalid_result = false;
    for status in pods
        .iter()
        .filter_map(|pod| pod.data["status"]["containerStatuses"].as_array())
        .flatten()
    {
        if status["name"] == "task" {
            let terminated = &status["state"]["terminated"];
            if terminated["reason"] == "OOMKilled" {
                return "OOMKilled";
            }
            failed |= terminated["exitCode"].as_i64().is_some_and(|code| code != 0);
        } else if status["name"] == "results" {
            invalid_result |= crate::diagnostics::task_io_message(
                &status["state"]["terminated"],
                &["task_io_integrity_failed", "task_io_failed"],
            )
            .is_some();
        }
    }
    if job.data["status"]["conditions"].as_array().is_some_and(|items| {
        items.iter().any(|c| c["status"] == "True" && c["reason"] == "DeadlineExceeded")
    }) {
        "DeadlineExceeded"
    } else if failed {
        "NonZeroExit"
    } else if invalid_result {
        "protocol_failed"
    } else {
        "JobFailed"
    }
}
async fn finish_evaluation(
    worker: &Worker,
    job_ref: &ResourceRef,
    job: Option<&DynamicObject>,
    failure: Option<&str>,
) -> Result<(), Error> {
    let mut tx = worker.store.pool.begin().await?;
    let changed: Option<bool> = sqlx::query_scalar(
        "UPDATE resource.resource_locations SET plan=plan||'{\"settled\":true}'::jsonb \
         WHERE resource_id=$1 AND uid=$2 AND lifecycle='ready' AND owner_service='experiment' \
         AND NOT (plan->>'settled')::boolean AND NOT (plan->>'cancelRequested')::boolean RETURNING plan ? 'probe'",
    )
    .bind(job_ref.resource_id)
    .bind(&job_ref.uid)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(probe) = changed {
        let (phase, condition) = if failure.is_some() {
            (TaskPhase::Failed, "Failed")
        } else {
            (TaskPhase::Succeeded, "Complete")
        };
        let observation = ResourceObservation {
            phase: Some(phase_text(&phase)?),
            reason: failure.or(probe.then_some("VerifiedEvidence")).map(str::to_owned),
            ..ResourceObservation::default()
        };
        sqlx::query(
            "UPDATE resource.resource_projection SET status=$2,conditions=$3,observation=$4, \
             native_config=$5,resource_version=$6,last_observed_at=now() WHERE resource_id=$1",
        )
        .bind(job_ref.resource_id)
        .bind(task_status(&phase))
        .bind(json!([{"type":condition,"status":"True","reason":failure,"message":null}]))
        .bind(serde_json::to_value(observation)?)
        .bind(job.map(serde_json::to_value).transpose()?)
        .bind(job.and_then(ResourceExt::resource_version))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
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
    let evaluation = record.plan.spec.evaluation.is_some();
    if let Some(target) = &record.probe {
        return settle_probe(worker, record, target, job_ref, refs).await;
    }
    if evaluation && record.plan.spec.argv == crate::vm_probe::ARGV {
        return finish_evaluation(worker, job_ref, None, Some("invalid_evidence")).await;
    }
    let Some(job) = TaskClient::new(worker.kube.clone())
        .observe(job_ref)
        .await?
    else {
        if evaluation {
            return finish_evaluation(worker, job_ref, None, Some("JobMissing")).await;
        }
        return Ok(());
    };
    match task::observe_task(&job, None, &[], false).phase {
        TaskPhase::Succeeded => {
            let pods = pods(worker, job_ref).await?;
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
            if evaluation {
                let failure = match outcome {
                    Ok(()) => None,
                    Err(error) if error.status.is_server_error() => {
                        // The collector has completed; a permanently missing
                        // object must not strand the attempt in running.
                        let completed = job.data["status"]["completionTime"]
                            .as_str()
                            .and_then(|s| crate::parse_time(s).ok());
                        if completed.is_some_and(|t| {
                            time::OffsetDateTime::now_utc() - t.get() < time::Duration::minutes(2)
                        }) {
                            return Err(error);
                        }
                        Some("ArtifactUnavailable")
                    }
                    Err(_) => Some("protocol_failed"),
                };
                return finish_evaluation(worker, job_ref, Some(&job), failure).await;
            }
            let failure = match outcome {
                Ok(()) => None,
                Err(error) if error.status.is_server_error() => return Err(error),
                Err(error) => Some(format!("{}: {}", error.code, error.detail)),
            };
            merge_plan(worker, id, json!({"settled":true,"publishFailure":failure})).await
        }
        TaskPhase::Failed if evaluation => {
            let reason = evaluation_failure(&job, &pods(worker, job_ref).await?);
            finish_evaluation(worker, job_ref, Some(&job), Some(reason)).await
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
async fn settle_probe(
    worker: &Worker, record: &TaskRecord, target: &crate::vm_probe::Target,
    job_ref: &ResourceRef, refs: &[ResourceRef],
) -> Result<(), Error> {
    let id = job_ref.resource_id;
    let job = match TaskClient::new(worker.kube.clone()).observe(job_ref).await {
        Ok(job) => job,
        Err(CoreError::IdentityChanged) => None,
        Err(error) => return Err(error.into()),
    };
    let phase = job.as_ref().map(|j| task::observe_task(j, None, &[], false).phase);
    if !matches!(phase, None | Some(TaskPhase::Succeeded | TaskPhase::Failed)) {
        if !target.expired() { return Ok(()); }
        kubevirt::delete_observed(&worker.kube, job_ref).await?;
    }
    crate::vm_probe::cleanup(worker, refs).await?;
    let verified = async {
        let job = job.as_ref().ok_or_else(crate::vm_probe::invalid)?;
        let observed = pods(worker, job_ref).await?;
        let bytes = crate::vm_probe::result(worker, record, target, job, &observed).await?;
        let key = output_key(worker, id, 0)?;
        let receipt = task::OutputReceipt {
            size: bytes.len() as u64,
            path: "result.json".into(),
            sha256: persistence::Sha256Digest::of_bytes(&bytes).to_string(),
        };
        let temporary = tempfile::NamedTempFile::new_in(&worker.staging)?;
        tokio::fs::write(temporary.path(), &bytes).await?;
        // A previous worker may have completed its conditional PUT before
        // losing the lease. publish() still verifies the exact bytes/version.
        if worker.artifacts.put_versioned_file(&key, temporary.path(), receipt.size, "application/json").await.is_err() {
            worker.artifacts.current_version(&key).await.map_err(crate::object_store)?;
        }
        publish(worker, id, record, &[receipt]).await
    }.await;
    let failure = verified.err().map(|_| "invalid_evidence");
    finish_evaluation(worker, job_ref, job.as_ref(), failure).await?;
    tracing::info!(event="resource.routing_probe.settled", resource_id=%id,
        attempt_id=%record.plan.context.owner.owner_id, verified=failure.is_none());
    Ok(())
}

async fn verified_output(
    worker: &Worker,
    key: &str,
    receipt: &task::OutputReceipt,
    evaluation: bool,
) -> Result<(String, String), Error> {
    if evaluation && !(1..=MAX_RESULT_BYTES).contains(&receipt.size) {
        return Err(Error::unprocessable("protocol_failed", "Invalid grader result size"));
    }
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
    if evaluation {
        let bytes = tokio::fs::read(verified.path()).await?;
        let result = contracts::parse_strict_json::<contracts::experiment::EvaluationResult>(&bytes)
            .map_err(|_| Error::unprocessable("protocol_failed", "Invalid grader result"))?;
        if result.version != "1" {
            return Err(Error::unprocessable("protocol_failed", "Unknown grader result version"));
        }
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
        let (version, media) =
            verified_output(worker, &key, receipt, record.plan.spec.evaluation.is_some()).await?;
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
    let (version, _) = verified_output(worker, &key, receipt, false).await?;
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
