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
fn exited(status: &str) -> bool {
    matches!(status, "stopped" | "exited" | "interrupted" | "failed" | "protocol_failed")
}
pub(crate) fn observation(
    id: Uuid, mode: PiMode, result: &Value,
) -> Result<(&str, Option<Uuid>), Error> {
    if result["sessionId"] != json!(id) || result["mode"] != json!(mode) {
        return Err(Error::conflict("Runtime pi identity or mode differs"));
    }
    let status = result["status"].as_str()
        .filter(|status| matches!(*status, "running" | "stopping") || exited(status))
        .ok_or_else(|| Error::unavailable("Invalid native pi status"))?;
    let terminal = (mode == PiMode::Interactive).then_some(id);
    if result["terminalId"] != json!(terminal) {
        return Err(Error::conflict("Runtime pi terminal identity differs"));
    }
    Ok((status, terminal.filter(|_| status == "running")))
}
pub(crate) async fn lock_ready(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, workspace: Uuid, launch: bool,
) -> Result<(), Error> {
    let (status, enabled): (String, bool) = sqlx::query_as(
        "SELECT status,pi_enabled FROM workspace.workspaces WHERE id=$1 FOR UPDATE",
    ).bind(workspace).fetch_one(&mut **tx).await?;
    if launch && !enabled {
        return Err(Error::forbidden());
    }
    if status != "ready" {
        return Err(Error::conflict("Workspace must be ready before operating pi"));
    }
    Ok(())
}
async fn session(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    write: bool,
) -> Result<PiSession, Error> {
    let row = sqlx::query(
        "SELECT s.*,a.resource_id AS agent_id FROM workspace.pi_sessions s \
         LEFT JOIN workspace.agent_bindings a USING(workspace_id) WHERE s.id=$1",
    ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::not_found)?;
    let mut session = decode(&row)?;
    let current = workspace(state, context, session.workspace_id, write).await?;
    if let Some(resource) = row.try_get::<Option<Uuid>, _>("resource_id")?
        && current.status == "ready" && current.pi_enabled && session.status == "running"
    {
        if row.try_get::<Option<Uuid>, _>("agent_id")? != Some(resource) {
            return Err(Error::conflict("Native pi Agent binding changed"));
        }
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
        let observed: Value = resource_client::ResourceClient::decode(response).await?;
        let (status, terminal) = observation(id, session.mode, &observed)?;
        if session.status != status || session.terminal_id != terminal {
            let updated = sqlx::query(
                "UPDATE workspace.pi_sessions SET status=$2,terminal_id=$3 WHERE id=$1 \
                 AND status='running' AND operation_id=$4 RETURNING *",
            ).bind(id).bind(status).bind(terminal).bind(row.try_get::<Uuid, _>("operation_id")?)
                .fetch_optional(&state.store.pool).await?;
            session = match updated {
                Some(row) => decode(&row)?,
                None => decode(&sqlx::query("SELECT * FROM workspace.pi_sessions WHERE id=$1")
                    .bind(id).fetch_one(&state.store.pool).await?)?,
            };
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
    if !workspace.pi_enabled {
        return Err(Error::new(
            http::StatusCode::FORBIDDEN,
            "forbidden",
            "Native pi is disabled for this assignment",
        ));
    }
    if workspace.shared_directory_backing == Some(contracts::resource::VolumeBacking::Network) {
        return Err(Error::placement_conflict(
            "Network-backed directories are VM-only and cannot host a native pi container",
            &["project-work".into()],
        ));
    }
    Ok(())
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
    lock_ready(&mut tx, id, true).await?;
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
    lock_ready(&mut tx, session.workspace_id, resume).await?;
    let binding = sqlx::query(
        "SELECT s.status,s.resource_id,o.status AS operation_status FROM workspace.pi_sessions s \
         JOIN workspace.agent_bindings a ON a.workspace_id=s.workspace_id AND a.resource_id=s.resource_id \
         JOIN workspace.operations o ON o.operation_id=s.operation_id \
         WHERE s.id=$1 AND s.workspace_id=$2 AND a.credential_delivered FOR UPDATE OF s",
    ).bind(id).bind(session.workspace_id).fetch_optional(&mut *tx).await?
        .ok_or_else(|| Error::conflict("No native pi process was created; retry its creation operation"))?;
    let status: String = binding.try_get("status")?;
    if binding.try_get::<String, _>("operation_status")? != "succeeded"
        || (resume && !exited(&status)) || (!resume && status != "running")
    {
        return Err(Error::conflict("Native pi must be running to stop or fully exited to resume"));
    }
    let step = Step {
        name: format!("$pi-{id}"),
        action: if resume { "piStart" } else { "piStop" }.into(),
        resource_id: Some(binding.try_get("resource_id")?),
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
    sqlx::query("UPDATE workspace.pi_sessions SET operation_id=$2,status=$3,terminal_id=NULL WHERE id=$1")
        .bind(id).bind(operation).bind(if resume { "creating" } else { "stopping" })
        .execute(&mut *tx).await?;
    let mut result = accepted(session.workspace_id, operation)?;
    result.body["piSessionId"] = json!(id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_terminal_is_only_handed_out_for_the_matching_running_interactive_process() -> Result<(), Error> {
        let id = Uuid::from_u128(1);
        let mut record = json!({"sessionId":id,"mode":"interactive","status":"running","terminalId":id});
        assert_eq!(observation(id, PiMode::Interactive, &record)?.1, Some(id));
        assert!(observation(id, PiMode::Rpc, &record).is_err());
        assert!(observation(Uuid::from_u128(2), PiMode::Interactive, &record).is_err());
        record["status"] = json!("interrupted");
        assert_eq!(observation(id, PiMode::Interactive, &record)?.1, None);
        record["terminalId"] = json!(Uuid::from_u128(3));
        assert!(observation(id, PiMode::Interactive, &record).is_err());
        record["mode"] = json!("rpc");
        assert!(observation(id, PiMode::Rpc, &record).is_err());
        record["terminalId"] = Value::Null;
        assert_eq!(observation(id, PiMode::Rpc, &record)?.1, None);
        Ok(())
    }
}
