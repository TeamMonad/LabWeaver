//! M12 node-administration allowlist. Cordon, drain and uncordon are available
//! only on the single deployment stage bootstrap bound `lw-node-admin` to; every
//! operation is preceded by the impact preview that lists the running VMs,
//! sandboxes and GPU holders of the node.
//!
//! Each confirmation authorizes one synchronous Resource action. No credentials
//! are stored and no background action survives a cancelled preview.
use crate::{
    Error,
    api::{ApiState, MutationJson, key},
    identity::Actor,
    store::require_admin,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::HeaderMap,
};
use contracts::platform::{NodeImpact, NodeOperation, NodeStepStatus, OpNodeRequest, OpNodeResult};
use sqlx::types::Json as DbJson;
use http::StatusCode;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

/// The stage role `deploy/cluster_service_configs.py` renders only on the
/// deployment stage holding the `lw-node-admin` ClusterRoleBinding.
pub const NODE_ADMIN_STAGE: &str = "node_admin";

/// Only the node-admin stage may administer nodes. The check fails closed: an
/// unknown, unconfigured or ordinary stage is rejected with a 403 naming the
/// required stage.
pub fn node_admin_required(platform_stage: &str) -> Result<(), Error> {
    if platform_stage == NODE_ADMIN_STAGE {
        return Ok(());
    }
    Err(Error::new(
        StatusCode::FORBIDDEN,
        "node_admin_stage_required",
        format!(
            "Node administration is available only on the node_admin stage; this deployment is {}",
            if platform_stage.is_empty() {
                "(unconfigured)"
            } else {
                platform_stage
            }
        ),
    ))
}

/// Cordon and drain require a 24-hour announcement when they interrupt running
/// VMs or sandboxes. Uncordon never does, and a node with no workloads is safe
/// to change without one.
#[must_use]
pub fn announce_for(
    operation: Option<NodeOperation>,
    impact: &NodeImpact,
) -> (bool, Option<String>) {
    if matches!(operation, Some(NodeOperation::Uncordon))
        || (impact.vms.is_empty() && impact.sandboxes.is_empty()
            && impact.gpu_holders.is_empty() && impact.remaining_pods.is_empty())
    {
        return (false, None);
    }
    (
        true,
        Some(format!(
            "Cordon/drain of {} affects active workloads including {} VM(s) and {} sandbox(es); announce this maintenance at least 24 hours in advance.",
            impact.node,
            impact.vms.len(),
            impact.sandboxes.len(),
        )),
    )
}

fn authorize(state: &ApiState, actor: &Actor, node: &str) -> Result<(), Error> {
    require_admin(actor)?;
    actor.require_person()?;
    node_admin_required(&state.platform_stage)?;
    if !state.interactive_clients.contains(&actor.client_id)
        || actor.service.as_deref().is_some_and(|s| s != "labweaver-access-gateway")
    {
        return Err(Error::forbidden());
    }
    if node.len() > 253 || node.split('.').any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    }) {
        return Err(Error::invalid("Invalid worker DNS name"));
    }
    Ok(())
}

enum Request<'a> {
    Impact,
    Diagnostics,
    Step(&'a OpNodeResult),
}

