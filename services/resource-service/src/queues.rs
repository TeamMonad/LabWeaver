//! Kueue objects owned by Resource (M5.2). `resource.queue_quotas` is the only
//! source of nominal quota; the stage leader converges one `ResourceFlavor`
//! `lw-<stage>-<group>` per row and the stage `ClusterQueue` `lw-<stage>-tasks`.
//! Project `LocalQueue`s come from `network::project_objects`.
use crate::{
    Error,
    api::{ApiState, MutationJson},
    container::{CoreError, Stage},
    identity::Actor,
    limits::expected_revision,
    network::{CONTAINER_DEFAULT_REQUEST, api_resource, dynamic},
    nodes::{GROUP_LABEL, milli},
    profile::valid_quantity,
    task::RUNSC_LABEL,
    worker::Worker,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use contracts::resource::{
    PutQueueQuota, QueueFlavorUsage, QueueOverview, QueueQuota, QueueWorkload,
};
use kube::{
    Api,
    api::{DynamicObject, Patch, PatchParams},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{collections::BTreeMap, sync::Arc};

const API_VERSION: &str = "kueue.x-k8s.io/v1beta2";
const FIELD_MANAGER: &str = "labweaver-resource-queues";
/// Every flavor lists these in this order, as Kueue requires per resource group.
const COVERED: [&str; 5] = [
    "cpu",
    "memory",
    "ephemeral-storage",
    "nvidia.com/gpu",
    "nvidia.com/gpu.shared",
];

#[must_use]
pub fn cluster_queue_name(stage: Stage) -> String {
    format!("lw-{}-tasks", stage.as_str())
}
#[must_use]
pub fn flavor_name(stage: Stage, group: &str) -> String {
    format!("lw-{}-{group}", stage.as_str())
}
fn valid_group(group: &str) -> bool {
    let bytes = group.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes.first() != Some(&b'-')
        && bytes.last() != Some(&b'-')
}
fn validate(group: &str, body: &PutQueueQuota) -> Result<(), Error> {
    if !valid_group(group) {
        return Err(Error::invalid("Invalid node group name"));
    }
    if !valid_quantity(&body.cpu, false)
        || !valid_quantity(&body.memory, true)
        || !valid_quantity(&body.ephemeral_storage, true)
        || body.gpu > 64
        || body.gpu_shared > 1024
    {
        return Err(Error::invalid(
            "cpu/memory/ephemeralStorage must be Kubernetes quantities; gpu<=64, gpuShared<=1024",
        ));
    }
    Ok(())
}
fn labels(stage: Stage) -> Value {
    json!({"labweaver.io/stage":stage.as_str(),"app.kubernetes.io/managed-by":"labweaver-resource"})
}
fn quota(row: &sqlx::postgres::PgRow) -> Result<QueueQuota, Error> {
    let count = |name: &str| -> Result<u32, Error> {
        u32::try_from(row.try_get::<i32, _>(name)?).map_err(|_| Error::invalid("Invalid quota"))
    };
    let revision: i64 = row.try_get("revision")?;
    let provisioned: i64 = row.try_get("provisioned_revision")?;
    Ok(QueueQuota {
        node_group: row.try_get("node_group")?,
        cpu: row.try_get("cpu")?,
        memory: row.try_get("memory")?,
        ephemeral_storage: row.try_get("ephemeral_storage")?,
        gpu: count("gpu")?,
        gpu_shared: count("gpu_shared")?,
        revision: u64::try_from(revision).map_err(|_| Error::invalid("Invalid revision"))?,
        applied: provisioned >= revision,
    })
}
async fn quotas(pool: &sqlx::PgPool) -> Result<Vec<QueueQuota>, Error> {
    sqlx::query("SELECT node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared,revision,provisioned_revision FROM resource.queue_quotas ORDER BY node_group")
        .fetch_all(pool)
        .await?
        .iter()
        .map(quota)
        .collect()
}

/// One `ResourceFlavor` per node group, pinned to gVisor-verified nodes.
pub fn render_flavor(stage: Stage, group: &str) -> Result<DynamicObject, CoreError> {
    dynamic(
        API_VERSION,
        "ResourceFlavor",
        json!({"metadata":{"name":flavor_name(stage, group),"labels":labels(stage)},
            "spec":{"nodeLabels":{GROUP_LABEL:group,RUNSC_LABEL:"true"}}}),
    )
}
/// The stage `ClusterQueue`: only this stage's namespaces, FIFO without cohort.
pub fn render_cluster_queue(
    stage: Stage,
    quotas: &[QueueQuota],
) -> Result<DynamicObject, CoreError> {
    let flavors: Vec<Value> = quotas
        .iter()
        .map(|q| {
            let values = [
                json!(q.cpu),
                json!(q.memory),
                json!(q.ephemeral_storage),
                json!(q.gpu),
                json!(q.gpu_shared),
            ];
            json!({"name":flavor_name(stage, &q.node_group),
                "resources":COVERED.iter().zip(values).map(|(name, quota)| json!({"name":name,"nominalQuota":quota})).collect::<Vec<_>>()})
        })
        .collect();
    dynamic(
        API_VERSION,
        "ClusterQueue",
        json!({"metadata":{"name":cluster_queue_name(stage),"labels":labels(stage)},
            "spec":{"namespaceSelector":{"matchLabels":{"labweaver.io/stage":stage.as_str()}},
                "queueingStrategy":"BestEffortFIFO",
                "resourceGroups":[{"coveredResources":COVERED,"flavors":flavors}]}}),
    )
}
async fn apply(worker: &Worker, object: &DynamicObject) -> Result<(), CoreError> {
    let types = object
        .types
        .as_ref()
        .ok_or(CoreError::Invalid("missing type"))?;
    let name = object
        .metadata
        .name
        .as_deref()
        .ok_or(CoreError::Invalid("missing name"))?;
    let api: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &api_resource(&types.api_version, &types.kind),
    );
    api.patch(
        name,
        &PatchParams::apply(FIELD_MANAGER).force(),
        &Patch::Apply(object),
    )
    .await?;
    Ok(())
}

/// Leader-only convergence on the governance tick. Applies when any quota row
/// is unapplied or the `ClusterQueue` is missing. Test runners with a project
/// scope never touch the shared stage queue.
pub async fn converge(worker: &Worker) -> Result<(), Error> {
    if worker.project_scope.is_some() {
        return Ok(());
    }
    let rows = quotas(&worker.store.pool).await?;
    let queues: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &api_resource(API_VERSION, "ClusterQueue"),
    );
    let missing = queues
        .get_opt(&cluster_queue_name(worker.stage))
        .await
        .map_err(CoreError::from)?
        .is_none();
    if rows.is_empty() || (!missing && rows.iter().all(|q| q.applied)) {
        return Ok(());
    }
    for q in &rows {
        apply(worker, &render_flavor(worker.stage, &q.node_group)?).await?;
    }
    apply(worker, &render_cluster_queue(worker.stage, &rows)?).await?;
    for q in rows.iter().filter(|q| !q.applied) {
        sqlx::query("UPDATE resource.queue_quotas SET provisioned_revision=$2 WHERE node_group=$1 AND provisioned_revision<$2")
            .bind(&q.node_group)
            .bind(i64::try_from(q.revision).map_err(|_| Error::invalid("Invalid revision"))?)
            .execute(&worker.store.pool)
            .await?;
    }
    Ok(())
}

