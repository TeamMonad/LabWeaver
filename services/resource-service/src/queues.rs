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
use uuid::Uuid;
const API_VERSION: &str = "kueue.x-k8s.io/v1beta2";
const FIELD_MANAGER: &str = "labweaver-resource-queues";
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
fn disabled_values(
    cpu: &str,
    memory: &str,
    ephemeral_storage: &str,
    gpu: u32,
    gpu_shared: u32,
) -> bool {
    cpu == "0" && memory == "0" && ephemeral_storage == "0" && gpu == 0 && gpu_shared == 0
}
#[must_use]
pub fn disabled(quota: &QueueQuota) -> bool {
    disabled_values(
        &quota.cpu,
        &quota.memory,
        &quota.ephemeral_storage,
        quota.gpu,
        quota.gpu_shared,
    )
}
fn validate(group: &str, body: &PutQueueQuota) -> Result<(), Error> {
    if !contracts::names::node_group(group) {
        return Err(Error::invalid("Invalid node group name"));
    }
    if disabled_values(
        &body.cpu,
        &body.memory,
        &body.ephemeral_storage,
        body.gpu,
        body.gpu_shared,
    ) {
        return Ok(());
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
pub fn render_flavor(stage: Stage, group: &str) -> Result<DynamicObject, CoreError> {
    dynamic(
        API_VERSION,
        "ResourceFlavor",
        json!({"metadata":{"name":flavor_name(stage, group),"labels":labels(stage)},
            "spec":{"nodeLabels":{GROUP_LABEL:group,RUNSC_LABEL:"true"}}}),
    )
}
pub fn render_cluster_queue(
    stage: Stage,
    quotas: &[QueueQuota],
) -> Result<DynamicObject, CoreError> {
    let flavors: Vec<Value> = quotas
        .iter()
        .filter(|q| !disabled(q))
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
    let resource_groups = if flavors.is_empty() {
        Vec::new()
    } else {
        vec![json!({"coveredResources":COVERED,"flavors":flavors})]
    };
    dynamic(
        API_VERSION,
        "ClusterQueue",
        json!({"metadata":{"name":cluster_queue_name(stage),"labels":labels(stage)},
            "spec":{"namespaceSelector":{"matchLabels":{"labweaver.io/stage":stage.as_str()}},
                "queueingStrategy":"BestEffortFIFO",
                "resourceGroups":resource_groups}}),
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
    for q in rows.iter().filter(|q| !disabled(q)) {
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Demand {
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
async fn put_quota(
    pool: &sqlx::PgPool,
    actor: &Actor,
    group: &str,
    expected: i64,
    body: &PutQueueQuota,
    raw: &Value,
) -> Result<QueueQuota, Error> {
    let result = async {
        validate(group, body)?;
        let disabled = disabled_values(
            &body.cpu,
            &body.memory,
            &body.ephemeral_storage,
            body.gpu,
            body.gpu_shared,
        );
        if disabled && expected == 0 {
            return Err(Error::conflict(
                "Only an existing queue quota can be disabled",
            ));
        }
        let int =
            |value: u32| i32::try_from(value).map_err(|_| Error::invalid("Quota too large"));
        let mut tx = pool.begin().await?;
        if disabled {
            let rows = sqlx::query("SELECT node_group,revision,(cpu='0' AND memory='0' AND ephemeral_storage='0' AND gpu=0 AND gpu_shared=0) AS disabled FROM resource.queue_quotas ORDER BY node_group FOR UPDATE")
                .fetch_all(&mut *tx)
                .await?;
            let mut target_exists = false;
            let mut other_enabled = false;
            for row in rows {
                let name: String = row.try_get("node_group")?;
                if name == group {
                    target_exists = true;
                    if row.try_get::<i64, _>("revision")? != expected {
                        return Err(Error::conflict("If-Match revision is stale"));
                    }
                } else if !row.try_get::<bool, _>("disabled")? {
                    other_enabled = true;
                }
            }
            if !target_exists {
                return Err(Error::conflict("If-Match revision is stale"));
            }
            if !other_enabled {
                return Err(Error::conflict(
                    "At least one enabled queue quota must remain",
                ));
            }
        }
        let query = if expected == 0 {
            "INSERT INTO resource.queue_quotas(node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT (node_group) DO NOTHING"
        } else {
            "UPDATE resource.queue_quotas SET cpu=$2,memory=$3,ephemeral_storage=$4,gpu=$5,gpu_shared=$6,revision=revision+1,updated_at=now() WHERE node_group=$1 AND revision=$7"
        };
        let affected = sqlx::query(query)
            .bind(group)
            .bind(&body.cpu)
            .bind(&body.memory)
            .bind(&body.ephemeral_storage)
            .bind(int(body.gpu)?)
            .bind(int(body.gpu_shared)?)
            .bind(expected)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(Error::conflict("If-Match revision is stale"));
        }
        let row = sqlx::query("SELECT node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared,revision,provisioned_revision FROM resource.queue_quotas WHERE node_group=$1")
            .bind(group)
            .fetch_one(&mut *tx)
            .await?;
        let updated = quota(&row)?;
        sqlx::query("INSERT INTO resource.admin_operations(id,kind,target,actor,body,status,failure) VALUES($1,'queue.update',$2,$3,$4,'succeeded',NULL)")
            .bind(Uuid::now_v7())
            .bind(group)
            .bind(json!({"issuer":actor.issuer,"subject":actor.subject,"clientId":actor.client_id}))
            .bind(raw)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(updated)
    }
    .await;
    match result {
        Ok(updated) => Ok(updated),
        Err(error) => {
            let failure = json!({"code": error.code, "detail": error.detail});
            sqlx::query("INSERT INTO resource.admin_operations(id,kind,target,actor,body,status,failure) VALUES($1,'queue.update',$2,$3,$4,'failed',$5)")
                .bind(Uuid::now_v7())
                .bind(group)
                .bind(json!({"issuer":actor.issuer,"subject":actor.subject,"clientId":actor.client_id}))
                .bind(raw)
                .bind(Some(failure))
                .execute(pool)
                .await?;
            Err(error)
        }
    }
}
pub async fn admin_put(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(group): Path<String>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<PutQueueQuota>,
) -> Result<Json<QueueQuota>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let expected = expected_revision(&h)?;
    Ok(Json(
        put_quota(&s.store.pool, &a, &group, expected, &body, &raw).await?,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Actor;
    use persistence::mutation::MutationScope;

    fn queue_quota(
        node_group: &str,
        cpu: &str,
        memory: &str,
        ephemeral_storage: &str,
        gpu: u32,
        gpu_shared: u32,
    ) -> QueueQuota {
        QueueQuota {
            node_group: node_group.into(),
            cpu: cpu.into(),
            memory: memory.into(),
            ephemeral_storage: ephemeral_storage.into(),
            gpu,
            gpu_shared,
            revision: 1,
            applied: true,
        }
    }
    fn put(cpu: &str, memory: &str, ephemeral_storage: &str, gpu: u32, gpu_shared: u32) -> PutQueueQuota {
        PutQueueQuota {
            cpu: cpu.into(),
            memory: memory.into(),
            ephemeral_storage: ephemeral_storage.into(),
            gpu,
            gpu_shared,
        }
    }
    fn actor() -> Actor {
        Actor {
            issuer: "labweaver".into(),
            subject: "admin".into(),
            client_id: "test".into(),
            admin: true,
            scope: MutationScope::User {
                issuer: "labweaver".into(),
                client_id: "test".into(),
                subject: "admin".into(),
            },
            service: None,
            mapped_project: None,
            caller: None,
            delegation: HeaderMap::new(),
            continuation: None,
        }
    }
    #[test]
    fn all_zero_is_the_only_zero_quota_form() {
        let disabled = put("0", "0", "0", 0, 0);
        assert!(validate("acc-v014-nogroup", &disabled).is_ok());
        assert!(validate("general", &put("16", "64Gi", "100Gi", 0, 0)).is_ok());
        for invalid in [
            put("0", "64Gi", "100Gi", 0, 0),
            put("16", "0", "100Gi", 0, 0),
            put("16", "64Gi", "0", 0, 0),
            put("0", "0", "0", 1, 0),
            put("0", "0", "0", 0, 1),
            put("0m", "0", "0", 0, 0),
        ] {
            let error = validate("general", &invalid).unwrap_err();
            assert_eq!(error.code, "invalid_argument");
        }
        assert!(validate("Invalid Group", &disabled).is_err());
    }
    #[test]
    fn disabled_quotas_do_not_render_selectable_flavors() {
        let disabled = queue_quota("acc-v014-nogroup", "0", "0", "0", 0, 0);
        let queue = render_cluster_queue(
            Stage::Dev,
            &[
                disabled.clone(),
                queue_quota("general", "16", "64Gi", "100Gi", 0, 0),
                queue_quota("gpu", "8", "32Gi", "100Gi", 2, 8),
            ],
        )
        .unwrap();
        let flavors = queue.data["spec"]["resourceGroups"][0]["flavors"]
            .as_array()
            .unwrap();
        assert_eq!(
            flavors
                .iter()
                .map(|flavor| flavor["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["lw-dev-general", "lw-dev-gpu"]
        );
        assert_eq!(flavors[0]["resources"][0]["nominalQuota"], json!("16"));
        assert!(nominal_limits(Stage::Dev, &queue.data, Some("acc-v014-nogroup")).is_none());
        assert_eq!(
            nominal_limits(Stage::Dev, &queue.data, None).unwrap()["cpu"].0,
            16_000
        );
        let active_only = render_cluster_queue(
            Stage::Dev,
            &[
                queue_quota("general", "16", "64Gi", "100Gi", 0, 0),
                queue_quota("gpu", "8", "32Gi", "100Gi", 2, 8),
            ],
        )
        .unwrap();
        assert_eq!(
            queue.data["spec"]["resourceGroups"],
            active_only.data["spec"]["resourceGroups"]
        );
        let none_enabled = render_cluster_queue(Stage::Dev, &[disabled]).unwrap();
        assert_eq!(none_enabled.data["spec"]["resourceGroups"], json!([]));
    }
    #[tokio::test]
    async fn admin_disable_keeps_revision_and_records_audit() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            sqlx::query("INSERT INTO resource.queue_quotas(node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared) VALUES('gpu','8','32Gi','100Gi',2,8)")
                .execute(&pool)
                .await?;
            let raw = json!({"cpu":"0","memory":"0","ephemeralStorage":"0","gpu":0,"gpuShared":0});
            let body: PutQueueQuota = serde_json::from_value(raw.clone())?;
            let updated = put_quota(&pool, &actor(), "general", 1, &body, &raw).await?;
            assert!(disabled(&updated));
            assert_eq!(updated.revision, 2);
            assert_eq!(updated.node_group, "general");
            let row = sqlx::query("SELECT cpu,memory,ephemeral_storage,gpu,gpu_shared,revision FROM resource.queue_quotas WHERE node_group='general'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(row.try_get::<String, _>("cpu")?, "0");
            assert_eq!(row.try_get::<String, _>("memory")?, "0");
            assert_eq!(row.try_get::<String, _>("ephemeral_storage")?, "0");
            assert_eq!(row.try_get::<i32, _>("gpu")?, 0);
            assert_eq!(row.try_get::<i32, _>("gpu_shared")?, 0);
            assert_eq!(row.try_get::<i64, _>("revision")?, 2);
            let audit = sqlx::query("SELECT kind,target,status,actor,body,failure FROM resource.admin_operations WHERE kind='queue.update' AND target='general'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(audit.try_get::<String, _>("kind")?, "queue.update");
            assert_eq!(audit.try_get::<String, _>("target")?, "general");
            assert_eq!(audit.try_get::<String, _>("status")?, "succeeded");
            assert_eq!(audit.try_get::<Value, _>("body")?, raw);
            assert_eq!(audit.try_get::<Value, _>("actor")?, json!({"issuer":"labweaver","subject":"admin","clientId":"test"}));
            assert!(audit.try_get::<Option<Value>, _>("failure")?.is_none());
            let stale = put_quota(&pool, &actor(), "general", 1, &body, &raw).await.unwrap_err();
            assert_eq!(stale.status, StatusCode::CONFLICT);
            let failed: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.admin_operations WHERE kind='queue.update' AND target='general' AND status='failed'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(failed, 1);
            let revision: i64 = sqlx::query_scalar("SELECT revision FROM resource.queue_quotas WHERE node_group='general'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(revision, 2);
            Ok(())
        })
        .await
    }
    #[tokio::test]
    async fn cannot_disable_last_or_create_a_disabled_quota() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let raw = json!({"cpu":"0","memory":"0","ephemeralStorage":"0","gpu":0,"gpuShared":0});
            let body: PutQueueQuota = serde_json::from_value(raw.clone())?;
            let last = put_quota(&pool, &actor(), "general", 1, &body, &raw)
                .await
                .unwrap_err();
            assert_eq!(last.status, StatusCode::CONFLICT);
            assert!(last.detail.contains("At least one enabled"));
            let missing = put_quota(&pool, &actor(), "missing", 0, &body, &raw)
                .await
                .unwrap_err();
            assert_eq!(missing.status, StatusCode::CONFLICT);
            assert!(missing.detail.contains("existing queue quota"));
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.queue_quotas")
                .fetch_one(&pool)
                .await?;
            assert_eq!(rows, 1);
            let revision: i64 = sqlx::query_scalar("SELECT revision FROM resource.queue_quotas WHERE node_group='general'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(revision, 1);
            let failed: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.admin_operations WHERE kind='queue.update' AND status='failed'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(failed, 2);
            Ok(())
        })
        .await
    }
    #[tokio::test]
    async fn concurrent_disables_cannot_remove_the_last_enabled_quota() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            sqlx::query("INSERT INTO resource.queue_quotas(node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared) VALUES('extra','8','32Gi','100Gi',0,0)")
                .execute(&pool)
                .await?;
            let raw = json!({"cpu":"0","memory":"0","ephemeralStorage":"0","gpu":0,"gpuShared":0});
            let body: PutQueueQuota = serde_json::from_value(raw.clone())?;
            let actor = actor();
            let first = put_quota(&pool, &actor, "general", 1, &body, &raw);
            let second = put_quota(&pool, &actor, "extra", 1, &body, &raw);
            let (first, second) = tokio::join!(first, second);
            let results = [first, second];
            assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
            for result in results {
                match result {
                    Ok(quota) => assert!(disabled(&quota)),
                    Err(error) => assert_eq!(error.status, StatusCode::CONFLICT),
                }
            }
            let enabled: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.queue_quotas WHERE NOT (cpu='0' AND memory='0' AND ephemeral_storage='0' AND gpu=0 AND gpu_shared=0)")
                .fetch_one(&pool)
                .await?;
            assert_eq!(enabled, 1);
            let audit: (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE status='succeeded'),count(*) FILTER (WHERE status='failed') FROM resource.admin_operations WHERE kind='queue.update'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(audit, (1, 1));
            Ok(())
        })
        .await
    }
}
