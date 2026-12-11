use crate::{
    Error,
    store::{Store, insert_operation, session},
    upstream::Actor,
};
use contracts::sandbox::{RenewSandbox, SandboxStatus};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
impl Store {
    pub async fn mutate(
        &self,
        actor: &Actor,
        id: Uuid,
        key: &str,
        action: &str,
        body: &Value,
    ) -> Result<MutationResponse, Error> {
        let (method, route) = match action {
            "deleteSandbox" => ("DELETE", "/api/v1/sandboxes/{id}"),
            "renewSandbox" => ("POST", "/api/v1/sandboxes/{id}/renew"),
            "executeSandbox" => ("POST", "/api/v1/sandboxes/{id}/executions"),
            _ => return Err(Error::invalid("Unknown action")),
        };
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: &json!({"id":id}),
            body,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            action,
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(response) => return Ok(response),
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key has a different request",
                ));
            }
            MutationDecision::Reserved => {}
        }
        let row = sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(Error::not_found)?;
        let sandbox = session(&row)?;
        let operation = Uuid::now_v7();
        if action == "deleteSandbox" {
            // Same-key replays were handled above. A new key may retry a
            // terminally rejected delete, but never fork an active one.
            if sandbox.status == SandboxStatus::Deleted
                || (sandbox.status == SandboxStatus::Deleting
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT status NOT IN ('failed','cancelled') FROM sandbox.operations \
                         WHERE operation_id=$1 AND object_id=$2 AND action='deleteSandbox'",
                    )
                    .bind(sandbox.operation_id)
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?)
            {
                return reuse_delete(tx, actor, key, &sandbox).await;
            }
        }
        let (intent, status, result) = match action {
            "deleteSandbox" => delete_session(&mut tx, &sandbox, operation).await?,
            "renewSandbox" => renew_session(&mut tx, &sandbox, body).await?,
            "executeSandbox" => {
                crate::store::touch(&mut *tx, id).await?;
                enqueue_execution(&mut tx, actor, &sandbox, operation, body).await?
            }
            _ => return Err(Error::invalid("Unknown action")),
        };
        insert_operation(
            &mut tx,
            actor,
            operation,
            sandbox.project_id,
            id,
            action,
            &intent,
        )
        .await?;
        if status == "succeeded" {
            sqlx::query(
                "UPDATE sandbox.operations SET status='succeeded',result=$2 WHERE operation_id=$1",
            )
            .bind(operation)
            .bind(&result)
            .execute(&mut *tx)
            .await?;
        }
        let response = MutationResponse {
            status: if status == "succeeded" { 200 } else { 202 },
            body: result,
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            action,
            key,
            id,
            operation,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
}
impl Store {
    pub async fn cancel_queued(
        &self,
        actor: &Actor,
        id: Uuid,
        execution: Uuid,
        key: &str,
        body: &Value,
    ) -> Result<MutationResponse, Error> {
        let _: contracts::resource::CancelExecution = serde_json::from_value(body.clone())?;
        let digest = MutationRequest {
            method: "POST",
            route_template: "/api/v1/sandboxes/{id}/executions/{executionId}/cancel",
            path_parameters: &json!({"id":id,"executionId":execution}),
            body,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            "cancelSandboxExecution",
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(response) => return Ok(response),
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key has a different request",
                ));
            }
            MutationDecision::Reserved => {}
        }
        let row=sqlx::query("SELECT e.*,s.project_id,s.resource_id FROM sandbox.execution_bindings e JOIN sandbox.sessions s ON s.id=e.sandbox_id WHERE e.sandbox_id=$1 AND execution_id=$2 FOR UPDATE OF e").bind(id).bind(execution).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
        let status: String = row.try_get("status")?;
        let mut result: Value = row.try_get::<Option<Value>, _>("result")?.unwrap_or_else(
            || json!({"executionId":execution,"state":"queued","outputAvailable":true}),
        );
        let operation = Uuid::now_v7();
        let terminal = matches!(
            result["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "timed_out" | "interrupted")
        );
        let immediate = status == "queued" || terminal;
        if status == "queued" {
            result["state"] = json!("cancelled");
            result["cancelReason"] = body["cancelReason"].clone();
            sqlx::query("UPDATE sandbox.execution_bindings SET status='cancelled',result=$2 WHERE execution_id=$1").bind(execution).bind(&result).execute(&mut *tx).await?;
            sqlx::query("UPDATE sandbox.operations SET status='cancelled',result=$2,sync_pending=true WHERE operation_id=$1").bind(row.try_get::<Uuid,_>("operation_id")?).bind(&result).execute(&mut *tx).await?;
        } else if !terminal {
            result["cancelRequested"] = json!(true);
        }
        insert_operation(&mut tx,actor,operation,row.try_get("project_id")?,id,"cancelSandboxExecution",&json!({"resourceId":row.try_get::<Option<Uuid>,_>("resource_id")?,"executionId":execution,"request":body,"resourceRequests":[]})).await?;
        if immediate {
            sqlx::query(
                "UPDATE sandbox.operations SET status='succeeded',result=$2 WHERE operation_id=$1",
            )
            .bind(operation)
            .bind(&result)
            .execute(&mut *tx)
            .await?;
        }
        let response = MutationResponse {
            status: 200,
            body: result,
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            "cancelSandboxExecution",
            key,
            id,
            operation,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
}
impl Store {
    pub(crate) async fn complete_deletion(
        &self,
        id: Uuid,
        operation: Uuid,
        resource: Option<Uuid>,
    ) -> Result<bool, Error> {
        let mut tx = self.pool.begin().await?;
        // Fence stale workers and a late Resource binding. No secrets, receipts
        // or operations are finalized if this is no longer the same deletion.
        let changed = sqlx::query(
            "UPDATE sandbox.sessions SET status='deleted',deleted_at=date_trunc('milliseconds',clock_timestamp()) \
             WHERE id=$1 AND status='deleting' AND operation_id=$2 AND resource_id IS NOT DISTINCT FROM $3",
        )
        .bind(id)
        .bind(operation)
        .bind(resource)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sandbox.execution_bindings SET result=COALESCE(result,'{}')||'{\"outputAvailable\":false}'::jsonb WHERE sandbox_id=$1").bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.operations o SET status='cancelled',result=e.result,sync_pending=true,updated_at=clock_timestamp() FROM sandbox.execution_bindings e WHERE o.operation_id=e.operation_id AND e.sandbox_id=$1 AND o.status IN ('accepted','running')").bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.operations SET status='cancelled',sync_pending=true,updated_at=clock_timestamp() WHERE object_id=$1 AND action IN ('createSandbox','cancelSandboxExecution') AND status IN ('accepted','running')").bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.mutation_receipts SET object_deleted_at=clock_timestamp() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(id).execute(&mut *tx).await?;
        let result = json!({"sandboxId":id,"status":"deleted"});
        sqlx::query("UPDATE sandbox.operations SET status='succeeded',result=$2,sync_pending=true,updated_at=clock_timestamp() WHERE operation_id=$1 AND (status<>'succeeded' OR result IS DISTINCT FROM $2)").bind(operation).bind(&result).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
    pub async fn complete_unprovisioned_deletion(&self, id: Uuid) -> Result<bool, Error> {
        let operation: Option<Uuid> = sqlx::query_scalar(
            "SELECT s.operation_id FROM sandbox.sessions s JOIN sandbox.operations o ON o.object_id=s.id \
             WHERE s.id=$1 AND s.status='deleting' AND s.resource_id IS NULL AND o.action='createSandbox' \
             AND (o.status='failed' OR o.intent->'dispatchStarted'='false'::jsonb)",
        )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(operation) = operation else {
            return Ok(false);
        };
        self.complete_deletion(id, operation, None).await
    }
}
async fn reuse_delete(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &Actor,
    key: &str,
    sandbox: &contracts::sandbox::Sandbox,
) -> Result<MutationResponse, Error> {
    let response = MutationResponse {
        status: if sandbox.status == SandboxStatus::Deleted {
            200
        } else {
            202
        },
        body: json!({"operationId":sandbox.operation_id,"status":"accepted","statusUrl":format!("/api/v1/sandboxes/operations/{}",sandbox.operation_id)}),
    };
    mutation::complete_mutation(
        &mut tx,
        Domain::Sandbox,
        &actor.scope,
        "deleteSandbox",
        key,
        sandbox.sandbox_id,
        sandbox.operation_id,
        &response,
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}
async fn delete_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sandbox: &contracts::sandbox::Sandbox,
    operation: Uuid,
) -> Result<(Value, &'static str, Value), Error> {
    let id = sandbox.sandbox_id;
    let reason: String = sqlx::query_scalar("UPDATE sandbox.sessions SET status='deleting',cancel_reason=COALESCE(cancel_reason,'session_deleted'),operation_id=$2,claim_until=CASE WHEN claim_id IS NULL THEN NULL ELSE claim_until END WHERE id=$1 RETURNING cancel_reason").bind(id).bind(operation).fetch_one(&mut **tx).await?;
    sqlx::query("UPDATE sandbox.execution_bindings SET status='cancelled',result=COALESCE(result,'{}')||jsonb_build_object('executionId',execution_id,'state','cancelled','cancelReason',$2::text,'outputAvailable',true) WHERE sandbox_id=$1 AND status='queued'").bind(id).bind(&reason).execute(&mut **tx).await?;
    Ok((
        json!({"resourceId":sandbox.resource_id,"cancelReason":reason,"resourceRequests":[]}),
        "accepted",
        json!({"operationId":operation,"status":"accepted","statusUrl":format!("/api/v1/sandboxes/operations/{operation}")}),
    ))
}
async fn renew_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sandbox: &contracts::sandbox::Sandbox,
    body: &Value,
) -> Result<(Value, &'static str, Value), Error> {
    if !matches!(
        sandbox.status,
        SandboxStatus::Creating | SandboxStatus::Ready
    ) {
        return Err(Error::conflict("Sandbox does not accept renewal"));
    }
    let request: RenewSandbox = serde_json::from_value(body.clone())?;
    let idle = request
        .idle_timeout_seconds
        .unwrap_or(sandbox.idle_timeout_seconds);
    if idle == 0 || idle > sandbox.effective_profile.idle_max_seconds {
        return Err(Error::invalid("idleTimeoutSeconds exceeds profile limit"));
    }
    let row=sqlx::query("UPDATE sandbox.sessions SET idle_timeout_seconds=$2,last_activity_at=date_trunc('milliseconds',clock_timestamp()),idle_expires_at=LEAST(max_expires_at,date_trunc('milliseconds',clock_timestamp())+$2*interval '1 second') WHERE id=$1 AND max_expires_at>clock_timestamp() RETURNING *").bind(sandbox.sandbox_id).bind(i64::from(idle)).fetch_optional(&mut **tx).await?.ok_or_else(||Error::conflict("Maximum lifetime elapsed"))?;
    Ok((
        body.clone(),
        "succeeded",
        serde_json::to_value(session(&row)?)?,
    ))
}
async fn enqueue_execution(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &Actor,
    sandbox: &contracts::sandbox::Sandbox,
    operation: Uuid,
    body: &Value,
) -> Result<(Value, &'static str, Value), Error> {
    if !matches!(
        sandbox.status,
        SandboxStatus::Creating | SandboxStatus::Ready
    ) {
        return Err(Error::conflict("Sandbox does not accept executions"));
    }
    let request: contracts::resource::CreateExecution = serde_json::from_value(body.clone())?;
    let execution = request.execution_id.unwrap_or_else(Uuid::now_v7);
    if execution.get_version_num() != 7 {
        return Err(Error::invalid("executionId must be UUIDv7"));
    }
    let mut request = serde_json::to_value(&request)?;
    request["executionId"] = json!(execution);
    let now: time::OffsetDateTime =
        sqlx::query_scalar("SELECT date_trunc('milliseconds',clock_timestamp())")
            .fetch_one(&mut **tx)
            .await?;
    let queued = json!({"executionId":execution,"resourceId":sandbox.resource_id,"state":"queued","argv":request["argv"],"shell":request["shell"],"cwd":request["cwd"],"timeoutSeconds":request["timeoutSeconds"],"createdAt":crate::store::timestamp(now)?,"startedAt":null,"finishedAt":null,"exitCode":null,"cancelRequested":false,"cancelReason":null,"diagnosticCode":null,"stdout":{"text":"","nextOffset":0,"truncated":false},"stderr":{"text":"","nextOffset":0,"truncated":false},"outputAvailable":true,"operationId":operation});
    sqlx::query("INSERT INTO sandbox.execution_bindings(execution_id,sandbox_id,request,actor,status,operation_id,result) VALUES($1,$2,$3,$4,'queued',$5,$6)").bind(execution).bind(sandbox.sandbox_id).bind(&request).bind(serde_json::to_value(actor)?).bind(operation).bind(&queued).execute(&mut **tx).await?;
    Ok((
        json!({"resourceId":sandbox.resource_id,"request":request,"resourceRequests":[]}),
        "accepted",
        queued,
    ))
}
