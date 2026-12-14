//! Workspace public and service-authenticated REST endpoints.
use crate::{
    Error,
    store::{Actor, Step, Store, accepted},
    template,
    upstream::Supervisor,
};
use crate::{pi_api::*, templates_api::*};
use auth::{
    ServiceTokenVerifier,
    caller::{CallerTokenVerifier, VerifiedCaller},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use contracts::{
    platform::{ListQuery, Page},
    resource::{CreateResource, OwnerService, ResourceKind, ResourceOwner, VolumeBacking},
    workspace::*,
};
use http::{HeaderMap, StatusCode};
use persistence::mutation::{MutationResponse, MutationScope};
use resource_client::{Authorization, ResourceClient};
use serde_json::{Value, json};
use sqlx::Row;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
mod batch;
mod resources;
mod workspaces;
use batch::*;
use resources::*;
use workspaces::*;
pub(crate) use workspaces::{binding_order, check_placement, create_step};
#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub supervisor: Supervisor,
    pub resource: ResourceClient,
    pub callers: CallerTokenVerifier,
    pub services: ServiceTokenVerifier,
    pub continuation_sources: BTreeMap<String, url::Url>,
    pub resource_client_id: String,
    pub pi_profile: contracts::resource::ContainerProfile,
    pub public_base: url::Url,
    pub issuer: String,
}
#[derive(Clone)]
pub struct Context {
    pub actor: Actor,
    pub caller: Option<VerifiedCaller>,
    pub continuation_project: Option<Uuid>,
    pub restricted_workspace: Option<Uuid>,
    pub admin: bool,
    pub continuation: Value,
    pub source_client: Option<String>,
    pub source_operation: Option<Uuid>,
}
pub struct MutationJson(pub Value);
impl<S: Send + Sync> axum::extract::FromRequest<S> for MutationJson {
    type Rejection = Error;
    async fn from_request(request: Request, state: &S) -> Result<Self, Error> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| Error::invalid("JSON body is unavailable or exceeds the limit"))?;
        Ok(Self(contracts::parse_strict_json(&bytes).map_err(
            |_| Error::invalid("Invalid or duplicate-key JSON body"),
        )?))
    }
}
pub struct EmptyMutation;
impl<S: Send + Sync> axum::extract::FromRequest<S> for EmptyMutation {
    type Rejection = Error;
    async fn from_request(request: Request, state: &S) -> Result<Self, Error> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| Error::invalid("Unexpected mutation body"))?;
        if !bytes.is_empty()
            && contracts::parse_strict_json::<Value>(&bytes)
                .map_err(|_| Error::invalid("Invalid mutation body"))?
                != Value::Null
        {
            return Err(Error::invalid("This mutation does not accept a body"));
        }
        Ok(Self)
    }
}
pub fn router(state: Arc<ApiState>) -> Router {
    let rest = rest_router(state.clone());
    let resource = format!(
        "{}/mcp/workspaces",
        state.public_base.as_str().trim_end_matches('/')
    );
    let issuer = state.issuer.clone();
    rest.clone().nest("/mcp/workspaces",crate::mcp::service(rest,state.clone(),&state.public_base))
        .route("/.well-known/oauth-protected-resource/mcp/workspaces",get(move||{let resource=resource.clone();let issuer=issuer.clone();async move{Json(json!({"resource":resource,"authorization_servers":[issuer],"bearer_methods_supported":["header"]}))}}))
}
fn rest_router(state: Arc<ApiState>) -> Router {
    let public = Router::new()
        .route(
            "/api/v1/workspaces",
            get(list_workspaces).post(create_workspace),
        )
        .route(
            "/api/v1/workspaces/{id}",
            get(get_workspace)
                .patch(update_workspace)
                .delete(delete_workspace),
        )
        .route("/api/v1/workspaces/{id}/start", post(start_workspace))
        .route("/api/v1/workspaces/{id}/stop", post(stop_workspace))
        .route("/api/v1/workspaces/{id}/resources", post(add_resource))
        .route(
            "/api/v1/workspaces/{id}/resources/{resourceId}",
            axum::routing::patch(patch_resource).delete(delete_resource),
        )
        .route(
            "/api/v1/workspaces/{id}/resources/{resourceId}/manifest",
            get(get_manifest).put(put_manifest),
        )
        .route(
            "/api/v1/workspaces/{id}/resources/{resourceId}/start",
            post(start_resource),
        )
        .route(
            "/api/v1/workspaces/{id}/resources/{resourceId}/stop",
            post(stop_resource),
        )
        .route(
            "/api/v1/workspaces/{id}/resources/{resourceId}/cancel",
            post(cancel_task),
        )
        .route(
            "/api/v1/workspaces/{id}/upgrade-preview",
            post(preview_upgrade),
        )
        .route("/api/v1/workspaces/{id}/upgrade", post(upgrade))
        .route("/api/v1/workspaces/operations/{id}", get(get_operation))
        .route(
            "/api/v1/workspaces/operations/{id}/retry",
            post(retry_operation),
        )
        .route(
            "/api/v1/templates",
            get(list_templates).post(create_template),
        )
        .route(
            "/api/v1/templates/{id}/versions",
            post(create_template_version),
        )
        .route(
            "/api/v1/templates/{id}/versions/{version}",
            get(get_template_version),
        )
        .route(
            "/api/v1/templates/{id}/versions/{version}/export",
            get(export_template),
        )
        .route(
            "/api/v1/workspaces/{id}/pi-sessions",
            get(list_pi_sessions).post(create_pi_session),
        )
        .route(
            "/api/v1/pi-sessions/{id}",
            get(get_pi_session).delete(delete_pi_session),
        )
        .route("/api/v1/pi-sessions/{id}/resume", post(resume_pi_session))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    public
        .route(
            "/internal/v1/templates/{id}/routing-sample",
            get(crate::routing_sample::template_proof),
        )
        .route(
            "/internal/v1/workspaces/{id}/routing-sample",
            get(crate::routing_sample::workspace_proof),
        )
        .route(
            "/internal/v1/workspaces/operations/{id}",
            get(internal_operation),
        )
        .route(
            "/internal/v1/workspaces/{id}/pi-sessions/{session}",
            get(internal_pi_binding),
        )
        .route(
            "/healthz",
            get(|| async { Json(json!({"service":"workspace-service","status":"ok"})) }),
        )
        .with_state(state)
}
async fn authenticate(
    State(state): State<Arc<ApiState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let headers = request.headers();
    let context = if let Some(operation) = headers.get("x-labweaver-on-behalf-of-operation") {
        let identity = state
            .services
            .authenticate_with_permission(headers, "invoke")
            .await
            .map_err(|_| unauthenticated())?;
        if identity.client_id != "labweaver-experiment"
            || headers.contains_key(auth::caller::CALLER_TOKEN)
        {
            return Err(Error::forbidden());
        }
        let operation: Uuid = operation
            .to_str()
            .map_err(|_| Error::invalid("Invalid continuation ID"))?
            .parse()
            .map_err(|_| Error::invalid("Invalid continuation ID"))?;
        let value: Value = state
            .experiment_get(&format!("/api/v1/experiments/operations/{operation}"), None)
            .await?;
        if value["operationId"] != json!(operation)
            || !matches!(value["status"].as_str(), Some("accepted" | "running"))
            || !continuation_allowed(request.method(), request.uri().path(), &value)
        {
            return Err(Error::forbidden());
        }
        let text = |name: &str| {
            value[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(Error::forbidden)
        };
        let project = serde_json::from_value(value["projectId"].clone())?;
        let issuer = text("actorIssuer")?;
        let subject = text("actor")?;
        let client_id = text("clientId")?;
        Context {
            actor: Actor {
                scope: serde_json::from_value(value["scope"].clone())?,
                issuer,
                subject,
                client_id,
            },
            caller: None,
            continuation_project: Some(project),
            restricted_workspace: None,
            admin: false,
            continuation: value,
            source_client: Some(identity.client_id),
            source_operation: Some(operation),
        }
    } else {
        let caller = if headers.contains_key(auth::caller::CALLER_TOKEN) {
            state
                .callers
                .authenticate_forwarded(&state.services, headers)
                .await
                .map_err(|_| unauthenticated())?
                .1
        } else {
            state
                .callers
                .authenticate(headers)
                .await
                .map_err(|_| unauthenticated())?
        };
        auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
        let policy: contracts::platform::CallerAuthorization = state
            .supervisor
            .call::<(), _>(
                http::Method::GET,
                "/internal/v1/authorization",
                None,
                Some(&caller),
            )
            .await?;
        if caller.client_id().starts_with("lw-workspace-") {
            let workspace = policy.workspace_id.ok_or_else(Error::forbidden)?;
            let route = request.extensions().get::<axum::extract::MatchedPath>()
                .ok_or_else(Error::forbidden)?.as_str();
            if caller.client_id() != format!("lw-workspace-{}", workspace.simple())
                || !matches!((request.method().as_str(), route),
                    ("GET", "/api/v1/workspaces/{id}" | "/api/v1/workspaces/operations/{id}")
                    | ("POST", "/api/v1/workspaces/{id}/resources"
                        | "/api/v1/workspaces/{id}/resources/{resourceId}/cancel"))
            {
                return Err(Error::forbidden());
            }
        }
        let actor = Actor {
            issuer: caller.issuer.clone(),
            subject: caller.claims.sub.clone(),
            client_id: caller.client_id().to_owned(),
            scope: MutationScope::User {
                issuer: caller.issuer.clone(),
                subject: caller.claims.sub.clone(),
                client_id: caller.client_id().to_owned(),
            },
        };
        Context {
            actor,
            caller: Some(caller),
            continuation_project: None,
            restricted_workspace: policy.workspace_id,
            admin: policy.platform_admin,
            continuation: Value::Null,
            source_client: None,
            source_operation: None,
        }
    };
    request.extensions_mut().insert(context);
    Ok(next.run(request).await)
}
fn continuation_allowed(method: &http::Method, path: &str, operation: &Value) -> bool {
    let action = operation["action"].as_str();
    let reset = matches!(action, Some("experimentResetAssignment" | "experimentForceUpgrade"));
    let create = reset || matches!(action, Some("experimentCreateAssignment" | "experimentPreview"));
    let expire = action == Some("expirePreview");
    let intent = &operation["intent"];
    if method == http::Method::POST {
        return create && path == "/api/v1/workspaces" && intent["workspaceRequest"].is_object();
    }
    let Some(target) = path.strip_prefix("/api/v1/workspaces/") else {
        return false;
    };
    if let Some(id) = target.strip_prefix("operations/") {
        return method == http::Method::GET && (reset || expire)
            && intent["deleteOperationId"].as_str() == Some(id);
    }
    if method == http::Method::DELETE {
        return (expire && intent["workspaceId"].as_str() == Some(target))
            || (reset && intent["oldWorkspaceId"].as_str() == Some(target));
    }
    // The workspace handler additionally binds the ID to the assignment or
    // the persisted origin, including the first read after a lost create reply.
    method == http::Method::GET && (create || expire) && !target.contains('/')
}
#[cfg(test)]
#[test]
fn assignment_continuations_only_permit_the_bound_lifecycle() {
    use http::Method;
    let old = Uuid::now_v7();
    let current = Uuid::now_v7();
    let deletion = Uuid::now_v7();
    let mut operation = json!({
        "action":"experimentResetAssignment",
        "intent":{"workspaceRequest":{}, "oldWorkspaceId":old,
                  "workspaceId":current, "deleteOperationId":deletion}
    });
    let old_path = format!("/api/v1/workspaces/{old}");
    let path = format!("/api/v1/workspaces/{current}");
    let poll = format!("/api/v1/workspaces/operations/{deletion}");
    assert!(continuation_allowed(&Method::GET, &old_path, &operation));
    assert!(continuation_allowed(&Method::DELETE, &old_path, &operation));
    assert!(!continuation_allowed(&Method::DELETE, &path, &operation));
    assert!(continuation_allowed(&Method::GET, &poll, &operation));
    operation["action"] = json!("experimentCreateAssignment");
    assert!(continuation_allowed(&Method::POST, "/api/v1/workspaces", &operation));
    assert!(continuation_allowed(&Method::GET, &path, &operation));
    assert!(!continuation_allowed(&Method::GET, &poll, &operation));
    assert!(!continuation_allowed(&Method::GET, "/api/v1/templates", &operation));
    assert!(!continuation_allowed(&Method::DELETE, &path, &operation));
    operation["action"] = json!("expirePreview");
    assert!(continuation_allowed(&Method::DELETE, &path, &operation));
    assert!(!continuation_allowed(&Method::POST, "/api/v1/workspaces", &operation));
}
fn unauthenticated() -> Error {
    Error::new(
        StatusCode::UNAUTHORIZED,
        "unauthenticated",
        "A valid caller and service identity are required",
    )
}
pub(crate) fn caller(context: &Context) -> Result<&VerifiedCaller, Error> {
    context.caller.as_ref().ok_or_else(Error::forbidden)
}
async fn authorize(
    state: &ApiState,
    context: &Context,
    project: Uuid,
    write: bool,
) -> Result<(), Error> {
    if let Some(caller) = &context.caller {
        state.supervisor.authorize(caller, project, write).await
    } else if context.continuation_project == Some(project) {
        Ok(())
    } else {
        Err(Error::not_found())
    }
}
pub(crate) async fn workspace(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    write: bool,
) -> Result<Workspace, Error> {
    let workspace = state.store.workspace(id).await?;
    authorize(state, context, workspace.project_id, write).await?;
    if context.restricted_workspace.is_some_and(|bound| bound != id) {
        return Err(Error::not_found());
    }
    if context.restricted_workspace.is_some() && (!workspace.pi_enabled || workspace.status != "ready") {
        return Err(Error::forbidden());
    }
    if context.source_operation.is_some()
        && context.continuation["intent"]["workspaceId"] != json!(id)
        && context.continuation["intent"]["oldWorkspaceId"] != json!(id)
    {
        let matches:bool=sqlx::query_scalar("SELECT COALESCE(origin_service_client=$2 AND origin_operation_id=$3,false) FROM workspace.workspaces WHERE id=$1").bind(id).bind(&context.source_client).bind(context.source_operation).fetch_one(&state.store.pool).await?;
        if !matches {
            return Err(Error::not_found());
        }
    }
    Ok(workspace)
}
pub(crate) async fn billing(
    state: &ApiState,
    context: &Context,
    project: Uuid,
) -> Result<Uuid, Error> {
    if let Some(caller) = &context.caller {
        let access: Value = state
            .supervisor
            .call::<(), _>(
                http::Method::GET,
                &format!("/internal/v1/projects/{project}/authorization"),
                None,
                Some(caller),
            )
            .await?;
        Ok(serde_json::from_value(access["billingProjectId"].clone())?)
    } else {
        Ok(serde_json::from_value(
            context.continuation["billingProjectId"].clone(),
        )?)
    }
}
pub(crate) fn key(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::invalid("Idempotency-Key is required"))
}
fn revision(headers: &HeaderMap) -> Result<u64, Error> {
    headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim_matches('"').parse().ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| Error::invalid("If-Match business revision is required"))
}
pub(crate) fn response(response: MutationResponse) -> Result<Response, Error> {
    Ok((
        StatusCode::from_u16(response.status)
            .map_err(|_| Error::invalid("Invalid stored response"))?,
        Json(response.body),
    )
        .into_response())
}
