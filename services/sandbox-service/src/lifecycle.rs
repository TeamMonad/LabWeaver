//! Session mutations share the same replay transaction as durable work.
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
        let resource = sandbox.resource_id;
        let (intent, status, result) = match action {
            "deleteSandbox" => {
                if sandbox.status == SandboxStatus::Deleting
                    || sandbox.status == SandboxStatus::Deleted
                {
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
                        action,
                        key,
                        id,
                        sandbox.operation_id,
                        &response,
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(response);
                }
                let intent = json!({"resourceId":resource,"cancelReason":"session_deleted"});
                sqlx::query("UPDATE sandbox.sessions SET status='deleting',cancel_reason='session_deleted',operation_id=$2 WHERE id=$1").bind(id).bind(operation).execute(&mut *tx).await?;
                sqlx::query("UPDATE sandbox.execution_bindings SET status='cancelled',result=jsonb_build_object('executionId',execution_id,'state','cancelled','cancelReason','session_deleted','outputAvailable',true) WHERE sandbox_id=$1 AND status='queued'").bind(id).execute(&mut *tx).await?;
                (
                    intent,
                    "accepted",
                    json!({"operationId":operation,"status":"accepted","statusUrl":format!("/api/v1/sandboxes/operations/{operation}")}),
                )
            }
            "renewSandbox" => {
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
                let row=sqlx::query("UPDATE sandbox.sessions SET idle_timeout_seconds=$2,last_activity_at=date_trunc('milliseconds',clock_timestamp()),idle_expires_at=LEAST(max_expires_at,date_trunc('milliseconds',clock_timestamp())+$2*interval '1 second') WHERE id=$1 AND max_expires_at>clock_timestamp() RETURNING *").bind(id).bind(i64::from(idle)).fetch_optional(&mut *tx).await?.ok_or_else(||Error::conflict("Maximum lifetime elapsed"))?;
                (
                    body.clone(),
                    "succeeded",
                    serde_json::to_value(session(&row)?)?,
                )
            }
            "executeSandbox" => {
                if !matches!(
                    sandbox.status,
                    SandboxStatus::Creating | SandboxStatus::Ready
                ) {
                    return Err(Error::conflict("Sandbox does not accept executions"));
                }
                let request: contracts::resource::CreateExecution =
                    serde_json::from_value(body.clone())?;
                let execution = request.execution_id.unwrap_or_else(Uuid::now_v7);
                let mut request = body.clone();
                request["executionId"] = json!(execution);
                sqlx::query("INSERT INTO sandbox.execution_bindings(execution_id,sandbox_id,request,actor,status,operation_id) VALUES($1,$2,$3,$4,'queued',$5)").bind(execution).bind(id).bind(&request).bind(serde_json::to_value(actor)?).bind(operation).execute(&mut *tx).await?;
                sqlx::query("UPDATE sandbox.sessions SET last_activity_at=date_trunc('milliseconds',clock_timestamp()),idle_expires_at=LEAST(max_expires_at,date_trunc('milliseconds',clock_timestamp())+idle_timeout_seconds*interval '1 second') WHERE id=$1").bind(id).execute(&mut *tx).await?;
                (
                    json!({"resourceId":resource,"request":request,"resourceRequests":[]}),
                    "accepted",
                    json!({"executionId":execution,"resourceId":resource,"state":"queued","outputAvailable":true,"operationId":operation}),
                )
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