async fn resource<T: serde::de::DeserializeOwned>(
    state: &ApiState, headers: &HeaderMap, node: &str, request: Request<'_>,
) -> Result<T, Error> {
    let client = &state.resource;
    let action = match request {
        Request::Impact => "impact",
        Request::Diagnostics => "diagnostics",
        Request::Step(_) => "operations",
    };
    let url = client.base.join(&format!("internal/v1/nodes/{node}/{action}"))
        .map_err(|_| Error::invalid("Invalid Resource URL"))?;
    let caller = if headers.contains_key(auth::caller::CALLER_TOKEN) {
        state.callers.authenticate_forwarded(&state.services, headers).await
            .map_err(|_| Error::forbidden())?.1
    } else {
        state.callers.authenticate(headers).await.map_err(|_| Error::forbidden())?
    };
    let mut forwarded = HeaderMap::new();
    let unavailable = || Error::new(StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable",
        "Resource did not return a verified result; refresh node impact before retrying");
    auth::caller::forward_caller(&mut forwarded, &caller, &client.tokens, &url,
        "labweaver-resource", &std::collections::BTreeSet::from(["invoke".into()]))
        .await.map_err(|_| unavailable())?;
    let response = match request {
        Request::Impact | Request::Diagnostics => client.http.get(url),
        Request::Step(body) => client.http.post(url).json(body),
    }.headers(forwarded).timeout(std::time::Duration::from_secs(30))
        .send().await.map_err(|_| unavailable())?;
    match response.status() {
        StatusCode::OK => response.json().await.map_err(|_| unavailable()),
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Err(Error::forbidden()),
        StatusCode::NOT_FOUND => Err(Error::not_found()),
        StatusCode::CONFLICT => Err(Error::conflict("Node or workloads changed; preview again")),
        _ => Err(unavailable()),
    }
}

fn announce(impact: &mut NodeImpact, operation: Option<NodeOperation>) {
    (impact.requires_announce, impact.announce_reason) = announce_for(operation, impact);
}

async fn record(
    db: &mut sqlx::PgConnection, actor: &Actor, kind: &str, node: &str, detail: serde_json::Value,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,kind,object,detail) \
         VALUES($1,now(),$2,$3,'platform_admin',$4,$5,$6,$7)",
    ).bind(Uuid::now_v7()).bind(&actor.issuer).bind(&actor.subject)
        .bind(&actor.client_id).bind(kind).bind(node).bind(detail).execute(db).await?;
    Ok(())
}

pub async fn impact(
    State(state): State<Arc<ApiState>>, Extension(actor): Extension<Actor>,
    Path(node): Path<String>, headers: HeaderMap,
) -> Result<Json<NodeImpact>, Error> {
    authorize(&state, &actor, &node)?;
    let mut impact = resource(&state, &headers, &node, Request::Impact).await?;
    announce(&mut impact, None);
    record(&mut *state.store.pool.acquire().await?, &actor, "node.preview", &node,
        json!({"requiresAnnounce":impact.requires_announce,"remaining":impact.remaining_pods.len()})).await?;
    Ok(Json(impact))
}

pub async fn diagnostics(
    State(state): State<Arc<ApiState>>, Extension(actor): Extension<Actor>,
    Path(node): Path<String>, headers: HeaderMap,
) -> Result<Json<contracts::platform::NodeDiagnostics>, Error> {
    authorize(&state,&actor,&node)?;
    let result = resource(&state,&headers,&node,Request::Diagnostics).await?;
    record(&mut *state.store.pool.acquire().await?, &actor, "node.diagnostics", &node, json!({})).await?;
    Ok(Json(result))
}

async fn latest(
    db: &mut sqlx::PgConnection, actor: &Actor, node: &str, id: Uuid,
) -> Result<(DbJson<OpNodeResult>, bool), Error> {
    sqlx::query_as("SELECT receipt,created_at > clock_timestamp()-interval '10 minutes' \
        FROM platform.node_operations WHERE preview_id=$1 AND node=$2 AND issuer=$3 \
        AND subject=$4 AND client_id=$5 ORDER BY version DESC LIMIT 1")
        .bind(id).bind(node).bind(&actor.issuer).bind(&actor.subject).bind(&actor.client_id)
        .fetch_optional(db).await?.ok_or_else(Error::not_found)
}

pub async fn receipt(
    State(state): State<Arc<ApiState>>, Extension(actor): Extension<Actor>,
    Path((node,id)): Path<(String,Uuid)>,
) -> Result<Json<OpNodeResult>,Error> {
    authorize(&state,&actor,&node)?;
    let (DbJson(result),_) = latest(&mut *state.store.pool.acquire().await?, &actor,&node,id).await?;
    Ok(Json(result))
}

