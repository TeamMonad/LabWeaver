use crate::{
    Error,
    container::{self, AuthorizedMount, ContainerPlan, ContainerSpec},
    data,
    identity::{Access, Actor, Identity},
    now,
    store::{Accepted, Store},
    worker::Worker,
};
use auth::caller::CALLER_TOKEN;
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, MatchedPath, Path, Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use contracts::platform::EffectiveProjectRole;
use contracts::resource::{
    CancelExecution, Cluster, ClusterStatus, ContainerResourceSpec, CreateExecution,
    CreateResource, Execution, ExecutionState, ListQuery, OperationStatus, OutputPreview,
    OwnerService, Page, Resource, ResourceKind, ResourceListQuery, ResourceManifest,
    ResourceOperation, ResourceStatus, UpdateResource, VolumeBacking, VolumeResourceSpec,
};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
mod mcp;
mod cluster;
#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub identity: Identity,
    pub worker: Worker,
    pub primary: crate::clusters::Primary,
    pub platform: crate::settings::Platform,
    pub prometheus: url::Url,
    pub artifact_prefix: String,
    pub gateway_clients: std::collections::BTreeSet<String>,
    /// Cluster CA for the outbound binding check against Supervisor and Experiment.
    pub ca_pem: Vec<u8>,
    pub experiment_base: url::Url,
}
pub fn router(state: Arc<ApiState>, public_base: &url::Url, issuer: &str) -> Router {
    let rest = Router::new()
        .route("/api/v1/clusters", get(list_clusters).post(cluster::register))
        .route("/api/v1/clusters/{id}", get(get_cluster).patch(cluster::update))
        .route("/api/v1/clusters/{id}/capabilities", get(cluster::capabilities))
        .route("/api/v1/resources", get(list).post(create))
        .route("/api/v1/resources/{id}", get(get_resource).patch(update).delete(delete))
        .route("/api/v1/resources/{id}/start", post(start))
        .route("/api/v1/resources/{id}/stop", post(stop))
        .route("/api/v1/resources/{id}/export", post(crate::tasks::export::accept))
        .route("/api/v1/resources/{id}/manifest", get(manifest).put(put_manifest))
        .route("/api/v1/resources/operations/{id}", get(operation))
        .route("/api/v1/resources/operations/{id}/cancel", post(cancel_operation))
        .route("/api/v1/resources/operations/{id}/retry", post(retry_operation))
        .route("/api/v1/resources/{id}/executions", get(executions).post(execute))
        .route("/api/v1/resources/{id}/executions/{executionId}", get(execution))
        .route("/api/v1/resources/{id}/executions/{executionId}/events", get(data::events))
        .route("/api/v1/resources/{id}/executions/{executionId}/cancel", post(cancel_execution))
        .route("/api/v1/resources/{id}/files", get(data::files).put(data::write_file))
        .route("/api/v1/resources/{id}/artifacts", get(data::artifacts).post(data::publish))
        .route("/api/v1/artifacts/{artifactId}", get(data::artifact).delete(data::delete_artifact))
        .route("/api/v1/artifacts/{artifactId}/download", get(data::download))
        .route("/api/v1/resources/{id}/terminals", post(data::terminal))
        .route("/api/v1/terminals/{terminalId}", get(data::get_terminal))
        .route("/internal/v1/terminals/{terminalId}/stream", get(data::terminal_stream))
        .route("/internal/v1/terminals/{terminalId}/authorize", post(data::terminal_authorize))
        .route("/api/v1/resources/{id}/consoles", post(crate::console::create_console))
        .route("/internal/v1/consoles/{consoleId}/authorize", post(crate::console::console_authorize))
        .route("/internal/v1/consoles/{consoleId}/stream", get(crate::console::console_stream))
        .route("/api/v1/resources/{id}/tunnels", post(crate::console::create_tunnel))
        .route("/internal/v1/tunnels/{tunnelId}/authorize", post(crate::console::tunnel_authorize))
        .route("/internal/v1/tunnels/{tunnelId}/stream", get(crate::console::tunnel_stream))
        .route("/api/v1/resources/{id}/metrics", get(data::metrics))
        .route("/api/v1/resources/{id}/logs", get(crate::tasks::logs))
        .route("/api/v1/egress-policies", get(crate::egress::list_summaries))
        .route("/api/v1/admin/egress-policies", get(crate::egress::admin_list).post(crate::egress::admin_create))
        .route(
            "/api/v1/admin/egress-policies/{name}",
            get(crate::egress::admin_get)
                .patch(crate::egress::admin_update)
                .delete(crate::egress::admin_delete),
        )
        .route(
            "/api/v1/images",
            get(crate::catalog::list).post(crate::catalog::create),
        )
        .route(
            "/api/v1/images/{id}",
            get(crate::catalog::get).delete(crate::catalog::delete),
        )
        .route(
            "/api/v1/images/{id}/complete",
            post(crate::catalog_import::project_complete),
        )
        .route("/api/v1/admin/images", get(crate::catalog::admin_list).post(crate::catalog::admin_create))
        .route("/api/v1/admin/images/lxc-catalog", get(crate::catalog_import::lxc_catalog))
        .route(
            "/api/v1/admin/images/{id}",
            get(crate::catalog::admin_get)
                .patch(crate::catalog::admin_update)
                .delete(crate::catalog::admin_delete),
        )
        .route("/api/v1/admin/images/{id}/complete", post(crate::catalog_import::complete))
        .route(
            "/api/v1/admin/images/{id}/promote",
            post(crate::catalog::promote),
        )
        .route("/internal/v1/images/builtin/{builtinName}", get(crate::catalog::builtin))
        .route("/api/v1/admin/nodes", get(crate::nodes::admin_list))
        .route("/api/v1/admin/nodes/{nodeName}", axum::routing::patch(crate::nodes::admin_update))
        .route("/internal/v1/nodes/{nodeName}/diagnostics", get(crate::nodes::diagnostics))
        .route("/internal/v1/nodes/{nodeName}/impact", get(crate::nodes::node_impact))
        .route("/internal/v1/nodes/{nodeName}/operations", post(crate::nodes::apply_step))
        .route("/api/v1/node-groups", get(crate::nodes::groups))
        .route("/api/v1/admin/queues", get(crate::queues::admin_list))
        .route("/api/v1/admin/queues/{nodeGroup}", axum::routing::put(crate::queues::admin_put))
        .route("/api/v1/admin/project-limits/{projectId}", get(crate::limits::admin_get).put(crate::limits::admin_put))
        .route("/api/v1/admin/course-limits/{courseId}", get(crate::pools::course_limits::read))
        .route("/api/v1/project-limits/{projectId}", get(crate::limits::member_get))
        // M9 resource governance.
        .route("/api/v1/pools", get(crate::pools::list))
        .route("/api/v1/pools/{id}", get(crate::pools::get).patch(crate::pools::update))
        .route("/api/v1/pools/{id}/allocation", get(crate::pools::allocation))
        .route("/api/v1/resource-requests", post(crate::requests::create).get(crate::requests::list))
        .route("/api/v1/resource-requests/{id}/approve", post(crate::requests::approve))
        .route("/api/v1/resource-requests/{id}/reject", post(crate::requests::reject))
        .route("/api/v1/resource-requests/{id}/cancel", post(crate::requests::cancel))
        .route("/api/v1/reservations", get(crate::requests::list_reservations).post(crate::requests::create_reservation))
        .route("/api/v1/reservations/{reservationId}/approve", post(crate::requests::approve_reservation))
        .route("/api/v1/reservations/{reservationId}/cancel", post(crate::requests::cancel_reservation))
        .route("/api/v1/admin/usage", get(crate::billing_routes::admin_usage))
        // Supervisor's service token exports one organization's usage through this.
        .route(
            "/internal/v1/usage",
            get(crate::billing_routes::admin_usage),
        )
        .route("/api/v1/admin/credits/operations", get(crate::billing_routes::list_operations).post(crate::billing_routes::create_operation))
        .route("/api/v1/admin/credits/batch", post(crate::billing_routes::batch))
        .route("/api/v1/admin/rates", get(crate::billing_routes::list_rates).post(crate::billing_routes::publish_rate))
        .route("/api/v1/admin/billing-settings", get(crate::billing_routes::get_settings).put(crate::billing_routes::put_settings))
        .route("/api/v1/billing/projects/{projectId}/account", get(crate::billing_routes::project_account))
        .route("/api/v1/billing/projects/{projectId}/entries", get(crate::billing_routes::project_entries))
        .route("/api/v1/billing/projects/{projectId}/usage", get(crate::billing_routes::project_usage))
        .route("/api/v1/billing/projects/{projectId}/charges", get(crate::billing_routes::project_charges))
        .route("/api/v1/billing/projects/{projectId}/alert-threshold", get(crate::billing_routes::get_alert).put(crate::billing_routes::put_alert))
        .route("/internal/v1/pools", get(crate::pools::list_internal).post(crate::pools::create_internal))
        .route("/internal/v1/pools/reserve-project", post(crate::pools::reserve_project))
        .route("/internal/v1/pools/{id}", axum::routing::delete(crate::pools::delete_internal))
        .route("/internal/v1/pools/{id}/allocation", get(crate::pools::allocation))
        .route(crate::pi::CREDENTIALS, axum::routing::put(data::pi_credentials))
        .route(crate::pi::COMMAND, post(data::pi))
        .route("/internal/v1/container-profiles/validate", post(crate::profile::validate_internal))
        .route(contracts::experiment::VALIDATE_GRADER, post(crate::tasks::graders::validate))
        .route("/internal/v1/subjects/offboard", post(crate::offboard::offboard))
        .route("/internal/v1/projects/{id}/purge", get(crate::purge::status).post(crate::purge::request))
        .route("/api/v1/me/devices", get(crate::tailnet::my_devices))
        .route(
            "/api/v1/me/devices/{deviceId}",
            axum::routing::delete(crate::tailnet::delete_my_device),
        )
        .route("/api/v1/admin/devices", get(crate::tailnet::admin_devices))
        .route("/api/v1/admin/devices/flows", get(crate::tailnet::admin_flows))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            authenticate,
        ))
        .route("/healthz", get(|| async { Json(json!({"service":"resource-service","status":"ok"})) }))
        .with_state(Arc::clone(&state));
    mcp::mount(rest, state, public_base, issuer)
}
fn authorize_service_route(route: &str, method: &str, client: &str) -> Result<(), Error> {
    if route == "/internal/v1/usage" || route.starts_with("/internal/v1/pools") {
        let experiment_pool = client == "labweaver-experiment"
            && route == "/internal/v1/pools"
            && matches!(method, "GET" | "POST");
        if client != crate::offboard::SUPERVISOR_CLIENT_ID && !experiment_pool {
            return Err(Error::forbidden());
        }
    }
    Ok(())
}

