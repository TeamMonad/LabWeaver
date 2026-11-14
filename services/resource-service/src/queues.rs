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
    network::{api_resource, dynamic},
    nodes::GROUP_LABEL,
    profile::valid_quantity,
    task::RUNSC_LABEL,
    worker::Worker,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::HeaderMap,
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
}