async fn notice(
    db: &mut sqlx::PgConnection, node: &str, step: &OpNodeResult,
) -> Result<(),Error> {
    if !step.impact.requires_announce { return Ok(()); }
    let action = match step.operation {
        NodeOperation::Cordon => "cordon",
        NodeOperation::Drain => "drain",
        NodeOperation::Uncordon => return Ok(()),
    };
    let marker = format!("[node:{node}:{action}]");
    // Keep withdrawal serialized with this bounded synchronous step. Leave
    // enough of the published window for the entire outbound request.
    sqlx::query("SELECT a.id FROM platform.announcements a JOIN platform.node_notice_publications p \
        ON p.announcement_id=a.id WHERE a.id=$1 AND a.disruptive AND a.withdrawn_at IS NULL \
        AND p.published_at + interval '24 hours' <= a.starts_at AND a.starts_at<=clock_timestamp() \
        AND a.ends_at>clock_timestamp()+interval '35 seconds' \
        AND $2=ANY(string_to_array(replace(a.body,chr(13),''),chr(10))) FOR SHARE OF a,p")
        .bind(step.announcement_id).bind(&marker).fetch_optional(db).await?
        .ok_or_else(|| Error::conflict(format!("Active 24-hour disruptive notice required: {marker}")))?;
    Ok(())
}

