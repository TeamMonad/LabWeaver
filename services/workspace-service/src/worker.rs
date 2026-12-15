//! Short-claim, persisted per-resource orchestration. Never replays a successful step.
use crate::{Error, api::ApiState, template};
use contracts::{
    platform::{
        OperationStatus, UserOperationEvent, WorkspaceClientAction, WorkspaceClientCredential,
        WorkspaceClientRequest,
    },
    resource::{
        CreateResource, OwnerService, ResourceKind, ResourceOwner,
        VolumeBacking,
    },
    workspace::{DeletePolicy, ResourceFingerprint, Workspace},
};
use http::Method;
use resource_client::{Authorization, ResourceClient};
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
#[derive(Clone)]
pub struct Worker {
    pub state: Arc<ApiState>,
    pub api_base: String,
    pub issuer: String,
}
struct Job {
    operation: Uuid,
    workspace: Workspace,
    ordinal: i32,
    name: String,
    action: String,
    resource: Option<Uuid>,
    resource_operation: Option<Uuid>,
    request: Value,
    before: Option<ResourceFingerprint>,
}
enum Outcome {
    Pending,
    Done(Option<Uuid>),
}
impl Worker {
    pub async fn tick(&self) -> Result<bool, Error> {
        if let Err(error) = self.project_events().await {
            tracing::warn!(code=%error.code,"Workspace operation projection remains pending");
        }
        let lease = Uuid::now_v7();
        let row=sqlx::query("UPDATE workspace.operations SET lease_token=$1,lease_until=now()+interval '120 seconds',status='running' WHERE operation_id=(SELECT operation_id FROM workspace.operations WHERE status IN ('accepted','running') AND (lease_until IS NULL OR lease_until<now()) ORDER BY updated_at,created_at,operation_id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING operation_id,object_id,action").bind(lease).fetch_optional(&self.state.store.pool).await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let operation: Uuid = row.try_get("operation_id")?;
        let workspace_id: Uuid = row.try_get("object_id")?;
        // Provisioning the PVC, Agent, identity and process is a dependency chain.
        // A retry restarts the failed step; nothing after it may run beforehand.
        let pi = matches!(row.try_get::<&str, _>("action")?, "pi_create" | "pi_resume" | "pi_stop");
        let step = sqlx::query(
            "SELECT * FROM workspace.operation_steps WHERE operation_id=$1 AND status IN ('pending','running') \
             AND (NOT $2 OR NOT EXISTS(SELECT 1 FROM workspace.operation_steps WHERE operation_id=$1 AND status='failed')) \
             ORDER BY ordinal LIMIT 1",
        ).bind(operation).bind(pi).fetch_optional(&self.state.store.pool).await?;
        let Some(step) = step else {
            let failed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace.operation_steps WHERE operation_id=$1 AND status='failed')").bind(operation).fetch_one(&self.state.store.pool).await?;
            if failed {
                self.fail(
                    operation,
                    workspace_id,
                    &row.try_get::<String, _>("action")?,
                    lease,
                )
                .await?;
            } else {
                self.finish(
                    operation,
                    workspace_id,
                    &row.try_get::<String, _>("action")?,
                    lease,
                )
                .await?;
            }
            return Ok(true);
        };
        let mut job = Job {
            operation,
            workspace: self.state.store.workspace(workspace_id).await?,
            ordinal: step.try_get("ordinal")?,
            name: step.try_get("logical_name")?,
            action: step.try_get("action")?,
            resource: step.try_get("resource_id")?,
            resource_operation: step.try_get("resource_operation_id")?,
            request: step.try_get("request")?,
            before: step
                .try_get::<Option<Value>, _>("before_fingerprint")?
                .map(serde_json::from_value)
                .transpose()?,
        };
        let result = match tokio::time::timeout(
            std::time::Duration::from_secs(60),
            self.step(&mut job),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(Error::new(
                http::StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                "Resource step exceeded its deadline; retry the same durable operation to recover its accepted state",
            )),
        };
        let mut tx = self.state.store.pool.begin().await?;
        if sqlx::query("SELECT operation_id FROM workspace.operations WHERE operation_id=$1 AND lease_token=$2 FOR UPDATE").bind(operation).bind(lease).fetch_optional(&mut *tx).await?.is_none(){return Ok(true);}
        let changed = !matches!(result, Ok(Outcome::Pending));
        match result {
            Ok(Outcome::Pending) => {}
            Ok(Outcome::Done(resource)) => {
                if job.action == "reclaimVolume" {
                    crate::store::Store::forget_volume(
                        &mut tx, &job.workspace, resource.ok_or_else(Error::not_found)?,
                    ).await?;
                }
                sqlx::query("UPDATE workspace.operation_steps SET status='succeeded',resource_id=COALESCE($3,resource_id),diagnostic=NULL WHERE operation_id=$1 AND ordinal=$2").bind(operation).bind(job.ordinal).bind(resource).execute(&mut *tx).await?;
            }
            Err(error) => {
                let diagnostic = json!({"diagnosticCode":error.code,"detail":error.detail});
                sqlx::query("UPDATE workspace.operation_steps SET status='failed',diagnostic=$3 WHERE operation_id=$1 AND ordinal=$2").bind(operation).bind(job.ordinal).bind(&diagnostic).execute(&mut *tx).await?;
                sqlx::query("UPDATE workspace.creation_progress SET status='failed',diagnostic=$3 WHERE workspace_id=$1 AND logical_name=$2 AND operation_id=$4").bind(job.workspace.id).bind(&job.name).bind(&diagnostic).bind(operation).execute(&mut *tx).await?;
                if pi {
                    sqlx::query("UPDATE workspace.pi_sessions SET status='failed',terminal_id=NULL WHERE operation_id=$1 AND status IN ('creating','stopping')")
                        .bind(operation).execute(&mut *tx).await?;
                }
            }
        }
        sqlx::query("UPDATE workspace.operations SET lease_until=NULL,lease_token=NULL,updated_at=now(),sync_pending=sync_pending OR $3 WHERE operation_id=$1 AND lease_token=$2").bind(operation).bind(lease).bind(changed).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
    async fn request(
        &self,
        job: &mut Job,
        method: Method,
        route: &str,
        path: Value,
        body: Value,
        if_match: Option<String>,
    ) -> Result<Value, Error> {
        let request = json!({"method":method.as_str(),"routeTemplate":route,"pathParameters":path,"body":body});
        job.request["resourceRequest"] = request;
        sqlx::query("UPDATE workspace.operation_steps SET request=$3,status='running' WHERE operation_id=$1 AND ordinal=$2").bind(job.operation).bind(job.ordinal).bind(&job.request).execute(&self.state.store.pool).await?;
        sqlx::query("UPDATE workspace.creation_progress SET status='running' WHERE workspace_id=$1 AND logical_name=$2 AND operation_id=$3").bind(job.workspace.id).bind(&job.name).bind(job.operation).execute(&self.state.store.pool).await?;
        let mut url = route.to_owned();
        for (name, value) in path.as_object().into_iter().flatten() {
            if let Some(value) = value.as_str() {
                url = url.replace(&format!("{{{name}}}"), value);
            }
        }
        let key = if route != "/api/v1/resources/operations/{id}/retry"
            && matches!(job.action.as_str(), "agentVolume" | "agentCreate" | "piStart" | "piStop" | "reclaimVolume")
        {
            // The reply may be lost after durable acceptance; the original
            // submission always keeps its key across retries.
            format!("workspace:{}:{}", job.operation, job.action)
        } else {
            format!(
                "workspace:{}:{}:{}",
                job.operation,
                job.ordinal,
                job.request["retryAttempt"].as_u64().unwrap_or(0)
            )
        };
        let mut outgoing = self
            .state
            .resource
            .request(method, &url, Authorization::Continuation(job.operation))
            .await?
            .header("Idempotency-Key", key);
        if !body.is_null() {
            outgoing = outgoing.json(&body);
        }
        if let Some(version) = if_match {
            outgoing = outgoing.header("If-Match", version);
        }
        if let Some(before) = &job.before {
            outgoing = outgoing
                .header(
                    "X-Labweaver-Expected-Generation",
                    before.generation.to_string(),
                )
                .header("X-Labweaver-Expected-Spec-Sha256", &before.spec_sha256);
        }
        Ok(ResourceClient::decode(
            outgoing
                .send()
                .await
                .map_err(resource_client::Error::from)?,
        )
        .await?)
    }
    async fn poll(&self, job: &mut Job) -> Result<Option<Outcome>, Error> {
        let Some(operation) = job.resource_operation else {
            return Ok(None);
        };
        let operation = self
            .state
            .resource
            .operation(operation, Authorization::Continuation(job.operation))
            .await?;
        if job.action == "reclaimVolume"
            && (job.resource != Some(operation.resource_id) || operation.action != "delete")
        {
            return Err(Error::conflict("Resource operation is not the retained volume delete"));
        }
        if matches!(job.action.as_str(), "piStart" | "piStop")
            && (job.resource != Some(operation.resource_id) || operation.action != "pi")
        {
            return Err(Error::conflict("Resource operation is not bound to the expected Agent"));
        }
        if matches!(operation.status, OperationStatus::Failed)
            && job.request["retryResource"] == json!(true)
        {
            let route = "/api/v1/resources/operations/{id}/retry";
            let _: Value = self
                .request(
                    job,
                    Method::POST,
                    route,
                    json!({"id":operation.operation_id}),
                    Value::Null,
                    None,
                )
                .await?;
            job.request["retryResource"] = json!(false);
            sqlx::query("UPDATE workspace.operation_steps SET request=$3 WHERE operation_id=$1 AND ordinal=$2").bind(job.operation).bind(job.ordinal).bind(&job.request).execute(&self.state.store.pool).await?;
            return Ok(Some(Outcome::Pending));
        }
        match operation.status {
            OperationStatus::Accepted | OperationStatus::Running => {
                self.accept_identity(job, operation.resource_id).await?;
                let diagnostic = operation.diagnostic_code.map(|code| json!({"diagnosticCode":code}));
                sqlx::query("UPDATE workspace.operation_steps SET diagnostic=$3
                    WHERE operation_id=$1 AND ordinal=$2 AND status='running' AND diagnostic IS DISTINCT FROM $3")
                    .bind(job.operation).bind(job.ordinal).bind(diagnostic).execute(&self.state.store.pool).await?;
                Ok(Some(Outcome::Pending))
            }
            OperationStatus::Succeeded => {
                job.resource = Some(operation.resource_id);
                if matches!(job.action.as_str(), "piStart" | "piStop") {
                    return Ok(Some(
                        self.complete_pi(
                            job,
                            operation.result.ok_or_else(|| {
                                Error::unavailable("Resource pi operation has no runtime result")
                            })?,
                        )
                        .await?,
                    ));
                }
                self.complete_resource(job, operation.resource_id).await?;
                Ok(Some(Outcome::Done(Some(operation.resource_id))))
            }
            OperationStatus::Failed | OperationStatus::Cancelled => Err(Error::new(
                http::StatusCode::CONFLICT,
                operation
                    .diagnostic_code
                    .unwrap_or_else(|| "resource_creation_failed".into()),
                operation
                    .detail
                    .unwrap_or_else(|| "Resource operation failed".into()),
            )),
        }
    }
    async fn submit(
        &self,
        job: &mut Job,
        method: Method,
        route: &str,
        body: Value,
        if_match: Option<String>,
    ) -> Result<Outcome, Error> {
        let parameters = if route.contains("{id}") {
            json!({"id":job.resource})
        } else {
            json!({})
        };
        let value = self
            .request(job, method, route, parameters, body, if_match)
            .await?;
        let operation: contracts::platform::AcceptedOperation = serde_json::from_value(value)?;
        job.resource_operation = Some(operation.operation_id.as_uuid());
        if matches!(job.action.as_str(), "agentVolume" | "agentCreate" | "reclaimVolume") {
            sqlx::query("UPDATE workspace.operation_steps SET resource_operation_id=$3 WHERE operation_id=$1 AND ordinal=$2")
                .bind(job.operation).bind(job.ordinal).bind(job.resource_operation)
                .execute(&self.state.store.pool).await?;
            if job.action == "reclaimVolume" {
                // The bound target is already known; never overwrite it from a poll.
                return Ok(Outcome::Pending);
            }
        }
        let observation = self
            .state
            .resource
            .operation(
                operation.operation_id.as_uuid(),
                Authorization::Continuation(job.operation),
            )
            .await?;
        sqlx::query("UPDATE workspace.operation_steps SET resource_operation_id=$3,resource_id=$4,status='running' WHERE operation_id=$1 AND ordinal=$2").bind(job.operation).bind(job.ordinal).bind(operation.operation_id.as_uuid()).bind(observation.resource_id).execute(&self.state.store.pool).await?;
        job.resource = Some(observation.resource_id);
        self.accept_identity(job, observation.resource_id).await?;
        Ok(Outcome::Pending)
    }
    async fn step(&self, job: &mut Job) -> Result<Outcome, Error> {
        if matches!(
            job.action.as_str(),
            "agentVolume" | "agentCreate" | "agentCredentials" | "piStart"
        ) {
            crate::pi_api::require_pi_enabled(&job.workspace)?;
        }
        if let Some(result) = self.poll(job).await? {
            return Ok(result);
        }
        match job.action.as_str() {
            "discoverDelete" => self.discover_delete(job).await,
            "validateCluster" => {
                let response = self
                    .state
                    .resource
                    .request(
                        Method::GET,
                        &format!("/api/v1/clusters/{}", job.workspace.cluster_id),
                        Authorization::Continuation(job.operation),
                    )
                    .await?
                    .send()
                    .await
                    .map_err(resource_client::Error::from)?;
                let cluster: Value = ResourceClient::decode(response).await?;
                if cluster["id"] != json!(job.workspace.cluster_id) {
                    return Err(Error::not_found());
                }
                Ok(Outcome::Done(None))
            }
            "create" => {
                let mut resource: CreateResource =
                    serde_json::from_value(job.request["resource"].clone())?;
                let dependencies: Vec<String> = serde_json::from_value(
                    job.request
                        .get("dependsOn")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )?;
                for name in dependencies {
                    let status:Option<String>=sqlx::query_scalar("SELECT status FROM workspace.creation_progress WHERE workspace_id=$1 AND logical_name=$2").bind(job.workspace.id).bind(name).fetch_optional(&self.state.store.pool).await?;
                    if status.as_deref() != Some("succeeded") {
                        return Err(Error::new(
                            http::StatusCode::CONFLICT,
                            "resource_creation_failed",
                            "A required resource dependency has not succeeded",
                        ));
                    }
                }
                crate::managed_network::resolve_creation(
                    &self.state, &job.workspace, job.operation, &job.request, &mut resource.spec,
                ).await?;
                let shared = job
                    .workspace
                    .resources
                    .iter()
                    .find(|binding| binding.shared)
                    .map(|binding| binding.resource_id);
                // Only the verified teaching grant (not the nested user spec)
                // isolates its restricted VMs from the report directory.
                if let Some(shared) = shared && job.request.get("routingSample").is_none() {
                    Self::mount(
                        resource.kind,
                        &mut resource.spec,
                        shared,
                        "/workspace",
                        job.request["guestSupportsVirtiofs"]
                            .as_bool()
                            .unwrap_or(false),
                    )?;
                } else if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM workspace.operation_steps
                     WHERE operation_id=$1 AND action='sharedVolume' AND status='failed')",
                ).bind(job.operation).fetch_one(&self.state.store.pool).await? {
                    return Err(Error::conflict("The project directory could not be attached"));
                }
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources",
                    json!(resource),
                    None,
                )
                .await
            }
            "sharedVolume" => {
                let backing: VolumeBacking = job
                    .request
                    .get("backing")
                    .and_then(|value| serde_json::from_value(value.clone()).ok())
                    .or(job.workspace.shared_directory_backing)
                    .unwrap_or_default();
                let mut tx = self.state.store.pool.begin().await?;
                sqlx::query("INSERT INTO workspace.project_volumes(project_id,cluster_id,creation_operation_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(job.workspace.project_id).bind(job.workspace.cluster_id).bind(job.operation).execute(&mut *tx).await?;
                let Some(row) = sqlx::query(
                    "SELECT resource_id,creation_operation_id FROM workspace.project_volumes
                     WHERE project_id=$1 AND cluster_id=$2 FOR UPDATE",
                )
                .bind(job.workspace.project_id)
                .bind(job.workspace.cluster_id)
                .fetch_optional(&mut *tx)
                .await? else {
                    // A concurrent reclaim removed the old slot after our insert.
                    return Ok(Outcome::Pending);
                };
                let resource: Option<Uuid> = row.try_get("resource_id")?;
                let creator: Uuid = row.try_get("creation_operation_id")?;
                if let Some(resource) = resource
                    && let Some((operation, status)) =
                        crate::store::Store::reclaiming(&mut tx, resource).await?
                {
                    if status == "failed" {
                        return Err(Error::conflict(format!(
                            "Retry project directory reclamation {operation} before creating a Workspace"
                        )));
                    }
                    return Ok(Outcome::Pending);
                }
                tx.commit().await?;
                if let Some(resource) = resource {
                    let observed = self
                        .state
                        .resource
                        .get(resource, Authorization::Continuation(job.operation))
                        .await?;
                    if observed.status == contracts::resource::ResourceStatus::Deleted {
                        let mut tx = self.state.store.pool.begin().await?;
                        let slot = sqlx::query(
                            "SELECT 1 FROM workspace.project_volumes WHERE project_id=$1
                             AND cluster_id=$2 AND resource_id=$3 FOR UPDATE",
                        )
                        .bind(job.workspace.project_id)
                        .bind(job.workspace.cluster_id)
                        .bind(resource)
                        .fetch_optional(&mut *tx)
                        .await?;
                        if slot.is_some() && crate::store::Store::reclaiming(&mut tx, resource).await?.is_none() {
                            crate::store::Store::forget_volume(&mut tx, &job.workspace, resource).await?;
                            tx.commit().await?;
                        }
                        return Ok(Outcome::Pending);
                    }
                    if observed.status == contracts::resource::ResourceStatus::Deleting {
                        return Ok(Outcome::Pending);
                    }
                    if observed.status == contracts::resource::ResourceStatus::Failed {
                        return Err(Error::conflict(
                            "Project shared volume failed; retry its original Resource operation",
                        ));
                    }
                    let observed_backing: VolumeBacking = observed
                        .spec
                        .get("backing")
                        .and_then(|value| serde_json::from_value(value.clone()).ok())
                        .unwrap_or_default();
                    if observed_backing != backing {
                        return Err(Error::placement_conflict(
                            format!(
                                "The project shared directory is already {} backed and cannot become {} backed",
                                if observed_backing == VolumeBacking::Network {
                                    "network"
                                } else {
                                    "local"
                                },
                                if backing == VolumeBacking::Network {
                                    "network"
                                } else {
                                    "local"
                                }
                            ),
                            &["project-work".to_owned()],
                        ));
                    }
                    if observed.spec["diskGiB"].as_u64().unwrap_or(0)
                        < job.request["sizeGiB"].as_u64().unwrap_or(5)
                    {
                        return Err(Error::conflict(
                            "Existing project directory allocation is smaller than requested; explicitly expand it before retrying",
                        ));
                    }
                    if !self.bind(
                        job,
                        resource,
                        true,
                        observed.status == contracts::resource::ResourceStatus::Ready,
                    ).await? {
                        // Re-read the generation on the next tick. A reclaim won
                        // the slot lock while we were talking to Resource.
                        return Ok(Outcome::Pending);
                    }
                    return Ok(
                        if observed.status == contracts::resource::ResourceStatus::Ready {
                            Outcome::Done(Some(resource))
                        } else {
                            Outcome::Pending
                        },
                    );
                }
                if creator != job.operation {
                    let status: String = sqlx::query_scalar(
                        "SELECT status FROM workspace.operations WHERE operation_id=$1",
                    )
                    .bind(creator)
                    .fetch_one(&self.state.store.pool)
                    .await?;
                    if matches!(status.as_str(), "failed" | "cancelled") {
                        return Err(Error::conflict(format!(
                            "Project shared volume creation failed; retry operation {creator}"
                        )));
                    }
                    return Ok(Outcome::Pending);
                }
                let resource = self.volume(
                    job,
                    true,
                    false,
                    job.request["sizeGiB"].as_u64().unwrap_or(5),
                    backing,
                );
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources",
                    json!(resource),
                    None,
                )
                .await
            }
            "agentVolume" => {
                let resource: Option<Uuid> = sqlx::query_scalar(
                    "SELECT private_volume_id FROM workspace.agent_bindings WHERE workspace_id=$1",
                )
                .bind(job.workspace.id)
                .fetch_one(&self.state.store.pool)
                .await?;
                if let Some(resource) = resource {
                    return Ok(Outcome::Done(Some(resource)));
                }
                if !self.owns_agent_creation(job).await? {
                    return Ok(Outcome::Pending);
                }
                let resource = self.volume(job, false, true, 5, VolumeBacking::Local);
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources",
                    json!(resource),
                    None,
                )
                .await
            }
            "agentCreate" => {
                let row=sqlx::query("SELECT resource_id,private_volume_id,credential_delivered FROM workspace.agent_bindings WHERE workspace_id=$1").bind(job.workspace.id).fetch_one(&self.state.store.pool).await?;
                if let Some(resource) = row.try_get::<Option<Uuid>, _>("resource_id")? {
                    if row.try_get::<bool, _>("credential_delivered")? {
                        return Ok(Outcome::Done(Some(resource)));
                    }
                    if !self.owns_agent_creation(job).await? {
                        return Ok(Outcome::Pending);
                    }
                    let observed = self.state.resource.get(resource, Authorization::Continuation(job.operation)).await?;
                    if observed.status != contracts::resource::ResourceStatus::Ready {
                        return Err(Error::conflict("The bound Agent is not ready"));
                    }
                    return Ok(Outcome::Done(Some(resource)));
                }
                if !self.owns_agent_creation(job).await? {
                    return Ok(Outcome::Pending);
                }
                let volume: Uuid = row.try_get("private_volume_id")?;
                let mut resource = CreateResource {
                    project_id: job.workspace.project_id,
                    cluster_id: job.workspace.cluster_id,
                    owner: ResourceOwner {
                        project_id: job.workspace.project_id,
                        owner_service: OwnerService::Workspace,
                        owner_id: job.workspace.id,
                    },
                    kind: ResourceKind::Container,
                    spec: json!({"profile":job.request["profile"],"env":{},"ports":[],"volumes":[],"maxExpiresAt":null}),
                };
                Self::mount(resource.kind, &mut resource.spec, volume, "/var/lib/labweaver", true)?;
                let shared = job.workspace.resources.iter().find(|binding| binding.shared)
                    .ok_or_else(|| Error::conflict("Agent requires the project directory"))?;
                Self::mount(resource.kind, &mut resource.spec, shared.resource_id, "/workspace", true)?;
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources",
                    json!(resource),
                    None,
                )
                .await
            }
            "agentCredentials" => self.credentials(job).await,
            "piStart" | "piStop" => {
                let bound: Option<Uuid> = sqlx::query_scalar(
                    "SELECT resource_id FROM workspace.agent_bindings WHERE workspace_id=$1",
                )
                .bind(job.workspace.id)
                .fetch_one(&self.state.store.pool)
                .await?;
                let resource = bound.filter(|id| job.resource.is_none_or(|expected| *id == expected))
                    .ok_or_else(|| Error::conflict("Native pi Agent binding is unavailable or changed"))?;
                job.resource = Some(resource);
                sqlx::query("UPDATE workspace.operation_steps SET resource_id=$3 WHERE operation_id=$1 AND ordinal=$2").bind(job.operation).bind(job.ordinal).bind(resource).execute(&self.state.store.pool).await?;
                let observed = self
                    .state
                    .resource
                    .get(resource, Authorization::Continuation(job.operation))
                    .await?;
                if observed.status != contracts::resource::ResourceStatus::Ready {
                    return Err(Error::conflict("The bound Agent is not running"));
                }
                let op = job.action.clone();
                let body = if op == "piStart" {
                    json!({"op":op,"sessionId":job.request["sessionId"],"mode":job.request["mode"],"resume":job.request["resume"]})
                } else {
                    json!({"op":op,"sessionId":job.request["sessionId"]})
                };
                let value = self
                    .request(
                        job,
                        Method::POST,
                        "/internal/v1/resources/{id}/pi/{op}",
                        json!({"id":resource,"op":op}),
                        body,
                        None,
                    )
                    .await?;
                let accepted: contracts::platform::AcceptedOperation =
                    serde_json::from_value(value)?;
                sqlx::query("UPDATE workspace.operation_steps SET resource_operation_id=$3 WHERE operation_id=$1 AND ordinal=$2").bind(job.operation).bind(job.ordinal).bind(accepted.operation_id.as_uuid()).execute(&self.state.store.pool).await?;
                Ok(Outcome::Pending)
            }
            "start" => {
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources/{id}/start",
                    Value::Null,
                    None,
                )
                .await
            }
            "stop" => {
                self.submit(
                    job,
                    Method::POST,
                    "/api/v1/resources/{id}/stop",
                    Value::Null,
                    None,
                )
                .await
            }
            "delete" | "agentDelete" | "agentVolumeDelete" | "reclaimVolume" => {
                self.submit(
                    job,
                    Method::DELETE,
                    "/api/v1/resources/{id}",
                    Value::Null,
                    None,
                )
                .await
            }
            "patch" => {
                let id = job.resource.ok_or_else(Error::not_found)?;
                if let Some(before) = &job.before {
                    let native = self
                        .state
                        .resource
                        .manifest(id, Authorization::Continuation(job.operation))
                        .await?;
                    if &template::fingerprint(&native.manifest).map_err(|error| vec![error])?
                        != before
                    {
                        return Err(Error::conflict(
                            "Native spec changed; create another upgrade preview",
                        ));
                    }
                }
                let resource = self
                    .state
                    .resource
                    .get(id, Authorization::Continuation(job.operation))
                    .await?;
                self.submit(
                    job,
                    Method::PATCH,
                    "/api/v1/resources/{id}",
                    json!({"spec":job.request["spec"]}),
                    Some(
                        job.request["ifMatch"]
                            .as_str()
                            .map_or_else(|| resource.revision.to_string(), str::to_owned),
                    ),
                )
                .await
            }
            "manifest" => {
                self.submit(
                    job,
                    Method::PUT,
                    "/api/v1/resources/{id}/manifest",
                    job.request["body"].clone(),
                    job.request["ifMatch"].as_str().map(str::to_owned),
                )
                .await
            }
            "unbind" => {
                sqlx::query("DELETE FROM workspace.resource_bindings WHERE workspace_id=$1 AND logical_name=$2").bind(job.workspace.id).bind(&job.name).execute(&self.state.store.pool).await?;
                Ok(Outcome::Done(job.resource))
            }
            "finalizeUpgrade" => {
                let failed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace.operation_steps WHERE operation_id=$1 AND status='failed')").bind(job.operation).fetch_one(&self.state.store.pool).await?;
                if failed {
                    return Err(Error::conflict(
                        "Upgrade resources have failed; retry the failed items",
                    ));
                }
                let target: Uuid =
                    serde_json::from_value(job.request["targetTemplateVersionId"].clone())?;
                sqlx::query("UPDATE workspace.workspaces SET template_version_id=$2,revision=revision+1 WHERE id=$1 AND template_version_id IS DISTINCT FROM $2").bind(job.workspace.id).bind(target).execute(&self.state.store.pool).await?;
                Ok(Outcome::Done(None))
            }
            "clientDisable" => {
                let request = WorkspaceClientRequest {
                    project_id: job.workspace.project_id,
                    workspace_id: job.workspace.id,
                    operation_id: job.operation,
                    action: WorkspaceClientAction::Disable,
                };
                let credential: WorkspaceClientCredential = self
                    .state
                    .supervisor
                    .call(
                        Method::POST,
                        "/internal/v1/workspace-clients",
                        Some(&request),
                        None,
                    )
                    .await?;
                if credential.enabled {
                    return Err(Error::conflict("Workspace client remains enabled"));
                }
                sqlx::query("UPDATE workspace.agent_bindings SET client_id=NULL,credential_delivered=false WHERE workspace_id=$1").bind(job.workspace.id).execute(&self.state.store.pool).await?;
                Ok(Outcome::Done(None))
            }
            _ => Err(Error::invalid("Unknown persisted Workspace action")),
        }
    }
    fn volume(
        &self,
        job: &Job,
        shared: bool,
        private: bool,
        size: u64,
        backing: VolumeBacking,
    ) -> CreateResource {
        CreateResource {
            project_id: job.workspace.project_id,
            cluster_id: job.workspace.cluster_id,
            owner: ResourceOwner {
                project_id: job.workspace.project_id,
                owner_service: OwnerService::Workspace,
                owner_id: job.workspace.id,
            },
            kind: ResourceKind::Volume,
            spec: json!({"shared":shared,"private":private,"diskGiB":size,"backing":backing,"deletePolicy":if shared{"retain"}else{"delete"}}),
        }
    }
    pub(crate) fn mount(
        kind: ResourceKind,
        spec: &mut Value,
        volume: Uuid,
        path: &str,
        virtiofs: bool,
    ) -> Result<(), Error> {
        let (field, mount) = match kind {
            ResourceKind::Vm => {
                if !virtiofs {
                    return Err(Error::invalid("Guest must declare virtiofs support"));
                }
                ("sharedDirectories", serde_json::to_value(contracts::resource::VmSharedDirectory {
                    resource_id: volume,
                    mount_path: path.to_owned(),
                })?)
            }
            ResourceKind::Container => (
                "volumes",
                json!({"resourceId":volume,"mountPath":path,"subPath":null,"readOnly":false}),
            ),
            _ => return Ok(()),
        };
        let mounts = spec
            .as_object_mut()
            .ok_or_else(|| Error::invalid("Resource spec must be an object"))?
            .entry(field)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| Error::invalid(format!("spec.{field} must be an array")))?;
        if mounts.iter().any(|item| item["mountPath"].as_str() == Some(path)) {
            return Err(Error::conflict(
                "Template must not override the managed shared/private directory",
            ));
        }
        mounts.push(mount);
        Ok(())
    }
    async fn bind(
        &self,
        job: &Job,
        resource: Uuid,
        shared: bool,
        completed: bool,
    ) -> Result<bool, Error> {
        let depends: Vec<String> = serde_json::from_value(
            job.request
                .get("dependsOn")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )?;
        let policy = if shared || job.request["deletePolicy"] == json!(DeletePolicy::Retain) {
            "retain"
        } else {
            "delete"
        };
        let mut tx = self.state.store.pool.begin().await?;
        if shared {
            let slot = sqlx::query(
                "SELECT resource_id,creation_operation_id FROM workspace.project_volumes
                 WHERE project_id=$1 AND cluster_id=$2 FOR UPDATE",
            )
            .bind(job.workspace.project_id)
            .bind(job.workspace.cluster_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(slot) = slot else { return Ok(false) };
            let bound: Option<Uuid> = slot.try_get("resource_id")?;
            if bound.is_none() && slot.try_get::<Uuid, _>("creation_operation_id")? == job.operation {
                sqlx::query(
                    "UPDATE workspace.project_volumes SET resource_id=$3
                     WHERE project_id=$1 AND cluster_id=$2 AND resource_id IS NULL
                       AND creation_operation_id=$4",
                )
                .bind(job.workspace.project_id)
                .bind(job.workspace.cluster_id)
                .bind(resource)
                .bind(job.operation)
                .execute(&mut *tx)
                .await?;
            } else if bound != Some(resource)
                || crate::store::Store::reclaiming(&mut tx, resource).await?.is_some()
            {
                return Ok(false);
            }
            let active = sqlx::query(
                "SELECT 1 FROM workspace.workspaces WHERE id=$1
                 AND status NOT IN ('deleted','deleting') FOR UPDATE",
            ).bind(job.workspace.id).fetch_optional(&mut *tx).await?;
            if active.is_none() {
                return Err(Error::conflict("Workspace is deleting or deleted"));
            }
        }
        let inserted=sqlx::query("INSERT INTO workspace.resource_bindings(workspace_id,logical_name,resource_id,depends_on,shared,delete_policy) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(workspace_id,logical_name) DO NOTHING").bind(job.workspace.id).bind(&job.name).bind(resource).bind(depends).bind(shared).bind(policy).execute(&mut *tx).await?.rows_affected();
        if inserted == 0 {
            let existing:Uuid=sqlx::query_scalar("SELECT resource_id FROM workspace.resource_bindings WHERE workspace_id=$1 AND logical_name=$2").bind(job.workspace.id).bind(&job.name).fetch_one(&mut *tx).await?;
            if existing != resource {
                return Err(Error::conflict(
                    "Logical resource binding changed during creation",
                ));
            }
        } else {
            sqlx::query("UPDATE workspace.workspaces SET revision=revision+1 WHERE id=$1")
                .bind(job.workspace.id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO workspace.creation_progress(workspace_id,logical_name,status,operation_id) VALUES($1,$2,$3,$4) ON CONFLICT(workspace_id,logical_name) DO UPDATE SET status=excluded.status,operation_id=excluded.operation_id,diagnostic=NULL").bind(job.workspace.id).bind(&job.name).bind(if completed{"succeeded"}else{"running"}).bind(job.operation).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
    /// The first ready member establishes the local directory's node; every later
    /// member must land on it or the workspace reports the conflicting members.
    async fn verify_shared_placement(&self, job: &Job, resource: Uuid) -> Result<(), Error> {
        if job.action != "create" || job.request.get("routingSample").is_some()
            || job.workspace.shared_directory_backing.unwrap_or_default()
                != VolumeBacking::Local
            || !job
                .workspace
                .resources
                .iter()
                .any(|binding| binding.shared)
        {
            return Ok(());
        }
        let kind: ResourceKind =
            serde_json::from_value(job.request["resource"]["kind"].clone())
                .unwrap_or(ResourceKind::Volume);
        if !matches!(kind, ResourceKind::Container | ResourceKind::Vm) {
            return Ok(());
        }
        let current = self
            .state
            .resource
            .get(resource, Authorization::Continuation(job.operation))
            .await?;
        let Some(node) = current
            .observation
            .as_ref()
            .and_then(|observation| observation.node_name.clone())
        else {
            return Ok(());
        };
        let mut conflicts = Vec::new();
        for binding in job
            .workspace
            .resources
            .iter()
            .filter(|binding| !binding.shared)
        {
            if binding.resource_id == resource {
                continue;
            }
            let other = self
                .state
                .resource
                .get(
                    binding.resource_id,
                    Authorization::Continuation(job.operation),
                )
                .await?;
            if !matches!(other.kind, ResourceKind::Container | ResourceKind::Vm)
                || (other.kind == ResourceKind::Vm && !other.spec["sharedDirectories"]
                    .as_array().is_some_and(|mounts| mounts.iter().any(|m| m["mountPath"] == "/workspace")))
            {
                continue;
            }
            if other
                .observation
                .as_ref()
                .and_then(|observation| observation.node_name.as_deref())
                .is_some_and(|other_node| other_node != node)
            {
                conflicts.push(binding.logical_name.clone());
            }
        }
        if !conflicts.is_empty() {
            conflicts.push(job.name.clone());
            return Err(Error::placement_conflict(
                format!(
                    "A local shared directory requires every member on node {node}, but members are spread across nodes: {}",
                    conflicts.join(", ")
                ),
                &conflicts,
            ));
        }
        Ok(())
    }
    async fn complete_resource(&self, job: &Job, resource: Uuid) -> Result<(), Error> {
        match job.action.as_str() {
            "create" => {
                self.verify_shared_placement(job, resource).await?;
                self.bind(job, resource, false, true).await?;
            }
            "start" => {
                sqlx::query("UPDATE workspace.creation_progress p SET status='succeeded',diagnostic=NULL
                    FROM workspace.operations o WHERE p.workspace_id=$1 AND p.logical_name=$2
                    AND p.operation_id=o.operation_id AND o.status='cancelled' AND p.status='running'")
                    .bind(job.workspace.id).bind(&job.name).execute(&self.state.store.pool).await?;
            }
            "sharedVolume" => {
                if !self.bind(job, resource, true, true).await? {
                    return Err(Error::conflict("Project directory changed during creation"));
                }
            }
            "agentVolume" => {
                sqlx::query("UPDATE workspace.agent_bindings SET private_volume_id=$2 WHERE workspace_id=$1 AND private_volume_id IS NULL").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            "agentCreate" => {
                sqlx::query("UPDATE workspace.agent_bindings SET resource_id=$2 WHERE workspace_id=$1 AND resource_id IS NULL").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            "agentDelete" => {
                sqlx::query("UPDATE workspace.agent_bindings SET resource_id=NULL WHERE workspace_id=$1 AND resource_id=$2").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            "agentVolumeDelete" => {
                sqlx::query("UPDATE workspace.agent_bindings SET private_volume_id=NULL WHERE workspace_id=$1 AND private_volume_id=$2").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            "delete" => {
                // Older accepted explicit deletes used an ordinary delete step.
                // They too must clear every alias of a successfully released PVC.
                if job.workspace.resources.iter().any(|b| b.shared && b.resource_id == resource) {
                    let mut tx = self.state.store.pool.begin().await?;
                    crate::store::Store::forget_volume(&mut tx, &job.workspace, resource).await?;
                    tx.commit().await?;
                } else {
                    sqlx::query(
                        "WITH removed AS (DELETE FROM workspace.resource_bindings
                         WHERE workspace_id=$1 AND resource_id=$2 AND NOT shared RETURNING workspace_id)
                         UPDATE workspace.workspaces SET revision=revision+1
                         WHERE id IN (SELECT workspace_id FROM removed)",
                    ).bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    async fn accept_identity(&self, job: &Job, resource: Uuid) -> Result<(), Error> {
        match job.action.as_str() {
            "create" => {
                self.bind(job, resource, false, false).await?;
            }
            "sharedVolume" => {
                if !self.bind(job, resource, true, false).await? {
                    return Err(Error::conflict("Project directory changed during creation"));
                }
            }
            "agentVolume" => {
                sqlx::query("UPDATE workspace.agent_bindings SET private_volume_id=$2 WHERE workspace_id=$1 AND private_volume_id IS NULL").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            "agentCreate" => {
                sqlx::query("UPDATE workspace.agent_bindings SET resource_id=$2 WHERE workspace_id=$1 AND resource_id IS NULL").bind(job.workspace.id).bind(resource).execute(&self.state.store.pool).await?;
            }
            _ => {}
        }
        Ok(())
    }
    async fn discover_delete(&self, job: &mut Job) -> Result<Outcome, Error> {
        let query = contracts::resource::ResourceListQuery {
            project_id: Some(job.workspace.project_id),
            cluster_id: Some(job.workspace.cluster_id),
            owner_id: Some(job.workspace.id),
            cursor: job.request["cursor"].as_str().map(str::to_owned),
            limit: Some(200),
            kind: None,
        };
        let mut page = self
            .state
            .resource
            .list(&query, Authorization::Continuation(job.operation))
            .await?;
        page.items
            .sort_by_key(|resource| resource.kind == ResourceKind::Volume);
        let mut tx = self.state.store.pool.begin().await?;
        let mut ordinal: i32 = sqlx::query_scalar(
            "SELECT COALESCE(max(ordinal),0) FROM workspace.operation_steps WHERE operation_id=$1",
        )
        .bind(job.operation)
        .fetch_one(&mut *tx)
        .await?;
        let private: Option<Uuid> = serde_json::from_value(job.request["privateVolumeId"].clone())?;
        for resource in page.items {
            if resource.owner.owner_id != job.workspace.id
                || resource.project_id != job.workspace.project_id
            {
                return Err(Error::forbidden());
            }
            if resource.status == contracts::resource::ResourceStatus::Deleted
                || private == Some(resource.resource_id)
                || (resource.kind == ResourceKind::Volume && resource.spec["shared"] == json!(true))
                || job.workspace.resources.iter().any(|binding| {
                    binding.resource_id == resource.resource_id
                        && (binding.shared || binding.delete_policy == DeletePolicy::Retain)
                })
            {
                continue;
            }
            if sqlx::query("SELECT ordinal FROM workspace.operation_steps WHERE operation_id=$1 AND resource_id=$2").bind(job.operation).bind(resource.resource_id).fetch_optional(&mut *tx).await?.is_some(){continue;}
            ordinal += 1;
            sqlx::query("INSERT INTO workspace.operation_steps(operation_id,ordinal,logical_name,action,resource_id,request,status) VALUES($1,$2,$3,'delete',$4,'{}','pending') ON CONFLICT(operation_id,logical_name) DO NOTHING").bind(job.operation).bind(ordinal).bind(format!("$orphan-{}",resource.resource_id)).bind(resource.resource_id).execute(&mut *tx).await?;
        }
        if page.next_cursor.is_none() && let Some(volume) = private {
            sqlx::query(
                "INSERT INTO workspace.operation_steps(operation_id,ordinal,logical_name,action,resource_id,request,status) \
                 VALUES($1,$2,'$agent-volume-delete','agentVolumeDelete',$3,'{}','pending') \
                 ON CONFLICT(operation_id,logical_name) DO NOTHING",
            ).bind(job.operation).bind(ordinal + 1).bind(volume).execute(&mut *tx).await?;
        }
        job.request["cursor"] = json!(page.next_cursor);
        sqlx::query(
            "UPDATE workspace.operation_steps SET request=$3 WHERE operation_id=$1 AND ordinal=$2",
        )
        .bind(job.operation)
        .bind(job.ordinal)
        .bind(&job.request)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if page.next_cursor.is_some() {
            Ok(Outcome::Pending)
        } else {
            Ok(Outcome::Done(None))
        }
    }
    async fn complete_pi(&self, job: &mut Job, mut result: Value) -> Result<Outcome, Error> {
        let resource = job.resource.ok_or_else(Error::not_found)?;
        let session: Uuid = serde_json::from_value(job.request["sessionId"].clone())?;
        if job.action == "piStop" && result["status"] == json!("stopping") {
            let response = self
                .state
                .resource
                .request(
                    Method::POST,
                    &format!("/internal/v1/resources/{resource}/pi/piStatus"),
                    Authorization::Continuation(job.operation),
                )
                .await?
                .json(&json!({"op":"piStatus","sessionId":session}))
                .send()
                .await
                .map_err(resource_client::Error::from)?;
            result = ResourceClient::decode(response).await?;
            if result["status"] == json!("stopping") {
                return Ok(Outcome::Pending);
            }
        }
        let mode = serde_json::from_value(job.request["mode"].clone())?;
        let (status, terminal) = crate::pi_api::observation(session, mode, &result)?;
        if (job.action == "piStart") != (status == "running") {
            return Err(Error::conflict("Native pi did not reach its requested state"));
        }
        let changed = sqlx::query(
            "UPDATE workspace.pi_sessions SET resource_id=$2,terminal_id=$3,status=$4 \
             WHERE id=$1 AND operation_id=$5 AND workspace_id=$6 AND (resource_id IS NULL OR resource_id=$2)",
        ).bind(session).bind(resource).bind(terminal).bind(status)
            .bind(job.operation).bind(job.workspace.id).execute(&self.state.store.pool).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::conflict("Native pi operation was superseded"));
        }
        Ok(Outcome::Done(Some(resource)))
    }
    async fn credentials(&self, job: &mut Job) -> Result<Outcome, Error> {
        let row=sqlx::query("SELECT resource_id,credential_delivered FROM workspace.agent_bindings WHERE workspace_id=$1").bind(job.workspace.id).fetch_one(&self.state.store.pool).await?;
        let resource: Uuid = row.try_get("resource_id")?;
        if row.try_get::<bool, _>("credential_delivered")? {
            return Ok(Outcome::Done(Some(resource)));
        }
        if !self.owns_agent_creation(job).await? {
            return Ok(Outcome::Pending);
        }
        let credential_operation = Uuid::now_v7();
        let request = WorkspaceClientRequest {
            project_id: job.workspace.project_id,
            workspace_id: job.workspace.id,
            operation_id: credential_operation,
            action: if job.request["credentialAttempted"] == json!(true) {
                WorkspaceClientAction::Rotate
            } else {
                WorkspaceClientAction::Create
            },
        };
        job.request["credentialAttempted"] = json!(true);
        sqlx::query(
            "UPDATE workspace.operation_steps SET request=$3 WHERE operation_id=$1 AND ordinal=$2",
        )
        .bind(job.operation)
        .bind(job.ordinal)
        .bind(&job.request)
        .execute(&self.state.store.pool)
        .await?;
        let credential: WorkspaceClientCredential = self
            .state
            .supervisor
            .call(
                Method::POST,
                "/internal/v1/workspace-clients",
                Some(&request),
                None,
            )
            .await?;
        if !credential.enabled || credential.project_id != job.workspace.project_id
            || credential.workspace_id != job.workspace.id
            || credential.client_id != format!("lw-workspace-{}", job.workspace.id.simple())
        {
            return Err(Error::forbidden());
        }
        let secret = credential.client_secret.ok_or_else(|| {
            Error::unavailable("Supervisor did not deliver Workspace credentials")
        })?;
        // Never store the secret or a replayable credential response in business/operation JSON.
        let body = json!({"issuer":self.issuer,"clientId":credential.client_id,"clientSecret":secret,"baseUrl":self.api_base,"projectId":job.workspace.project_id,"workspaceId":job.workspace.id});
        let digest = persistence::Sha256Digest::of_canonical(&body)
            .map_err(|_| Error::invalid("Credential digest failed"))?;
        job.request["resourceRequest"] = json!({"method":"PUT","routeTemplate":"/internal/v1/resources/{id}/pi/credentials","pathParameters":{"id":resource},"bodySha256":digest.to_string()});
        sqlx::query(
            "UPDATE workspace.operation_steps SET request=$3 WHERE operation_id=$1 AND ordinal=$2",
        )
        .bind(job.operation)
        .bind(job.ordinal)
        .bind(&job.request)
        .execute(&self.state.store.pool)
        .await?;
        let result = self
            .state
            .resource
            .request(
                Method::PUT,
                &format!("/internal/v1/resources/{resource}/pi/credentials"),
                Authorization::Continuation(job.operation),
            )
            .await?
            .header("Idempotency-Key", format!("workspace:{credential_operation}:credentials"))
            .json(&body)
            .send()
            .await
            .map_err(resource_client::Error::from)?;
        if result.status() != http::StatusCode::NO_CONTENT {
            return Err(Error::new(
                if result.status().is_success() { http::StatusCode::BAD_GATEWAY } else { result.status() },
                "cluster_unavailable", "Agent credential delivery was not acknowledged",
            ));
        }
        let updated = sqlx::query(
            "UPDATE workspace.agent_bindings SET client_id=$2,credential_revision=$3,credential_delivered=true \
             WHERE workspace_id=$1 AND resource_id=$4 AND creation_operation_id=$5",
        ).bind(job.workspace.id).bind(credential.client_id)
            .bind(i64::try_from(credential.revision).map_err(|_|Error::invalid("Invalid credential revision"))?)
            .bind(resource).bind(job.operation).execute(&self.state.store.pool).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::conflict("Agent credential binding changed"));
        }
        Ok(Outcome::Done(Some(resource)))
    }
    async fn finish(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        lease: Uuid,
    ) -> Result<(), Error> {
        if action == "delete" {
            let agent=sqlx::query("SELECT resource_id,private_volume_id,client_id FROM workspace.agent_bindings WHERE workspace_id=$1").bind(id).fetch_optional(&self.state.store.pool).await?;
            if let Some(agent) = agent {
                for field in ["resource_id", "private_volume_id"] {
                    if agent.try_get::<Option<Uuid>, _>(field)?.is_some() {
                        return Err(Error::conflict(
                            "Agent cleanup must complete before Workspace deletion",
                        ));
                    }
                }
                if agent.try_get::<Option<String>, _>("client_id")?.is_some() {
                    return Err(Error::conflict(
                        "Workspace client must be disabled before deletion",
                    ));
                }
            }
        }
        let mut tx = self.state.store.pool.begin().await?;
        let status = if action == "delete" {
            "deleted"
        } else if action == "stop" {
            "stopped"
        } else {
            "ready"
        };
        if matches!(action, "create" | "start" | "stop" | "delete" | "upgrade") {
            sqlx::query(
                "UPDATE workspace.workspaces SET status=$2 WHERE id=$1 AND status<>'deleted'",
            )
            .bind(id)
            .bind(status)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE workspace.operations SET status='succeeded',lease_token=NULL,lease_until=NULL,sync_pending=true,updated_at=now() WHERE operation_id=$1 AND lease_token=$2").bind(operation).bind(lease).execute(&mut *tx).await?;
        if action == "delete" {
            sqlx::query("UPDATE workspace.pi_sessions SET status='deleted',terminal_id=NULL WHERE workspace_id=$1")
                .bind(id).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM workspace.agent_bindings WHERE workspace_id=$1")
                .bind(id).execute(&mut *tx).await?;
            sqlx::query("UPDATE workspace.mutation_receipts SET object_deleted_at=now() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(id).execute(&mut *tx).await?;
        } else if action == "stop" {
            sqlx::query("UPDATE workspace.pi_sessions SET status='interrupted',terminal_id=NULL WHERE workspace_id=$1 AND status='running'")
                .bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn fail(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        lease: Uuid,
    ) -> Result<(), Error> {
        let mut tx = self.state.store.pool.begin().await?;
        sqlx::query("UPDATE workspace.operations SET status='failed',sync_pending=true,lease_token=NULL,lease_until=NULL,updated_at=now() WHERE operation_id=$1 AND lease_token=$2").bind(operation).bind(lease).execute(&mut *tx).await?;
        if matches!(action, "create" | "start" | "stop" | "delete" | "upgrade") {
            sqlx::query("UPDATE workspace.workspaces SET status=$2 WHERE id=$1 AND status<>'deleted'")
                .bind(id)
                .bind(if action == "upgrade" {
                    "upgrade_failed"
                } else {
                    "failed"
                })
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn owns_agent_creation(&self, job: &Job) -> Result<bool, Error> {
        let creator: Uuid = sqlx::query_scalar(
            "SELECT creation_operation_id FROM workspace.agent_bindings WHERE workspace_id=$1",
        )
        .bind(job.workspace.id)
        .fetch_one(&self.state.store.pool)
        .await?;
        if creator == job.operation {
            return Ok(true);
        }
        let status: String =
            sqlx::query_scalar("SELECT status FROM workspace.operations WHERE operation_id=$1")
                .bind(creator)
                .fetch_one(&self.state.store.pool)
                .await?;
        if matches!(status.as_str(), "failed" | "cancelled") {
            return Err(Error::conflict(format!(
                "Agent creation failed; retry operation {creator}"
            )));
        }
        Ok(false)
    }
    async fn project_events(&self) -> Result<(), Error> {
        let rows=sqlx::query("SELECT * FROM workspace.operations WHERE sync_pending ORDER BY created_at,operation_id LIMIT 20").fetch_all(&self.state.store.pool).await?;
        let mut first_error = None;
        for row in rows {
            let operation: Uuid = row.try_get("operation_id")?;
            let status: String = row.try_get("status")?;
            match self.project_event(&row, operation, &status).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        event = "workspace.operation_projection.failed",
                        operation_id = %operation,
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
    async fn project_event(
        &self,
        row: &sqlx::postgres::PgRow,
        operation: Uuid,
        status: &str,
    ) -> Result<(), Error> {
        let project: Option<Uuid> = row.try_get("project_id")?;
        let event = UserOperationEvent {
            source_service: "workspace".into(),
            source_operation_id: serde_json::from_value(json!(operation))?,
            project_id: project
                .map(|project| serde_json::from_value(json!(project)))
                .transpose()?,
            actor: row.try_get("actor")?,
            actor_issuer: row.try_get("actor_issuer")?,
            client_id: row.try_get("client_id")?,
            object_id: row.try_get("object_id")?,
            action: row.try_get("action")?,
            status: serde_json::from_value(json!(status))?,
            created_at: contracts::UtcTimestamp::from_utc(row.try_get("created_at")?)
                .map_err(|_| Error::invalid("Invalid stored timestamp"))?,
        };
        let url = self
            .state
            .supervisor
            .base
            .join("/internal/v1/user-operations")
            .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
        let mut headers = http::HeaderMap::new();
        self.state
            .supervisor
            .tokens
            .bearer_auth_for(
                &mut headers,
                "labweaver-supervisor",
                &std::collections::BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| Error::unavailable("Supervisor projection authentication failed"))?;
        let response = self
            .state
            .supervisor
            .http
            .post(url)
            .headers(headers)
            .json(&event)
            .send()
            .await
            .map_err(|_| Error::unavailable("Supervisor operation projection failed"))?;
        let http_status = response.status();
        if !http_status.is_success() {
            let problem: Value = response.json().await.unwrap_or(Value::Null);
            let code = problem["diagnosticCode"]
                .as_str()
                .filter(|code| contracts::diagnostic::PLATFORM_DIAGNOSTICS.contains(code))
                .unwrap_or("cluster_unavailable");
            return Err(Error::new(
                http_status,
                code,
                problem["detail"]
                    .as_str()
                    .unwrap_or("Supervisor rejected operation projection"),
            ));
        }
        sqlx::query("UPDATE workspace.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2")
            .bind(operation)
            .bind(status)
            .execute(&self.state.store.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::resource::{VmResourceSpec, VmSharedDirectory};

    #[test]
    fn vm_project_directory_is_a_resource_mount_and_cannot_be_shadowed()
    -> Result<(), Box<dyn std::error::Error>> {
        let data = Uuid::now_v7();
        let project = Uuid::now_v7();
        let mut spec = json!({
            "imageId": Uuid::now_v7(), "cpu": 1, "memory": "1Gi",
            "systemDiskGiB": 10, "egressPolicy": "none",
            "sharedDirectories": [{"resourceId": data, "mountPath": "/data"}]
        });
        Worker::mount(ResourceKind::Vm, &mut spec, project, "/workspace", true)?;
        let error = Worker::mount(ResourceKind::Vm, &mut spec, data, "/workspace", true)
            .err().ok_or("a template shadowed the managed VM mount")?;
        assert_eq!(error.status, http::StatusCode::CONFLICT);
        let decoded: VmResourceSpec = serde_json::from_value(spec)?;
        assert_eq!(
            decoded.shared_directories,
            vec![
                VmSharedDirectory { resource_id: data, mount_path: "/data".into() },
                VmSharedDirectory { resource_id: project, mount_path: "/workspace".into() },
            ]
        );
        Ok(())
    }
}
