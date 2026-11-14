//! Restart-safe continuations; the Resource service rechecks persisted intent.
use crate::{
    Error,
    store::{Store, insert_operation, session},
    upstream::Actor,
};
use contracts::{
    platform::ListQuery,
    resource::{
        CancelExecution, CancelReason, CreateExecution, CreateResource, ExecutionState,
        ResourceStatus,
    },
    sandbox::SandboxStatus,
};
use resource_client::{Authorization, ResourceClient};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

#[derive(Clone)]
pub struct Worker {
    pub store: Store,
    pub resource: ResourceClient,
    pub supervisor: crate::upstream::Upstream,
}
impl Worker {
    pub async fn tick(&self) -> Result<(), Error> {
        if let Err(error) = self.project_operations().await {
            tracing::warn!(
                event = "sandbox.operation_projection.pending",
                diagnostic_code = error.code
            );
        }
        let claim = Uuid::now_v7();
        let row=sqlx::query("UPDATE sandbox.sessions SET claim_id=$1,claim_until=clock_timestamp()+interval '30 seconds' WHERE id=(SELECT id FROM sandbox.sessions WHERE status IN ('creating','ready','deleting') AND (claim_until IS NULL OR claim_until<clock_timestamp()) ORDER BY claim_until NULLS FIRST,created_at FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING *").bind(claim).fetch_optional(&self.store.pool).await?;
        let Some(row) = row else { return Ok(()) };
        let sandbox = session(&row)?;
        let result = self.reconcile(&row).await;
        sqlx::query("UPDATE sandbox.sessions SET claim_until=clock_timestamp()+interval '1 second',claim_id=NULL WHERE id=$1 AND claim_id=$2").bind(sandbox.sandbox_id).bind(claim).execute(&self.store.pool).await?;
        result
    }
    async fn reconcile(&self, row: &sqlx::postgres::PgRow) -> Result<(), Error> {
        let mut sandbox = session(row)?;
        let actor: Actor = serde_json::from_value(row.try_get("actor")?)?;
        let create=sqlx::query("SELECT operation_id,intent FROM sandbox.operations WHERE object_id=$1 AND action='createSandbox' ORDER BY created_at LIMIT 1").bind(sandbox.sandbox_id).fetch_one(&self.store.pool).await?;
        let create_id: Uuid = create.try_get("operation_id")?;
        let create_intent: Value = create.try_get("intent")?;
        if !self
            .ensure_resource(&mut sandbox, create_id, &create_intent)
            .await?
        {
            return Ok(());
        }
        let resource_id = sandbox.resource_id.ok_or_else(Error::not_found)?;
        let resource = self
            .resource
            .get(resource_id, Authorization::Continuation(create_id))
            .await?;
        if resource.project_id != sandbox.project_id
            || resource.owner.owner_id != sandbox.sandbox_id
        {
            return Err(Error::forbidden());
        }
        if sandbox.status == SandboxStatus::Creating {
            match resource.status {
                ResourceStatus::Ready => {
                    sqlx::query("UPDATE sandbox.sessions SET status='ready' WHERE id=$1 AND status='creating'").bind(sandbox.sandbox_id).execute(&self.store.pool).await?;
                    self.finish(create_id, "succeeded", &serde_json::to_value(&resource)?)
                        .await?;
                    sandbox.status = SandboxStatus::Ready;
                }
                ResourceStatus::Failed => {
                    self.creation_failed(
                        sandbox.sandbox_id,
                        create_id,
                        &Error::new(
                            http::StatusCode::CONFLICT,
                            "resource_creation_failed",
                            resource
                                .diagnostic_code
                                .as_deref()
                                .unwrap_or("Resource creation failed"),
                        ),
                    )
                    .await?;
                    return Ok(());
                }
                _ => {}
            }
        }
        let now = time::OffsetDateTime::now_utc();
        if sandbox.status != SandboxStatus::Deleting
            && (now >= sandbox.max_expires_at.get() || now >= sandbox.idle_expires_at.get())
        {
            let hard = now >= sandbox.max_expires_at.get();
            if hard || !self.running(resource_id, create_id).await? {
                let mut tx = self.store.pool.begin().await?;
                // A simultaneous renew/delete wins if it changed this row first.
                let current = sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1 FOR UPDATE")
                    .bind(sandbox.sandbox_id)
                    .fetch_one(&mut *tx)
                    .await?;
                let latest = session(&current)?;
                if matches!(
                    latest.status,
                    SandboxStatus::Creating | SandboxStatus::Ready
                ) && (hard || now >= latest.idle_expires_at.get())
                {
                    let operation = Uuid::now_v7();
                    let reason = if hard {
                        "max_lifetime"
                    } else {
                        "session_deleted"
                    };
                    insert_operation(&mut tx,&actor,operation,sandbox.project_id,sandbox.sandbox_id,"deleteSandbox",&json!({"resourceId":resource_id,"cancelReason":reason,"resourceRequests":[]})).await?;
                    sqlx::query("UPDATE sandbox.sessions SET status='deleting',operation_id=$2,cancel_reason=$3 WHERE id=$1").bind(sandbox.sandbox_id).bind(operation).bind(reason).execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        // Re-read only DB lifecycle, never cached resource state, before dispatch.
        let current = sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1")
            .bind(sandbox.sandbox_id)
            .fetch_one(&self.store.pool)
            .await?;
        let sandbox = session(&current)?;
        if sandbox.status == SandboxStatus::Deleting {
            let reason = current
                .try_get::<Option<String>, _>("cancel_reason")?
                .unwrap_or_else(|| "session_deleted".into());
            self.delete(&sandbox, resource_id, &reason).await?;
        } else if sandbox.status == SandboxStatus::Ready {
            self.dispatch(&sandbox, resource_id).await?;
            self.cancellations(sandbox.sandbox_id, resource_id).await?;
            self.observe_executions(&sandbox, resource_id, create_id)
                .await?;
        }
        Ok(())
    }
    async fn ensure_resource(
        &self,
        sandbox: &mut contracts::sandbox::Sandbox,
        create_id: Uuid,
        intent: &Value,
    ) -> Result<bool, Error> {
        if sandbox.resource_id.is_some() {
            return Ok(true);
        }
        let body = match self
            .continuation_body(sandbox.sandbox_id, &intent["create"])
            .await
        {
            Ok(body) => body,
            Err(error) if error.status.is_client_error() => {
                if sandbox.status == SandboxStatus::Deleting {
                    self.complete_deletion(sandbox).await?;
                } else {
                    self.creation_failed(sandbox.sandbox_id, create_id, &error)
                        .await?;
                }
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let body: CreateResource = serde_json::from_value(body)?;
        let accepted = match self
            .resource
            .create(
                &body,
                &create_id.to_string(),
                Authorization::Continuation(create_id),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                let error: Error = error.into();
                if sandbox.status == SandboxStatus::Deleting
                    && [
                        "invalid_argument",
                        "quota_exceeded",
                        "insufficient_credits",
                        "rate_missing",
                    ]
                    .contains(&error.code)
                {
                    self.complete_deletion(sandbox).await?;
                    return Ok(false);
                }
                if error.status.is_client_error() && sandbox.status != SandboxStatus::Deleting {
                    self.creation_failed(sandbox.sandbox_id, create_id, &error)
                        .await?;
                    return Ok(false);
                }
                return Err(error);
            }
        };
        let operation = self
            .resource
            .operation(
                accepted.operation_id.as_uuid(),
                Authorization::Continuation(create_id),
            )
            .await?;
        // Resource now owns the encrypted values; drop Sandbox's copy with the binding.
        let mut tx = self.store.pool.begin().await?;
        sqlx::query(
            "UPDATE sandbox.sessions SET resource_id=$2 WHERE id=$1 AND resource_id IS NULL",
        )
        .bind(sandbox.sandbox_id)
        .bind(operation.resource_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(sandbox.sandbox_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        sandbox.resource_id = Some(operation.resource_id);
        Ok(true)
    }
    /// The intent's create with sealed `secretEnv` values substituted for their HMACs.
    /// Missing or mismatched sealed values fail closed (never create without secrets).
    async fn continuation_body(&self, sandbox: Uuid, create: &Value) -> Result<Value, Error> {
        if create
            .pointer("/spec/secretEnv")
            .and_then(Value::as_object)
            .is_none_or(serde_json::Map::is_empty)
        {
            return Ok(create.clone());
        }
        let row = sqlx::query("SELECT key_id,payload FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(sandbox)
            .fetch_optional(&self.store.pool)
            .await?
            .ok_or_else(|| {
                Error::new(
                    http::StatusCode::CONFLICT,
                    "resource_creation_failed",
                    "Sealed secretEnv is no longer available",
                )
            })?;
        let clear = self.store.secrets.open(
            sandbox,
            &auth::EncryptedValue {
                key_id: row.try_get("key_id")?,
                payload: row.try_get("payload")?,
            },
        )?;
        crate::secrets::restore(create, &clear, &self.store.secrets)
    }
    async fn cancel_all(&self, resource: Uuid, operation: Uuid, reason: &str) -> Result<(), Error> {
        let mut cursor = None;
        loop {
            let page = self
                .resource
                .executions(
                    resource,
                    &ListQuery {
                        cursor,
                        limit: Some(200),
                    },
                    Authorization::Continuation(operation),
                )
                .await?;
            for execution in page.items {
                if matches!(
                    execution.state,
                    ExecutionState::Queued | ExecutionState::Running
                ) {
                    let cancel = CancelExecution {
                        cancel_reason: Some(if reason == "max_lifetime" {
                            CancelReason::MaxLifetime
                        } else {
                            CancelReason::SessionDeleted
                        }),
                    };
                    self.authorize(
                        operation,
                        "POST",
                        "/api/v1/resources/{id}/executions/{executionId}/cancel",
                        json!({"id":resource,"executionId":execution.execution_id}),
                        serde_json::to_value(&cancel)?,
                    )
                    .await?;
                    self.resource
                        .cancel_execution(
                            resource,
                            execution.execution_id,
                            &cancel,
                            &format!("{operation}-{}", execution.execution_id),
                            Authorization::Continuation(operation),
                        )
                        .await?;
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(());
            }
        }
    }
    async fn creation_failed(&self, id: Uuid, operation: Uuid, error: &Error) -> Result<(), Error> {
        let result = json!({"diagnosticCode":"resource_creation_failed","detail":error.detail});
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE sandbox.sessions SET status='failed',failure=$2 WHERE id=$1 AND status='creating'").bind(id).bind(&result).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sandbox.execution_bindings SET status='failed',result=COALESCE(result,'{}')||jsonb_build_object('executionId',execution_id,'state','failed','diagnosticCode','resource_creation_failed','outputAvailable',false) WHERE sandbox_id=$1 AND status='queued'").bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.operations SET status='failed',result=$2,sync_pending=true WHERE operation_id=$1 OR operation_id IN (SELECT operation_id FROM sandbox.execution_bindings WHERE sandbox_id=$3 AND status='failed')").bind(operation).bind(result).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn running(&self, resource: Uuid, operation: Uuid) -> Result<bool, Error> {
        let mut cursor = None;
        loop {
            let page = self
                .resource
                .executions(
                    resource,
                    &ListQuery {
                        cursor,
                        limit: Some(200),
                    },
                    Authorization::Continuation(operation),
                )
                .await?;
            if page
                .items
                .iter()
                .any(|e| matches!(e.state, ExecutionState::Running))
            {
                return Ok(true);
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(false);
            }
        }
    }
    async fn dispatch(
        &self,
        sandbox: &contracts::sandbox::Sandbox,
        resource: Uuid,
    ) -> Result<(), Error> {
        let rows=sqlx::query("SELECT * FROM sandbox.execution_bindings WHERE sandbox_id=$1 AND status IN ('queued','dispatching') ORDER BY created_at,execution_id").bind(sandbox.sandbox_id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: Uuid = row.try_get("execution_id")?;
            let operation: Uuid = row.try_get("operation_id")?;
            let body: Value = row.try_get("request")?;
            let claimed=sqlx::query("UPDATE sandbox.execution_bindings SET status='dispatching' WHERE execution_id=$1 AND status IN ('queued','dispatching') AND EXISTS(SELECT 1 FROM sandbox.sessions WHERE id=sandbox_id AND status='ready')").bind(id).execute(&self.store.pool).await?.rows_affected();
            if claimed == 0 {
                continue;
            }
            self.authorize(
                operation,
                "POST",
                "/api/v1/resources/{id}/executions",
                json!({"id":resource}),
                body.clone(),
            )
            .await?;
            let execution = self
                .resource
                .execute(
                    resource,
                    &serde_json::from_value::<CreateExecution>(body)?,
                    &operation.to_string(),
                    0,
                    Authorization::Continuation(operation),
                )
                .await?;
            if execution.state != ExecutionState::Queued {
                self.store.activity(sandbox.sandbox_id).await?;
            }
            sqlx::query("UPDATE sandbox.execution_bindings SET status='dispatched',result=$2 WHERE execution_id=$1 AND status='dispatching'").bind(id).bind(serde_json::to_value(execution)?).execute(&self.store.pool).await?;
        }
        Ok(())
    }
    async fn observe_executions(
        &self,
        sandbox: &contracts::sandbox::Sandbox,
        resource: Uuid,
        read_operation: Uuid,
    ) -> Result<(), Error> {
        let rows=sqlx::query("SELECT execution_id,operation_id,result FROM sandbox.execution_bindings WHERE sandbox_id=$1 AND status='dispatched'").bind(sandbox.sandbox_id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: Uuid = row.try_get("execution_id")?;
            let operation: Uuid = row.try_get("operation_id")?;
            let execution = self
                .resource
                .execution(resource, id, Authorization::Continuation(read_operation))
                .await?;
            let previous: Value = row.try_get("result")?;
            let value = serde_json::to_value(&execution)?;
            if previous["state"] != value["state"] {
                self.store.activity(sandbox.sandbox_id).await?;
                sqlx::query(
                    "UPDATE sandbox.execution_bindings SET result=$2 WHERE execution_id=$1",
                )
                .bind(id)
                .bind(&value)
                .execute(&self.store.pool)
                .await?;
            }
            if !matches!(
                execution.state,
                ExecutionState::Queued | ExecutionState::Running
            ) {
                self.finish(
                    operation,
                    if execution.state == ExecutionState::Succeeded {
                        "succeeded"
                    } else {
                        "failed"
                    },
                    &value,
                )
                .await?;
            }
        }
        Ok(())
    }
    async fn cancellations(&self, sandbox: Uuid, resource: Uuid) -> Result<(), Error> {
        let rows=sqlx::query("SELECT operation_id,intent FROM sandbox.operations WHERE object_id=$1 AND action='cancelSandboxExecution' AND status='accepted' ORDER BY created_at").bind(sandbox).fetch_all(&self.store.pool).await?;
        for row in rows {
            let op: Uuid = row.try_get("operation_id")?;
            let intent: Value = row.try_get("intent")?;
            let execution: Uuid = serde_json::from_value(intent["executionId"].clone())?;
            let cancel: CancelExecution = serde_json::from_value(intent["request"].clone())?;
            self.authorize(
                op,
                "POST",
                "/api/v1/resources/{id}/executions/{executionId}/cancel",
                json!({"id":resource,"executionId":execution}),
                serde_json::to_value(&cancel)?,
            )
            .await?;
            let result = self
                .resource
                .cancel_execution(
                    resource,
                    execution,
                    &cancel,
                    &op.to_string(),
                    Authorization::Continuation(op),
                )
                .await?;
            if !matches!(
                result.state,
                ExecutionState::Queued | ExecutionState::Running
            ) {
                self.finish(op, "succeeded", &serde_json::to_value(&result)?)
                    .await?;
            }
        }
        Ok(())
    }
    async fn delete(
        &self,
        sandbox: &contracts::sandbox::Sandbox,
        resource: Uuid,
        reason: &str,
    ) -> Result<(), Error> {
        let op = sandbox.operation_id;
        sqlx::query("UPDATE sandbox.execution_bindings SET status='cancelled',result=COALESCE(result,'{}')||jsonb_build_object('executionId',execution_id,'state','cancelled','cancelReason',$2::text,'outputAvailable',false) WHERE sandbox_id=$1 AND status='queued'").bind(sandbox.sandbox_id).bind(reason).execute(&self.store.pool).await?;
        self.cancel_all(resource, op, reason).await?;
        self.authorize(
            op,
            "DELETE",
            "/api/v1/resources/{id}",
            json!({"id":resource}),
            Value::Null,
        )
        .await?;
        let accepted = self
            .resource
            .delete(resource, &op.to_string(), Authorization::Continuation(op))
            .await?;
        let result = self
            .resource
            .operation(
                accepted.operation_id.as_uuid(),
                Authorization::Continuation(op),
            )
            .await?;
        if result.status == contracts::platform::OperationStatus::Failed {
            self.finish(op, "failed", &serde_json::to_value(result)?)
                .await?;
            return Ok(());
        }
        if result.status != contracts::platform::OperationStatus::Succeeded {
            return Ok(());
        }
        let resource = self
            .resource
            .get(resource, Authorization::Continuation(op))
            .await?;
        if resource.status != ResourceStatus::Deleted {
            return Ok(());
        }
        let rows=sqlx::query("SELECT execution_id FROM sandbox.execution_bindings WHERE sandbox_id=$1 AND status IN ('dispatching','dispatched')").bind(sandbox.sandbox_id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let execution: Uuid = row.try_get("execution_id")?;
            let observed = self
                .resource
                .execution(
                    resource.resource_id,
                    execution,
                    Authorization::Continuation(op),
                )
                .await;
            let value = match observed {
                Ok(execution) => serde_json::to_value(execution)?,
                Err(resource_client::Error::Problem { status: 404, .. }) => {
                    json!({"executionId":execution,"state":"cancelled","cancelReason":reason,"outputAvailable":false})
                }
                Err(error) => return Err(error.into()),
            };
            sqlx::query("UPDATE sandbox.execution_bindings SET result=COALESCE(result,'{}')||$2::jsonb WHERE execution_id=$1").bind(execution).bind(&value).execute(&self.store.pool).await?;
        }
        self.complete_deletion(sandbox).await?;
        Ok(())
    }
    async fn complete_deletion(&self, sandbox: &contracts::sandbox::Sandbox) -> Result<(), Error> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE sandbox.sessions SET status='deleted',deleted_at=date_trunc('milliseconds',clock_timestamp()) WHERE id=$1 AND status='deleting'").bind(sandbox.sandbox_id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(sandbox.sandbox_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sandbox.execution_bindings SET result=COALESCE(result,'{}')||'{\"outputAvailable\":false}'::jsonb WHERE sandbox_id=$1").bind(sandbox.sandbox_id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.operations SET status=CASE WHEN action='executeSandbox' THEN 'cancelled' ELSE 'succeeded' END,result=e.result,sync_pending=true FROM sandbox.execution_bindings e WHERE sandbox.operations.operation_id=e.operation_id AND e.sandbox_id=$1 AND sandbox.operations.status IN ('accepted','running')").bind(sandbox.sandbox_id).execute(&mut *tx).await?;
        sqlx::query("UPDATE sandbox.mutation_receipts SET object_deleted_at=clock_timestamp() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(sandbox.sandbox_id).execute(&mut *tx).await?;
        tx.commit().await?;
        self.finish(
            sandbox.operation_id,
            "succeeded",
            &json!({"sandboxId":sandbox.sandbox_id,"status":"deleted"}),
        )
        .await?;
        Ok(())
    }
    async fn authorize(
        &self,
        id: Uuid,
        method: &str,
        route: &str,
        path: Value,
        body: Value,
    ) -> Result<(), Error> {
        let entry =
            json!({"method":method,"routeTemplate":route,"pathParameters":path,"body":body});
        sqlx::query("UPDATE sandbox.operations SET intent=jsonb_set(intent,'{resourceRequests}',COALESCE(intent->'resourceRequests','[]')||jsonb_build_array($2::jsonb)) WHERE operation_id=$1 AND NOT COALESCE(intent->'resourceRequests','[]') @> jsonb_build_array($2::jsonb)").bind(id).bind(entry).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn finish(&self, id: Uuid, status: &str, result: &Value) -> Result<(), Error> {
        sqlx::query("UPDATE sandbox.operations SET status=$2,result=$3,sync_pending=true,updated_at=clock_timestamp() WHERE operation_id=$1 AND (status<>$2 OR result IS DISTINCT FROM $3)").bind(id).bind(status).bind(result).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn project_operations(&self) -> Result<(), Error> {
        let rows=sqlx::query("SELECT operation_id FROM sandbox.operations WHERE sync_pending ORDER BY created_at LIMIT 20").fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: Uuid = row.try_get("operation_id")?;
            let operation = self.store.operation(id).await?;
            let event = json!({"sourceService":"sandbox","sourceOperationId":id,"projectId":operation["projectId"],"actor":operation["actor"],"actorIssuer":operation["actorIssuer"],"clientId":operation["clientId"],"objectId":operation["objectId"],"action":operation["action"],"status":operation["status"],"createdAt":operation["createdAt"]});
            let headers = self.supervisor.worker_headers(id).await?;
            self.supervisor
                .json(
                    http::Method::POST,
                    "/internal/v1/user-operations",
                    headers,
                    Some(&event),
                )
                .await?;
            sqlx::query("UPDATE sandbox.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2").bind(id).bind(operation["status"].as_str().unwrap_or("")).execute(&self.store.pool).await?;
        }
        Ok(())
    }
}