pub async fn operate(
    State(state): State<Arc<ApiState>>, Extension(actor): Extension<Actor>,
    Path(node): Path<String>, headers: HeaderMap,
    MutationJson { typed, raw }: MutationJson<OpNodeRequest>,
) -> Result<Json<OpNodeResult>, Error> {
    authorize(&state,&actor,&node)?;
    let key = key(&headers)?;
    let mut tx = state.store.pool.begin().await?;
    // Serialize replays even when the same key is submitted for another node.
    for lock in [format!("node-key:{key}"), format!("node-step:{node}")] {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(lock).execute(&mut *tx).await?;
    }
    let replay: Option<(bool,DbJson<OpNodeResult>)> = sqlx::query_as(
        "SELECT node=$5 AND request=$6,receipt FROM platform.node_operations \
         WHERE issuer=$1 AND subject=$2 AND client_id=$3 AND request_key=$4")
        .bind(&actor.issuer).bind(&actor.subject).bind(&actor.client_id)
        .bind(key).bind(&node).bind(&raw).fetch_optional(&mut *tx).await?;
    if let Some((same,DbJson(result))) = replay {
        if !same { return Err(Error::conflict("Idempotency key reused with different request")); }
        return Ok(Json(result));
    }
    let mut result = match (typed.confirm,typed.cancel,typed.preview_id,typed.version) {
        (false,false,None,None) if typed.announcement_id.is_none() => {
            let mut impact = resource(&state,&headers,&node,Request::Impact).await?;
            announce(&mut impact,Some(typed.operation));
            OpNodeResult { preview_id:Uuid::now_v7(),version:1,operation:typed.operation,
                announcement_id:None, status:NodeStepStatus::Preview,detail:None,accepted:false,impact }
        }
        (confirm,cancel,Some(id),Some(version)) if confirm != cancel => {
            let (DbJson(mut step),fresh) = latest(&mut tx,&actor,&node,id).await?;
            if step.version != version || step.operation != typed.operation
                || !matches!(step.status, NodeStepStatus::Preview | NodeStepStatus::Blocked | NodeStepStatus::InProgress)
                || (!fresh && confirm) {
                return Err(Error::conflict("Preview expired, changed or closed; preview again"));
            }
            step.version += 1;
            if cancel {
                step.status = NodeStepStatus::Cancelled;
                step.accepted = false;
                step.detail = Some("Stopped; previously applied steps were not reversed".into());
                step
            } else {
                step.announcement_id = typed.announcement_id;
                if let Err(e) = notice(&mut tx,&node,&step).await {
                    record(&mut tx,&actor,"node.denied",&node,json!({"previewId":id,"reason":e.code})).await?;
                    tx.commit().await?;
                    return Err(e);
                }
                match resource(&state,&headers,&node,Request::Step(&step)).await {
                    Ok(outcome) => outcome,
                    Err(e) if e.status == StatusCode::SERVICE_UNAVAILABLE => {
                        step.status = NodeStepStatus::Failed;
                        step.detail = Some(e.detail);
                        step.accepted = false;
                        step
                    }
                    Err(e) => {
                        record(&mut tx,&actor,"node.denied",&node,json!({"previewId":id,"reason":e.code})).await?;
                        tx.commit().await?;
                        return Err(e);
                    }
                }
            }
        }
        _ => return Err(Error::invalid("Expected preview or one versioned confirm/cancel")),
    };
    announce(&mut result.impact,Some(result.operation));
    sqlx::query("INSERT INTO platform.node_operations(preview_id,version,issuer,subject,client_id,request_key,node,request,receipt) \
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(result.preview_id).bind(result.version).bind(&actor.issuer).bind(&actor.subject)
        .bind(&actor.client_id).bind(key).bind(&node).bind(raw).bind(DbJson(&result)).execute(&mut *tx).await?;
    record(&mut tx,&actor,"node.operation",&node,json!({"previewId":result.preview_id,
        "version":result.version,"operation":result.operation,"status":result.status,
        "announcementId":result.announcement_id,"remaining":result.impact.remaining_pods.len()})).await?;
    tx.commit().await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::platform::{ImpactSandbox, ImpactVm};
    fn impact(vms: usize, sandboxes: usize) -> NodeImpact {
        NodeImpact {
            node: "node-a".into(),
            node_uid: "uid".into(),
            cordoned: false,
            blockers: vec![],
            remaining_pods: vec![],
            pod_versions: vec![],
            vms: (0..vms)
                .map(|_| ImpactVm {
                    id: Uuid::now_v7(),
                    project_id: Uuid::now_v7(),
                    name: "vm".into(),
                    namespace: "lw-test-p-0123456789abcdef0123456789abcdef".into(),
                })
                .collect(),
            sandboxes: (0..sandboxes)
                .map(|_| ImpactSandbox {
                    id: Uuid::now_v7(),
                    project_id: Uuid::now_v7(),
                    name: "sandbox".into(),
                    interactive: true,
                })
                .collect(),
            gpu_holders: vec![],
            requires_announce: false,
            announce_reason: None,
        }
    }
    #[test]
    fn only_the_node_admin_stage_may_operate_nodes() {
        assert!(node_admin_required(NODE_ADMIN_STAGE).is_ok());
        for stage in ["dev", "test", "prod", "app-test", "worker", ""] {
            let error = node_admin_required(stage).expect_err(stage);
            assert_eq!(error.status, StatusCode::FORBIDDEN, "{stage}");
            assert_eq!(error.code, "node_admin_stage_required", "{stage}");
        }
    }
    #[test]
    fn protected_or_unattributed_pods_still_require_notice() {
        let mut busy = impact(0,0);
        busy.remaining_pods.push("1 protected pod".into());
        assert!(announce_for(Some(NodeOperation::Drain),&busy).0);
        assert!(announce_for(Some(NodeOperation::Cordon),&busy).0);
        assert!(!announce_for(Some(NodeOperation::Uncordon),&busy).0);
    }
    #[test]
    fn announcements_apply_only_to_interrupting_operations_with_workloads() {
        let empty = impact(0, 0);
        assert_eq!(announce_for(None, &empty), (false, None));
        assert_eq!(
            announce_for(Some(NodeOperation::Cordon), &empty),
            (false, None)
        );
        let busy = impact(1, 2);
        let (required, reason) = announce_for(Some(NodeOperation::Drain), &busy);
        assert!(required);
        assert!(
            reason
                .as_deref()
                .is_some_and(|reason| reason.contains("24 hours"))
        );
        assert!(announce_for(None, &busy).0);
        assert_eq!(
            announce_for(Some(NodeOperation::Uncordon), &busy),
            (false, None)
        );
    }
}
