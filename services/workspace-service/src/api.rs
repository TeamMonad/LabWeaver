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
async fn list_workspaces(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Workspace>>, Error> {
    let projects = state.supervisor.projects(caller(&context)?).await?;
    Ok(Json(state.store.list(&projects, context.restricted_workspace, &query).await?))
}
async fn get_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<Workspace>, Error> {
    Ok(Json(workspace(&state, &context, id, false).await?))
}
fn resource_kind(kind: ResourceKind) -> contracts::resource::ResourceKind {
    match kind {
        ResourceKind::Container => contracts::resource::ResourceKind::Container,
        ResourceKind::Vm => contracts::resource::ResourceKind::Vm,
        ResourceKind::Task => contracts::resource::ResourceKind::Task,
        ResourceKind::Volume => contracts::resource::ResourceKind::Volume,
        ResourceKind::Network => contracts::resource::ResourceKind::Network,
    }
}
pub(crate) fn create_step(
    workspace: Uuid,
    project: Uuid,
    cluster: Uuid,
    resource: &TemplateResource,
) -> Result<Step, Error> {
    if resource.name.starts_with('$') {
        return Err(Error::invalid("Names starting with $ are reserved for Workspace operations"));
    }
    Ok(Step {
        name: resource.name.clone(),
        action: "create".into(),
        resource_id: None,
        before: None,
        request: json!({"resource":CreateResource{project_id:project,cluster_id:cluster,owner:ResourceOwner{project_id:project,owner_service:OwnerService::Workspace,owner_id:workspace},kind:resource_kind(resource.kind),spec:resource.spec.clone()},"dependsOn":resource.depends_on,"deletePolicy":resource.delete_policy,"guestSupportsVirtiofs":resource.guest_supports_virtiofs}),
    })
}
// Only the authenticated Experiment operation may grant access to a release's
// source project or course. None of these grants come from CreateWorkspace.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspacePolicy {
    template_project_id: Option<Uuid>,
    course_id: Option<Uuid>,
    #[serde(default)]
    pi_enabled: bool,
}
fn release_policy(intent: &Value, request: &Value, payer: Uuid) -> Result<WorkspacePolicy, Error> {
    if &intent["workspaceRequest"] != request || intent["billingProjectId"] != json!(payer) {
        return Err(Error::forbidden());
    }
    serde::Deserialize::deserialize(intent).map_err(|_| Error::forbidden())
}

