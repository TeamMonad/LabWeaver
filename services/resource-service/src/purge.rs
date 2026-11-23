//! Project purge: before the Supervisor deletes a project whose retention
//! expired, it asks Resource to delete everything the project owns. The request
//! is durable (`resource.project_purges`); the stage worker keeps requesting
//! ordinary resource deletes and deletes published artifacts until no resource
//! row and no staging/ready artifact of the project is left.
use crate::{
    Error, api::ApiState, identity::Actor, offboard::SUPERVISOR_CLIENT_ID, timestamp,
    worker::Worker,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use contracts::resource::{ProjectPurge, ProjectPurgeStatus};
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

fn supervisor_only(actor: &Actor) -> Result<(), Error> {
    if actor.service.as_deref() == Some(SUPERVISOR_CLIENT_ID) {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}

/// `POST /internal/v1/projects/{id}/purge`: records (or reopens) the purge,
/// advances it once and answers 202 with its state.
pub async fn request(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Response, Error> {
    supervisor_only(&a)?;
    start(&s.store.pool, &a, project).await?;
    advance(&s.worker, project).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(state(&s.store.pool, project).await?),
    )
        .into_response())
}

/// Records the purge of `project` requested by `actor` (once; later requests reuse it).
pub async fn start(pool: &sqlx::PgPool, actor: &Actor, project: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO resource.project_purges(project_id,operation_id,actor,status) VALUES($1,$2,$3,'running') ON CONFLICT (project_id) DO NOTHING")
        .bind(project)
        .bind(Uuid::now_v7())
        .bind(serde_json::to_value(actor)?)
        .execute(pool)
        .await?;
    Ok(())
}

/// `GET /internal/v1/projects/{id}/purge`: the purge's `statusUrl`.
pub async fn status(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Json<ProjectPurge>, Error> {
    supervisor_only(&a)?;
    Ok(Json(state(&s.store.pool, project).await?))
}

async fn remaining(pool: &sqlx::PgPool, project: Uuid) -> Result<(i64, i64), Error> {
    let row = sqlx::query("SELECT (SELECT count(*) FROM resource.resource_locations WHERE project_id=$1 AND lifecycle<>'deleted') AS resources,(SELECT count(*) FROM resource.artifacts WHERE project_id=$1 AND state IN ('staging','ready')) AS artifacts")
        .bind(project)
        .fetch_one(pool)
        .await?;
    Ok((row.try_get("resources")?, row.try_get("artifacts")?))
}

/// The purge of `project` with what is left of it; 404 when none was requested.
pub async fn state(pool: &sqlx::PgPool, project: Uuid) -> Result<ProjectPurge, Error> {
    let row = sqlx::query("SELECT operation_id,status,requested_at,completed_at FROM resource.project_purges WHERE project_id=$1")
        .bind(project)
        .fetch_optional(pool)
        .await?
        .ok_or_else(Error::not_found)?;
    let (resources, artifacts) = remaining(pool, project).await?;
    let count = |n: i64| u32::try_from(n).map_err(|_| Error::invalid("Count exceeds range"));
    Ok(ProjectPurge {
        project_id: project,
        operation_id: row.try_get("operation_id")?,
        status: if row.try_get::<String, _>("status")? == "succeeded" {
            ProjectPurgeStatus::Succeeded
        } else {
            ProjectPurgeStatus::Running
        },
        status_url: format!("/internal/v1/projects/{project}/purge"),
        remaining_resources: count(resources)?,
        remaining_artifacts: count(artifacts)?,
        requested_at: timestamp(row.try_get("requested_at")?)?,
        completed_at: row
            .try_get::<Option<time::OffsetDateTime>, _>("completed_at")?
            .map(timestamp)
            .transpose()?,
    })
}

/// Worker pass over every running purge (of the worker's project scope).
pub async fn reconcile(worker: &Worker) -> Result<(), Error> {
    let projects: Vec<Uuid> = sqlx::query_scalar("SELECT project_id FROM resource.project_purges WHERE status='running' AND ($1::uuid IS NULL OR project_id=$1) ORDER BY requested_at")
        .bind(worker.project_scope)
        .fetch_all(&worker.store.pool)
        .await?;
    for project in projects {
        if let Err(error) = advance(worker, project).await {
            tracing::warn!(event = "resource.project_purge.retry", project_id = %project, diagnostic_code = error.code);
        }
    }
    Ok(())
}

/// One purge step: requests a delete for every live resource without one in
/// flight (networks once nothing uses them, tasks once their outputs settled),
/// deletes ready/expired artifacts, then records whether anything is left.
pub async fn advance(worker: &Worker, project: Uuid) -> Result<(), Error> {
    let pool = &worker.store.pool;
    let Some(actor) = sqlx::query_scalar::<_, Value>(
        "SELECT actor FROM resource.project_purges WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    let actor: Actor = serde_json::from_value(actor)?;
    // A failed delete is requested again under a new key; a running one is awaited.
    let rows = sqlx::query("SELECT l.resource_id,l.kind,l.revision,(SELECT count(*) FROM resource.operations o WHERE o.object_id=l.resource_id AND o.action='delete' AND o.status IN ('failed','cancelled')) AS failed FROM resource.resource_locations l WHERE l.project_id=$1 AND l.lifecycle<>'deleted' AND NOT EXISTS(SELECT 1 FROM resource.operations o WHERE o.object_id=l.resource_id AND o.action='delete' AND o.status IN ('accepted','running')) ORDER BY l.resource_id")
        .bind(project)
        .fetch_all(pool)
        .await?;
    for row in rows {
        let id: Uuid = row.try_get("resource_id")?;
        let kind: String = row.try_get("kind")?;
        if kind == "network" && !crate::networks::in_use(pool, id).await?.is_empty() {
            continue;
        }
        if kind == "task" {
            match crate::tasks::ensure_outputs_settled(pool, id).await {
                Ok(()) => {}
                Err(error) if error.status == StatusCode::CONFLICT => continue,
                Err(error) => return Err(error),
            }
        }
        let key = format!(
            "purge-{}-{}-{}",
            id.simple(),
            row.try_get::<i64, _>("revision")?,
            row.try_get::<i64, _>("failed")?
        );
        let accepted = worker
            .store
            .accept(
                &actor,
                &key,
                "DELETE",
                "/api/v1/resources/{id}",
                &json!({"id":id}),
                &Value::Null,
                id,
                project,
                "delete",
                &json!({"cancelReason":"session_deleted"}),
                202,
                Value::Null,
            )
            .await;
        match accepted {
            Ok(_) => {}
            // Deleted or changed between the scan and acceptance: the next pass decides.
            Err(error) if error.status == StatusCode::CONFLICT => {}
            Err(error) => return Err(error),
        }
    }
    delete_artifacts(worker, &actor, project).await?;
    let (resources, artifacts) = remaining(pool, project).await?;
    if resources == 0 && artifacts == 0 {
        sqlx::query("UPDATE resource.project_purges SET status='succeeded',completed_at=now() WHERE project_id=$1 AND status='running'")
            .bind(project).execute(pool).await?;
    } else {
        sqlx::query("UPDATE resource.project_purges SET status='running',completed_at=NULL WHERE project_id=$1 AND status='succeeded'")
            .bind(project).execute(pool).await?;
    }
    Ok(())
}

/// Ready and expired artifacts become `deleted` with an attributed operation;
/// their objects are removed now or by the deleted-artifact sweep. Staging
/// artifacts end with their publication (cancelled by the resource delete).
async fn delete_artifacts(worker: &Worker, actor: &Actor, project: Uuid) -> Result<(), Error> {
    let mut tx = worker.store.pool.begin().await?;
    let rows = sqlx::query("UPDATE resource.artifacts SET state='deleted' WHERE project_id=$1 AND state IN ('ready','expired') RETURNING id,object_key")
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;
    let ids: Vec<Uuid> = rows
        .iter()
        .map(|r| r.try_get("id"))
        .collect::<Result<_, _>>()?;
    let operations: Vec<Uuid> = ids.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query("INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status) SELECT o.operation_id,$1,$2,$3,$4,o.object_id,'artifactDelete','succeeded' FROM unnest($5::uuid[],$6::uuid[]) AS o(operation_id,object_id)")
        .bind(project)
        .bind(&actor.subject)
        .bind(&actor.issuer)
        .bind(&actor.client_id)
        .bind(&operations)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for row in rows {
        let id: Uuid = row.try_get("id")?;
        let key: String = row.try_get("object_key")?;
        if let Err(error) = crate::data::remove_deleted_object(worker, id, &key).await {
            tracing::warn!(event = "resource.project_purge.artifact_retry", artifact_id = %id, diagnostic_code = error.code);
        }
    }
    Ok(())
}
