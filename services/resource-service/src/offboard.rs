//! Account offboarding. When the Supervisor disables an account, every project
//! the subject solely owns stops consuming compute: running or queued
//! containers, VMs and tasks (including scenario-owned ones such as sandboxes)
//! receive ordinary `stop` operations. Nothing is deleted; retention is the
//! Supervisor's decision (it purges the project before deleting it). Tailnet
//! devices are not handled here.
use crate::{
    Error,
    access_sync::{self, Feed},
    api::{ApiState, MutationJson},
    identity::Actor,
    store::Store,
};
use axum::{Extension, Json, extract::State};
use contracts::resource::{OffboardReceipt, OffboardSubject, ResourceKind};
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

/// The Supervisor's service client: the only caller that disables accounts.
pub const SUPERVISOR_CLIENT_ID: &str = "labweaver-supervisor";

/// `POST /internal/v1/subjects/offboard`.
pub async fn offboard(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    MutationJson { typed, .. }: MutationJson<OffboardSubject>,
) -> Result<Json<OffboardReceipt>, Error> {
    if a.service.as_deref() != Some(SUPERVISOR_CLIENT_ID) {
        return Err(Error::forbidden());
    }
    for value in [&typed.issuer, &typed.subject] {
        if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
            return Err(Error::invalid(
                "issuer and subject must be 1..512 printable characters",
            ));
        }
    }
    // The feed copy is brought up to date first: sole ownership must be current.
    access_sync::sync(
        &s.store.pool,
        &Feed {
            http: &s.identity.http,
            tokens: &s.identity.tokens,
            supervisor: &s.identity.supervisor,
        },
    )
    .await?;
    let projects = access_sync::sole_owned(&s.store.pool, &typed.issuer, &typed.subject).await?;
    Ok(Json(stop_projects(&s.store, &a, &projects).await?))
}

/// Accepts one `stop` per live container, VM or task of `projects` that is
/// not already stopping or being deleted. The idempotency key pins the
/// resource revision, so concurrent or repeated calls replay one operation.
pub async fn stop_projects(
    store: &Store,
    actor: &Actor,
    projects: &[Uuid],
) -> Result<OffboardReceipt, Error> {
    let mut receipt = OffboardReceipt {
        projects: u32::try_from(projects.len()).map_err(|_| Error::invalid("Too many projects"))?,
        stopped_resources: 0,
        cancelled_tasks: 0,
    };
    if projects.is_empty() {
        return Ok(receipt);
    }
    // Public status as `store::resource_row` derives it; stopped lifecycles stay stopped.
    let rows = sqlx::query("SELECT resource_id,project_id,kind,revision FROM (SELECT l.resource_id,l.project_id,l.kind,l.revision,CASE WHEN l.lifecycle IN ('deleting','deleted','failed','creating','stopped') THEN l.lifecycle ELSE COALESCE(p.status,'unknown') END AS status FROM resource.resource_locations l LEFT JOIN resource.resource_projection p USING(resource_id) WHERE l.project_id=ANY($1) AND l.kind IN ('container','vm','task')) r WHERE status IN ('creating','ready','unknown') AND NOT EXISTS (SELECT 1 FROM resource.operations o WHERE o.object_id=r.resource_id AND o.action IN ('stop','delete') AND o.status IN ('accepted','running')) ORDER BY resource_id")
        .bind(projects)
        .fetch_all(&store.pool)
        .await?;
    for row in rows {
        let id: Uuid = row.try_get("resource_id")?;
        let project: Uuid = row.try_get("project_id")?;
        let kind: ResourceKind = serde_json::from_value(Value::String(row.try_get("kind")?))?;
        let revision: i64 = row.try_get("revision")?;
        let accepted = store
            .accept(
                actor,
                &format!("offboard-{}-{revision}", id.simple()),
                "POST",
                "/api/v1/resources/{id}/stop",
                &json!({"id":id}),
                &Value::Null,
                id,
                project,
                "stop",
                &json!({}),
                202,
                Value::Null,
            )
            .await;
        match accepted {
            Ok(_) if kind == ResourceKind::Task => receipt.cancelled_tasks += 1,
            Ok(_) => receipt.stopped_resources += 1,
            // Deleted between the scan and acceptance: nothing left to stop.
            Err(error) if error.status == StatusCode::CONFLICT && error.code == "conflict" => {}
            Err(error) => return Err(error),
        }
    }
    Ok(receipt)
}