#[cfg(test)]
#[test]
fn release_grants_are_bound_to_the_exact_create_and_payer() -> Result<(), Error> {
    let payer = Uuid::now_v7();
    let project = Uuid::now_v7();
    let course = Uuid::now_v7();
    let mut request = json!({
        "projectId": Uuid::now_v7(), "templateVersionId": Uuid::now_v7(),
        "parameters": {"piEnabled":true,"courseId":Uuid::now_v7()}
    });
    let mut intent = json!({
        "workspaceRequest":request, "billingProjectId":payer,
        "courseId":course, "templateProjectId":project
    });
    let policy = release_policy(&intent, &request, payer)?;
    assert_eq!(policy.course_id, Some(course));
    assert_eq!(policy.template_project_id, Some(project));
    assert!(!policy.pi_enabled);
    intent["piEnabled"] = json!(true);
    assert!(release_policy(&intent, &request, payer)?.pi_enabled);
    assert!(release_policy(&intent, &request, project).is_err());
    request["templateVersionId"] = json!(Uuid::now_v7());
    assert!(release_policy(&intent, &request, payer).is_err());
    Ok(())
}
async fn create_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let body: CreateWorkspace = serde_json::from_value(raw.clone())?;
    authorize(&state, &context, body.project_id, true).await?;
    let payer = billing(&state, &context, body.project_id).await?;
    if context.restricted_workspace.is_some() {
        return Err(Error::forbidden());
    }
    let policy = if let Some(operation) = context.source_operation {
        if key(&headers)? != operation.to_string() {
            return Err(Error::forbidden());
        }
        release_policy(&context.continuation["intent"], &raw, payer)?
    } else {
        WorkspacePolicy {
            template_project_id: Some(body.project_id),
            course_id: None,
            pi_enabled: true,
        }
    };
    validate_name(&body.name)?;
    verify_ssh(&body.ssh_endpoints).await?;
    let (resources, directory, routing) = if let Some(id) = body.template_version_id {
        let version = state
            .store
            .template(id, policy.template_project_id, policy.course_id)
            .await?;
        let grant = crate::routing_sample::creation_grant(&version, &context.continuation, &body)?;
        (
            template::instantiate(&version.template, &body.parameters)?,
            version.template.shared_directory,
            grant,
        )
    } else {
        if !body.parameters.is_empty() {
            return Err(Error::invalid("Parameters require a template version"));
        }
        (Vec::new(), None, None)
    };
    let size = directory.as_ref().map_or(5, |directory| directory.size_gi_b);
    let backing = directory.as_ref().map_or(VolumeBacking::Local, |directory| directory.backing);
    check_placement(&resources, backing)?;
    if let Some(caller) = &context.caller {
        let response = state
            .resource
            .request(
                http::Method::GET,
                &format!("/api/v1/clusters/{}", body.cluster_id),
                Authorization::Caller(caller),
            )
            .await?
            .send()
            .await
            .map_err(resource_client::Error::from)?;
        let cluster: Value = ResourceClient::decode(response).await?;
        if cluster["id"] != json!(body.cluster_id) {
            return Err(Error::not_found());
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces",
            &json!({}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workspace.workspaces
         (id,project_id,cluster_id,name,template_version_id,parameters,status,ssh_endpoints,
          shared_directory_backing,origin_service_client,origin_operation_id,pi_enabled)
         VALUES($1,$2,$3,$4,$5,$6,'creating',$7,$8,$9,$10,$11)",
    )
    .bind(id)
    .bind(body.project_id)
    .bind(body.cluster_id)
    .bind(body.name)
    .bind(body.template_version_id)
    .bind(sqlx::types::Json(&body.parameters))
    .bind(sqlx::types::Json(&body.ssh_endpoints))
    .bind(match backing {
        VolumeBacking::Local => "local",
        VolumeBacking::Network => "network",
    })
    .bind(&context.source_client)
    .bind(context.source_operation)
    .bind(policy.pi_enabled)
    .execute(&mut *tx)
    .await?;
    let mut steps = vec![Step {
        name: "$cluster".into(),
        action: "validateCluster".into(),
        resource_id: None,
        request: json!({}),
        before: None,
    }];
    steps.push(Step {
        name: "project-work".into(),
        action: "sharedVolume".into(),
        resource_id: None,
        before: None,
        request: json!({"sizeGiB":size,"backing":backing}),
    });
    for resource in resources {
        let mut step = create_step(id, body.project_id, body.cluster_id, &resource)?;
        if resource.kind == ResourceKind::Vm && let Some(grant) = &routing {
            step.request["routingSample"] = grant.clone();
            step.request["routingSample"]["role"] = json!(resource.name);
            step.request["routingPreview"] = json!(context.continuation["action"] == "experimentPreview");
        }
        steps.push(step);
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(body.project_id),
        Some(payer),
        "create",
        &steps,
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
fn validate_name(name: &str) -> Result<(), Error> {
    if name.trim().is_empty() || name.len() > 120 {
        Err(Error::invalid("Name must contain 1..120 bytes"))
    } else {
        Ok(())
    }
}
fn member_node_group(resource: &TemplateResource) -> Option<&str> {
    match resource.kind {
        ResourceKind::Container => resource
            .spec
            .pointer("/profile/nodeGroup")
            .and_then(Value::as_str),
        ResourceKind::Vm => resource.spec.get("nodeGroup").and_then(Value::as_str),
        _ => None,
    }
}
/// Local directories pin every member to the first member's node; declared
/// constraints that can never share one node fail before any resource is created.
pub(crate) fn check_placement(resources: &[TemplateResource], backing: VolumeBacking) -> Result<(), Error> {
    if backing == VolumeBacking::Network {
        let containers = resources
            .iter()
            .filter(|resource| resource.kind == ResourceKind::Container)
            .map(|resource| resource.name.clone())
            .collect::<Vec<_>>();
        if !containers.is_empty() {
            return Err(Error::placement_conflict(
                format!(
                    "A network shared directory requires every member to be a virtual machine, but {} is a container",
                    containers.join(", ")
                ),
                &containers,
            ));
        }
        return Ok(());
    }
    let mut groups = BTreeMap::<&str, Vec<String>>::new();
    for resource in resources
        .iter()
        .filter(|resource| matches!(resource.kind, ResourceKind::Container | ResourceKind::Vm))
    {
        if let Some(group) = member_node_group(resource) {
            groups.entry(group).or_default().push(resource.name.clone());
        }
    }
    if groups.len() > 1 {
        let members = groups
            .values()
            .flatten()
            .cloned()
            .collect::<Vec<String>>();
        return Err(Error::placement_conflict(
            format!(
                "A local shared directory requires every member on one node, but members declare different node groups: {}",
                members.join(", ")
            ),
            &members,
        ));
    }
    Ok(())
}
async fn verify_ssh(endpoints: &[SshEndpoint]) -> Result<(), Error> {
    let mut names = std::collections::BTreeSet::new();
    for endpoint in endpoints {
        if !names.insert(&endpoint.name)
            || endpoint.port == 0
            || endpoint.user.is_empty()
            || endpoint.credential_secret_ref.is_empty()
            || endpoint.host.is_empty()
            || endpoint.host.starts_with('-')
            || !endpoint
                .host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
        {
            return Err(Error::invalid("Invalid or duplicate SSH endpoint"));
        }
        let key = ssh_key::PublicKey::from_openssh(&endpoint.host_key)
            .map_err(|_| Error::invalid("Invalid SSH host key"))?;
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio::process::Command::new("ssh-keyscan")
                .args(["-T", "10", "-p", &endpoint.port.to_string(), &endpoint.host])
                .output(),
        )
        .await
        .map_err(|_| Error::unavailable("SSH host key verification timed out"))?
        .map_err(|_| Error::unavailable("ssh-keyscan is unavailable"))?;
        let matched = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, key)| key))
            .filter_map(|line| ssh_key::PublicKey::from_openssh(line).ok())
            .any(|observed| observed.key_data() == key.key_data());
        if !output.status.success() || !matched {
            return Err(Error::conflict(
                "Remote SSH host key does not match the pinned key",
            ));
        }
    }
    Ok(())
}
async fn update_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let previous = workspace(&state, &context, id, true).await?;
    let body: UpdateWorkspace = serde_json::from_value(raw.clone())?;
    validate_name(&body.name)?;
    verify_ssh(&body.ssh_endpoints).await?;
    let payer = billing(&state, &context, previous.project_id).await?;
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "PATCH",
            "/api/v1/workspaces/{id}",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let updated=sqlx::query("UPDATE workspace.workspaces SET name=$2,ssh_endpoints=$3,revision=revision+1 WHERE id=$1 AND revision=$4").bind(id).bind(&body.name).bind(json!(body.ssh_endpoints)).bind(i64::try_from(revision(&headers)?).map_err(|_|Error::invalid("Invalid revision"))?).execute(&mut *tx).await?.rows_affected();
    if updated != 1 {
        return Err(Error::conflict("Workspace revision changed"));
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(previous.project_id),
        Some(payer),
        "update",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    let mut updated = previous;
    updated.name = body.name;
    updated.ssh_endpoints = body.ssh_endpoints;
    updated.revision += 1;
    let result = MutationResponse {
        status: 200,
        body: json!(updated),
    };
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "PATCH",
        "/api/v1/workspaces/{id}",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub(crate) fn binding_order(workspace: &Workspace) -> Result<Vec<&ResourceBinding>, Error> {
    let bindings = workspace.resources.iter().filter(|binding| !binding.shared).collect::<Vec<_>>();
    let graph = TemplateInput {
        name: "bindings".into(),
        version: "1".into(),
        visibility: TemplateVisibility::Platform,
        owner_id: None,
        parameters: BTreeMap::new(),
        shared_directory: None,
        resources: bindings.iter().map(|binding| TemplateResource {
            name: binding.logical_name.clone(),
            kind: ResourceKind::Container,
            spec: json!({}),
            depends_on: binding.depends_on.clone(),
            delete_policy: binding.delete_policy,
            guest_supports_virtiofs: true,
        }).collect(),
    };
    let order = template::validate(&graph)?;
    Ok(order.into_iter().map(|index| bindings[index]).collect())
}
async fn batch(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    headers: &HeaderMap,
    action: &str,
    only: Option<Uuid>,
    body: Value,
    method: &str,
    route: &str,
) -> Result<Response, Error> {
    let current = workspace(state, context, id, true).await?;
    let payer = billing(state, context, current.project_id).await?;
    if let Some(resource) = only {
        if action == "delete" && current.status == "deleted" {
            // A successful reclaim removes its binding. Resolve the receipt
            // after authorization but before requiring that binding again.
            let (mut tx, replay) = state.store.begin(
                &context.actor, key(headers)?, method, route,
                &json!({"id":id,"resourceId":resource}), &body,
            ).await?;
            if let Some(replay) = replay {
                return response(replay);
            }
            let binding = current.resources.iter()
                .find(|binding| binding.resource_id == resource)
                .ok_or_else(Error::not_found)?;
            if !binding.shared || binding.logical_name != "project-work"
                || binding.delete_policy != DeletePolicy::Retain
            {
                return Err(Error::conflict("Workspace deleted"));
            }
            if headers.contains_key("if-match") && revision(headers)? != current.revision {
                return Err(Error::conflict("Workspace revision changed"));
            }
            let owner = Store::lock_reclaim(&mut tx, &current, resource, None).await?;
            let operation = Store::accept(
                &mut tx, &context.actor, id, Some(current.project_id), Some(payer),
                "reclaim_volume",
                &[Step {
                    name: binding.logical_name.clone(),
                    action: "reclaimVolume".into(),
                    resource_id: Some(resource),
                    request: json!({"ownerWorkspaceId":owner,"clusterId":current.cluster_id}),
                    before: None,
                }],
            ).await?;
            let result = accepted(id, operation)?;
            Store::receipt(
                &mut tx, &context.actor, key(headers)?, method, route, id, operation, &result,
            ).await?;
            tx.commit().await?;
            return response(result);
        }
        let binding = current
            .resources
            .iter()
            .find(|binding| binding.resource_id == resource)
            .ok_or_else(Error::not_found)?;
        if action == "delete" && binding.shared {
            return Err(Error::conflict(
                "Delete all attached Workspaces before reclaiming the retained project directory",
            ));
        }
        if action == "delete"
            && current
                .resources
                .iter()
                .any(|other| other.depends_on.contains(&binding.logical_name))
        {
            return Err(Error::conflict(
                "Remove dependent resources before deleting this binding",
            ));
        }
    }
    let mut order = binding_order(&current)?;
    if matches!(action, "delete" | "stop") {
        order.reverse();
    }
    let mut steps = Vec::new();
    let mut step_request = if action == "manifest" {
        json!({"body":body})
    } else {
        body.clone()
    };
    if let Some(version) = headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
    {
        step_request["ifMatch"] = json!(version);
    }
    for binding in order {
        if only.is_some_and(|resource| resource != binding.resource_id) {
            continue;
        }
        if matches!(action, "start" | "stop") {
            let resource = state
                .resource
                .get(binding.resource_id, Authorization::Caller(caller(context)?))
                .await?;
            if matches!(
                resource.kind,
                contracts::resource::ResourceKind::Volume
                    | contracts::resource::ResourceKind::Network
            ) {
                continue;
            }
        }
        if only.is_none() && action == "delete" && binding.delete_policy == DeletePolicy::Retain {
            continue;
        }
        steps.push(Step {
            name: binding.logical_name.clone(),
            action: action.into(),
            resource_id: Some(binding.resource_id),
            request: step_request.clone(),
            before: None,
        });
    }
    let (mut tx, replay) = state.store.begin(
        &context.actor, key(headers)?, method, route,
        &json!({"id":id,"resourceId":only}), &body,
    ).await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let status: String =
        sqlx::query_scalar("SELECT status FROM workspace.workspaces WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if only.is_none() && matches!(action, "stop" | "delete") && matches!(status.as_str(), "creating" | "updating") {
        // Only supersede a bound, still waiting classroom operation. Serialize
        // with Resource admission, not with arbitrary in-flight provisioning.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,25))")
            .bind(id).execute(&mut *tx).await?;
        let cancelled = sqlx::query(
            "UPDATE workspace.operations o SET status='cancelled',lease_token=NULL,lease_until=NULL,
                sync_pending=true,updated_at=now()
             WHERE o.object_id=$1 AND o.project_id=$2 AND o.action IN ('create','start','resource_action')
               AND o.status='running' AND EXISTS(
                 SELECT FROM workspace.operation_steps s JOIN resource.classroom_machines m
                 ON m.waiting_operation_id=s.resource_operation_id AND m.resource_id=s.resource_id
                 WHERE s.operation_id=o.operation_id AND m.workspace_id=o.object_id AND m.project_id=o.project_id
                   AND s.status='running' AND s.action IN ('create','start') AND s.resource_id=ANY($3))",
        ).bind(id).bind(current.project_id)
            .bind(steps.iter().filter_map(|s|s.resource_id).collect::<Vec<_>>())
            .execute(&mut *tx).await?;
        if cancelled.rows_affected()!=1 {
            return Err(Error::conflict("Workspace is not waiting for classroom capacity"));
        }
    } else if matches!(status.as_str(), "creating" | "upgrading" | "deleting" | "updating" | "deleted") {
        return Err(Error::conflict("Another Workspace operation is active or Workspace deleted"));
    }
    let mut private_volume: Option<Uuid> = None;
    if only.is_none() {
        // Serialize the cleanup snapshot with Pi acceptance and retries.
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace.operations WHERE object_id=$1 \
             AND action IN ('pi_create','pi_stop','pi_resume') AND status IN ('accepted','running'))",
        ).bind(id).fetch_one(&mut *tx).await?;
        if active {
            return Err(Error::conflict("A native pi operation is active"));
        }
        let agent = sqlx::query(
            "SELECT resource_id,private_volume_id,client_id,EXISTS(SELECT 1 FROM workspace.operation_steps \
             WHERE operation_id=creation_operation_id AND action='agentCredentials' \
             AND request->>'credentialAttempted'='true') AS attempted \
             FROM workspace.agent_bindings WHERE workspace_id=$1",
        ).bind(id).fetch_optional(&mut *tx).await?;
        if let Some(agent) = agent {
            if action == "delete" {
                // Pod deletion reaps every process even if PID1 is unreachable.
                let mut cleanup = Vec::new();
                if agent.try_get::<bool, _>("attempted")? || agent.try_get::<Option<String>, _>("client_id")?.is_some() {
                    cleanup.push(Step {
                        name: "$agent-disable".into(),
                        action: "clientDisable".into(),
                        resource_id: None,
                        request: json!({}),
                        before: None,
                    });
                }
                if let Some(resource) = agent.try_get::<Option<Uuid>, _>("resource_id")? {
                    cleanup.push(Step {
                        name: "$agent-delete".into(),
                        action: "agentDelete".into(),
                        resource_id: Some(resource),
                        request: json!({}),
                        before: None,
                    });
                }
                // An Agent create reply may have been lost before the resource
                // ID was bound. Discover and reclaim it before removing its PVC.
                private_volume = agent.try_get("private_volume_id")?;
                cleanup.extend(steps);
                steps = cleanup;
            } else if let Some(resource) = agent.try_get::<Option<Uuid>, _>("resource_id")? {
                steps.push(Step {
                    name: "$agent".into(),
                    action: action.into(),
                    resource_id: Some(resource),
                    request: json!({}),
                    before: None,
                });
            }
        }
    }
    if action == "delete" && only.is_none() {
        steps.push(Step {
            name: "$discover-delete".into(),
            action: "discoverDelete".into(),
            resource_id: None,
            request: json!({"privateVolumeId":private_volume}),
            before: None,
        });
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(current.project_id),
        Some(payer),
        if only.is_none() {
            action
        } else {
            "resource_action"
        },
        &steps,
    )
    .await?;
    if only.is_none() && action == "start" {
        // Continue untouched template members after a stopped initial create.
        // The first (already bound) member is resumed by the normal start step.
        sqlx::query(
            "WITH moved AS (
               UPDATE workspace.creation_progress p SET operation_id=$2
               FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
               WHERE o.object_id=$1 AND o.status='cancelled' AND p.workspace_id=$1
               AND p.operation_id=o.operation_id AND p.logical_name=s.logical_name
               AND s.action='create' AND s.status='pending'
               RETURNING s.logical_name,s.action,s.request,s.ordinal)
             INSERT INTO workspace.operation_steps(operation_id,ordinal,logical_name,action,request,status)
             SELECT $2,$3::int+ordinal,logical_name,action,request,'pending' FROM moved",
        ).bind(id).bind(operation).bind(i32::try_from(steps.len()).map_err(|_|Error::invalid("Too many machines"))?)
            .execute(&mut *tx).await?;
    }
    if only.is_none() {
        sqlx::query("UPDATE workspace.workspaces SET status=$2 WHERE id=$1")
            .bind(id)
            .bind(if action == "delete" {
                "deleting"
            } else {
                "updating"
            })
            .execute(&mut *tx)
            .await?;
    }
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(headers)?,
        method,
        route,
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
macro_rules! batch_handler {
    ($name:ident,$action:literal,$method:literal,$route:literal) => {
        async fn $name(
            State(state): State<Arc<ApiState>>,
            Extension(context): Extension<Context>,
            Path(id): Path<Uuid>,
            headers: HeaderMap,
            _body: EmptyMutation,
        ) -> Result<Response, Error> {
            batch(
                &state,
                &context,
                id,
                &headers,
                $action,
                None,
                Value::Null,
                $method,
                $route,
            )
            .await
        }
    };
}
batch_handler!(
    start_workspace,
    "start",
    "POST",
    "/api/v1/workspaces/{id}/start"
);
batch_handler!(
    stop_workspace,
    "stop",
    "POST",
    "/api/v1/workspaces/{id}/stop"
);
#[derive(serde::Deserialize)]
struct DeleteWorkspaceQuery {
    #[serde(rename = "confirmName")]
    confirm_name: Option<String>,
}
async fn delete_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteWorkspaceQuery>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let current = workspace(&state, &context, id, true).await?;
    if query.confirm_name.as_deref() != Some(current.name.as_str()) {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            format!(
                "Deleting a Workspace requires ?confirmName={}",
                current.name
            ),
        ));
    }
    batch(
        &state,
        &context,
        id,
        &headers,
        "delete",
        None,
        Value::Null,
        "DELETE",
        "/api/v1/workspaces/{id}",
    )
    .await
}
macro_rules! resource_handler {
    ($name:ident,$action:literal,$method:literal,$route:literal) => {
        async fn $name(
            State(state): State<Arc<ApiState>>,
            Extension(context): Extension<Context>,
            Path((id, resource)): Path<(Uuid, Uuid)>,
            headers: HeaderMap,
            _body: EmptyMutation,
        ) -> Result<Response, Error> {
            batch(
                &state,
                &context,
                id,
                &headers,
                $action,
                Some(resource),
                Value::Null,
                $method,
                $route,
            )
            .await
        }
    };
}
resource_handler!(
    start_resource,
    "start",
    "POST",
    "/api/v1/workspaces/{id}/resources/{resourceId}/start"
);
resource_handler!(
    stop_resource,
    "stop",
    "POST",
    "/api/v1/workspaces/{id}/resources/{resourceId}/stop"
);
resource_handler!(
    delete_resource,
    "delete",
    "DELETE",
    "/api/v1/workspaces/{id}/resources/{resourceId}"
);
async fn patch_resource(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    MutationJson(body): MutationJson,
) -> Result<Response, Error> {
    let _: contracts::resource::UpdateResource = serde_json::from_value(body.clone())?;
    revision(&headers)?;
    batch(
        &state,
        &context,
        id,
        &headers,
        "patch",
        Some(resource),
        body,
        "PATCH",
        "/api/v1/workspaces/{id}/resources/{resourceId}",
    )
    .await
}
async fn get_manifest(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
) -> Result<Json<contracts::resource::ResourceManifest>, Error> {
    let workspace = workspace(&state, &context, id, false).await?;
    if !workspace
        .resources
        .iter()
        .any(|binding| binding.resource_id == resource)
    {
        return Err(Error::not_found());
    }
    Ok(Json(
        state
            .resource
            .manifest(resource, Authorization::Caller(caller(&context)?))
            .await?,
    ))
}
async fn put_manifest(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    MutationJson(body): MutationJson,
) -> Result<Response, Error> {
    let _: contracts::resource::ResourceManifest = serde_json::from_value(body.clone())?;
    let _version = headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| Error::invalid("If-Match resourceVersion is required"))?;
    batch(
        &state,
        &context,
        id,
        &headers,
        "manifest",
        Some(resource),
        body,
        "PUT",
        "/api/v1/workspaces/{id}/resources/{resourceId}/manifest",
    )
    .await
}
async fn add_resource(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let workspace = workspace(&state, &context, id, true).await?;
    let body: TemplateResource = serde_json::from_value(raw.clone())?;
    if context.restricted_workspace.is_some()
        && (body.kind != ResourceKind::Task
            || body.spec.get("class").is_some_and(|class| class != "batch"))
    {
        // Image builds publish project-wide catalog entries, beyond the
        // non-delegating Agent's authority to run a batch in this Workspace.
        return Err(Error::forbidden());
    }
    if !matches!(workspace.status.as_str(), "ready" | "stopped") {
        return Err(Error::conflict(
            "Workspace must be ready or stopped before adding resources",
        ));
    }
    let payer = billing(&state, &context, workspace.project_id).await?;
    let all = workspace
        .resources
        .iter()
        .filter(|binding| !binding.shared)
        .map(|binding| TemplateResource {
            name: binding.logical_name.clone(),
            kind: ResourceKind::Container,
            spec: json!({}),
            depends_on: binding.depends_on.clone(),
            delete_policy: binding.delete_policy,
            guest_supports_virtiofs: true,
        })
        .chain(std::iter::once(body.clone()))
        .collect();
    template::validate_graph(&TemplateInput {
        name: "binding-validation".into(),
        version: "1".into(),
        visibility: TemplateVisibility::Platform,
        owner_id: None,
        parameters: BTreeMap::new(),
        shared_directory: None,
        resources: all,
    }, true)?;
    if let Some(backing) = workspace.shared_directory_backing {
        if backing == VolumeBacking::Network && body.kind == ResourceKind::Container {
            return Err(Error::placement_conflict(
                format!(
                    "A network shared directory requires every member to be a virtual machine, but {} is a container",
                    body.name
                ),
                &[body.name.clone()],
            ));
        }
        if backing == VolumeBacking::Local
            && let Some(group) = member_node_group(&body)
        {
            let mut conflicts = Vec::new();
            for binding in workspace
                .resources
                .iter()
                .filter(|binding| !binding.shared)
            {
                let existing = state
                    .resource
                    .get(
                        binding.resource_id,
                        Authorization::Caller(caller(&context)?),
                    )
                    .await?;
                let existing_group = match existing.kind {
                    ResourceKind::Container => existing
                        .spec
                        .pointer("/profile/nodeGroup")
                        .and_then(Value::as_str),
                    ResourceKind::Vm => existing.spec.get("nodeGroup").and_then(Value::as_str),
                    _ => None,
                };
                if existing_group.is_some_and(|existing_group| existing_group != group) {
                    conflicts.push(binding.logical_name.clone());
                }
            }
            if !conflicts.is_empty() {
                conflicts.push(body.name.clone());
                return Err(Error::placement_conflict(
                    format!(
                        "A local shared directory requires every member on one node, but members declare different node groups: {}",
                        conflicts.join(", ")
                    ),
                    &conflicts,
                ));
            }
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/resources",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(workspace.project_id),
        Some(payer),
        "add_resource",
        &[create_step(
            id,
            workspace.project_id,
            workspace.cluster_id,
            &body,
        )?],
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/{id}/resources",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
async fn get_operation(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkspaceOperation>, Error> {
    let (authorization, operation) = state.store.operation(id).await?;
    workspace(&state, &context, authorization.workspace_id, false).await?;
    Ok(Json(operation))
}
async fn internal_pi_binding(
    State(state): State<Arc<ApiState>>,
    Path((workspace, session)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let identity = state.services.authenticate_with_permission(&headers, "invoke")
        .await.map_err(|_| unauthenticated())?;
    if identity.client_id != state.resource_client_id {
        return Err(Error::forbidden());
    }
    let binding = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('sessionId',s.id,'mode',s.mode,'workspaceId',w.id,\
             'projectId',w.project_id,'resourceId',a.resource_id,'privateVolumeId',a.private_volume_id) \
         FROM workspace.pi_sessions s JOIN workspace.workspaces w ON w.id=s.workspace_id \
         JOIN workspace.agent_bindings a ON a.workspace_id=w.id AND a.resource_id=s.resource_id \
         WHERE w.id=$1 AND s.id=$2 AND w.pi_enabled AND w.status='ready' AND s.status='running' \
         AND (s.mode='rpc' OR s.terminal_id=s.id) AND a.credential_delivered AND a.private_volume_id IS NOT NULL",
    ).bind(workspace).bind(session).fetch_optional(&state.store.pool).await?
        .ok_or_else(Error::forbidden)?;
    Ok(Json(binding))
}
async fn internal_operation(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let identity = state
        .services
        .authenticate_with_permission(&headers, "invoke")
        .await
        .map_err(|_| unauthenticated())?;
    if identity.client_id != state.resource_client_id {
        return Err(Error::forbidden());
    }
    let (authorization, _) = state.store.operation(id).await?;
    let pi = matches!(authorization.action.as_str(), "pi_create" | "pi_resume" | "pi_stop");
    let reclaim = authorization.action == "reclaim_volume";
    let mut result = serde_json::to_value(authorization)?;
    if reclaim {
        result["intent"] = sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object('resourceRequests',jsonb_build_array(s.request->'resourceRequest'),
                 'ownerWorkspaceId',s.request->'ownerWorkspaceId','sharedVolumeId',s.resource_id,
                 'clusterId',s.request->'clusterId',
                 'resourceOperationId',s.resource_operation_id)
             FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
             WHERE s.operation_id=$1 AND o.status='running' AND s.action='reclaimVolume'
               AND s.status IN ('pending','running')",
        ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::forbidden)?;
        return Ok(Json(result));
    }
    if pi {
        // Issue only the current step's capability. Never expose previous
        // credentials (not even their digest) to a later step or completed job.
        result["intent"] = sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object('step',st.action,'resourceOperationId',st.resource_operation_id,\
                 'resourceRequests',jsonb_build_array(st.request->'resourceRequest'),\
                 'piEnabled',w.pi_enabled,'agentResourceId',a.resource_id,'privateVolumeId',a.private_volume_id,\
                 'sharedVolumeId',(SELECT resource_id FROM workspace.resource_bindings \
                     WHERE workspace_id=w.id AND shared),\
                 'creationOperationId',a.creation_operation_id,'credentialDelivered',a.credential_delivered,\
                 'sessionId',s.id,'mode',s.mode) \
             FROM workspace.operations o JOIN workspace.workspaces w ON w.id=o.object_id \
             JOIN workspace.pi_sessions s ON s.operation_id=o.operation_id AND s.workspace_id=w.id \
             JOIN workspace.agent_bindings a ON a.workspace_id=w.id \
             JOIN workspace.operation_steps st ON st.operation_id=o.operation_id \
             WHERE o.operation_id=$1 AND o.status='running' AND w.status='ready' \
             AND st.status IN ('pending','running') ORDER BY st.ordinal LIMIT 1",
        ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::forbidden)?;
        return Ok(Json(result));
    }
    if result["action"] == "create" && result["status"] == "running" {
        let routing: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('routingSample',s.request->'routingSample',
                   'resourceRequests',jsonb_build_array(s.request->'resourceRequest'))
             FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
             JOIN workspace.workspaces w ON w.id=o.object_id
             WHERE s.operation_id=$1 AND s.action='create' AND s.status='running'
               AND s.request ? 'routingSample' AND w.origin_service_client='labweaver-experiment'
               AND w.template_version_id::text=s.request->'routingSample'->>'templateVersionId'
               AND w.status NOT IN ('deleted','deleting')
             ORDER BY s.ordinal LIMIT 1",
        ).bind(id).fetch_optional(&state.store.pool).await?;
        if let Some(intent) = routing {
            result["intent"] = intent;
            return Ok(Json(result));
        }
    }
    let rows = sqlx::query("SELECT request FROM workspace.operation_steps WHERE operation_id=$1")
        .bind(id)
        .fetch_all(&state.store.pool)
        .await?;
    let requests = rows
        .iter()
        .filter_map(|row| row.try_get::<Value, _>("request").ok())
        .filter(|request| request.get("routingSample").is_none())
        .filter_map(|request| request.get("resourceRequest").cloned())
        .collect::<Vec<_>>();
    result["intent"] = json!({"resourceRequests":requests});
    Ok(Json(result))
}
async fn retry_operation(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let (authorization, _) = state.store.operation(id).await?;
    let workspace = workspace(&state, &context, authorization.workspace_id, true).await?;
    if matches!(authorization.action.as_str(), "pi_create" | "pi_resume") {
        require_pi_enabled(&workspace)?;
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/operations/{id}/retry",
            &json!({"id":id}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let status: String = sqlx::query_scalar(
        "SELECT status FROM workspace.operations WHERE operation_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if status != "failed" {
        return Err(Error::conflict("Only a failed operation can be retried"));
    }
    let steps=sqlx::query("SELECT resource_id,before_fingerprint FROM workspace.operation_steps WHERE operation_id=$1 AND status='failed' AND resource_operation_id IS NULL").bind(id).fetch_all(&mut *tx).await?;
    // Read-only native observations happen without business row locks.
    tx.rollback().await?;
    for step in steps {
        if let (Some(resource), Some(before)) = (
            step.try_get::<Option<Uuid>, _>("resource_id")?,
            step.try_get::<Option<Value>, _>("before_fingerprint")?,
        ) {
            let manifest = state
                .resource
                .manifest(resource, Authorization::Caller(caller(&context)?))
                .await?;
            if json!(template::fingerprint(&manifest.manifest).map_err(|error| vec![error])?)
                != before
            {
                return Err(Error::conflict(
                    "Failed resource spec changed; create a new upgrade preview",
                ));
            }
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/operations/{id}/retry",
            &json!({"id":id}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let pi = matches!(authorization.action.as_str(), "pi_create" | "pi_resume" | "pi_stop");
    if pi {
        lock_ready(&mut tx, workspace.id, authorization.action != "pi_stop").await?;
    } else if authorization.action == "reclaim_volume" {
        let resource: Uuid = sqlx::query_scalar(
            "SELECT resource_id FROM workspace.operation_steps
             WHERE operation_id=$1 AND action='reclaimVolume' AND status='failed'",
        ).bind(id).fetch_one(&mut *tx).await?;
        Store::lock_reclaim(&mut tx, &workspace, resource, Some(id)).await?;
    } else {
        let status: String = sqlx::query_scalar(
            "SELECT status FROM workspace.workspaces WHERE id=$1 FOR UPDATE",
        ).bind(workspace.id).fetch_one(&mut *tx).await?;
        if matches!(status.as_str(), "deleted" | "deleting") {
            return Err(Error::conflict("Workspace is deleting or deleted"));
        }
    }
    let claimed = sqlx::query("UPDATE workspace.operations SET status='accepted',lease_token=NULL,lease_until=NULL WHERE operation_id=$1 AND status='failed'")
        .bind(id).execute(&mut *tx).await?.rows_affected();
    if claimed != 1 {
        return Err(Error::conflict("Only a failed operation can be retried"));
    }
    let session_id = if pi {
        Some(sqlx::query_scalar::<_, Uuid>(
            "UPDATE workspace.pi_sessions SET status=$3,terminal_id=NULL \
             WHERE workspace_id=$1 AND operation_id=$2 AND status='failed' RETURNING id",
        ).bind(workspace.id).bind(id)
            .bind(if authorization.action == "pi_stop" { "stopping" } else { "creating" })
            .fetch_optional(&mut *tx).await?.ok_or_else(|| Error::conflict("Pi operation superseded"))?)
    } else {
        None
    };
    sqlx::query("UPDATE workspace.operation_steps SET status='pending',diagnostic=NULL,request=jsonb_set(jsonb_set(request,'{retryResource}','true'),'{retryAttempt}',to_jsonb(COALESCE((request->>'retryAttempt')::bigint,0)+1)) WHERE operation_id=$1 AND status='failed'").bind(id).execute(&mut *tx).await?;
    let receipt_operation = Store::accept(
        &mut tx,
        &context.actor,
        authorization.workspace_id,
        Some(authorization.project_id),
        Some(authorization.billing_project_id),
        "retry",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(receipt_operation)
        .execute(&mut *tx)
        .await?;
    let mut result = accepted(authorization.workspace_id, id)?;
    if let Some(session_id) = session_id {
        result.body["piSessionId"] = json!(session_id);
    }
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/operations/{id}/retry",
        authorization.workspace_id,
        receipt_operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}

async fn cancel_task(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let current = workspace(&state, &context, id, true).await?;
    if !current
        .resources
        .iter()
        .any(|binding| binding.resource_id == resource)
    {
        return Err(Error::not_found());
    }
    let observed = state
        .resource
        .get(resource, Authorization::Caller(caller(&context)?))
        .await?;
    if observed.kind != contracts::resource::ResourceKind::Task {
        return Err(Error::invalid(
            "Only Task resources have a cancellation operation; use start/stop for containers and VMs",
        ));
    }
    if observed.project_id != current.project_id
        || observed.owner.owner_service != OwnerService::Workspace || observed.owner.owner_id != id
    {
        return Err(Error::not_found());
    }
    let payer = billing(&state, &context, current.project_id).await?;
    let route = "/api/v1/workspaces/{id}/resources/{resourceId}/cancel";
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            route,
            &json!({"id":id,"resourceId":resource}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let step = Step {
        name: current
            .resources
            .iter()
            .find(|binding| binding.resource_id == resource)
            .ok_or_else(Error::not_found)?
            .logical_name
            .clone(),
        // A Task's creation operation completed when its Job was accepted.
        // Resource stop cancels the live Job and waits for its Pods to leave.
        action: "stop".into(),
        resource_id: Some(resource),
        request: json!({}),
        before: None,
    };
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(current.project_id),
        Some(payer),
        "cancel_task",
        &[step],
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        route,
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
