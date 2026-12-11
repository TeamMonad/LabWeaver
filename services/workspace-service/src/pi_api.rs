//! Native pi session authorization and durable lifecycle acceptance.
use crate::{
    Error,
    api::{
        ApiState, Context, EmptyMutation, MutationJson, billing, caller, key, response, workspace,
    },
    store::{Step, Store, accepted, timestamp},
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::Response,
};
use contracts::{
    platform::{ListQuery, Page, PagePosition},
    workspace::*,
};
use http::HeaderMap;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
fn decode(row: &sqlx::postgres::PgRow) -> Result<PiSession, Error> {
    Ok(PiSession {
        id: row.try_get("id")?,
        workspace_id: row.try_get("workspace_id")?,
        mode: serde_json::from_value(json!(row.try_get::<String, _>("mode")?))?,
        terminal_id: row.try_get("terminal_id")?,
        status: row.try_get("status")?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
async fn session(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    write: bool,
) -> Result<PiSession, Error> {
    let row = sqlx::query("SELECT * FROM workspace.pi_sessions WHERE id=$1")
        .bind(id)
        .fetch_one(&state.store.pool)
        .await?;
    let mut session = decode(&row)?;
    workspace(state, context, session.workspace_id, write).await?;
    if let Some(resource) = row.try_get::<Option<Uuid>, _>("resource_id")?
        && session.status != "deleted"
    {
        let response = state
            .resource
            .request(
                http::Method::POST,
                &format!("/internal/v1/resources/{resource}/pi/piStatus"),
                resource_client::Authorization::Caller(caller(context)?),
            )
            .await?
            .json(&json!({"op":"piStatus","sessionId":id}))
            .send()
            .await
            .map_err(resource_client::Error::from)?;
        if response.status() != http::StatusCode::NOT_FOUND
            || !matches!(session.status.as_str(), "creating" | "failed")
        {
            let observed: Value = resource_client::ResourceClient::decode(response).await?;
            if observed["sessionId"] != json!(id) {
                return Err(Error::conflict("Runtime pi session identity differs"));
            }
            session.status = observed["status"]
                .as_str()
                .ok_or_else(|| Error::unavailable("Runtime pi status is missing"))?
                .to_owned();
            sqlx::query("UPDATE workspace.pi_sessions SET status=$2 WHERE id=$1")
                .bind(id)
                .bind(&session.status)
                .execute(&state.store.pool)
                .await?;
        }
    }
    Ok(session)
}
pub async fn list_pi_sessions(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<PiSession>>, Error> {
    workspace(&state, &context, id, false).await?;
    let limit = query.limit().map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(persistence::mutation::decode_position)
        .transpose()
        .map_err(|_| Error::invalid("Invalid cursor"))?;
    let rows=sqlx::query("SELECT * FROM workspace.pi_sessions WHERE workspace_id=$1 AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) ORDER BY created_at DESC,id DESC LIMIT $4").bind(id).bind(position.as_ref().map(|position|position.created_at.get())).bind(position.as_ref().map(|position|position.id)).bind(i64::from(limit)+1).fetch_all(&state.store.pool).await?;
    let next = if rows.len() > usize::from(limit) {
        let row = &rows[usize::from(limit) - 1];
        Some(persistence::mutation::encode_position(&PagePosition {
            id: row.try_get("id")?,
            created_at: contracts::UtcTimestamp::from_utc(row.try_get("created_at")?)
                .map_err(|_| Error::invalid("Invalid stored timestamp"))?,
        })?)
    } else {
        None
    };
    Ok(Json(Page {
        items: rows
            .iter()
            .take(usize::from(limit))
            .map(decode)
            .collect::<Result<_, _>>()?,
        next_cursor: next,
    }))
}
pub async fn get_pi_session(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<PiSession>, Error> {
    Ok(Json(session(&state, &context, id, false).await?))
}
pub(crate) fn require_pi_enabled(workspace: &Workspace) -> Result<(), Error> {
    if workspace.pi_enabled {
        Ok(())
    } else {
        Err(Error::new(
            http::StatusCode::FORBIDDEN,
            "forbidden",
            "Native pi is disabled for this assignment",
        ))
    }
}
pub async fn create_pi_session(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let workspace = workspace(&state, &context, id, true).await?;
    caller(&context)?;
    require_pi_enabled(&workspace)?;
    let payer = billing(&state, &context, workspace.project_id).await?;
    if workspace.status != "ready" {
        return Err(Error::conflict(
            "Workspace must be ready before starting pi",
        ));
    }
    let body: CreatePiSession = serde_json::from_value(raw.clone())?;
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/pi-sessions",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let session_id = Uuid::now_v7();
    sqlx::query("INSERT INTO workspace.pi_sessions(id,workspace_id,mode,session_path,status,started_by) VALUES($1,$2,$3,$4,'creating',$5)").bind(session_id).bind(id).bind(if body.mode==PiMode::Interactive{"interactive"}else{"rpc"}).bind(format!("/var/lib/labweaver/pi-sessions/{session_id}")).bind(json!({"issuer":context.actor.issuer,"subject":context.actor.subject,"clientId":context.actor.client_id})).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO workspace.agent_bindings(workspace_id) VALUES($1) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let steps = [
        Step {
            name: "$agent-private".into(),
            action: "agentVolume".into(),
            resource_id: None,
            request: json!({}),
            before: None,
        },
        Step {
            name: "$agent".into(),
            action: "agentCreate".into(),
            resource_id: None,
            request: json!({"profile":state.pi_profile}),
            before: None,
        },
        Step {
            name: "$agent-identity".into(),
            action: "agentCredentials".into(),
            resource_id: None,
            request: json!({}),
            before: None,
        },
        Step {
            name: format!("$pi-{session_id}"),
            action: "piStart".into(),
            resource_id: None,
            request: json!({"sessionId":session_id,"mode":body.mode,"resume":false}),
            before: None,
        },
    ];
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(workspace.project_id),
        Some(payer),
        "pi_create",
        &steps,
    )
    .await?;
    sqlx::query("UPDATE workspace.pi_sessions SET operation_id=$2 WHERE id=$1")
        .bind(session_id)
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE workspace.agent_bindings SET creation_operation_id=COALESCE(creation_operation_id,$2) WHERE workspace_id=$1").bind(id).bind(operation).execute(&mut *tx).await?;
    let mut result = accepted(id, operation)?;
    result.body["piSessionId"] = json!(session_id);
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/{id}/pi-sessions",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
async fn change(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    headers: &HeaderMap,
    resume: bool,
) -> Result<Response, Error> {
    let session = session(state, context, id, true).await?;
    let workspace = workspace(state, context, session.workspace_id, true).await?;
    if resume {
        require_pi_enabled(&workspace)?;
    }
    let payer = billing(state, context, workspace.project_id).await?;
    let route = if resume {
        "/api/v1/pi-sessions/{id}/resume"
    } else {
        "/api/v1/pi-sessions/{id}"
    };
    let method = if resume { "POST" } else { "DELETE" };
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(headers)?,
            method,
            route,
            &json!({"id":id}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let step = Step {
        name: format!("$pi-{id}"),
        action: if resume { "piStart" } else { "piStop" }.into(),
        resource_id: None,
        request: json!({"sessionId":id,"mode":session.mode,"resume":resume}),
        before: None,
    };
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        session.workspace_id,
        Some(workspace.project_id),
        Some(payer),
        if resume { "pi_resume" } else { "pi_stop" },
        &[step],
    )
    .await?;
    let result = accepted(session.workspace_id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(headers)?,
        method,
        route,
        session.workspace_id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub async fn delete_pi_session(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    change(&state, &context, id, &headers, false).await
}
pub async fn resume_pi_session(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    change(&state, &context, id, &headers, true).await
}
