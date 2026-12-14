use crate::{Error, identity::Actor, timestamp};
use contracts::{
    UtcTimestamp,
    platform::PagePosition,
    resource::{
        CreateExecution, CreateResource, Execution, ListQuery, Page, Resource, ResourceKind,
        ResourceListQuery, ResourceOperation, ResourceOwner, Terminal,
    },
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;
#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
}
pub struct Accepted {
    pub response: MutationResponse,
    pub operation_id: Uuid,
}
impl Store {
    /// One operation per resource, FIFO within it. Rotate by last attempt,
    /// not creation time: a batch of Pending Pods must not starve later deletes.
    pub async fn claim_operations(
        &self,
        cluster: Uuid,
        project: Option<Uuid>,
        holder: &str,
    ) -> Result<Vec<PgRow>, Error> {
        Ok(sqlx::query(
            "UPDATE resource.operations o SET claim_owner=$2,claim_until=now()+interval '30 seconds', \
               status='running',updated_at=clock_timestamp() FROM (\
               SELECT p.operation_id,l.owner_service='sandbox' AND l.kind='container' \
                 AND p.action IN ('create','delete') AS session_work \
               FROM resource.operations p JOIN resource.resource_locations l ON l.resource_id=p.object_id \
               WHERE l.cluster_id=$1 AND ($3::uuid IS NULL OR l.project_id=$3) \
                 AND p.status IN ('accepted','running') AND p.action<>'piCredentials' \
                 AND NOT EXISTS (SELECT FROM resource.start_queue q WHERE q.operation_id=p.operation_id AND q.admitted_at IS NULL) \
                 AND NOT EXISTS (SELECT 1 FROM resource.operations earlier \
                   WHERE earlier.object_id=p.object_id AND earlier.status IN ('accepted','running') \
                   AND earlier.action<>'piCredentials' \
                   AND (earlier.created_at,earlier.operation_id)<(p.created_at,p.operation_id)) \
                 AND (p.claim_until IS NULL OR p.claim_until<now() OR p.claim_owner=$2) \
               ORDER BY p.updated_at,p.created_at,p.operation_id LIMIT 32 FOR UPDATE OF p SKIP LOCKED\
             ) picked WHERE o.operation_id=picked.operation_id \
             RETURNING o.operation_id,o.object_id,o.action,o.request,o.created_at,picked.session_work",
        )
        .bind(cluster)
        .bind(holder)
        .bind(project)
        .fetch_all(&self.pool)
        .await?)
    }
    pub async fn replay(
        &self,
        actor: &Actor,
        key: &str,
        method: &'static str,
        route: &'static str,
        params: &Value,
        body: &Value,
        action: &str,
    ) -> Result<Option<Accepted>, Error> {
        let scope = persistence::Sha256Digest::of_canonical(&actor.scope)
            .map_err(|_| Error::invalid("Invalid actor scope"))?
            .to_string();
        let row=sqlx::query("SELECT request_sha256,response,operation_id FROM resource.mutation_receipts WHERE scope=$1 AND operation=$2 AND idempotency_key=$3").bind(scope).bind(action).bind(key).fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: params,
            body,
            byte_sha256: None,
        }
        .digest()?
        .to_string();
        if row.try_get::<String, _>("request_sha256")? != digest {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "idempotency_conflict",
                "Key was already used for another request",
            ));
        }
        Ok(Some(Accepted {
            response: serde_json::from_value(row.try_get("response")?)?,
            operation_id: row.try_get("operation_id")?,
        }))
    }
    pub async fn retry(
        &self,
        actor: &Actor,
        key: &str,
        id: Uuid,
        access_block: Option<&str>,
    ) -> Result<MutationResponse, Error> {
        let params = json!({"id":id});
        let body = Value::Null;
        let digest = MutationRequest {
            method: "POST",
            route_template: "/api/v1/resources/operations/{id}/retry",
            path_parameters: &params,
            body: &body,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Resource,
            &actor.scope,
            "retry",
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(response) => {
                tx.commit().await?;
                return Ok(response);
            }
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Retry key was used for another operation",
                ));
            }
            MutationDecision::Reserved => {}
        }
        let row = sqlx::query(
            "SELECT object_id,status,CASE WHEN action='start' AND request->>'resumeCreate'='true'
             THEN 'create' ELSE action END AS action FROM resource.operations WHERE operation_id=$1 FOR UPDATE",
        ).bind(id).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
        if row.try_get::<String, _>("status")? != "failed" {
            return Err(Error::conflict(
                "Only failed operations may be explicitly retried",
            ));
        }
        let action: String = row.try_get("action")?;
        if !["create", "delete", "start", "stop", "update", "manifest", "pi"].contains(&action.as_str()) {
            return Err(Error::conflict(
                "This operation requires a new explicit action instead of retry",
            ));
        }
        let resource: Uuid = row.try_get("object_id")?;
        crate::tasks::export::lock(&mut tx, resource, &action, None).await?;
        sqlx::query("UPDATE resource.operations SET status='accepted',diagnostic_code=NULL,detail=NULL,claim_until=NULL,sync_pending=true WHERE operation_id=$1").bind(id).execute(&mut *tx).await?;
        persistence::wake::notify_tx(&mut tx, "lw_resource").await;
        if action == "create" {
            let retry = sqlx::query(
                "UPDATE resource.resource_locations SET lifecycle='creating',diagnostic_code=NULL \
                 WHERE resource_id=$1 AND lifecycle='failed' AND NOT EXISTS (\
                   SELECT 1 FROM resource.operations WHERE object_id=$1 AND action='delete' \
                   AND status IN ('accepted','running')) RETURNING project_id,kind,owner_service,spec",
            )
            .bind(resource)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| Error::conflict("Creation was superseded by deletion"))?;
            lock_shared_mounts(
                &mut tx,
                from_text(retry.try_get("kind")?)?,
                &retry.try_get("spec")?,
            ).await?;
            // Pre-upgrade failed creates could have lost their address. Never
            // restart one onto a machine network without a real reservation.
            if let Some(block) = access_block
                && crate::pi::private_volume(&retry.try_get::<Value, _>("spec")?).is_none()
                && crate::networks::access_machine(
                    from_text(retry.try_get("kind")?)?,
                    from_text(retry.try_get("owner_service")?)?,
                )
            {
                crate::attached_network::allocate_access(
                    &mut tx,
                    resource,
                    retry.try_get("project_id")?,
                    block,
                )
                .await?;
            }
        }
        crate::classroom::enqueue(&mut tx, resource, id, &action).await?;
        let response = MutationResponse {
            status: 202,
            body: json!({"operationId":id,"status":"accepted","statusUrl":format!("/api/v1/resources/operations/{id}")}),
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Resource,
            &actor.scope,
            "retry",
            key,
            resource,
            id,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
    pub async fn resource(&self, id: Uuid) -> Result<Resource, Error> {
        let row=sqlx::query("SELECT l.*,p.native_config,p.conditions,p.status AS observed_status,p.last_observed_at,p.observation FROM resource.resource_locations l LEFT JOIN resource.resource_projection p USING(resource_id) WHERE resource_id=$1").bind(id).fetch_optional(&self.pool).await?.ok_or_else(Error::not_found)?;
        resource_row(&row)
    }
    pub fn owner_visible(&self, actor: &Actor, resource: &Resource) -> Result<(), Error> {
        if let Some(facts) = &actor.continuation {
            let owner = facts
                .get("objectId")
                .or_else(|| facts.get("workspaceId"))
                .or_else(|| facts.get("sandboxId"))
                .and_then(Value::as_str);
            let shared = resource.kind == ResourceKind::Volume
                && resource.spec["shared"] == true
                && resource.spec["private"] == false;
            if (!shared && owner != Some(&resource.owner.owner_id.to_string()))
                || facts["projectId"].as_str() != Some(&resource.project_id.to_string())
            {
                return Err(Error::not_found());
            }
        }
        Ok(())
    }
    pub async fn list(
        &self,
        projects: &[Uuid],
        q: &ResourceListQuery,
        owner_service: Option<contracts::resource::OwnerService>,
    ) -> Result<Page<Resource>, Error> {
        let limit = ListQuery {
            cursor: q.cursor.clone(),
            limit: q.limit,
        }
        .limit()
        .map_err(Error::invalid)?;
        let pos = q
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let kind = q
            .kind
            .map(serde_json::to_value)
            .transpose()?
            .and_then(|v| v.as_str().map(str::to_owned));
        let rows=sqlx::query("SELECT l.*,p.native_config,p.conditions,p.status AS observed_status,p.last_observed_at,p.observation FROM resource.resource_locations l LEFT JOIN resource.resource_projection p USING(resource_id) WHERE l.project_id=ANY($1) AND NOT (l.kind='task' AND l.owner_service='experiment') AND ($2::uuid IS NULL OR l.project_id=$2) AND ($3::uuid IS NULL OR l.cluster_id=$3) AND ($4::uuid IS NULL OR l.owner_id=$4) AND ($5::text IS NULL OR l.kind=$5) AND ($6::timestamptz IS NULL OR (l.created_at,l.resource_id)<($6,$7)) AND ($9::text IS NULL OR l.owner_service=$9) ORDER BY l.created_at DESC,l.resource_id DESC LIMIT $8")
            .bind(projects).bind(q.project_id).bind(q.cluster_id).bind(q.owner_id).bind(kind).bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.map(|p|p.id)).bind(i64::from(limit)+1).bind(owner_service.map(|service| service.as_str())).fetch_all(&self.pool).await?;
        page(rows, usize::from(limit), resource_row, |r| {
            (r.created_at, r.resource_id)
        })
    }
    pub async fn operation(&self, id: Uuid) -> Result<ResourceOperation, Error> {
        let r = sqlx::query("SELECT * FROM resource.operations WHERE operation_id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        Ok(ResourceOperation {
            operation_id: id,
            resource_id: r.try_get("object_id")?,
            project_id: r.try_get("project_id")?,
            action: r.try_get("action")?,
            status: from_text(r.try_get("status")?)?,
            result: r.try_get("result")?,
            diagnostic_code: r.try_get("diagnostic_code")?,
            detail: r.try_get("detail")?,
            created_at: timestamp(r.try_get("created_at")?)?,
        })
    }
    pub async fn accept(
        &self,
        actor: &Actor,
        key: &str,
        method: &'static str,
        route: &'static str,
        params: &Value,
        body: &Value,
        resource_id: Uuid,
        project_id: Uuid,
        action: &str,
        request: &Value,
        status: u16,
        response: Value,
    ) -> Result<Accepted, Error> {
        self.accept_with_secret(
            actor,
            key,
            method,
            route,
            params,
            body,
            resource_id,
            project_id,
            action,
            request,
            status,
            response,
            None,
            None,
        )
        .await
    }
    pub async fn accept_with_secret(
        &self,
        actor: &Actor,
        key: &str,
        method: &'static str,
        route: &'static str,
        params: &Value,
        body: &Value,
        resource_id: Uuid,
        project_id: Uuid,
        action: &str,
        request: &Value,
        status: u16,
        response: Value,
        secret: Option<&auth::EncryptedValue>,
        access_block: Option<&str>,
    ) -> Result<Accepted, Error> {
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: params,
            body,
            byte_sha256: request["byteSha256"]
                .as_str()
                .map(str::parse)
                .transpose()
                .map_err(|_| Error::invalid("Invalid upload hash"))?,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Resource,
            &actor.scope,
            action,
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key was already used for a different request",
                ));
            }
            MutationDecision::Replay(response) => {
                let id=sqlx::query("SELECT operation_id FROM resource.mutation_receipts WHERE scope=$1 AND operation=$2 AND idempotency_key=$3").bind(persistence::Sha256Digest::of_canonical(&actor.scope).map_err(|_|Error::invalid("Invalid actor scope"))?.to_string()).bind(action).bind(key).fetch_one(&mut *tx).await?.try_get("operation_id")?;
                tx.commit().await?;
                return Ok(Accepted {
                    response,
                    operation_id: id,
                });
            }
            MutationDecision::Reserved => {}
        }
        let operation_id = Uuid::now_v7();
        if matches!(action, "create" | "export") {
            let create: CreateResource = serde_json::from_value(request["create"].clone())?;
            if action == "export" {
                crate::tasks::export::lock(&mut tx, serde_json::from_value(params["id"].clone())?, action, Some(request)).await?;
            }
            lock_shared_mounts(&mut tx, create.kind, &create.spec).await?;
            sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,spec,plan,actor,max_expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
                .bind(resource_id).bind(project_id).bind(request["billingProjectId"].as_str().and_then(|v|v.parse::<Uuid>().ok()).ok_or_else(||Error::invalid("Billing identity absent"))?).bind(create.cluster_id).bind(enum_text(&create.owner.owner_service)?).bind(create.owner.owner_id).bind(enum_text(&create.kind)?).bind(create.spec).bind(request.get("plan")).bind(serde_json::to_value(actor)?).bind(request["maxExpiresAt"].as_str().map(crate::parse_time).transpose()?.map(UtcTimestamp::get)).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO resource.resource_projection(resource_id,status) VALUES($1,'creating')").bind(resource_id).execute(&mut *tx).await?;
            if let Some(block) = access_block
                && crate::networks::access_machine(create.kind, create.owner.owner_service)
                && crate::pi::private_volume(&request["create"]["spec"]).is_none()
            {
                crate::attached_network::allocate_access(
                    &mut tx,
                    resource_id,
                    project_id,
                    block,
                )
                .await?;
            }
            if let Some(policy) = request["egressPolicy"].as_str() {
                sqlx::query("UPDATE resource.resource_locations SET egress_policy=$2,egress_policy_revision=$3 WHERE resource_id=$1")
                    .bind(resource_id)
                    .bind(policy)
                    .bind(request["egressPolicyRevision"].as_i64().ok_or_else(|| Error::invalid("Egress policy revision absent"))?)
                    .execute(&mut *tx)
                    .await?;
            }
            if let Some(secret) = secret {
                sqlx::query(
                    "INSERT INTO resource.secret_env(resource_id,key_id,payload) VALUES($1,$2,$3)",
                )
                .bind(resource_id)
                .bind(&secret.key_id)
                .bind(&secret.payload)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            lock_acceptance_state(&mut tx, resource_id, action, request).await?;
            if matches!(action, "stop" | "delete") {
                crate::classroom::cancel_waiting(&mut tx, resource_id).await?;
            }
        }
        if action == "delete" {
            // The location row is locked. Coalesce caller retries, project purge and
            // failed-session cleanup without ever reopening a deleted resource.
            if let Some(existing) = sqlx::query_scalar::<_, Uuid>(
                "SELECT operation_id FROM resource.operations WHERE object_id=$1 \
                 AND action='delete' AND status IN ('accepted','running','succeeded') \
                 ORDER BY created_at DESC,operation_id DESC LIMIT 1",
            )
            .bind(resource_id)
            .fetch_optional(&mut *tx)
            .await?
            {
                let response = accepted_operation(existing, status);
                mutation::complete_mutation(
                    &mut tx, Domain::Resource, &actor.scope, action, key, resource_id, existing, &response,
                )
                .await?;
                tx.commit().await?;
                return Ok(Accepted { response, operation_id: existing });
            }
            sqlx::query("UPDATE resource.operations SET status='cancelled',claim_until=NULL,sync_pending=true WHERE object_id=$1 AND action='create' AND status IN ('accepted','running')").bind(resource_id).execute(&mut *tx).await?;
            sqlx::query("UPDATE resource.operations SET status='cancelled',claim_until=NULL,sync_pending=true,detail=COALESCE(detail,'Superseded by resource deletion') WHERE object_id=$1 AND action = ANY($2) AND status IN ('accepted','running')").bind(resource_id).bind(&crate::worker::DATA_ACTIONS[..]).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE resource.resource_locations SET lifecycle='deleting' WHERE resource_id=$1",
            )
            .bind(resource_id)
            .execute(&mut *tx)
            .await?;
        }
        accept_runtime_action(
            &mut tx,
            actor,
            resource_id,
            project_id,
            action,
            request,
            &response,
        )
        .await?;
        let synchronous = matches!(action, "execution" | "cancelExecution" | "piCredentials");
        sqlx::query("INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,request) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").bind(operation_id).bind(project_id).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id).bind(resource_id).bind(action).bind(if synchronous {"succeeded"}else{"accepted"}).bind(request).execute(&mut *tx).await?;
        persistence::wake::notify_tx(&mut tx, "lw_resource").await;
        crate::classroom::enqueue(&mut tx, resource_id, operation_id, action).await?;
        sqlx::query("INSERT INTO resource.resource_events(resource_id,event_id,action,actor) VALUES($1,$2,$3,$4)").bind(resource_id).bind(operation_id).bind(action).bind(serde_json::to_value(actor)?).execute(&mut *tx).await?;
        let response = if response.is_null() {
            accepted_operation(operation_id, status)
        } else {
            MutationResponse { status, body: response }
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Resource,
            &actor.scope,
            action,
            key,
            resource_id,
            operation_id,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(Accepted {
            response,
            operation_id,
        })
    }
    pub async fn execution(&self, id: Uuid, execution_id: Uuid) -> Result<Execution, Error> {
        let r = sqlx::query("SELECT * FROM resource.executions WHERE id=$1 AND resource_id=$2")
            .bind(execution_id)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        execution_row(&r)
    }
    pub async fn executions(&self, id: Uuid, q: &ListQuery) -> Result<Page<Execution>, Error> {
        let limit = q.limit().map_err(Error::invalid)?;
        let pos = q
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let rows=sqlx::query("SELECT * FROM resource.executions WHERE resource_id=$1 AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) ORDER BY created_at DESC,id DESC LIMIT $4").bind(id).bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&self.pool).await?;
        page(rows, usize::from(limit), execution_row, |e| {
            (e.created_at, e.execution_id)
        })
    }
    pub async fn activity(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("INSERT INTO resource.activity(resource_id) VALUES($1) ON CONFLICT(resource_id) DO UPDATE SET last_activity_at=now(),sequence=resource.activity.sequence+1").bind(id).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn terminal(&self, id: Uuid) -> Result<Terminal, Error> {
        let r = sqlx::query("SELECT * FROM resource.terminals WHERE id=$1 AND kind='shell'")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        Ok(Terminal {
            terminal_id: id,
            resource_id: r.try_get("resource_id")?,
            project_id: r.try_get("project_id")?,
            session: r.try_get("tmux_session")?,
            created_at: timestamp(r.try_get("created_at")?)?,
        })
    }
}
fn accepted_operation(operation_id: Uuid, status: u16) -> MutationResponse {
    MutationResponse {
        status,
        body: json!({"operationId":operation_id,"status":"accepted","statusUrl":format!("/api/v1/resources/operations/{operation_id}")}),
    }
}
pub fn enum_text<T: serde::Serialize>(v: &T) -> Result<String, Error> {
    serde_json::to_value(v)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::invalid("Invalid enum"))
}
fn from_text<T: serde::de::DeserializeOwned>(v: String) -> Result<T, Error> {
    Ok(serde_json::from_value(Value::String(v))?)
}
fn resource_row(r: &PgRow) -> Result<Resource, Error> {
    let lifecycle: String = r.try_get("lifecycle")?;
    let observed: Option<String> = r.try_get("observed_status")?;
    let status = if ["deleting", "deleted", "failed", "creating"].contains(&lifecycle.as_str()) {
        lifecycle
    } else {
        observed.unwrap_or_else(|| "unknown".into())
    };
    let project_id = r.try_get("project_id")?;
    Ok(Resource {
        resource_id: r.try_get("resource_id")?,
        project_id,
        billing_project_id: r.try_get("billing_project_id")?,
        cluster_id: r.try_get("cluster_id")?,
        owner: ResourceOwner {
            project_id,
            owner_service: from_text(r.try_get("owner_service")?)?,
            owner_id: r.try_get("owner_id")?,
        },
        kind: from_text(r.try_get("kind")?)?,
        status: from_text(status)?,
        spec: r.try_get("spec")?,
        native_config: r.try_get("native_config")?,
        references: serde_json::from_value(r.try_get("refs")?)?,
        conditions: serde_json::from_value(
            r.try_get::<Option<Value>, _>("conditions")?
                .unwrap_or_else(|| json!([])),
        )?,
        last_observed_at: r
            .try_get::<Option<time::OffsetDateTime>, _>("last_observed_at")?
            .map(timestamp)
            .transpose()?,
        created_at: timestamp(r.try_get("created_at")?)?,
        revision: u64::try_from(r.try_get::<i64, _>("revision")?)
            .map_err(|_| Error::invalid("Invalid revision"))?,
        diagnostic_code: r.try_get("diagnostic_code")?,
        observation: r
            .try_get::<Option<Value>, _>("observation")?
            .map(serde_json::from_value)
            .transpose()?,
    })
}
fn execution_row(r: &PgRow) -> Result<Execution, Error> {
    let request: Value = r.try_get("request")?;
    let create: CreateExecution =
        serde_json::from_value(request.get("execution").cloned().unwrap_or(request))?;
    let receipt: Option<Value> = r.try_get("receipt")?;
    let receipt = receipt.unwrap_or(Value::Null);
    Ok(Execution {
        execution_id: r.try_get("id")?,
        resource_id: r.try_get("resource_id")?,
        state: from_text(r.try_get("status")?)?,
        argv: create.argv,
        shell: create.shell,
        cwd: create.cwd,
        timeout_seconds: create.timeout_seconds,
        created_at: timestamp(r.try_get("created_at")?)?,
        started_at: r
            .try_get::<Option<time::OffsetDateTime>, _>("started_at")?
            .map(timestamp)
            .transpose()?,
        finished_at: r
            .try_get::<Option<time::OffsetDateTime>, _>("finished_at")?
            .map(timestamp)
            .transpose()?,
        exit_code: receipt["exitCode"]
            .as_i64()
            .and_then(|v| i32::try_from(v).ok()),
        cancel_requested: r.try_get("cancel_requested")?,
        cancel_reason: r
            .try_get::<Option<String>, _>("cancel_reason")?
            .map(from_text)
            .transpose()?,
        diagnostic_code: r.try_get("diagnostic_code")?,
        stdout: serde_json::from_value(
            receipt
                .get("stdout")
                .cloned()
                .unwrap_or_else(|| json!({"text":"","nextOffset":0,"truncated":false})),
        )?,
        stderr: serde_json::from_value(
            receipt
                .get("stderr")
                .cloned()
                .unwrap_or_else(|| json!({"text":"","nextOffset":0,"truncated":false})),
        )?,
        output_available: r.try_get("output_available")?,
    })
}
fn page<T>(
    rows: Vec<PgRow>,
    limit: usize,
    convert: fn(&PgRow) -> Result<T, Error>,
    position: fn(&T) -> (UtcTimestamp, Uuid),
) -> Result<Page<T>, Error> {
    let more = rows.len() > limit;
    let items = rows
        .into_iter()
        .take(limit)
        .map(|row| convert(&row))
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = if more {
        items
            .last()
            .map(|v| {
                let (created_at, id) = position(v);
                mutation::encode_position(&PagePosition { created_at, id })
            })
            .transpose()?
    } else {
        None
    };
    Ok(Page { items, next_cursor })
}
pub async fn finish(
    tx: &mut Transaction<'_, Postgres>,
    operation: Uuid,
    result: &Value,
) -> Result<(), Error> {
    sqlx::query("UPDATE resource.operations SET status='succeeded',result=$2,diagnostic_code=NULL,detail=NULL,claim_until=NULL,sync_pending=true,updated_at=now() WHERE operation_id=$1").bind(operation).bind(result).execute(&mut **tx).await?;
    Ok(())
}
async fn accept_runtime_action(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    resource_id: Uuid,
    project_id: Uuid,
    action: &str,
    request: &Value,
    response: &Value,
) -> Result<(), Error> {
    if action == "execution" {
        let execution: Execution = serde::Deserialize::deserialize(response)?;
        sqlx::query("INSERT INTO resource.executions(id,resource_id,project_id,status,request,actor,created_at) VALUES($1,$2,$3,'queued',$4,$5,$6)").bind(execution.execution_id).bind(resource_id).bind(project_id).bind(request).bind(serde_json::to_value(actor)?).bind(execution.created_at.get()).execute(&mut **tx).await?;
    }
    if action == "cancelExecution" {
        let execution_id = request["executionId"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| Error::invalid("Execution identity missing"))?;
        sqlx::query("UPDATE resource.executions SET cancel_requested=true,cancel_reason=COALESCE(cancel_reason,$3),status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,finished_at=CASE WHEN status='queued' THEN now() ELSE finished_at END WHERE id=$1 AND resource_id=$2 AND status IN ('queued','running')").bind(execution_id).bind(resource_id).bind(request["cancelReason"].as_str()).execute(&mut **tx).await?;
    }
    if action == "terminal" {
        let terminal: Terminal = serde::Deserialize::deserialize(response)?;
        sqlx::query("INSERT INTO resource.terminals(id,resource_id,project_id,tmux_session) VALUES($1,$2,$3,$4)").bind(terminal.terminal_id).bind(resource_id).bind(project_id).bind(terminal.session).execute(&mut **tx).await?;
    }
    Ok(())
}
// Authorization during planning precedes durable acceptance. Serialize the
// last possible attachment to a Workspace directory with DELETE's location
// lock. When the delete worker checks live plans it must see every winner.
pub(crate) async fn lock_shared_mounts(
    tx: &mut Transaction<'_, Postgres>,
    kind: ResourceKind,
    spec: &Value,
) -> Result<(), Error> {
    let fields: &[&str] = match kind {
        ResourceKind::Container => &["volumes"],
        ResourceKind::Vm => &["dataVolumes", "sharedDirectories"],
        _ => return Ok(()),
    };
    let mut volumes: Vec<Uuid> = Vec::new();
    for field in fields {
        for mount in spec[*field].as_array().into_iter().flatten() {
            volumes.push(serde::Deserialize::deserialize(&mount["resourceId"])?);
        }
    }
    if volumes.is_empty() {
        return Ok(());
    }
    let deleting = sqlx::query_scalar::<_, bool>(
        "SELECT COALESCE(bool_or(lifecycle IN ('deleting','deleted')), false) FROM (
             SELECT lifecycle FROM resource.resource_locations
             WHERE resource_id=ANY($1) AND kind='volume' AND owner_service IN ('workspace','project')
               AND spec @> '{\"shared\":true,\"private\":false}'::jsonb
             ORDER BY resource_id FOR SHARE
         ) AS mounts",
    )
    .bind(&volumes)
    .fetch_one(&mut **tx)
    .await?;
    if deleting {
        return Err(Error::conflict("The shared project directory is being reclaimed"));
    }
    crate::tasks::export::exclude(tx, &volumes).await
}

async fn lock_acceptance_state(
    tx: &mut Transaction<'_, Postgres>,
    resource_id: Uuid,
    action: &str,
    request: &Value,
) -> Result<(), Error> {
    let row = if matches!(action, "start" | "update" | "manifest" | "delete" | "stop") {
        crate::tasks::export::lock(tx, resource_id, action, None).await?
    } else {
        sqlx::query("SELECT lifecycle,revision FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE")
            .bind(resource_id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?
    };
    let lifecycle: String = row.try_get("lifecycle")?;
    if ["deleted", "deleting"].contains(&lifecycle.as_str())
        && action != "delete"
        && action != "cancelExecution"
    {
        return Err(Error::conflict("Resource is deleting or deleted"));
    }
    if request.get("revision").is_some()
        && request["revision"].as_i64() != Some(row.try_get("revision")?)
    {
        return Err(Error::conflict("Business revision changed"));
    }
    Ok(())
}