const SERVICE_ONLY: &[&str] = &[
    "/internal/v1/images/builtin/",
    "/internal/v1/container-profiles/validate",
    "/internal/v1/subjects/offboard",
    "/internal/v1/projects/",
    "/internal/v1/pools",
    "/internal/v1/usage",
];
fn service_only_route(route: &str, headers: &HeaderMap) -> Result<bool, Error> {
    let service_only = SERVICE_ONLY.iter().any(|prefix| route.starts_with(prefix));
    // Service-only authentication must never silently drop a forwarded caller.
    if service_only && headers.contains_key(CALLER_TOKEN) {
        return Err(Error::forbidden());
    }
    Ok(service_only)
}

async fn authenticate(
    State(s): State<Arc<ApiState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let route = request.extensions().get::<MatchedPath>().ok_or_else(Error::forbidden)?.as_str();
    // Pi needs either an authenticated continuation or the original caller as
    // well as the service token. Never erase it via service-only authentication.
    if matches!(route, crate::pi::CREDENTIALS | crate::pi::COMMAND) {
        let continuations = request.headers().get_all("x-labweaver-on-behalf-of-operation").iter().count();
        if continuations > 1 || (continuations == 1 && request.headers().contains_key(CALLER_TOKEN)) {
            return Err(Error::forbidden());
        }
    }
    let service_only = service_only_route(route, request.headers())?;
    let actor = if service_only {
        let actor = s.identity.authenticate_service(request.headers()).await?;
        authorize_service_route(route, request.method().as_str(), &actor.client_id)?;
        actor
    } else {
        s.identity.authenticate(request.headers()).await?
    };
    if request.uri().path().starts_with("/internal/") && actor.service.is_none() {
        return Err(Error::forbidden());
    }
    if !service_only && request.headers().contains_key(CALLER_TOKEN) && actor.caller.is_none() {
        return Err(Error::forbidden());
    }
    let method = request.method().as_str();
    if let Some(facts) = s.identity.experiment_operation(&actor) {
        crate::identity::experiment_route(facts, method, route)?;
    }
    if let Some(facts) = &actor.continuation
        && facts["action"] == "reclaim_volume"
    {
        s.identity.owner_allowed(&actor, OwnerService::Workspace)?;
        if facts["status"] != "running" || !matches!((method, route),
            ("DELETE", "/api/v1/resources/{id}")
            | ("GET", "/api/v1/resources/operations/{id}")
            | ("POST", "/api/v1/resources/operations/{id}/retry"))
        {
            return Err(Error::forbidden());
        }
    }
    if actor.workspace_client().is_some() && !matches!((method, route),
        ("GET", "/api/v1/resources" | "/api/v1/resources/{id}" | "/api/v1/resources/operations/{id}"
            | "/api/v1/artifacts/{artifactId}" | "/api/v1/resources/{id}/artifacts" | "/api/v1/images")
        | ("POST", "/api/v1/resources/{id}/artifacts"))
    {
        return Err(Error::forbidden());
    }
    if let Some(facts) = &actor.continuation
        && matches!(facts["action"].as_str(), Some("pi_create" | "pi_resume" | "pi_stop"))
    {
        s.identity.owner_allowed(&actor, OwnerService::Workspace)?;
        let step = facts["intent"]["step"].as_str().ok_or_else(Error::forbidden)?;
        crate::pi::step(facts, step)?;
        if !matches!((method, route),
            ("GET", "/api/v1/resources/{id}" | "/api/v1/resources/operations/{id}")
            | ("POST", "/api/v1/resources" | "/api/v1/resources/operations/{id}/retry" | crate::pi::COMMAND)
            | ("PUT", crate::pi::CREDENTIALS))
        {
            return Err(Error::forbidden());
        }
    }
    request.extensions_mut().insert(actor);
    Ok(persistence::problem_details_fallback(
        next.run(request).await,
        "Request path, query or JSON violates the contract",
    ))
}
pub use persistence::{
    EmptyMutation, MutationJson, idempotency_key as key, if_match, revision,
};
pub fn response(a: Accepted) -> Result<Response, Error> {
    Ok((
        StatusCode::from_u16(a.response.status)
            .map_err(|_| Error::invalid("Invalid stored status"))?,
        Json(a.response.body),
    )
        .into_response())
}
pub async fn authorized(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
    access: Access,
    owner_mutation: bool,
) -> Result<Resource, Error> {
    Ok(authorized_with_role(s, a, id, access, owner_mutation)
        .await?
        .0)
}
pub async fn authorized_with_role(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
    access: Access,
    owner_mutation: bool,
) -> Result<(Resource, Option<EffectiveProjectRole>), Error> {
    let (r, role) = checked_resource(s, a, id, access, owner_mutation).await?;
    if crate::pi::is_agent(&r) && access != Access::View
        && (!owner_mutation || a.continuation.is_none())
    {
        return Err(Error::forbidden());
    }
    Ok((r, role))
}
pub(crate) async fn checked_resource(
    s: &ApiState, a: &Actor, id: Uuid, access: Access, owner_mutation: bool,
) -> Result<(Resource, Option<EffectiveProjectRole>), Error> {
    let r = s.store.resource(id).await?;
    if let Some(facts) = &a.continuation
        && facts["action"] == "reclaim_volume"
    {
        crate::identity::reclaim_target(facts, &r)?;
    }
    if a.workspace_client().is_some_and(|workspace|
        r.owner.owner_service != OwnerService::Workspace || r.owner.owner_id != workspace)
        || a.mapped_project.is_some_and(|project| project != r.project_id) {
        return Err(Error::not_found());
    }
    if let Some(facts) = s.identity.experiment_operation(a) {
        crate::identity::experiment_target(facts, &r)?;
    } else {
        if r.kind == ResourceKind::Task && r.owner.owner_service == OwnerService::Experiment {
            return Err(Error::not_found());
        }
        s.store.owner_visible(a, &r)?;
        if a.continuation.is_some() || owner_mutation {
            s.identity.owner_allowed(a, r.owner.owner_service)?;
        }
    }
    let grant = s.identity.authorize(a, r.project_id, access).await?;
    Ok((r, grant.role))
}
async fn get_resource(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Resource>, Error> {
    if let Some(facts) = &a.continuation
        && matches!(facts["action"].as_str(), Some("pi_create" | "pi_resume" | "pi_stop"))
        && facts["intent"]["agentResourceId"] != json!(id)
    {
        return Err(Error::forbidden());
    }
    Ok(Json(authorized(&s, &a, id, Access::View, false).await?))
}
async fn list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(mut q): Query<ResourceListQuery>,
) -> Result<Json<Page<Resource>>, Error> {
    if let Some(workspace) = a.workspace_client() {
        if q.owner_id.is_some_and(|owner| owner != workspace) {
            return Err(Error::not_found());
        }
        q.owner_id = Some(workspace);
        let project = a.mapped_project.ok_or_else(Error::forbidden)?;
        return Ok(Json(s.store.list(&[project], &q, Some(OwnerService::Workspace)).await?));
    }
    let mut projects = s.identity.projects(&a).await?;
    if let Some(project) = a.mapped_project {
        projects.retain(|id| *id == project);
    }
    let mut owner_service = None;
    if let Some(facts) = &a.continuation {
        owner_service = Some(
            a.service
                .as_ref()
                .and_then(|service| s.identity.scenarios.get(service))
                .ok_or_else(Error::forbidden)?
                .owner_service,
        );
        q.owner_id = Some(
            facts
                .get("objectId")
                .or_else(|| facts.get("workspaceId"))
                .or_else(|| facts.get("sandboxId"))
                .and_then(Value::as_str)
                .and_then(|v| v.parse().ok())
                .ok_or_else(Error::forbidden)?,
        );
    }
    Ok(Json(s.store.list(&projects, &q, owner_service).await?))
}
async fn create(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateResource>,
) -> Result<Response, Error> {
    if body.project_id != body.owner.project_id
        || (body.owner.owner_service == OwnerService::Project
            && body.owner.owner_id != body.project_id)
    {
        return Err(Error::invalid("Owner/project mismatch"));
    }
    s.identity.owner_allowed(&a, body.owner.owner_service)?;
    if a.mapped_project.is_some_and(|project| project != body.project_id)
        || (body.owner.owner_service != OwnerService::Project && a.continuation.is_none())
        || (body.owner.owner_service == OwnerService::Sandbox && body.kind != ResourceKind::Container)
        || (body.owner.owner_service == OwnerService::Experiment
            && (body.kind == ResourceKind::Task) != s.identity.experiment_operation(&a).is_some())
    {
        return Err(Error::forbidden());
    }
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources",
        &json!({}),
        &raw,
        body.owner.owner_id,
    )?;
    let billing = s
        .identity
        .authorize(&a, body.project_id, Access::Mutate)
        .await?
        .billing;
    let digest_body = s.worker.secrets.redact(&raw);
    let mut body = body;
    if let Some(replay) = s
        .store
        .replay(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources",
            &json!({}),
            &digest_body,
            "create",
        )
        .await?
    {
        return response(replay);
    }
    if ![
        ResourceKind::Container,
        ResourceKind::Volume,
        ResourceKind::Vm,
        ResourceKind::Task,
        ResourceKind::Network,
    ]
    .contains(&body.kind)
    {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "capability_unavailable",
            "Resource kind is not implemented in this deployment",
        ));
    }
    if sqlx::query("SELECT id FROM resource.clusters WHERE id=$1")
        .bind(body.cluster_id)
        .fetch_optional(&s.store.pool)
        .await?
        .is_none()
    {
        return Err(Error::not_found());
    }
    if body.cluster_id != s.worker.cluster_id {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "cluster_unavailable",
            "No configured worker for the selected cluster",
        ));
    }
    let id = Uuid::now_v7();
    let kind_text = crate::store::enum_text(&body.kind)?;
    let mut sealed = None;
    let (plan, expiry, storage) = if body.kind == ResourceKind::Vm {
        let (plan, storage) = crate::vm::authorize_create(&s, &a, id, &body).await?;
        (plan, None, storage)
    } else if body.kind == ResourceKind::Network {
        let (plan, storage) = crate::networks::authorize_create(&s, id, &body).await?;
        (plan, None, storage)
    } else if body.kind == ResourceKind::Task {
        let (plan, storage) = crate::tasks::authorize_create(&s, &a, id, &body).await?;
        (plan, None, storage)
    } else if body.kind == ResourceKind::Container {
        let mut spec: ContainerResourceSpec = serde_json::from_value(body.spec.clone())?;
        if body.owner.owner_service == OwnerService::Sandbox && !spec.interfaces.is_empty() {
            return Err(Error::invalid("Sandbox sessions cannot attach project networks"));
        }
        if !spec.secret_env_names.is_empty() {
            return Err(Error::invalid("secretEnvNames is assigned by Resource"));
        }
        let agent = crate::pi::agent_create(a.continuation.as_ref(), &spec)?;
        if spec.desktop_base_memory.is_some() {
            return Err(Error::invalid("desktopBaseMemory is assigned by Resource"));
        }
        if spec.desktop {
            if agent || !crate::networks::access_machine(body.kind, body.owner.owner_service) {
                return Err(Error::forbidden());
            }
            let total = crate::profile::desktop_memory(&spec.profile.memory)?;
            body.spec["desktopBaseMemory"] = json!(spec.profile.memory);
            spec.profile.memory = total;
        }
        crate::secret::validate(&spec.env, &spec.secret_env)?;
        let secret_values = std::mem::take(&mut spec.secret_env);
        if !secret_values.is_empty() {
            sealed = Some(s.worker.secrets.encrypt(id, &secret_values)?);
        }
        crate::profile::resolve_builtin_image(&s.store.pool, &mut spec.profile).await?;
        if let Some(stored) = body.spec.as_object_mut() {
            stored.insert("profile".into(), serde_json::to_value(&spec.profile)?);
        }
        if let Some(stored) = body.spec.as_object_mut() {
            stored.remove("secretEnv");
            stored.insert(
                "secretEnvNames".into(),
                serde_json::to_value(secret_values.keys().collect::<Vec<_>>())?,
            );
        }
        let (profile, egress_revision) = crate::profile::authorize(
            &s.store.pool,
            &s.worker.kube,
            &s.platform,
            &spec.profile,
            Some(body.project_id),
        )
        .await?;
        if spec.desktop {
            crate::catalog::require_desktop(&s.worker, profile.image_id, &profile.image).await?;
        }
        let expiry = match spec.max_expires_at {
            Some(expires) => expires,
            None if body.owner.owner_service == OwnerService::Sandbox => {
                return Err(Error::invalid("Sandbox requires absolute maxExpiresAt"));
            }
            None => crate::parse_time("9999-12-31T23:59:59Z")?,
        };
        if expiry <= now()? {
            return Err(Error::invalid("maxExpiresAt must be in the future"));
        }
        let mut mounts = Vec::new();
        for mount in spec.volumes {
            let volume = s.store.resource(mount.resource_id).await?;
            if volume.project_id != body.project_id
                || volume.cluster_id != body.cluster_id
                || volume.kind != ResourceKind::Volume
            {
                return Err(Error::not_found());
            }
            let volume_spec: VolumeResourceSpec = serde_json::from_value(volume.spec)?;
            crate::profile::check_mount_backing(volume_spec.backing)?;
            if volume_spec.private
                && (!agent || body.owner.owner_service != OwnerService::Workspace
                    || volume.owner.owner_service != OwnerService::Workspace
                    || volume.owner.owner_id != body.owner.owner_id)
            {
                return Err(Error::forbidden());
            }
            if !volume_spec.shared && volume.owner.owner_id != body.owner.owner_id {
                return Err(Error::forbidden());
            }
            let path = std::path::Path::new(&mount.mount_path);
            let allowed = if volume_spec.private {
                mount.mount_path == crate::pi::PRIVATE && volume.status == ResourceStatus::Ready
            } else {
                mount.mount_path == "/workspace" || mount.mount_path.starts_with("/workspace/")
            };
            if !allowed
                || path.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
                || mount.sub_path.as_ref().is_some_and(|p| {
                    p.is_empty()
                        || p.starts_with('/')
                        || p.split('/').any(|c| c == ".." || c == ".")
                })
            {
                return Err(Error::invalid("Mount path escapes its authorized root"));
            }
            if mounts
                .iter()
                .any(|m: &AuthorizedMount| m.mount_path == mount.mount_path)
            {
                return Err(Error::invalid("Duplicate mount path"));
            }
            mounts.push(AuthorizedMount {
                resource_id: mount.resource_id,
                claim_name: format!("r-{}", mount.resource_id.simple()),
                mount_path: mount.mount_path,
                sub_path: mount.sub_path,
                read_only: mount.read_only,
            });
        }
        let mut interfaces = Vec::new();
        let mut interface_names = std::collections::BTreeSet::new();
        let mut interface_networks = std::collections::BTreeSet::new();
        for interface in &spec.interfaces {
            if !crate::networks::valid_interface_name(&interface.name)
                || !interface_names.insert(interface.name.clone())
                || !interface_networks.insert(interface.network_id)
            {
                return Err(Error::invalid(
                    "Interfaces need unique lowercase names (at most 15 characters, not eth0) and distinct subnets",
                ));
            }
            crate::attached_network::subnet_attachment(&s, &body, interface.network_id).await?;
            interfaces.push(crate::attached_network::Attachment {
                network_id: interface.network_id,
                interface: interface.name.clone(),
                address: None,
            });
        }
        let owner = container::ResourceOwner {
            project_id: body.project_id,
            owner_service: body.owner.owner_service,
            owner_id: body.owner.owner_id,
        };
        let plan = ContainerPlan {
            resource_id: id,
            cluster_id: body.cluster_id,
            stage: s.worker.stage,
            owner,
            profile,
            spec: ContainerSpec {
                desktop: spec.desktop,
                env: spec.env,
                ports: spec.ports,
            },
            max_expires_at: expiry.get(),
            mounts,
            env_revision: 0,
            interfaces,
            network_annotations: std::collections::BTreeMap::new(),
            in_course_window: false,
        };
        container::validate_user_spec(&plan.spec)?;
        let storage = json!({"egressPolicy":plan.profile.egress_policy,"egressPolicyRevision":egress_revision});
        (serde_json::to_value(plan)?, Some(expiry), storage)
    } else {
        let spec: VolumeResourceSpec = serde_json::from_value(body.spec.clone())?;
        if spec.disk_gib == 0
            || spec.private && (spec.shared || body.owner.owner_service != OwnerService::Workspace)
        {
            return Err(Error::invalid("Invalid volume capacity/privacy"));
        }
        if spec.private {
            let intent = crate::pi::step(a.continuation.as_ref().ok_or_else(Error::forbidden)?, "agentVolume")?;
            if !intent["privateVolumeId"].is_null() || spec.backing != VolumeBacking::Local
                || spec.delete_policy != contracts::resource::VolumeDeletePolicy::Delete
            {
                return Err(Error::forbidden());
            }
        }
        let (class, mode) = match spec.backing {
            VolumeBacking::Local => (&s.platform.workspace_storage_class, "ReadWriteOnce"),
            VolumeBacking::Network => (&s.platform.network_volume_storage_class, "ReadWriteMany"),
        };
        (
            Value::Null,
            None,
            json!({"storageClass":class,"accessMode":mode,"backing":spec.backing}),
        )
    };
    admit_credits(
        &s.worker, billing, &kind_text, &body.spec, crate::billing::gpu::Placement::New(&plan),
    ).await?;
    let mut request =
        json!({"create":body,"plan":plan,"maxExpiresAt":expiry,"billingProjectId":billing});
    if let (Some(target), Some(extra)) = (request.as_object_mut(), storage.as_object()) {
        target.extend(extra.clone());
    }
    let accepted = s
        .store
        .accept_with_secret(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources",
            &json!({}),
            &digest_body,
            id,
            body.project_id,
            "create",
            &request,
            202,
            Value::Null,
            sealed.as_ref(),
            s.platform.access.as_ref().map(|access| access.network.as_str()),
        )
        .await?;
    response(accepted)
}
pub(crate) struct PreparedCredits {
    skip: bool,
    meters: Vec<crate::billing::MeterAllocation>,
    gpu_error: Option<Error>,
}
impl PreparedCredits {
    pub(crate) fn base(kind: &str, spec: &Value) -> Self {
        if kind == "network" {
            return Self { skip: true, meters: Vec::new(), gpu_error: None };
        }
        Self { skip: false, meters: crate::billing::meters_for(kind, spec), gpu_error: None }
    }
}
/// Network reads used for Credits admission happen before the caller's transaction.
/// Any GPU discovery error is retained and only surfaces when billing is enabled,
/// keeping the disabled-billing fast path and the enabled path consistent.
pub(crate) async fn prepare_credits(
    worker: &Worker,
    kind: &str,
    spec: &Value,
    placement: crate::billing::gpu::Placement<'_>,
) -> PreparedCredits {
    let mut prepared = PreparedCredits::base(kind, spec);
    if prepared.skip {
        return prepared;
    }
    let profile = if kind == "container" { &spec["profile"] } else { spec };
    if profile["gpu"].is_object() {
        match crate::billing::gpu::candidates(worker, kind, profile, placement).await {
            Ok(meters) => prepared.meters.extend(meters),
            Err(error) => prepared.gpu_error = Some(error),
        }
    }
    prepared
}
pub(crate) async fn admit_credits_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    payer: Uuid,
    prepared: PreparedCredits,
) -> Result<(), Error> {
    if prepared.skip {
        return Ok(());
    }
    let at = time::OffsetDateTime::now_utc();
    if !crate::billing::enabled(tx, at)
        .await
        .map_err(crate::requests::billing_error)?
    {
        return Ok(());
    }
    if let Some(error) = prepared.gpu_error {
        return Err(error);
    }
    crate::billing::admit(tx, payer, &prepared.meters, at)
        .await
        .map_err(crate::requests::billing_error)
}
/// Refuse a create or restart when the paying account has no balance or a meter the
/// resource will use has no effective rate. A disabled billing configuration admits
/// everything and still records real usage. Existing resources keep running into a
/// negative balance; only new allocations and restarts are refused.
pub(crate) async fn admit_credits(
    worker: &Worker,
    payer: Uuid,
    kind: &str,
    spec: &Value,
    placement: crate::billing::gpu::Placement<'_>,
) -> Result<(), Error> {
    let prepared = prepare_credits(worker, kind, spec, placement).await;
    if prepared.skip {
        return Ok(());
    }
    let mut tx = worker.store.pool.begin().await?;
    admit_credits_in_tx(&mut tx, payer, prepared).await?;
    tx.commit().await?;
    Ok(())
}
async fn operation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ResourceOperation>, Error> {
    let op = s.store.operation(id).await?;
    authorized(&s, &a, op.resource_id, Access::View, false).await?;
    if a.continuation.as_ref().is_some_and(|facts| facts["action"] == "reclaim_volume"
        && (op.action != "delete" || facts["intent"]["resourceOperationId"] != json!(id)))
    {
        return Err(Error::forbidden());
    }
    if op.action == "pi" && a.continuation.is_none() {
        s.identity.authorize(&a, op.project_id, Access::Mutate).await?;
    }
    if a.continuation.as_ref().is_some_and(|facts|
        matches!(facts["action"].as_str(), Some("pi_create" | "pi_resume" | "pi_stop"))
        && facts["intent"]["resourceOperationId"] != json!(id)) {
        return Err(Error::forbidden());
    }
    Ok(Json(op))
}
async fn cancel_operation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Json<ResourceOperation>, Error> {
    let op = s.store.operation(id).await?;
    authorized(&s, &a, op.resource_id, Access::Mutate, true).await?;
    key(&h)?;
    if matches!(
        op.status,
        OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Cancelled
    ) {
        return Ok(Json(op));
    }
    Err(Error::new(
        StatusCode::CONFLICT,
        "capability_unavailable",
        "Only Task/import operations support cancellation",
    ))
}
async fn change(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
    h: &HeaderMap,
    (action, method, route): (&'static str, &'static str, &'static str),
    body: Value,
    request: Value,
) -> Result<Response, Error> {
    let r = authorized(s, a, id, action_access(action), true).await?;
    s.identity.continuation_request(
        a,
        method,
        route,
        &json!({"id":id}),
        &body,
        r.owner.owner_id,
    )?;
    if r.kind == ResourceKind::Network && action == "delete" {
        let users = crate::networks::in_use(&s.store.pool, id).await?;
        if !users.is_empty() {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "network_in_use",
                format!(
                    "Stop or delete the attached resources first: {}",
                    users
                        .iter()
                        .map(Uuid::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }
    if action == "start" {
        // A lost acknowledgement is not a second admission. The queued operation
        // still has to pass the current Credits gate when capacity opens.
        if let Some(replay) = s.store.replay(
            a, key(h)?, method, route, &json!({"id":id}), &body, action,
        ).await? {
            return response(replay);
        }
        // A restart is a new allocation of compute, so it faces the same Credits and
        // rate gate as a create; a running resource is never stopped by a deficit.
        admit_credits(
            &s.worker,
            r.billing_project_id,
            &crate::store::enum_text(&r.kind)?,
            &r.spec,
            crate::billing::gpu::Placement::Existing(id),
        )
        .await?;
    }
    let allowed = match r.kind {
        ResourceKind::Container => true,
        ResourceKind::Vm => ["delete", "start", "stop"].contains(&action),
        ResourceKind::Task => ["delete", "stop"].contains(&action),
        ResourceKind::Volume | ResourceKind::Network => action == "delete",
    };
    if !allowed {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "capability_unavailable",
            "Action not available for this resource kind",
        ));
    }
    if r.kind == ResourceKind::Task && action == "delete" {
        crate::tasks::ensure_outputs_settled(&s.store.pool, id).await?;
    }
    response(
        s.store
            .accept(
                a,
                key(h)?,
                method,
                route,
                &json!({"id":id}),
                &body,
                id,
                r.project_id,
                action,
                &request,
                202,
                Value::Null,
            )
            .await?,
    )
}
#[must_use]
pub fn action_access(action: &str) -> Access {
    if action == "stop" {
        Access::Operate
    } else {
        Access::Mutate
    }
}
async fn delete(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        id,
        &h,
        ("delete", "DELETE", "/api/v1/resources/{id}"),
        Value::Null,
        json!({"cancelReason":if a.continuation.as_ref().is_some_and(|facts|
            facts["action"] == "deleteSandbox" && facts["intent"]["cancelReason"] == "max_lifetime"
        ) { "max_lifetime" } else { "session_deleted" }}),
    )
    .await
}
async fn start(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        id,
        &h,
        ("start", "POST", "/api/v1/resources/{id}/start"),
        Value::Null,
        json!({}),
    )
    .await
}
async fn stop(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        id,
        &h,
        ("stop", "POST", "/api/v1/resources/{id}/stop"),
        Value::Null,
        json!({}),
    )
    .await
}
async fn update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<UpdateResource>,
) -> Result<Response, Error> {
    let r = authorized(&s, &a, id, Access::Mutate, true).await?;
    if let Some(replay) = s
        .store
        .replay(
            &a,
            key(&h)?,
            "PATCH",
            "/api/v1/resources/{id}",
            &json!({"id":id}),
            &raw,
            "update",
        )
        .await?
    {
        return response(replay);
    }
    if r.kind != ResourceKind::Container {
        return Err(Error::capability(
            "Only container specs are updated in place",
        ));
    }
    let before = expected_native_fingerprint(&s, &a, &h, id).await?;
    let mut body = body;
    let spec: ContainerResourceSpec = serde_json::from_value(body.spec.clone())?;
    let old: ContainerResourceSpec = serde_json::from_value(r.spec)?;
    if serde_json::to_value(&spec.profile)? != serde_json::to_value(&old.profile)?
        || serde_json::to_value(&spec.volumes)? != serde_json::to_value(&old.volumes)?
        || serde_json::to_value(&spec.interfaces)? != serde_json::to_value(&old.interfaces)?
        || spec.max_expires_at != old.max_expires_at
        || spec.desktop != old.desktop
        || spec.desktop_base_memory != old.desktop_base_memory
    {
        return Err(Error::forbidden());
    }
    if !spec.secret_env.is_empty() {
        return Err(Error::invalid(
            "secretEnv is write-once; recreate the resource to change it",
        ));
    }
    if !spec.secret_env_names.is_empty() && spec.secret_env_names != old.secret_env_names {
        return Err(Error::invalid("secretEnvNames is assigned by Resource"));
    }
    if let Some(name) = old
        .secret_env_names
        .iter()
        .find(|name| spec.env.contains_key(*name))
    {
        return Err(Error::unprocessable(
            "invalid_argument",
            format!("{name} appears in both env and secretEnv"),
        ));
    }
    if let Some(stored) = body.spec.as_object_mut() {
        stored.insert(
            "secretEnvNames".into(),
            serde_json::to_value(&old.secret_env_names)?,
        );
    }
    change(
        &s,
        &a,
        id,
        &h,
        ("update", "PATCH", "/api/v1/resources/{id}"),
        raw,
        json!({"revision":revision(&h)?,"spec":body.spec,"beforeFingerprint":before}),
    )
    .await
}
async fn manifest(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ResourceManifest>, Error> {
    let r = authorized(&s, &a, id, Access::View, false).await?;
    if crate::vm_probe::protected(&r) {
        return Err(Error::forbidden());
    }
    let actual = s.worker.native(r.resource_id).await?;
    let rv = kube::ResourceExt::resource_version(&actual)
        .ok_or_else(|| Error::conflict("Native resourceVersion missing"))?;
    Ok(Json(ResourceManifest {
        manifest: serde_json::to_value(actual)?,
        resource_version: rv,
    }))
}
async fn put_manifest(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<ResourceManifest>,
) -> Result<Response, Error> {
    let r = authorized(&s, &a, id, Access::Mutate, true).await?;
    if crate::vm_probe::protected(&r) {
        return Err(Error::forbidden());
    }
    if let Some(replay) = s
        .store
        .replay(
            &a,
            key(&h)?,
            "PUT",
            "/api/v1/resources/{id}/manifest",
            &json!({"id":id}),
            &raw,
            "manifest",
        )
        .await?
    {
        return response(replay);
    }
    let before = Worker::fingerprint(&s.worker.native(id).await?)?;
    let expected =
        if_match(&h).ok_or_else(|| Error::invalid("If-Match resourceVersion required"))?;
    if expected != body.resource_version {
        return Err(Error::conflict("Header/body resourceVersion mismatch"));
    }
    if r.kind == ResourceKind::Container {
        let plan: Option<Value> =
            sqlx::query_scalar("SELECT plan FROM resource.resource_locations WHERE resource_id=$1")
                .bind(id)
                .fetch_one(&s.store.pool)
                .await?;
        let plan: ContainerPlan = serde_json::from_value(
            plan.ok_or_else(|| Error::conflict("Container is not provisioned yet"))?,
        )?;
        manifest_violation(&plan, &body.manifest)?;
    }
    change(
        &s,
        &a,
        id,
        &h,
        ("manifest", "PUT", "/api/v1/resources/{id}/manifest"),
        raw,
        json!({"manifest":body.manifest,"resourceVersion":expected,"beforeFingerprint":before}),
    )
    .await
}
fn manifest_violation(plan: &ContainerPlan, manifest: &Value) -> Result<(), Error> {
    let unprocessable = |detail: &str| Error::unprocessable("invalid_argument", detail);
    let manifest: kube::core::DynamicObject = serde_json::from_value(manifest.clone())
        .map_err(|_| unprocessable("manifest is not a Kubernetes object"))?;
    match container::validate_manifest(plan, &manifest) {
        Ok(_) => Ok(()),
        Err(container::CoreError::Invalid(detail)) => Err(unprocessable(detail)),
        Err(container::CoreError::IdentityChanged) => Err(unprocessable(
            "manifest must keep the resource name and namespace",
        )),
        Err(container::CoreError::Json(_)) => Err(unprocessable("manifest has malformed fields")),
        Err(other) => Err(other.into()),
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WaitQuery {
    #[serde(default)]
    wait_seconds: u8,
}
async fn execute(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(wait): Query<WaitQuery>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateExecution>,
) -> Result<Response, Error> {
    if wait.wait_seconds > 60 {
        return Err(Error::invalid("waitSeconds must be 0..60"));
    }
    let resource = authorized(&s, &a, id, Access::Operate, false).await?;
    if let Some(replay) = s
        .store
        .replay(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources/{id}/executions",
            &json!({"id":id}),
            &raw,
            "execution",
        )
        .await?
    {
        return response(replay);
    }
    if resource.kind != ResourceKind::Container {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "execution_unsupported",
            "Executions run only in container resources",
        ));
    }
    if matches!(
        resource.status,
        ResourceStatus::Deleting | ResourceStatus::Deleted | ResourceStatus::Failed
    ) {
        return Err(Error::conflict("Resource cannot accept execution"));
    }
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/executions",
        &json!({"id":id}),
        &raw,
        resource.owner.owner_id,
    )?;
    let execution_id = validate_execution_request(&s.store, id, &body).await?;
    let execution = Execution {
        execution_id,
        resource_id: id,
        state: ExecutionState::Queued,
        argv: body.argv.clone(),
        shell: body.shell.clone(),
        cwd: body.cwd.clone(),
        timeout_seconds: body.timeout_seconds,
        created_at: now()?,
        started_at: None,
        finished_at: None,
        exit_code: None,
        cancel_requested: false,
        cancel_reason: None,
        diagnostic_code: None,
        stdout: OutputPreview::default(),
        stderr: OutputPreview::default(),
        output_available: true,
    };
    let accepted = s
        .store
        .accept(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources/{id}/executions",
            &json!({"id":id}),
            &raw,
            id,
            resource.project_id,
            "execution",
            &json!({"execution":body}),
            202,
            serde_json::to_value(execution)?,
        )
        .await?;
    let replay: Execution = serde_json::from_value(accepted.response.body.clone())?;
    if wait.wait_seconds > 0 {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(u64::from(wait.wait_seconds));
        loop {
            let e = s.store.execution(id, replay.execution_id).await?;
            if !matches!(e.state, ExecutionState::Queued | ExecutionState::Running)
                || tokio::time::Instant::now() >= deadline
            {
                return Ok((StatusCode::ACCEPTED, Json(e)).into_response());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    response(accepted)
}
async fn executions(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Execution>>, Error> {
    authorized(&s, &a, id, Access::View, false).await?;
    Ok(Json(s.store.executions(id, &q).await?))
}
async fn execution(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((id, eid)): Path<(Uuid, Uuid)>,
) -> Result<Json<Execution>, Error> {
    authorized(&s, &a, id, Access::View, false).await?;
    Ok(Json(s.store.execution(id, eid).await?))
}
async fn cancel_execution(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((id, eid)): Path<(Uuid, Uuid)>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CancelExecution>,
) -> Result<Response, Error> {
    let resource = authorized(&s, &a, id, Access::Operate, false).await?;
    let mut e = s.store.execution(id, eid).await?;
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/executions/{executionId}/cancel",
        &json!({"id":id,"executionId":eid}),
        &raw,
        resource.owner.owner_id,
    )?;
    if matches!(e.state, ExecutionState::Queued | ExecutionState::Running) {
        e.cancel_requested = true;
        e.cancel_reason = body.cancel_reason;
        if e.state == ExecutionState::Queued {
            e.state = ExecutionState::Cancelled;
            e.finished_at = Some(now()?);
        }
    }
    response(
        s.store
            .accept(
                &a,
                key(&h)?,
                "POST",
                "/api/v1/resources/{id}/executions/{executionId}/cancel",
                &json!({"id":id,"executionId":eid}),
                &raw,
                id,
                resource.project_id,
                "cancelExecution",
                &json!({"executionId":eid,"cancelReason":body.cancel_reason}),
                200,
                serde_json::to_value(e)?,
            )
            .await?,
    )
}
async fn retry_operation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    let operation = s.store.operation(id).await?;
    let resource = authorized(&s, &a, operation.resource_id, Access::Mutate, true).await?;
    if a.continuation.as_ref().is_some_and(|facts| facts["action"] == "reclaim_volume"
        && (operation.action != "delete" || facts["intent"]["resourceOperationId"] != json!(id)))
    {
        return Err(Error::forbidden());
    }
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/operations/{id}/retry",
        &json!({"id":id}),
        &Value::Null,
        resource.owner.owner_id,
    )?;
    if operation.action == "pi" {
        let facts = a.continuation.as_ref().ok_or_else(Error::forbidden)?;
        let step = if facts["action"] == "pi_stop" { "piStop" } else { "piStart" };
        let intent = crate::pi::bound_step(&resource, facts, step)?;
        if intent["resourceOperationId"] != json!(id) {
            return Err(Error::forbidden());
        }
    }
    if operation.action == "start" {
        // Retrying a failed start is another allocation of compute, so it faces the
        // same Credits and rate gate as a fresh start.
        admit_credits(
            &s.worker,
            resource.billing_project_id,
            &crate::store::enum_text(&resource.kind)?,
            &resource.spec,
            crate::billing::gpu::Placement::Existing(resource.resource_id),
        )
        .await?;
    }
    s.worker.validate_retry_native(id).await?;
    let replay = s.store.retry(
        &a,
        key(&h)?,
        id,
        s.platform.access.as_ref().map(|access| access.network.as_str()),
    ).await?;
    Ok((
        StatusCode::from_u16(replay.status).map_err(|_| Error::invalid("Invalid stored status"))?,
        Json(replay.body),
    )
        .into_response())
}
fn cluster_status(row: &sqlx::postgres::PgRow) -> Result<ClusterStatus, Error> {
    // A killed leader cannot mark itself unavailable. Use the database clock
    // for both timestamps and stop reporting ready after one missed Lease.
    let now: time::OffsetDateTime = row.try_get("observed_now")?;
    let last_seen: Option<time::OffsetDateTime> = row.try_get("last_observed_at")?;
    Ok(cluster::lease_status(row.try_get("status")?, last_seen, now))
}

fn cluster_row(row: &sqlx::postgres::PgRow, s: &ApiState) -> Result<Cluster, Error> {
    let id: Uuid = row.try_get("id")?;
    if id != s.worker.cluster_id || row.try_get::<&str, _>("name")? != "primary" {
        return Err(Error::not_found());
    }
    let (labels, revision) = cluster::decode_labels(row.try_get("labels")?)?;
    Ok(Cluster {
        id,
        name: row.try_get("name")?,
        kube_system_uid: row
            .try_get::<Option<String>, _>("kube_system_uid")?
            .ok_or_else(|| Error::unavailable("Cluster physical identity not verified"))?,
        api_server: s.primary.api_server.clone(),
        access_base_url: s.primary.access.clone(),
        labels,
        revision,
        status: cluster_status(row)?,
        created_at: crate::timestamp(row.try_get("created_at")?)?,
    })
}
async fn get_cluster(
    State(s): State<Arc<ApiState>>,
    Extension(_a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Cluster>, Error> {
    if id != s.worker.cluster_id {
        return Err(Error::not_found());
    }
    let row = sqlx::query("SELECT id,name,labels,status,last_observed_at,kube_system_uid,created_at,now() AS observed_now FROM resource.clusters WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    Ok(Json(cluster_row(&row, &s)?))
}
async fn list_clusters(
    State(s): State<Arc<ApiState>>,
    Extension(_a): Extension<Actor>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Cluster>>, Error> {
    q.limit().map_err(Error::invalid)?;
    let pos = q
        .cursor
        .as_deref()
        .map(persistence::mutation::decode_position)
        .transpose()?;
    let rows=sqlx::query("SELECT id,name,labels,status,last_observed_at,kube_system_uid,created_at,now() AS observed_now FROM resource.clusters WHERE id=$3 AND name='primary' AND ($1::timestamptz IS NULL OR (created_at,id)<($1,$2))").bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.map(|p|p.id)).bind(s.worker.cluster_id).fetch_all(&s.store.pool).await?;
    let items = rows.iter()
        .map(|row| cluster_row(row, &s))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(Page { items, next_cursor: None }))
}
async fn validate_execution_request(
    store: &Store,
    id: Uuid,
    body: &CreateExecution,
) -> Result<Uuid, Error> {
    if body.argv.is_some() == body.shell.is_some()
        || body.argv.as_ref().is_some_and(Vec::is_empty)
        || body.timeout_seconds == 0
    {
        return Err(Error::invalid(
            "Exactly one nonempty argv or shell is required",
        ));
    }
    if !(body.cwd == "/workspace" || body.cwd.starts_with("/workspace/"))
        || std::path::Path::new(&body.cwd)
            .components()
            .any(|p| p == std::path::Component::ParentDir)
    {
        return Err(Error::new(
            StatusCode::BAD_REQUEST,
            "path_outside_workspace",
            "cwd must be within /workspace",
        ));
    }
    let plan: Value =
        sqlx::query_scalar("SELECT plan FROM resource.resource_locations WHERE resource_id=$1")
            .bind(id)
            .fetch_one(&store.pool)
            .await?;
    let plan = ContainerPlan::deserialize(&plan)?;
    if body.timeout_seconds > plan.profile.max_timeout_seconds {
        return Err(Error::invalid("Execution timeout exceeds profile"));
    }
    let execution_id = body.execution_id.unwrap_or_else(Uuid::now_v7);
    if execution_id.get_version_num() != 7 {
        return Err(Error::invalid("executionId must be UUIDv7"));
    }
    Ok(execution_id)
}
async fn expected_native_fingerprint(
    s: &ApiState,
    actor: &Actor,
    headers: &HeaderMap,
    id: Uuid,
) -> Result<Value, Error> {
    let generation = headers.get("X-Labweaver-Expected-Generation");
    let hash = headers.get("X-Labweaver-Expected-Spec-Sha256");
    match (generation, hash) {
        (None, None) => Worker::fingerprint(&s.worker.native(id).await?),
        (Some(generation), Some(hash)) => {
            if !actor
                .service
                .as_ref()
                .is_some_and(|service| s.identity.scenarios.contains_key(service))
            {
                return Err(Error::forbidden());
            }
            let generation = generation
                .to_str()
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| Error::invalid("Expected generation must be positive"))?;
            let hash: persistence::Sha256Digest = hash
                .to_str()
                .map_err(|_| Error::invalid("Invalid native spec hash"))?
                .parse()
                .map_err(|_| Error::invalid("Invalid native spec hash"))?;
            Ok(json!({"generation":generation,"specSha256":hash.to_string()}))
        }
        _ => Err(Error::invalid(
            "Both native preview precondition headers are required",
        )),
    }
}

#[cfg(test)]
mod service_route_tests {
    use super::{CALLER_TOKEN, HeaderMap, SERVICE_ONLY, authorize_service_route, service_only_route};

    #[test]
    fn service_only_routes_never_discard_forwarded_callers() {
        let mut headers = HeaderMap::new();
        headers.insert(CALLER_TOKEN, http::HeaderValue::from_static("forwarded"));
        for route in SERVICE_ONLY {
            assert!(service_only_route(route, &headers).is_err());
            assert!(service_only_route(route, &HeaderMap::new()).unwrap());
        }
        assert!(!service_only_route("/api/v1/resources", &headers).unwrap());
        assert!(!service_only_route("/internal/v1/nodes/{nodeName}/impact", &headers).unwrap());
    }

    #[test]
    fn restrict_usage_and_pool_operations_to_expected_clients() {
        for (method, route, experiment_allowed) in [
            ("GET", "/internal/v1/usage", false),
            ("GET", "/internal/v1/pools", true),
            ("POST", "/internal/v1/pools", true),
            ("DELETE", "/internal/v1/pools/{id}", false),
            ("POST", "/internal/v1/pools/reserve-project", false),
            ("GET", "/internal/v1/pools/{id}/allocation", false),
        ] {
            for client in ["labweaver-access-gateway", "labweaver-workspace", "labweaver-sandbox"] {
                assert!(authorize_service_route(route, method, client).is_err());
            }
            assert!(authorize_service_route(route, method, "labweaver-supervisor").is_ok());
            assert_eq!(
                authorize_service_route(route, method, "labweaver-experiment").is_ok(),
                experiment_allowed
            );
        }
    }
}