/// One resource of a Pod as Kueue counts it, in milli-units: regular containers
/// add up and the largest init container is a floor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Demand {
    /// `(container name, request)` of every regular container, in Pod order.
    pub containers: Vec<(String, u128)>,
    pub init: u128,
}
impl Demand {
    #[must_use]
    pub fn total(&self) -> u128 {
        self.sum().max(self.init)
    }
    fn sum(&self) -> u128 {
        self.containers.iter().map(|(_, value)| value).sum()
    }
}
fn quantity(value: &Value) -> Option<u128> {
    match value {
        Value::String(text) => milli(text),
        Value::Number(number) => milli(&number.to_string()),
        _ => None,
    }
}
/// Kueue's effective container requests: declared requests, then the project
/// `LimitRange` defaults for missing ones, then limits for any still missing.
fn container_requests(container: &Value) -> BTreeMap<String, u128> {
    let resources = &container["resources"];
    let mut requests: BTreeMap<String, u128> = BTreeMap::new();
    for (name, value) in resources["requests"].as_object().into_iter().flatten() {
        if let Some(value) = quantity(value) {
            requests.insert(name.clone(), value);
        }
    }
    for (name, value) in CONTAINER_DEFAULT_REQUEST {
        if let Some(value) = milli(value) {
            requests.entry(name.to_owned()).or_insert(value);
        }
    }
    for (name, value) in resources["limits"].as_object().into_iter().flatten() {
        if let Some(value) = quantity(value) {
            requests.entry(name.clone()).or_insert(value);
        }
    }
    requests
}
/// Per-resource requests of a rendered Pod spec exactly as Kueue sums its Workload.
#[must_use]
pub fn pod_demand(pod: &Value) -> BTreeMap<String, Demand> {
    let mut demand: BTreeMap<String, Demand> = BTreeMap::new();
    for container in pod["containers"].as_array().into_iter().flatten() {
        let name = container["name"].as_str().unwrap_or_default();
        for (resource, value) in container_requests(container) {
            demand
                .entry(resource)
                .or_default()
                .containers
                .push((name.to_owned(), value));
        }
    }
    for container in pod["initContainers"].as_array().into_iter().flatten() {
        for (resource, value) in container_requests(container) {
            let entry = demand.entry(resource).or_default();
            entry.init = entry.init.max(value);
        }
    }
    demand
}
/// Largest nominal quota per resource, `(milli, quantity text)`, over the
/// `ClusterQueue` flavors a task can use: its node group's flavor, or every
/// flavor without a group. `None` when no flavor is usable. There is no cohort,
/// so nominal quota is also the ceiling.
#[must_use]
pub fn nominal_limits(
    stage: Stage,
    queue: &Value,
    node_group: Option<&str>,
) -> Option<BTreeMap<String, (u128, String)>> {
    let wanted = node_group.map(|group| flavor_name(stage, group));
    let mut limits: BTreeMap<String, (u128, String)> = BTreeMap::new();
    let mut usable = false;
    for group in queue["spec"]["resourceGroups"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for flavor in group["flavors"].as_array().into_iter().flatten() {
            if wanted
                .as_deref()
                .is_some_and(|name| flavor["name"].as_str() != Some(name))
            {
                continue;
            }
            usable = true;
            for resource in flavor["resources"].as_array().into_iter().flatten() {
                let (Some(name), Some(value)) = (
                    resource["name"].as_str(),
                    quantity(&resource["nominalQuota"]),
                ) else {
                    continue;
                };
                let text = match &resource["nominalQuota"] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                let entry = limits
                    .entry(name.to_owned())
                    .or_insert((value, text.clone()));
                if value > entry.0 {
                    *entry = (value, text);
                }
            }
        }
    }
    usable.then_some(limits)
}
fn violation_field(resource: &str) -> String {
    match resource {
        "nvidia.com/gpu" | "nvidia.com/gpu.shared" => "gpu".into(),
        "ephemeral-storage" => "ephemeralStorage".into(),
        other => other.into(),
    }
}
/// Human quantity of a milli-unit value: cores for cpu, binary units for bytes.
/// Bytes that are no exact binary unit show as whole Mi rounded down (as VM quota
/// messages do), so a remaining amount is never overstated.
fn show(resource: &str, value: u128) -> String {
    match resource {
        "cpu" if value.is_multiple_of(1000) => (value / 1000).to_string(),
        "cpu" => format!("{value}m"),
        "memory" | "ephemeral-storage" => {
            let bytes = value.div_ceil(1000);
            [("Ti", 40), ("Gi", 30), ("Mi", 20), ("Ki", 10)]
                .iter()
                .find(|(_, shift)| bytes >= 1 << shift && bytes.is_multiple_of(1 << shift))
                .map_or_else(
                    || {
                        if bytes >= 1 << 20 {
                            format!("{}Mi", bytes >> 20)
                        } else {
                            bytes.to_string()
                        }
                    },
                    |(suffix, shift)| format!("{}{suffix}", bytes >> shift),
                )
        }
        _ => value.div_ceil(1000).to_string(),
    }
}
/// `(field, message)` for every resource whose total request exceeds the
/// largest usable nominal quota; resources the queue does not cover have none.
#[must_use]
pub fn admission_violations(
    queue: &str,
    demand: &BTreeMap<String, Demand>,
    limits: &BTreeMap<String, (u128, String)>,
) -> Vec<(String, String)> {
    demand
        .iter()
        .filter_map(|(resource, demand)| {
            let total = demand.total();
            let (limit, text) = limits
                .get(resource)
                .map_or((0, "0"), |(value, text)| (*value, text.as_str()));
            if total == 0 || total <= limit {
                return None;
            }
            let parts = demand
                .containers
                .iter()
                .map(|(name, value)| {
                    let value = show(resource, *value);
                    if name == "task" {
                        format!("task {value}")
                    } else {
                        format!("{name} sidecar {value}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" + ");
            let breakdown = if demand.init > demand.sum() {
                format!("largest init container {}; {parts}", show(resource, demand.init))
            } else {
                parts
            };
            Some((
                violation_field(resource),
                format!(
                    "{resource} needs {} in total ({breakdown}) but ClusterQueue {queue} allows at most {text}",
                    show(resource, total)
                ),
            ))
        })
        .collect()
}
/// Rejects a task whose rendered Job Kueue could never admit under the stage
/// `ClusterQueue`. An unreadable or missing queue rejects nothing: Kueue decides.
pub async fn check_admissible(
    worker: &Worker,
    node_group: Option<&str>,
    job: &DynamicObject,
) -> Result<(), Error> {
    let name = cluster_queue_name(worker.stage);
    let queues: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &api_resource(API_VERSION, "ClusterQueue"),
    );
    let queue = match queues.get_opt(&name).await {
        Ok(Some(queue)) => queue,
        Ok(None) => return Ok(()),
        Err(error) => {
            tracing::warn!(event = "resource.task.queue.unreadable", error = %error);
            return Ok(());
        }
    };
    let scope = node_group.map_or_else(
        || format!("{name} (any node group)"),
        |group| format!("{name} (node group {group})"),
    );
    let Some(limits) = nominal_limits(worker.stage, &queue.data, node_group) else {
        let detail = format!(
            "ClusterQueue {scope} has no quota flavor, so the task could never be admitted"
        );
        return Err(
            Error::new(StatusCode::CONFLICT, "quota_exceeded", detail.clone())
                .with_references([("nodeGroup".to_owned(), detail)]),
        );
    };
    let violations = admission_violations(
        &scope,
        &pod_demand(&job.data["spec"]["template"]["spec"]),
        &limits,
    );
    if violations.is_empty() {
        return Ok(());
    }
    let detail = violations
        .iter()
        .map(|(_, message)| message.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    Err(Error::new(
        StatusCode::CONFLICT,
        "quota_exceeded",
        format!("Task can never be admitted: {detail}"),
    )
    .with_references(violations))
}

/// `(field, message)` for every resource whose Pod request certainly does not fit
/// what the project's Namespace `ResourceQuota` (`requests.*`) has left. Items the
/// quota does not limit, or reports in unparsed units, are skipped.
#[must_use]
pub fn namespace_quota_violations(
    quota: &Value,
    demand: &BTreeMap<String, Demand>,
) -> Vec<(String, String)> {
    let status = &quota["status"];
    demand
        .iter()
        .filter_map(|(resource, demand)| {
            let key = format!("requests.{resource}");
            let hard = status["hard"][&key].as_str().and_then(milli)?;
            let used = status["used"][&key].as_str().and_then(milli).unwrap_or(0);
            let available = hard.saturating_sub(used);
            let total = demand.total();
            (total > available).then(|| {
                (
                    violation_field(resource),
                    format!(
                        "{resource} needs {} in total but the project has {} of {} left",
                        show(resource, total),
                        show(resource, available),
                        show(resource, hard)
                    ),
                )
            })
        })
        .collect()
}
/// Rejects a task whose Pod the project's Namespace `ResourceQuota` would refuse
/// right now: Kueue does not see that quota, so it would admit the task and the
/// Job controller would retry the Pod until the task timed out. Before the first
/// resource creates the Namespace only the project limits apply; the worker's
/// `RoleBinding` lives in that Namespace, so reading its quota earlier is 403.
pub async fn check_project_quota(
    worker: &Worker,
    project_id: uuid::Uuid,
    job: &DynamicObject,
) -> Result<(), Error> {
    let namespace = crate::network::namespace_name(worker.stage, project_id);
    let exists = Api::<k8s_openapi::api::core::v1::Namespace>::all(worker.kube.clone())
        .get_opt(&namespace)
        .await
        .map_err(CoreError::from)?
        .is_some();
    if !exists {
        return Ok(());
    }
    let quotas: Api<k8s_openapi::api::core::v1::ResourceQuota> =
        Api::namespaced(worker.kube.clone(), &namespace);
    let Some(quota) = quotas.get_opt("project").await.map_err(CoreError::from)? else {
        return Ok(());
    };
    let violations = namespace_quota_violations(
        &serde_json::to_value(&quota)?,
        &pod_demand(&job.data["spec"]["template"]["spec"]),
    );
    if violations.is_empty() {
        return Ok(());
    }
    let detail = violations
        .iter()
        .map(|(_, message)| message.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    Err(Error::new(
        StatusCode::CONFLICT,
        "quota_exceeded",
        format!("Project quota exceeded: {detail}"),
    )
    .with_references(violations))
}

fn usage(stage: Stage, queue: &DynamicObject) -> Vec<QueueFlavorUsage> {
    let prefix = format!("lw-{}-", stage.as_str());
    queue.data["status"]["flavorsUsage"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|flavor| {
            let group = flavor["name"].as_str()?.strip_prefix(&prefix)?.to_owned();
            let usage = flavor["resources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let total = match &r["total"] {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => return None,
                    };
                    Some((r["name"].as_str()?.to_owned(), total))
                })
                .collect::<BTreeMap<_, _>>();
            Some(QueueFlavorUsage {
                node_group: group,
                usage,
            })
        })
        .collect()
}

pub async fn admin_list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
) -> Result<Json<QueueOverview>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let stage = s.worker.stage;
    let queues: Api<DynamicObject> = Api::all_with(
        s.worker.kube.clone(),
        &api_resource(API_VERSION, "ClusterQueue"),
    );
    let usage = match queues.get_opt(&cluster_queue_name(stage)).await {
        Ok(Some(queue)) => Some(usage(stage, &queue)),
        Ok(None) => Some(Vec::new()),
        Err(error) => {
            tracing::warn!(event = "resource.queue.status.unavailable", error = %error);
            None
        }
    };
    let workloads = sqlx::query("SELECT l.resource_id,l.project_id,p.observation->>'phase' AS phase,p.observation->>'reason' AS reason FROM resource.resource_locations l JOIN resource.resource_projection p USING(resource_id) WHERE l.kind='task' AND l.lifecycle IN ('creating','ready') AND COALESCE((l.plan->>'settled')::boolean,false)=false ORDER BY l.created_at LIMIT 500")
        .fetch_all(&s.store.pool)
        .await?
        .iter()
        .map(|row| {
            Ok(QueueWorkload {
                resource_id: row.try_get("resource_id")?,
                project_id: row.try_get("project_id")?,
                phase: row.try_get("phase")?,
                reason: row.try_get("reason")?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Json(QueueOverview {
        cluster_queue: cluster_queue_name(stage),
        quotas: quotas(&s.store.pool).await?,
        usage,
        workloads,
    }))
}

pub async fn admin_put(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(group): Path<String>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<PutQueueQuota>,
) -> Result<Json<QueueQuota>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let expected = expected_revision(&h)?;
    validate(&group, &body)?;
    let int = |value: u32| i32::try_from(value).map_err(|_| Error::invalid("Quota too large"));
    let query = if expected == 0 {
        "INSERT INTO resource.queue_quotas(node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT (node_group) DO NOTHING"
    } else {
        "UPDATE resource.queue_quotas SET cpu=$2,memory=$3,ephemeral_storage=$4,gpu=$5,gpu_shared=$6,revision=revision+1,updated_at=now() WHERE node_group=$1 AND revision=$7"
    };
    let affected = sqlx::query(query)
        .bind(&group)
        .bind(&body.cpu)
        .bind(&body.memory)
        .bind(&body.ephemeral_storage)
        .bind(int(body.gpu)?)
        .bind(int(body.gpu_shared)?)
        .bind(expected)
        .execute(&s.store.pool)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(Error::conflict("If-Match revision is stale"));
    }
    let row = sqlx::query("SELECT node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared,revision,provisioned_revision FROM resource.queue_quotas WHERE node_group=$1")
        .bind(&group)
        .fetch_one(&s.store.pool)
        .await?;
    Ok(Json(quota(&row)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_that_the_project_quota_cannot_fit_now_is_named() {
        // Round-5 dev case: 3015m/6.4Gi of a 4 CPU / 8Gi project in use; a 500m/512Mi
        // task is effectively 1 CPU / 2Gi because of its init container.
        let pod = json!({
            "initContainers":[{"name":"inputs","resources":{"requests":{"cpu":"1","memory":"2Gi"}}}],
            "containers":[
                {"name":"task","resources":{"requests":{"cpu":"500m","memory":"512Mi"}}},
                {"name":"results","resources":{"requests":{"cpu":"100m","memory":"64Mi"}}}
            ]
        });
        let quota = json!({"status":{
            "hard":{"requests.cpu":"4","requests.memory":"8Gi","requests.ephemeral-storage":"50Gi"},
            "used":{"requests.cpu":"3015m","requests.memory":"6871947673"}
        }});
        let violations = namespace_quota_violations(&quota, &pod_demand(&pod));
        let fields: Vec<&str> = violations.iter().map(|(field, _)| field.as_str()).collect();
        assert_eq!(fields, ["cpu", "memory"]);
        assert_eq!(
            violations[0].1,
            "cpu needs 1 in total but the project has 985m of 4 left"
        );
        assert_eq!(
            violations[1].1,
            "memory needs 2Gi in total but the project has 1638Mi of 8Gi left"
        );
        let roomy =
            json!({"status":{"hard":{"requests.cpu":"4","requests.memory":"8Gi"},"used":{}}});
        assert!(namespace_quota_violations(&roomy, &pod_demand(&pod)).is_empty());
    }

    fn q(group: &str, gpu: u32) -> QueueQuota {
        QueueQuota {
            node_group: group.into(),
            cpu: "16".into(),
            memory: "64Gi".into(),
            ephemeral_storage: "100Gi".into(),
            gpu,
            gpu_shared: 0,
            revision: 1,
            applied: false,
        }
    }

    #[test]
    fn cluster_queue_admits_only_its_stage_with_uniform_flavors() -> Result<(), CoreError> {
        let queue = render_cluster_queue(Stage::Test, &[q("general", 0), q("gpu-a", 2)])?;
        let spec = &queue.data["spec"];
        assert_eq!(queue.metadata.name.as_deref(), Some("lw-test-tasks"));
        assert_eq!(
            spec["namespaceSelector"]["matchLabels"]["labweaver.io/stage"],
            "test"
        );
        assert_eq!(spec["queueingStrategy"], "BestEffortFIFO");
        assert!(spec.get("cohort").is_none());
        let group = &spec["resourceGroups"][0];
        for flavor in group["flavors"].as_array().into_iter().flatten() {
            let names: Vec<_> = flavor["resources"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| r["name"].clone())
                .collect();
            assert_eq!(Value::Array(names), group["coveredResources"]);
        }
        assert_eq!(group["flavors"][1]["name"], "lw-test-gpu-a");
        assert_eq!(group["flavors"][1]["resources"][3]["nominalQuota"], 2);
        Ok(())
    }

    #[test]
    fn flavor_pins_group_and_gvisor_nodes() -> Result<(), CoreError> {
        let flavor = render_flavor(Stage::Dev, "general")?;
        assert_eq!(flavor.metadata.name.as_deref(), Some("lw-dev-general"));
        assert_eq!(flavor.data["spec"]["nodeLabels"][GROUP_LABEL], "general");
        assert_eq!(flavor.data["spec"]["nodeLabels"][RUNSC_LABEL], "true");
        Ok(())
    }

    #[test]
    fn rejects_bad_group_and_quantities() {
        let body = PutQueueQuota {
            cpu: "16".into(),
            memory: "64Gi".into(),
            ephemeral_storage: "100Gi".into(),
            gpu: 0,
            gpu_shared: 0,
        };
        assert!(validate("general", &body).is_ok());
        assert!(validate("-bad", &body).is_err());
        assert!(validate("Upper", &body).is_err());
        assert!(
            validate(
                "general",
                &PutQueueQuota {
                    gpu: 65,
                    ..body.clone()
                }
            )
            .is_err()
        );
        assert!(
            validate(
                "general",
                &PutQueueQuota {
                    memory: "lots".into(),
                    ..body
                }
            )
            .is_err()
        );
    }

    #[test]
    fn task_flavor_limits_follow_the_node_group() -> Result<(), CoreError> {
        let small = QueueQuota {
            cpu: "1".into(),
            memory: "1Gi".into(),
            ..q("small", 0)
        };
        let queue = render_cluster_queue(Stage::Dev, &[q("general", 2), small])?;
        let general = nominal_limits(Stage::Dev, &queue.data, Some("general"));
        assert_eq!(
            general.as_ref().and_then(|l| l.get("cpu")),
            Some(&(16_000, "16".to_owned()))
        );
        // Numeric nominal quotas (GPU counts) parse as counts.
        assert_eq!(
            general.as_ref().and_then(|l| l.get("nvidia.com/gpu")),
            Some(&(2_000, "2".to_owned()))
        );
        let small = nominal_limits(Stage::Dev, &queue.data, Some("small"));
        assert_eq!(
            small
                .as_ref()
                .and_then(|l| l.get("memory"))
                .map(|l| l.1.as_str()),
            Some("1Gi")
        );
        // Without a group Kueue may pick any flavor: the largest quota bounds it.
        let any = nominal_limits(Stage::Dev, &queue.data, None);
        assert_eq!(
            any.as_ref().and_then(|l| l.get("cpu")).map(|l| l.0),
            Some(16_000)
        );
        assert!(nominal_limits(Stage::Dev, &queue.data, Some("missing")).is_none());
        assert!(nominal_limits(Stage::Prod, &queue.data, Some("general")).is_none());
        Ok(())
    }

    #[test]
    fn admission_arithmetic_applies_limit_range_defaults_and_init_floor() {
        let pod = json!({
            "initContainers":[{"name":"install-io"},{"name":"inputs","resources":{"requests":{"cpu":"250m"}}}],
            "containers":[
                {"name":"task","resources":{"requests":{"cpu":"500m","memory":"3Gi"},"limits":{"nvidia.com/gpu":"1"}}},
                {"name":"results","resources":{"requests":{"cpu":"100m","memory":"64Mi"},"limits":{"cpu":"1","memory":"256Mi"}}}]});
        let demand = pod_demand(&pod);
        // Init containers without requests get the LimitRange 1 cpu / 2Gi.
        assert_eq!(demand["cpu"].init, 1000);
        assert_eq!(demand["cpu"].total(), 1000);
        assert_eq!(demand["memory"].total(), (3 * 1024 + 64) * (1 << 20) * 1000);
        // A limit without a request becomes the request.
        assert_eq!(demand["nvidia.com/gpu"].total(), 1000);
        let limits = BTreeMap::from([
            ("cpu".to_owned(), (800, "800m".to_owned())),
            (
                "memory".to_owned(),
                (8 * (1 << 30) * 1000, "8Gi".to_owned()),
            ),
            (
                "ephemeral-storage".to_owned(),
                (100 * (1 << 30) * 1000, "100Gi".to_owned()),
            ),
        ]);
        let violations =
            admission_violations("lw-dev-tasks (node group general)", &demand, &limits);
        assert_eq!(
            violations,
            vec![
                (
                    "cpu".to_owned(),
                    "cpu needs 1 in total (largest init container 1; task 500m + results sidecar 100m) but ClusterQueue lw-dev-tasks (node group general) allows at most 800m".to_owned()
                ),
                (
                    "gpu".to_owned(),
                    "nvidia.com/gpu needs 1 in total (task 1) but ClusterQueue lw-dev-tasks (node group general) allows at most 0".to_owned()
                ),
            ]
        );
    }
}
