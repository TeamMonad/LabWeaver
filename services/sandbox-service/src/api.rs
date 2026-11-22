//! REST entrypoints; MCP calls these same authenticated application handlers.
use crate::{
    Error,
    profiles::Profiles,
    store::Store,
    upstream::{Actor, Upstream},
};
use auth::{
    ServiceTokenVerifier,
    caller::{CallerTokenVerifier, VerifiedCaller},
};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{MatchedPath, OriginalUri, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use contracts::{
    platform::{EffectiveProjectRole, ListQuery},
    sandbox::{CreateSandbox, SandboxStatus, WaitQuery},
};
use persistence::mutation::MutationResponse;
use resource_client::{Authorization, ResourceClient};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub profiles: Profiles,
    pub callers: CallerTokenVerifier,
    pub services: ServiceTokenVerifier,
    pub interactive_clients: BTreeSet<String>,
    pub resource_services: BTreeSet<String>,
    pub supervisor: Upstream,
    pub resource: ResourceClient,
    /// Service-only calls to Resource internal routes (profile validation, builtin images).
    pub resource_internal: Upstream,
    pub default_cluster_id: Uuid,
    pub issuer: String,
    pub public_base: url::Url,
    /// In-cluster URL the access-gateway uses; its authority is an allowed MCP Host.
    pub internal_base: url::Url,
}
#[derive(Clone)]
pub struct Context {
    pub actor: Actor,
    pub caller: VerifiedCaller,
    pub original: HeaderMap,
}
/// What a request does to a sandbox session; the levels match Resource's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    /// Read sessions, executions, files, artifacts and operations.
    View,
    /// Use what exists: execute, cancel executions, write files, open terminals.
    Operate,
    /// Create, delete, renew, publish artifacts and every other session change.
    Mutate,
}
/// Effective-role gate (the Supervisor project read's `access.role`): viewers
/// only read; organization administrators also operate but never mutate.
pub fn permits(role: EffectiveProjectRole, access: Access) -> Result<(), Error> {
    let allowed = match role {
        EffectiveProjectRole::Owner
        | EffectiveProjectRole::Editor
        | EffectiveProjectRole::PlatformAdmin => true,
        EffectiveProjectRole::OrgAdmin => access != Access::Mutate,
        EffectiveProjectRole::Viewer => access == Access::View,
    };
    if allowed {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
/// Level of a request the generic proxy forwards to Resource, by route template.
/// Writes not listed as operating fall to `Mutate`, so a new proxied route fails closed.
fn proxy_access(method: &Method, route: &str) -> Access {
    if *method == Method::GET {
        return Access::View;
    }
    match (method.as_str(), route) {
        ("PUT", "/api/v1/sandboxes/{id}/files") | ("POST", "/api/v1/sandboxes/{id}/terminals") => {
            Access::Operate
        }
        _ => Access::Mutate,
    }
}
pub fn rest_router(state: Arc<ApiState>) -> Router {
    rest_routes(state.clone()).with_state(state)
}
fn rest_routes(state: Arc<ApiState>) -> Router<Arc<ApiState>> {
    Router::new()
        .route(
            "/api/v1/sandbox-profiles",
            get(list_profiles).post(create_profile),
        )
        .route(
            "/api/v1/sandbox-profiles/{name}",
            get(get_profile)
                .patch(update_profile)
                .delete(delete_profile),
        )
        .route(
            "/api/v1/sandboxes",
            get(list_sandboxes).post(create_sandbox),
        )
        .route(
            "/api/v1/sandboxes/{id}",
            get(get_sandbox).delete(delete_sandbox),
        )
        .route("/api/v1/sandboxes/{id}/renew", post(renew_sandbox))
        .route(
            "/api/v1/sandboxes/{id}/executions",
            get(list_executions).post(execute),
        )
        .route(
            "/api/v1/sandboxes/{id}/executions/{executionId}",
            get(get_execution),
        )
        .route(
            "/api/v1/sandboxes/{id}/executions/{executionId}/events",
            get(proxy),
        )
        .route(
            "/api/v1/sandboxes/{id}/executions/{executionId}/cancel",
            post(cancel_execution),
        )
        .route("/api/v1/sandboxes/{id}/files", get(proxy).put(proxy))
        .route(
            "/api/v1/sandboxes/{id}/artifacts",
            get(list_artifacts).post(proxy),
        )
        .route("/api/v1/sandboxes/{id}/terminals", post(proxy))
        .route("/api/v1/artifacts/{artifactId}", get(proxy))
        .route("/api/v1/artifacts/{artifactId}/download", get(proxy))
        .route("/api/v1/sandbox-usage", get(crate::usage::member))
        .route("/api/v1/admin/sandbox-usage", get(crate::usage::admin))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}
pub fn router(state: Arc<ApiState>) -> Router {
    let mcp = crate::mcp::service(&state)
        .layer(middleware::from_fn_with_state(state.clone(), authenticate));
    rest_routes(state.clone())
        .route("/api/v1/sandboxes/operations/{id}", get(get_operation))
        .route(
            "/internal/v1/sandboxes/{id}/activity",
            post(terminal_activity),
        )
        .route_service("/mcp/sandbox", mcp)
        .route(
            "/.well-known/oauth-protected-resource/mcp/sandbox",
            get(metadata),
        )
        .route("/.well-known/oauth-protected-resource", get(metadata))
        .route(
            "/healthz",
            get(|| async { Json(json!({"service":"sandbox-service","status":"ok"})) }),
        )
        .with_state(state)
}
async fn authenticate(
    State(state): State<Arc<ApiState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let context = match state.context(request.headers()).await {
        Ok(context) => context,
        Err(error) => {
            let unauthorized = error.status == StatusCode::UNAUTHORIZED;
            let mut response = error.into_response();
            if unauthorized && request.uri().path() == "/mcp/sandbox" {
                let metadata = state
                    .public_base
                    .join("/.well-known/oauth-protected-resource/mcp/sandbox")
                    .map_err(|_| Error::invalid("Invalid public base"))?;
                let challenge = format!("Bearer resource_metadata=\"{metadata}\"");
                response.headers_mut().insert(
                    http::header::WWW_AUTHENTICATE,
                    http::HeaderValue::from_str(&challenge)
                        .map_err(|_| Error::invalid("Invalid metadata URL"))?,
                );
            }
            return Ok(response);
        }
    };
    request.extensions_mut().insert(context);
    let response = next.run(request).await;
    if matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
    ) && response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/problem+json")
    {
        return Ok(
            Error::invalid("Request path, query or JSON violates the contract").into_response(),
        );
    }
    Ok(response)
}
impl ApiState {
    pub async fn context(&self, headers: &HeaderMap) -> Result<Context, Error> {
        let caller = if headers.contains_key(auth::caller::CALLER_TOKEN) {
            self.callers
                .authenticate_forwarded(&self.services, headers)
                .await
                .map(|(_, c)| c)
        } else {
            self.callers.authenticate(headers).await
        }
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "A valid access token is required",
            )
        })?;
        let consumer = if self.interactive_clients.contains(caller.client_id()) {
            None
        } else {
            let headers = self.supervisor.headers(&caller, headers).await?;
            Some(serde_json::from_value(
                self.supervisor
                    .json(Method::GET, "/internal/v1/consumer", headers, None)
                    .await?,
            )?)
        };
        let actor = Actor::from_caller(&caller, consumer, headers)?;
        Ok(Context {
            actor,
            caller,
            original: headers.clone(),
        })
    }
    /// The caller's Supervisor project view once its effective role permits `access`.
    /// Consumer-mapped callers are bound by their session binding and consumer
    /// settings; platform administrators hold every level.
    pub async fn project(&self, c: &Context, id: Uuid, access: Access) -> Result<Value, Error> {
        let headers = self.supervisor.headers(&c.caller, &c.original).await?;
        let project = self
            .supervisor
            .json(
                Method::GET,
                &format!("/api/v1/projects/{id}"),
                headers,
                None,
            )
            .await?;
        if !c.actor.admin && c.actor.consumer.is_none() {
            let role = serde_json::from_value(project["access"]["role"].clone())
                .map_err(|_| Error::forbidden())?;
            permits(role, access)?;
        }
        Ok(project)
    }
    pub async fn authorized(
        &self,
        c: &Context,
        id: Uuid,
        access: Access,
    ) -> Result<contracts::sandbox::Sandbox, Error> {
        let sandbox = self.store.get(id).await?;
        if c.actor.consumer.is_some() {
            let row=sqlx::query("SELECT binding_consumer,binding_tenant,subject_id FROM sandbox.sessions WHERE id=$1").bind(id).fetch_one(&self.store.pool).await?;
            if row.try_get::<String, _>("binding_consumer")? != c.actor.consumer_key
                || row.try_get::<String, _>("binding_tenant")? != c.actor.tenant
                || row.try_get::<String, _>("subject_id")? != c.actor.subject
            {
                return Err(Error::not_found());
            }
        }
        self.project(c, sandbox.project_id, access).await?;
        Ok(sandbox)
    }
    async fn resource_request(
        &self,
        c: &Context,
        method: Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, Error> {
        let mut request = self
            .resource
            .request(method, path, Authorization::Caller(&c.caller))
            .await?;
        for name in [auth::caller::TENANT, auth::caller::SUBJECT] {
            if let Some(value) = c.original.get(name) {
                request = request.header(name, value);
            }
        }
        Ok(request)
    }
}
pub fn key(headers: &HeaderMap) -> Result<&str, Error> {
    if headers.get_all("Idempotency-Key").iter().count() != 1 {
        return Err(Error::invalid("Idempotency-Key is required"));
    }
    headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .ok_or_else(|| Error::invalid("Invalid Idempotency-Key"))
}
fn response(value: MutationResponse) -> Result<Response, Error> {
    let status =
        StatusCode::from_u16(value.status).map_err(|_| Error::invalid("Invalid stored status"))?;
    if status == StatusCode::NO_CONTENT {
        return Ok(status.into_response());
    }
    Ok((status, Json(value.body)).into_response())
}
fn if_match(h: &HeaderMap) -> Result<u64, Error> {
    h.get("If-Match")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim_matches('"').parse().ok())
        .ok_or_else(|| Error::invalid("If-Match revision is required"))
}
async fn list_profiles(
    State(s): State<Arc<ApiState>>,
    Query(q): Query<ListQuery>,
) -> Result<Json<contracts::platform::Page<contracts::sandbox::SandboxProfile>>, Error> {
    Ok(Json(s.profiles.list(&q).await?))
}
async fn get_profile(
    State(s): State<Arc<ApiState>>,
    Path(name): Path<String>,
) -> Result<Json<contracts::sandbox::SandboxProfile>, Error> {
    Ok(Json(s.profiles.get(&name).await?))
}
async fn create_profile(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    if !c.actor.admin {
        return Err(Error::forbidden());
    }
    response(
        s.profiles
            .change(
                &c.actor.scope,
                &c.actor.subject,
                &c.actor.issuer,
                &c.actor.client_id,
                key(&h)?,
                None,
                None,
                &body,
                async |profile| {
                    crate::profiles::validate_with_resource(&s.resource_internal, profile).await
                },
            )
            .await?,
    )
}
async fn update_profile(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(name): Path<String>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    if !c.actor.admin {
        return Err(Error::forbidden());
    }
    let revision = if_match(&h)?;
    response(
        s.profiles
            .change(
                &c.actor.scope,
                &c.actor.subject,
                &c.actor.issuer,
                &c.actor.client_id,
                key(&h)?,
                Some(&name),
                Some(revision),
                &body,
                async |profile| {
                    crate::profiles::validate_with_resource(&s.resource_internal, profile).await
                },
            )
            .await?,
    )
}
async fn delete_profile(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(name): Path<String>,
    h: HeaderMap,
) -> Result<Response, Error> {
    if !c.actor.admin {
        return Err(Error::forbidden());
    }
    let revision = if_match(&h)?;
    response(
        s.profiles
            .delete(
                &c.actor.scope,
                &c.actor.subject,
                &c.actor.issuer,
                &c.actor.client_id,
                key(&h)?,
                &name,
                revision,
            )
            .await?,
    )
}
async fn create_sandbox(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Query(wait): Query<WaitQuery>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    let wait = wait.seconds(0).map_err(Error::invalid)?;
    let request: CreateSandbox = serde_json::from_value(body.clone())?;
    let profile = s.profiles.get(&request.profile).await?;
    let project = if c.actor.consumer.is_some() {
        let mut headers = s.supervisor.headers(&c.caller, &c.original).await?;
        headers.insert(
            "Idempotency-Key",
            http::HeaderValue::from_str(&format!("resolve-{}", Uuid::now_v7()))
                .map_err(|_| Error::invalid("Invalid key"))?,
        );
        let project = s
            .supervisor
            .json(
                Method::POST,
                "/internal/v1/external-subjects/resolve",
                headers,
                None,
            )
            .await?;
        if request
            .project_id
            .is_some_and(|id| Some(id.to_string()) != project["id"].as_str().map(str::to_owned))
        {
            return Err(Error::forbidden());
        }
        project
    } else {
        s.project(
            &c,
            request
                .project_id
                .ok_or_else(|| Error::invalid("projectId is required for interactive callers"))?,
            Access::Mutate,
        )
        .await?
    };
    let project_id = serde_json::from_value(project["id"].clone())?;
    let billing = serde_json::from_value(project["billingProjectId"].clone())?;
    let cluster = request.cluster_id.unwrap_or_else(|| {
        c.actor
            .consumer
            .as_ref()
            .map_or(s.default_cluster_id, |v| v.settings.default_cluster_id)
    });
    if c.actor
        .consumer
        .as_ref()
        .is_some_and(|v| !v.settings.allowed_profiles.contains(&profile.name))
    {
        return Err(Error::forbidden());
    }
    let mut accepted = s
        .store
        .create(
            &c.actor,
            key(&h)?,
            &body,
            &request,
            project_id,
            billing,
            cluster,
            &profile,
        )
        .await?;
    if wait > 0 && accepted.status == 202 {
        let id: Uuid = serde_json::from_value(accepted.body["sandboxId"].clone())?;
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(u64::from(wait));
        loop {
            let value = s.store.get(id).await?;
            if value.status != SandboxStatus::Creating || tokio::time::Instant::now() >= end {
                accepted.body = serde_json::to_value(value)?;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    response(accepted)
}
async fn get_sandbox(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<contracts::sandbox::Sandbox>, Error> {
    let mut sandbox = s.authorized(&c, id, Access::View).await?;
    if let Some(resource) = sandbox.resource_id {
        let observed = s
            .resource_request(&c, Method::GET, &format!("/api/v1/resources/{resource}"))
            .await?
            .send()
            .await;
        if let Ok(response) = observed
            && let Ok(observed) =
                ResourceClient::decode::<contracts::resource::Resource>(response).await
        {
            sandbox.resource_status = serde_json::to_value(observed.status)?
                .as_str()
                .unwrap_or("unknown")
                .into();
            sandbox.observed_at = observed.last_observed_at;
        }
    }
    Ok(Json(sandbox))
}
async fn list_sandboxes(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Query(q): Query<contracts::sandbox::SandboxListQuery>,
) -> Result<Json<contracts::platform::Page<contracts::sandbox::Sandbox>>, Error> {
    let mut projects = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut path = url::Url::parse("https://query.invalid/api/v1/projects")
            .map_err(|_| Error::invalid("Invalid query"))?;
        {
            let mut query = path.query_pairs_mut();
            query.append_pair("limit", "200");
            if let Some(cursor) = &cursor {
                query.append_pair("cursor", cursor);
            }
        }
        let headers = s.supervisor.headers(&c.caller, &c.original).await?;
        let page = s
            .supervisor
            .json(
                Method::GET,
                &format!("{}?{}", path.path(), path.query().unwrap_or("")),
                headers,
                None,
            )
            .await?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| Error::invalid("Invalid project page"))?;
        for project in items {
            projects.push(serde_json::from_value(project["id"].clone())?);
        }
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(Json(s.store.list(&c.actor, &projects, &q).await?))
}
async fn delete_sandbox(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    s.authorized(&c, id, Access::Mutate).await?;
    response(
        s.store
            .mutate(&c.actor, id, key(&h)?, "deleteSandbox", &Value::Null)
            .await?,
    )
}
async fn renew_sandbox(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    s.authorized(&c, id, Access::Mutate).await?;
    response(
        s.store
            .mutate(&c.actor, id, key(&h)?, "renewSandbox", &body)
            .await?,
    )
}
async fn execute(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(wait): Query<WaitQuery>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    let wait = wait.seconds(0).map_err(Error::invalid)?;
    let sandbox = s.authorized(&c, id, Access::Operate).await?;
    let request: contracts::resource::CreateExecution = serde_json::from_value(body.clone())?;
    if request.argv.is_some() == request.shell.is_some()
        || request.argv.as_ref().is_some_and(Vec::is_empty)
        || request.timeout_seconds == 0
        || request.timeout_seconds > u64::from(sandbox.effective_profile.max_timeout_seconds)
    {
        return Err(Error::invalid(
            "Specify nonempty argv or explicit shell, and timeout within the profile limit",
        ));
    }
    let mut accepted = s
        .store
        .mutate(&c.actor, id, key(&h)?, "executeSandbox", &body)
        .await?;
    let execution: Uuid = serde_json::from_value(accepted.body["executionId"].clone())?;
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(u64::from(wait));
    if wait == 0 {
        return response(accepted);
    }
    loop {
        let value = execution_value(&s, id, execution).await?;
        if !matches!(value["state"].as_str(), Some("queued" | "running"))
            || tokio::time::Instant::now() >= end
        {
            accepted.body = value;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    response(accepted)
}
async fn execution_value(s: &ApiState, id: Uuid, execution: Uuid) -> Result<Value, Error> {
    let row=sqlx::query("SELECT result,request,status FROM sandbox.execution_bindings WHERE sandbox_id=$1 AND execution_id=$2").bind(id).bind(execution).fetch_optional(&s.store.pool).await?.ok_or_else(Error::not_found)?;
    Ok(row.try_get::<Option<Value>, _>("result")?.unwrap_or_else(
        || json!({"executionId":execution,"state":"queued","outputAvailable":true}),
    ))
}
async fn get_execution(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path((id, execution)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, Error> {
    let sandbox = s.authorized(&c, id, Access::View).await?;
    let mut value = execution_value(&s, id, execution).await?;
    if matches!(sandbox.status, SandboxStatus::Deleted) {
        value["outputAvailable"] = json!(false);
    }
    if sandbox.status != SandboxStatus::Deleted
        && let Some(resource) = sandbox.resource_id
        && !matches!(
            value["state"].as_str(),
            Some("queued" | "failed" | "cancelled")
        )
    {
        value = ResourceClient::decode(
            s.resource_request(
                &c,
                Method::GET,
                &format!("/api/v1/resources/{resource}/executions/{execution}"),
            )
            .await?
            .send()
            .await?,
        )
        .await?;
    }
    Ok(Json(value))
}
async fn list_executions(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, Error> {
    s.authorized(&c, id, Access::View).await?;
    let limit = q.limit().map_err(Error::invalid)?;
    let cursor = q
        .cursor
        .as_deref()
        .map(persistence::mutation::decode_position)
        .transpose()?;
    let rows=sqlx::query("SELECT execution_id,created_at,result FROM sandbox.execution_bindings WHERE sandbox_id=$1 AND ($2::timestamptz IS NULL OR (created_at,execution_id)<($2,$3)) ORDER BY created_at DESC,execution_id DESC LIMIT $4").bind(id).bind(cursor.as_ref().map(|p|p.created_at.get())).bind(cursor.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&s.store.pool).await?;
    let mut items = Vec::new();
    for row in rows.iter().take(usize::from(limit)) {
        let execution: Uuid = row.try_get("execution_id")?;
        items.push(execution_value(&s, id, execution).await?);
    }
    let next = if rows.len() > usize::from(limit) {
        let row = &rows[usize::from(limit) - 1];
        Some(persistence::mutation::encode_position(
            &contracts::platform::PagePosition {
                id: row.try_get("execution_id")?,
                created_at: crate::store::timestamp(row.try_get("created_at")?)?,
            },
        )?)
    } else {
        None
    };
    Ok(Json(json!({"items":items,"nextCursor":next})))
}
async fn cancel_execution(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path((id, execution)): Path<(Uuid, Uuid)>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Error> {
    s.authorized(&c, id, Access::Operate).await?;
    let key = key(&h)?;
    s.store
        .cancel_queued(&c.actor, id, execution, key, &body)
        .await
        .map(response)?
}
async fn list_artifacts(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, Error> {
    s.authorized(&c, id, Access::View).await?;
    let limit = q.limit().map_err(Error::invalid)?;
    let cursor = q
        .cursor
        .as_deref()
        .map(persistence::mutation::decode_position)
        .transpose()?;
    let rows=sqlx::query("SELECT artifact_id,created_at FROM sandbox.artifact_bindings WHERE sandbox_id=$1 AND ($2::timestamptz IS NULL OR (created_at,artifact_id)<($2,$3)) ORDER BY created_at DESC,artifact_id DESC LIMIT $4").bind(id).bind(cursor.as_ref().map(|p|p.created_at.get())).bind(cursor.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&s.store.pool).await?;
    let mut items = Vec::new();
    for row in rows.iter().take(usize::from(limit)) {
        let artifact: Uuid = row.try_get("artifact_id")?;
        let request = s
            .resource_request(&c, Method::GET, &format!("/api/v1/artifacts/{artifact}"))
            .await?;
        let response = request.send().await?;
        // Artifacts deleted through Resource stay bound to the session; they are gone, not an error.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        items.push(ResourceClient::decode::<Value>(response).await?);
    }
    let next = if rows.len() > usize::from(limit) {
        let row = &rows[usize::from(limit) - 1];
        Some(persistence::mutation::encode_position(
            &contracts::platform::PagePosition {
                id: row.try_get("artifact_id")?,
                created_at: crate::store::timestamp(row.try_get("created_at")?)?,
            },
        )?)
    } else {
        None
    };
    Ok(Json(json!({"items":items,"nextCursor":next})))
}
async fn proxy(
    State(s): State<Arc<ApiState>>,
    Extension(c): Extension<Context>,
    Path(params): Path<HashMap<String, String>>,
    route: MatchedPath,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Result<Response, Error> {
    let method = request.method().clone();
    let mutation = method != Method::GET;
    let mut target = uri.path().to_owned();
    let mut sandbox_id = None;
    if let Some(id) = params.get("id") {
        let id = Uuid::parse_str(id).map_err(|_| Error::invalid("Invalid sandbox ID"))?;
        let sandbox = s
            .authorized(&c, id, proxy_access(&method, route.as_str()))
            .await?;
        sandbox_id = Some(id);
        if sandbox.status == SandboxStatus::Deleted && uri.path().contains("/events") {
            return Err(Error::new(
                StatusCode::GONE,
                "not_found",
                "Execution output was released with the sandbox volume",
            ));
        }
        if mutation && sandbox.status != SandboxStatus::Ready {
            return Err(Error::conflict("Sandbox must be ready for this action"));
        }
        let resource = sandbox
            .resource_id
            .ok_or_else(|| Error::conflict("Resource is not yet created"))?;
        target = target.replacen(
            &format!("/api/v1/sandboxes/{id}"),
            &format!("/api/v1/resources/{resource}"),
            1,
        );
    }
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut upstream = s
        .resource
        .request(method.clone(), &target, Authorization::Caller(&c.caller))
        .await?;
    for name in [
        "Idempotency-Key",
        "If-Match",
        "Content-Type",
        "Last-Event-ID",
        "Range",
    ] {
        if let Some(value) = request.headers().get(name) {
            upstream = upstream.header(name, value);
        }
    }
    for name in [auth::caller::TENANT, auth::caller::SUBJECT] {
        if let Some(value) = c.original.get(name) {
            upstream = upstream.header(name, value);
        }
    }
    if mutation {
        key(request.headers())?;
        upstream = upstream.body(reqwest::Body::wrap_stream(
            request.into_body().into_data_stream(),
        ));
    }
    let response = upstream.send().await?;
    let status = response.status();
    let headers = response.headers().clone();
    // Every user interaction proxied to the sandbox's Resource restarts the idle window:
    // file reads/writes, artifact publishing and terminal opening. Execution event streams
    // follow output automatically and do not count.
    if status.is_success()
        && (mutation || uri.path().ends_with("/files"))
        && let Some(id) = sandbox_id
    {
        s.store.activity(id).await?;
    }
    if method == Method::POST && uri.path().ends_with("/artifacts") && status.is_success() {
        let body: Value = response.json().await?;
        if let Some(id) = sandbox_id {
            for artifact in body["items"]
                .as_array()
                .ok_or_else(|| Error::invalid("Invalid artifact response"))?
            {
                let artifact: Uuid = serde_json::from_value(artifact["artifactId"].clone())?;
                sqlx::query("INSERT INTO sandbox.artifact_bindings(sandbox_id,artifact_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(id).bind(artifact).execute(&s.store.pool).await?;
            }
        }
        return Ok((status, Json(body)).into_response());
    }
    let mut result = Response::new(Body::from_stream(response.bytes_stream()));
    *result.status_mut() = status;
    for name in [
        "content-type",
        "content-length",
        "etag",
        "location",
        "cache-control",
        "content-disposition",
        "content-range",
    ] {
        if let Some(value) = headers.get(name) {
            result.headers_mut().insert(name, value.clone());
        }
    }
    Ok(result)
}
async fn get_operation(
    State(s): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let operation = s.store.operation(id).await?;
    if !h.contains_key(auth::caller::CALLER_TOKEN)
        && let Ok(identity) = s.services.authenticate_with_permission(&h, "invoke").await
        && s.resource_services.contains(&identity.client_id)
    {
        return Ok(Json(operation));
    }
    let c = s.context(&h).await?;
    if let Some(project) = operation["projectId"].as_str() {
        let id = Uuid::parse_str(project).map_err(|_| Error::not_found())?;
        s.project(&c, id, Access::View).await?;
    } else if !c.actor.admin {
        return Err(Error::not_found());
    }
    Ok(Json(operation))
}
async fn terminal_activity(
    State(s): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<StatusCode, Error> {
    let identity = s
        .services
        .authenticate_with_permission(&h, "invoke")
        .await
        .map_err(|_| Error::forbidden())?;
    if !s.resource_services.contains(&identity.client_id) {
        return Err(Error::forbidden());
    }
    sqlx::query("UPDATE sandbox.sessions SET last_activity_at=date_trunc('milliseconds',clock_timestamp()),idle_expires_at=LEAST(max_expires_at,date_trunc('milliseconds',clock_timestamp())+idle_timeout_seconds*interval '1 second') WHERE id=$1 AND status='ready' AND last_activity_at<=clock_timestamp()-GREATEST(1,LEAST(60,idle_timeout_seconds/3))*interval '1 second'").bind(id).execute(&s.store.pool).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn metadata(State(s): State<Arc<ApiState>>) -> Json<Value> {
    Json(
        json!({"resource":s.public_base.join("/mcp/sandbox").map_or_else(|_|String::new(),|u|u.to_string()),"authorization_servers":[s.issuer],"bearer_methods_supported":["header"],"resource_name":"LabWeaver Sandbox"}),
    )
}
#[cfg(test)]
mod access_tests {
    use super::{Access, permits, proxy_access};
    use axum::http::{Method, StatusCode};
    use contracts::platform::EffectiveProjectRole as Role;
    #[test]
    fn effective_roles_follow_the_permission_table() {
        let table = [
            (Role::Owner, [true, true, true]),
            (Role::Editor, [true, true, true]),
            (Role::PlatformAdmin, [true, true, true]),
            (Role::OrgAdmin, [true, true, false]),
            (Role::Viewer, [true, false, false]),
        ];
        for (role, expected) in table {
            for (access, allowed) in [Access::View, Access::Operate, Access::Mutate]
                .into_iter()
                .zip(expected)
            {
                let result = permits(role, access);
                assert_eq!(result.is_ok(), allowed, "{role:?} {access:?}");
                if let Err(error) = result {
                    assert_eq!(error.status, StatusCode::FORBIDDEN);
                }
            }
        }
    }
    /// Every proxied route (method + template as registered in `rest_routes`), plus
    /// unregistered writes on those templates, which must fail closed.
    #[test]
    fn proxied_routes_classify_by_method_and_template() {
        let events = "/api/v1/sandboxes/{id}/executions/{executionId}/events";
        let files = "/api/v1/sandboxes/{id}/files";
        let artifacts = "/api/v1/sandboxes/{id}/artifacts";
        let terminals = "/api/v1/sandboxes/{id}/terminals";
        let table = [
            (Method::GET, events, Access::View),
            (Method::GET, files, Access::View),
            (Method::GET, "/api/v1/artifacts/{artifactId}", Access::View),
            (
                Method::GET,
                "/api/v1/artifacts/{artifactId}/download",
                Access::View,
            ),
            (Method::PUT, files, Access::Operate),
            (Method::POST, terminals, Access::Operate),
            (Method::POST, artifacts, Access::Mutate),
            (Method::DELETE, files, Access::Mutate),
            (Method::PATCH, terminals, Access::Mutate),
            (Method::PUT, artifacts, Access::Mutate),
            (Method::POST, events, Access::Mutate),
        ];
        for (method, route, expected) in table {
            assert_eq!(proxy_access(&method, route), expected, "{method} {route}");
        }
    }
}
