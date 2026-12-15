use crate::{
    Error,
    store::{Store, insert_operation, session},
    upstream::Actor,
};
use contracts::{
    platform::{ListQuery, OperationStatus},
    resource::{
        CancelExecution, CreateExecution, CreateResource, ExecutionState, OwnerService, Resource,
        ResourceKind, ResourceStatus,
    },
    sandbox::{Sandbox, SandboxStatus},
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
        let (projection, work) = tokio::join!(self.project_operations(), self.drain());
        if let Err(error) = projection {
            tracing::warn!(
                event = "sandbox.operation_projection.pending",
                diagnostic_code = error.code
            );
        }
        work
    }
    async fn drain(&self) -> Result<(), Error> {
        let mut first_error = None;
        // Claim only as many sessions as can actually start immediately. Keep
        // a fixed cutoff so a slow burst cannot reclaim the same row twice.
        let cutoff: time::OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&self.store.pool)
            .await?;
        for _ in 0..4 {
            let claim = Uuid::now_v7();
            let rows = sqlx::query(
                "UPDATE sandbox.sessions SET claim_id=$1,claim_until=clock_timestamp()+interval '30 seconds' \
                 WHERE id IN (SELECT s.id FROM sandbox.sessions s \
                   WHERE s.status IN ('creating','ready','deleting') AND (s.claim_until IS NULL OR s.claim_until<$2) \
                   AND (s.status<>'deleting' OR EXISTS (SELECT 1 FROM sandbox.operations o \
                     WHERE o.operation_id=s.operation_id AND o.status IN ('accepted','running'))) \
                   AND (s.status<>'ready' OR s.max_expires_at<=$2 OR s.idle_expires_at<=$2 \
                     OR EXISTS (SELECT 1 FROM sandbox.execution_bindings e JOIN sandbox.operations o \
                       ON o.operation_id=e.operation_id WHERE e.sandbox_id=s.id AND o.status IN ('accepted','running')) \
                     OR EXISTS (SELECT 1 FROM sandbox.operations o WHERE o.object_id=s.id \
                       AND o.action='cancelSandboxExecution' AND o.status='accepted')) \
                   ORDER BY COALESCE(s.claim_until,s.created_at),s.id LIMIT 8 FOR UPDATE OF s SKIP LOCKED) \
                 RETURNING *",
            )
            .bind(claim)
            .bind(cutoff)
            .fetch_all(&self.store.pool)
            .await?;
            let full = rows.len() == 8;
            for result in futures_util::future::join_all(
                rows.iter().map(|row| self.process_claim(row, claim)),
            )
            .await
            {
                if let Err(error) = result {
                    first_error.get_or_insert(error);
                }
            }
            if !full {
                break;
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    async fn process_claim(&self, row: &sqlx::postgres::PgRow, claim: Uuid) -> Result<(), Error> {
        let id: Uuid = row.try_get("id")?;
        let work = self.reconcile(row);
        tokio::pin!(work);
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                () = tokio::time::sleep(std::time::Duration::from_secs(10)) => {
                    let renewed = sqlx::query("UPDATE sandbox.sessions SET claim_until=clock_timestamp()+interval '30 seconds' WHERE id=$1 AND claim_id=$2")
                        .bind(id).bind(claim).execute(&self.store.pool).await?;
                    if renewed.rows_affected() == 0 {
                        return Ok(());
                    }
                }
            }
        };
        sqlx::query("UPDATE sandbox.sessions SET claim_until=clock_timestamp()+interval '1 second',claim_id=NULL WHERE id=$1 AND claim_id=$2").bind(id).bind(claim).execute(&self.store.pool).await?;
        result
    }
    async fn reconcile(&self, row: &sqlx::postgres::PgRow) -> Result<(), Error> {
        let mut sandbox = session(row)?;
        if sandbox.resource_id.is_none() {
            let create = sqlx::query("SELECT operation_id,intent FROM sandbox.operations WHERE object_id=$1 AND action='createSandbox' ORDER BY created_at LIMIT 1")
                .bind(sandbox.sandbox_id).fetch_one(&self.store.pool).await?;
            if !self.ensure_resource(
                &mut sandbox,
                create.try_get("operation_id")?,
                &create.try_get("intent")?,
                row.try_get("claim_id")?,
            ).await? {
                return Ok(());
            }
        }
        let resource_id = sandbox.resource_id.ok_or_else(Error::not_found)?;
        // A failed creation is not a valid continuation. The delete operation
        // carries its own verified project, actor, billing and ownership facts.
        if sandbox.status == SandboxStatus::Deleting {
            return self.delete(&sandbox, resource_id, row).await;
        }
        let create_id = sandbox.operation_id;
        if sandbox.status == SandboxStatus::Creating {
            let resource = self.bound_resource(&sandbox, resource_id).await?;
            match resource.status {
                ResourceStatus::Ready => {
                    let mut tx = self.store.pool.begin().await?;
                    let changed = sqlx::query("UPDATE sandbox.sessions SET status='ready' WHERE id=$1 AND status='creating' AND operation_id=$2")
                        .bind(sandbox.sandbox_id).bind(create_id).execute(&mut *tx).await?;
                    if changed.rows_affected() == 0 {
                        return Ok(());
                    }
                    sqlx::query("UPDATE sandbox.operations SET status='succeeded',result=$2,sync_pending=true,updated_at=clock_timestamp() WHERE operation_id=$1")
                        .bind(create_id).bind(serde_json::to_value(resource)?).execute(&mut *tx).await?;
                    tx.commit().await?;
                    sandbox.status = SandboxStatus::Ready;
                }
                ResourceStatus::Failed | ResourceStatus::Deleted => {
                    // Resource may have already reclaimed a failed native create.
                    let code = resource.diagnostic_code.as_deref().unwrap_or("resource_creation_failed");
                    let detail = if code == "quota_exceeded" {
                        "Project resource quota exhausted; free capacity or raise the project limit"
                    } else {
                        code
                    };
                    self.creation_failed(
                        sandbox.sandbox_id,
                        create_id,
                        &Error::new(http::StatusCode::CONFLICT, code, detail),
                    )
                    .await?;
                    return Ok(());
                }
                _ => {}
            }
        }
        let now = time::OffsetDateTime::now_utc();
        if now >= sandbox.max_expires_at.get() || now >= sandbox.idle_expires_at.get() {
            let hard = now >= sandbox.max_expires_at.get();
            if hard || !self.running(resource_id, create_id).await? {
                let mut tx = self.store.pool.begin().await?;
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
                    let actor: Actor = serde_json::from_value(current.try_get("actor")?)?;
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
        let current = sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1")
            .bind(sandbox.sandbox_id)
            .fetch_one(&self.store.pool)
            .await?;
        let sandbox = session(&current)?;
        if sandbox.status == SandboxStatus::Deleting {
            self.delete(&sandbox, resource_id, &current).await?;
        } else if sandbox.status == SandboxStatus::Ready {
            self.dispatch(&sandbox, resource_id).await?;
            self.cancellations(sandbox.sandbox_id, resource_id).await?;
            self.observe_executions(&sandbox, resource_id, create_id)
                .await?;
        }
        Ok(())
    }
    async fn bound_resource(&self, sandbox: &Sandbox, id: Uuid) -> Result<Resource, Error> {
        let resource = self.resource.get(id, Authorization::Continuation(sandbox.operation_id)).await?;
        if resource.resource_id != id
            || resource.project_id != sandbox.project_id
            || resource.cluster_id != sandbox.cluster_id
            || resource.owner.project_id != sandbox.project_id
            || resource.owner.owner_service != OwnerService::Sandbox
            || resource.owner.owner_id != sandbox.sandbox_id
            || resource.kind != ResourceKind::Container
        {
            return Err(Error::forbidden());
        }
        Ok(resource)
    }
    async fn ensure_resource(
        &self,
        sandbox: &mut Sandbox,
        create_id: Uuid,
        intent: &Value,
        claim: Uuid,
    ) -> Result<bool, Error> {
        if sandbox.status == SandboxStatus::Deleting
            && self
                .store
                .complete_unprovisioned_deletion(sandbox.sandbox_id)
                .await?
        {
            return Ok(false);
        }
        let body = self.continuation_body(sandbox.sandbox_id, &intent["create"]).await?;
        let body: CreateResource = serde_json::from_value(body)?;
        if intent["dispatchStarted"] == false {
            // Serialize with DELETE, committing the ambiguity marker *before*
            // sending. After a crash we replay this same create idempotency key.
            let marked = sqlx::query(
                "UPDATE sandbox.operations o SET intent=jsonb_set(intent,'{dispatchStarted}','true'::jsonb) \
                 WHERE o.operation_id=$1 AND EXISTS (SELECT 1 FROM sandbox.sessions s \
                   WHERE s.id=o.object_id AND s.claim_id=$2 AND s.status='creating' FOR UPDATE)",
            )
            .bind(create_id)
            .bind(claim)
            .execute(&self.store.pool)
            .await?;
            if marked.rows_affected() == 0 {
                return Ok(false);
            }
        }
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
                // Authentication/transport failures do not prove a previous
                // attempt was rejected: never discard a potentially live binding.
                if error.status.is_client_error()
                    && !matches!(error.status.as_u16(), 401 | 403 | 408 | 429)
                    && error.code != "idempotency_conflict"
                {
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
        if operation.project_id != sandbox.project_id || operation.action != "create" {
            return Err(Error::forbidden());
        }
        let mut tx = self.store.pool.begin().await?;
        let bound = sqlx::query(
            "UPDATE sandbox.sessions SET resource_id=$2 WHERE id=$1 AND resource_id IS NULL \
             AND claim_id=$3 AND status IN ('creating','deleting')",
        )
        .bind(sandbox.sandbox_id)
        .bind(operation.resource_id)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
        if bound.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM sandbox.secret_env WHERE sandbox_id=$1")
            .bind(sandbox.sandbox_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        sandbox.resource_id = Some(operation.resource_id);
        Ok(true)
    }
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
    async fn creation_failed(&self, id: Uuid, operation: Uuid, error: &Error) -> Result<(), Error> {
        let result = json!({"diagnosticCode":error.code,"detail":error.detail});
        let mut tx = self.store.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE sandbox.sessions SET status=CASE WHEN status='deleting' THEN status ELSE 'failed' END,failure=$2 \
             WHERE id=$1 AND status IN ('creating','deleting')",
        )
        .bind(id)
        .bind(&result)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            return Ok(());
        }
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
        let rows=sqlx::query("SELECT e.execution_id,e.operation_id,e.result FROM sandbox.execution_bindings e JOIN sandbox.operations o ON o.operation_id=e.operation_id WHERE e.sandbox_id=$1 AND e.status='dispatched' AND o.status IN ('accepted','running')").bind(sandbox.sandbox_id).fetch_all(&self.store.pool).await?;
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
        sandbox: &Sandbox,
        resource: Uuid,
        row: &sqlx::postgres::PgRow,
    ) -> Result<(), Error> {
        let op = sandbox.operation_id;
        let reason: String = row.try_get("cancel_reason")?;
        let remote: Option<Uuid> = sqlx::query_scalar(
            "SELECT (intent->>'resourceOperationId')::uuid FROM sandbox.operations WHERE operation_id=$1",
        )
        .bind(op)
        .fetch_one(&self.store.pool)
        .await?;
        let remote = if let Some(id) = remote {
            id
        } else {
            self.bound_resource(sandbox, resource).await?;
            sqlx::query("UPDATE sandbox.execution_bindings SET status='cancelled',result=COALESCE(result,'{}')||jsonb_build_object('executionId',execution_id,'state','cancelled','cancelReason',$2::text,'outputAvailable',false) WHERE sandbox_id=$1 AND status='queued'").bind(sandbox.sandbox_id).bind(&reason).execute(&self.store.pool).await?;
            // Resource deletion cancels all its executions, including a dispatch
            // that raced this request. Do not block cleanup on paginating output.
            self.authorize(
                op,
                "DELETE",
                "/api/v1/resources/{id}",
                json!({"id":resource}),
                Value::Null,
            )
            .await?;
            let accepted = self.resource
                .delete(resource, &op.to_string(), Authorization::Continuation(op))
                .await?;
            let id = accepted.operation_id.as_uuid();
            sqlx::query("UPDATE sandbox.operations SET intent=jsonb_set(intent,'{resourceOperationId}',to_jsonb($2::uuid)) WHERE operation_id=$1")
                .bind(op).bind(id).execute(&self.store.pool).await?;
            id
        };
        let result = self.resource.operation(remote, Authorization::Continuation(op)).await?;
        if result.resource_id != resource || result.project_id != sandbox.project_id || result.action != "delete" {
            return Err(Error::forbidden());
        }
        if matches!(result.status, OperationStatus::Failed | OperationStatus::Cancelled) {
            self.finish(op, "failed", &serde_json::to_value(result)?).await?;
            return Ok(());
        }
        if result.status != OperationStatus::Succeeded
            || self.bound_resource(sandbox, resource).await?.status != ResourceStatus::Deleted
        {
            return Ok(());
        }
        let rows=sqlx::query("SELECT e.execution_id FROM sandbox.execution_bindings e JOIN sandbox.operations o ON o.operation_id=e.operation_id WHERE e.sandbox_id=$1 AND e.status IN ('dispatching','dispatched') AND o.status IN ('accepted','running')").bind(sandbox.sandbox_id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let execution: Uuid = row.try_get("execution_id")?;
            let observed = self
                .resource
                .execution(
                    resource,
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
        self.store
            .complete_deletion(sandbox.sandbox_id, sandbox.operation_id, Some(resource))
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
        let rows = sqlx::query(
            "SELECT operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,created_at \
             FROM sandbox.operations WHERE sync_pending ORDER BY created_at LIMIT 20",
        )
        .fetch_all(&self.store.pool)
        .await?;
        let mut first_error = None;
        for row in rows {
            let id: Uuid = row.try_get("operation_id")?;
            let status: String = row.try_get("status")?;
            match self.project_operation(&row, id, &status).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        event = "sandbox.operation_projection.failed",
                        operation_id = %id,
                        status = %status,
                        diagnostic_code = %error.code,
                        http_status = error.status.as_u16(),
                        sync_pending = true,
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    async fn project_operation(
        &self,
        row: &sqlx::postgres::PgRow,
        id: Uuid,
        status: &str,
    ) -> Result<(), Error> {
        let event = json!({
            "sourceService": "sandbox",
            "sourceOperationId": id,
            "projectId": row.try_get::<Option<Uuid>, _>("project_id")?,
            "actor": row.try_get::<String, _>("actor")?,
            "actorIssuer": row.try_get::<String, _>("actor_issuer")?,
            "clientId": row.try_get::<String, _>("client_id")?,
            "objectId": row.try_get::<Uuid, _>("object_id")?,
            "action": row.try_get::<String, _>("action")?,
            "status": status,
            "createdAt": crate::store::timestamp(row.try_get("created_at")?)?,
        });
        let headers = self.supervisor.worker_headers(id).await?;
        self.supervisor
            .json(
                http::Method::POST,
                "/internal/v1/user-operations",
                headers,
                Some(&event),
            )
            .await?;
        sqlx::query(
            "UPDATE sandbox.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2",
        )
        .bind(id)
        .bind(status)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }
}
