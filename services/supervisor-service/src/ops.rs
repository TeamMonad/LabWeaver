//! M12 node-administration allowlist. Cordon, drain and uncordon are available
//! only on the single deployment stage bootstrap bound `lw-node-admin` to; every
//! operation is preceded by the impact preview that lists the running VMs,
//! sandboxes and GPU holders of the node.
//!
//! Supervisor holds no cluster credentials. The impact facts come from
//! Resource's service-only preview endpoint, and no cluster-side executor for
//! node availability exists yet, so a confirmed request fails closed with
//! `node_admin_execution_unavailable` instead of faking success.
use crate::{
    Error,
    accounts::ResourceClient,
    api::{ApiState, MutationJson, key},
    identity::Actor,
    store::require_admin,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::HeaderMap,
};
use contracts::platform::{NodeImpact, NodeOperation, OpNodeRequest, OpNodeResult};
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
        || (impact.vms.is_empty() && impact.sandboxes.is_empty())
    {
        return (false, None);
    }
    (
        true,
        Some(format!(
            "Cordon/drain of {} affects {} VM(s) and {} sandbox(es); announce this maintenance at least 24 hours in advance.",
            impact.node,
            impact.vms.len(),
            impact.sandboxes.len(),
        )),
    )
}

impl ResourceClient {
    async fn node_impact(&self, node: &str) -> Result<NodeImpact, Error> {
        let value = self
            .get_json(&format!("internal/v1/nodes/{node}/impact"), "node impact")
            .await?;
        serde_json::from_value(value).map_err(|_| {
            Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                "Resource node impact answered an invalid body",
            )
        })
    }
}

fn node_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 253
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(Error::invalid(
            "node name violates the DNS subdomain contract",
        ));
    }
    Ok(())
}

async fn preview(
    state: &ApiState,
    node: &str,
    operation: Option<NodeOperation>,
) -> Result<NodeImpact, Error> {
    let mut impact = state.resource.node_impact(node).await?;
    let (requires_announce, announce_reason) = announce_for(operation, &impact);
    impact.requires_announce = requires_announce;
    impact.announce_reason = announce_reason;
    Ok(impact)
}

async fn record(
    state: &ApiState,
    actor: &Actor,
    kind: &str,
    node: &str,
    operation: Option<NodeOperation>,
    impact: &NodeImpact,
    accepted: bool,
) -> Result<(), Error> {
    let detail = json!({
        "platformStage": state.platform_stage,
        "operation": operation,
        "accepted": accepted,
        "vms": impact.vms.len(),
        "sandboxes": impact.sandboxes.len(),
        "gpuHolders": impact.gpu_holders.len(),
        "requiresAnnounce": impact.requires_announce,
        "announceReason": impact.announce_reason,
    });
    sqlx::query(
        "INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,kind,object,detail) \
         VALUES($1,now(),$2,$3,'platform_admin',$4,$5,$6,$7)",
    )
    .bind(Uuid::now_v7())
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .bind(&actor.client_id)
    .bind(kind)
    .bind(node)
    .bind(detail)
    .execute(&state.store.pool)
    .await?;
    Ok(())
}

/// `GET /api/v1/admin/ops/nodes/{nodeName}/impact` — the read-only preview,
/// including whether cordon/drain would need a 24-hour announcement.
pub async fn impact(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Path(node): Path<String>,
) -> Result<Json<NodeImpact>, Error> {
    require_admin(&actor)?;
    node_admin_required(&state.platform_stage)?;
    node_name(&node)?;
    let impact = preview(&state, &node, None).await?;
    record(&state, &actor, "node.preview", &node, None, &impact, false).await?;
    Ok(Json(impact))
}

/// `POST /api/v1/admin/ops/nodes/{nodeName}/operations` — `confirm: false`
/// returns the preview and `accepted: false`. `confirm: true` would execute,
/// but no cluster-side executor exists, so it fails closed after recording the
/// confirmed attempt.
pub async fn operate(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Path(node): Path<String>,
    headers: HeaderMap,
    MutationJson { typed, .. }: MutationJson<OpNodeRequest>,
) -> Result<Json<OpNodeResult>, Error> {
    require_admin(&actor)?;
    node_admin_required(&state.platform_stage)?;
    node_name(&node)?;
    key(&headers)?;
    let impact = preview(&state, &node, Some(typed.operation)).await?;
    if typed.confirm {
        record(
            &state,
            &actor,
            "node.operation",
            &node,
            Some(typed.operation),
            &impact,
            false,
        )
        .await?;
        return Err(Error::new(
            StatusCode::NOT_IMPLEMENTED,
            "node_admin_execution_unavailable",
            format!(
                "No cluster-side node-operation executor is deployed. The preview lists {} VM(s), {} sandbox(es) and {} GPU holder(s) on {node}; {} was not applied.",
                impact.vms.len(),
                impact.sandboxes.len(),
                impact.gpu_holders.len(),
                match typed.operation {
                    NodeOperation::Cordon => "cordon",
                    NodeOperation::Drain => "drain",
                    NodeOperation::Uncordon => "uncordon",
                }
            ),
        ));
    }
    record(
        &state,
        &actor,
        "node.preview",
        &node,
        Some(typed.operation),
        &impact,
        false,
    )
    .await?;
    Ok(Json(OpNodeResult {
        accepted: false,
        impact,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::platform::{ImpactSandbox, ImpactVm};
    fn impact(vms: usize, sandboxes: usize) -> NodeImpact {
        NodeImpact {
            node: "node-a".into(),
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
