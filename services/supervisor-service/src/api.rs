use crate::{
    Error,
    identity::{self, Actor},
    store::{Change, Store},
};
use auth::{ServiceTokenVerifier, caller::CallerTokenVerifier};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use contracts::platform::{
    Consumer, ConsumerSettings, CreateConsumer, CreateProject, ListQuery, Page, Project,
    ProjectMember, SetBillingProject, SetProjectMember, UpdateProject, UserOperationEvent,
};
use http::{HeaderMap, StatusCode};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub credential_keys: auth::KeyRing,
    pub directory: crate::directory::Directory,
    pub callers: CallerTokenVerifier,
    pub services: ServiceTokenVerifier,
    pub interactive_clients: std::collections::BTreeSet<String>,
    pub operation_sources: BTreeMap<String, String>,
    pub resource_service_client_id: String,
    /// Outbound client for the M9 pool and usage calls.
    pub resource: crate::accounts::ResourceClient,
    /// `node_admin` only on the deployment stage bootstrap bound `lw-node-admin` to.
    pub platform_stage: String,
}
pub fn router(state: Arc<ApiState>) -> Router {
    let public = Router::new()
        .route("/api/v1/projects", get(list_projects).post(create_project))
        .route(
            "/api/v1/projects/{id}",
            get(get_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route("/api/v1/projects/{id}/members", get(list_members).post(set_member))
        .route("/api/v1/projects/{id}/members/{subjectId}", get(get_member).patch(update_member).delete(remove_member))
        .route("/api/v1/projects/{id}/billing", put(set_billing))
        .route("/api/v1/projects/operations/{id}", get(get_operation))
        .route("/api/v1/directory/users", get(directory_users))
        .route("/api/v1/user-operations", get(list_user_operations))
        .route("/api/v1/admin/clients", get(list_clients).post(create_client))
        .route("/api/v1/admin/clients/{id}", get(get_client).patch(update_client).delete(disable_client))
        .route("/api/v1/admin/clients/{id}/rotate", post(rotate_client))
        .route("/api/v1/admin/ops/nodes/{nodeName}/diagnostics", get(crate::ops::diagnostics))
        .route("/api/v1/admin/ops/nodes/{nodeName}/impact", get(crate::ops::impact))
        .route("/api/v1/admin/ops/nodes/{nodeName}/operations", post(crate::ops::operate))
        .route("/api/v1/admin/ops/nodes/{nodeName}/operations/{id}", get(crate::ops::receipt))
        .route("/internal/v1/external-subjects/resolve", post(resolve_external))
        .route("/internal/v1/consumer", get(current_consumer))
        .merge(crate::foundation_api::authenticated())
        // M9: Resource re-checks the approver's authority on every decision.
        .route(
            "/internal/v1/organizations/{id}/admins",
            get(crate::m9::organization_admins),
        )
        // M10: workspace-service resolves the forwarded caller's local policy here.
        .route(
            "/internal/v1/authorization",
            get(crate::m9::caller_authorization),
        )
        // M10: workspace-service asks for one project's role, payer and Workspace.
        .route(
            "/internal/v1/projects/{id}/authorization",
            get(crate::m9::project_authorization),
        )
        .route(
            "/internal/v1/site-settings/root-pool-configured",
            post(crate::m9::root_pool_configured),
        )
        .route(
            "/api/v1/organizations/{id}/usage",
            get(crate::m9::organization_usage),
        )
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            authenticate,
        ));
    public
        .merge(
            Router::new()
                .route("/internal/v1/user-operations", post(project_operation))
                // M12 4.2: Alertmanager webhook; the handler verifies the
                // service identity itself (no caller-token header on it).
                .route("/internal/v1/alerts", post(crate::m9::platform_alerts))
                // M11 teaching: experiment-service calls these with its own
                // service identity; each handler verifies it itself.
                .route(
                    "/internal/v1/organizations/{id}/members",
                    get(crate::courses::organization_member),
                )
                .route(
                    "/internal/v1/courses/payer-project",
                    post(crate::courses::create_payer_project),
                )
                .route(
                    "/internal/v1/courses/student-project",
                    post(crate::courses::create_student_project),
                )
                .route(
                    "/internal/v1/courses/sync-projects",
                    post(crate::courses::sync_projects),
                )
                .route(
                    "/internal/v1/directory/resolve",
                    post(crate::courses::resolve_directory),
                )
                .route(
                    "/internal/v1/projects/{id}/purge",
                    post(crate::courses::purge_project),
                ),
        )
        .merge(crate::foundation_api::unauthenticated())
        .route("/internal/v1/billing-bindings/readiness", get(billing_bindings))
        .route(
            "/healthz",
            get(|| async {
                Json(serde_json::json!({"service":"supervisor-service","status":"ok"}))
            }),
        )
        .with_state(state)
}
async fn authenticate(
    State(state): State<Arc<ApiState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let actor = identity::authenticate(
        &state.store.pool,
        &state.callers,
        &state.services,
        &state.interactive_clients,
        request.headers(),
    )
    .await?;
    if request.uri().path().starts_with("/internal/")
        && !request.headers().contains_key(auth::caller::CALLER_TOKEN)
    {
        return Err(Error::forbidden());
    }
    if actor.client_id.starts_with("lw-workspace-") {
        // This is not a person or a project-wide consumer. Only Resource and
        // Workspace may resolve its local role; it cannot mutate Supervisor.
        let service = actor.service.as_ref().ok_or_else(Error::forbidden)?;
        let path = request.uri().path();
        let project = actor.mapped_project.ok_or_else(Error::forbidden)?;
        if request.method() != http::Method::GET
            || !(service == &state.resource_service_client_id
                || state.operation_sources.get(service).is_some_and(|source| source == "workspace"))
            || !(path == "/internal/v1/authorization"
                || path == format!("/internal/v1/projects/{project}/authorization")
                || path == format!("/api/v1/projects/{project}"))
        {
            return Err(Error::forbidden());
        }
    }
    request.extensions_mut().insert(actor);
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
            Error::invalid("Request path, query or JSON body violates the contract")
                .into_response(),
        );
    }
    Ok(response)
}
pub(crate) use persistence::{MutationJson, idempotency_key as key, revision};
pub(crate) fn id(id: Uuid) -> Result<Uuid, Error> {
    if id.get_version_num() == 7 {
        Ok(id)
    } else {
        Err(Error::invalid("Identifier must be UUIDv7"))
    }
}
pub(crate) fn response(value: persistence::mutation::MutationResponse) -> Result<Response, Error> {
    Ok((
        StatusCode::from_u16(value.status).map_err(|_| Error::invalid("Invalid stored status"))?,
        Json(value.body),
    )
        .into_response())
}
pub(crate) struct EmptyMutation;
impl<S: Send + Sync> axum::extract::FromRequest<S> for EmptyMutation {
    type Rejection = Error;
    async fn from_request(request: Request, state: &S) -> Result<Self, Error> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| Error::invalid("Unexpected request body"))?;
        if !bytes.is_empty()
            && contracts::parse_strict_json::<serde_json::Value>(&bytes)
                .map_err(|_| Error::invalid("Unexpected request body"))?
                != serde_json::Value::Null
        {
            return Err(Error::invalid(
                "This operation does not accept a request body",
            ));
        }
        Ok(Self)
    }
}
async fn list_projects(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Project>>, Error> {
    Ok(Json(s.store.list_projects(&a, &q).await?))
}
async fn create_project(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateProject>,
) -> Result<Response, Error> {
    let result = s
        .store
        .change(&a, key(&h)?, Change::CreateProject(body), &raw)
        .await?;
    let project = result.body["id"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            Error::unavailable("Project creation response lost its identifier")
        })?;
    let organization = result.body["organizationId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok());
    if let Err(error) = s.resource.reserve_project_quota(project, organization).await {
        // The project row is already committed. Return the refusal so the caller
        // sees pool_unconfigured / organization_pool_exhausted; an idempotent retry
        // replays the create and attempts the reservation again.
        tracing::warn!(
            event = "supervisor.project.quota_reservation_failed",
            project = %project,
            diagnostic_code = error.code,
            http_status = error.status.as_u16()
        );
        return Err(error);
    }
    response(result)
}
async fn get_project(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
) -> Result<Json<Project>, Error> {
    Ok(Json(s.store.get_project(&a, id(value)?).await?))
}
async fn update_project(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<UpdateProject>,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::UpdateProject {
                    id: id(value)?,
                    revision: revision(&h)?,
                    body,
                },
                &raw,
            )
            .await?,
    )
}
async fn delete_project(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::DeleteProject {
                    id: id(value)?,
                    revision: revision(&h)?,
                },
                &serde_json::Value::Null,
            )
            .await?,
    )
}
async fn list_members(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<ProjectMember>>, Error> {
    Ok(Json(s.store.list_members(&a, id(value)?, &q).await?))
}
async fn set_member(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: member, raw }: MutationJson<SetProjectMember>,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::SetMember {
                    id: id(value)?,
                    member,
                    update: false,
                },
                &raw,
            )
            .await?,
    )
}
#[derive(serde::Deserialize)]
pub(crate) struct IssuerQuery {
    pub issuer: String,
}
async fn get_member(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((value, subject)): Path<(Uuid, String)>,
    Query(q): Query<IssuerQuery>,
) -> Result<Json<ProjectMember>, Error> {
    s.store.get_project(&a, id(value)?).await?;
    let row = sqlx::query(
        concat!("SELECT * FROM ", crate::store::effective_memberships!(), " m WHERE project_id=$1 AND issuer=$2 AND subject_id=$3"),
    )
    .bind(value)
    .bind(q.issuer)
    .bind(subject)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(Error::not_found)?;
    Ok(Json(crate::store::member(&row)?))
}
async fn update_member(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((value, subject)): Path<(Uuid, String)>,
    h: HeaderMap,
    MutationJson { typed: member, raw }: MutationJson<SetProjectMember>,
) -> Result<Response, Error> {
    if member.subject_id != subject {
        return Err(Error::invalid("subjectId must match the route"));
    }
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::SetMember {
                    id: id(value)?,
                    member,
                    update: true,
                },
                &raw,
            )
            .await?,
    )
}
async fn remove_member(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((value, subject)): Path<(Uuid, String)>,
    Query(q): Query<IssuerQuery>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::RemoveMember {
                    id: id(value)?,
                    subject,
                    issuer: q.issuer,
                },
                &serde_json::Value::Null,
            )
            .await?,
    )
}
async fn set_billing(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<SetBillingProject>,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::SetBilling {
                    id: id(value)?,
                    revision: revision(&h)?,
                    billing: body.billing_project_id,
                },
                &raw,
            )
            .await?,
    )
}
async fn get_operation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
) -> Result<Response, Error> {
    let operation = s
        .store
        .get_operation(&a, id(value)?, &s.credential_keys)
        .await?;
    let mut response = Json(operation).into_response();
    response.headers_mut().insert(
        http::header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}
async fn list_clients(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Consumer>>, Error> {
    Ok(Json(s.store.list_clients(&a, &q).await?))
}
async fn create_client(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateConsumer>,
) -> Result<Response, Error> {
    response(
        s.store
            .change(&a, key(&h)?, Change::CreateClient(body), &raw)
            .await?,
    )
}
async fn get_client(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
) -> Result<Json<Consumer>, Error> {
    Ok(Json(s.store.get_client(&a, id(value)?).await?))
}
async fn update_client(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson {
        typed: settings,
        raw,
    }: MutationJson<ConsumerSettings>,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::UpdateClient {
                    id: id(value)?,
                    revision: revision(&h)?,
                    settings,
                },
                &raw,
            )
            .await?,
    )
}
async fn rotate_client(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::RotateClient { id: id(value)? },
                &serde_json::Value::Null,
            )
            .await?,
    )
}
async fn disable_client(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::DisableClient { id: id(value)? },
                &serde_json::Value::Null,
            )
            .await?,
    )
}
async fn resolve_external(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    response(
        s.store
            .change(
                &a,
                key(&h)?,
                Change::ResolveExternal,
                &serde_json::Value::Null,
            )
            .await?,
    )
}
async fn project_operation(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    Json(event): Json<UserOperationEvent>,
) -> Result<StatusCode, Error> {
    use sqlx::Row;
    let service = s
        .services
        .authenticate_with_permission(&h, "invoke")
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Verified service token required",
            )
        })?;
    if s.operation_sources.get(&service.client_id) != Some(&event.source_service) {
        return Err(Error::forbidden());
    }
    let mut tx = s.store.pool.begin().await?;
    let status = serde_json::to_value(event.status)?;
    let status = status
        .as_str()
        .ok_or_else(|| Error::invalid("Invalid operation status"))?;
    sqlx::query("INSERT INTO platform.user_operations(source_service,source_operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING").bind(&event.source_service).bind(event.source_operation_id.as_uuid()).bind(event.project_id.map(contracts::ProjectId::as_uuid)).bind(&event.actor).bind(&event.client_id).bind(event.object_id).bind(&event.action).bind(status).bind(event.created_at.get()).bind(&event.actor_issuer).execute(&mut *tx).await?;
    let row=sqlx::query("SELECT to_jsonb(u) AS facts,created_at FROM platform.user_operations u WHERE source_service=$1 AND source_operation_id=$2 FOR UPDATE").bind(&event.source_service).bind(event.source_operation_id.as_uuid()).fetch_optional(&mut *tx).await?.ok_or_else(||Error::conflict("Operation ID belongs to another source"))?;
    let existing: serde_json::Value = row.try_get("facts")?;
    for (key, value) in [
        ("actor", serde_json::json!(event.actor)),
        ("actor_issuer", serde_json::json!(event.actor_issuer)),
        ("client_id", serde_json::json!(event.client_id)),
        ("project_id", serde_json::json!(event.project_id)),
        ("object_id", serde_json::json!(event.object_id)),
        ("action", serde_json::json!(event.action)),
    ] {
        if existing[key] != value {
            return Err(Error::conflict("Source operation identity cannot change"));
        }
    }
    if row.try_get::<time::OffsetDateTime, _>("created_at")? != event.created_at.get() {
        return Err(Error::conflict("Source operation timestamp cannot change"));
    }
    let observed = existing["status"]
        .as_str()
        .ok_or_else(|| Error::conflict("Invalid stored source status"))?;
    if observed != status && (!matches!(observed, "accepted" | "running") || status == "accepted") {
        return Err(Error::conflict("Source operation status cannot regress"));
    }
    sqlx::query("UPDATE platform.user_operations SET status=$3 WHERE source_service=$1 AND source_operation_id=$2").bind(&event.source_service).bind(event.source_operation_id.as_uuid()).bind(status).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn list_user_operations(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<UserOperationEvent>>, Error> {
    Ok(Json(s.store.list_user_operations(&a, &q).await?))
}
async fn current_consumer(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
) -> Result<Json<Consumer>, Error> {
    let id = a.consumer_id.ok_or_else(Error::forbidden)?;
    let row=sqlx::query("SELECT * FROM platform.service_clients WHERE consumer_id=$1 AND enabled AND provisioning_state='ready'").bind(id).fetch_optional(&s.store.pool).await?.ok_or_else(Error::forbidden)?;
    Ok(Json(crate::store::consumer(&row)?))
}
async fn billing_bindings(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
) -> Result<Json<contracts::platform::BillingBindings>, Error> {
    use contracts::platform::{BillingBinding, BillingBindingKind, BillingBindings};
    use sqlx::Row;
    let service = s
        .services
        .authenticate_with_permission(&h, "invoke")
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Verified service token required",
            )
        })?;
    if service.client_id != s.resource_service_client_id {
        return Err(Error::forbidden());
    }
    let rows=sqlx::query("SELECT consumer_id AS id,billing_project_id,enabled,'consumer' AS kind FROM platform.service_clients UNION ALL SELECT id,billing_project_id,deleted_at IS NULL,'project' FROM platform.projects WHERE billing_project_id<>id ORDER BY id").fetch_all(&s.store.pool).await?;
    let bindings = rows
        .into_iter()
        .map(|row| {
            Ok(BillingBinding {
                source_kind: if row.try_get::<String, _>("kind")? == "consumer" {
                    BillingBindingKind::Consumer
                } else {
                    BillingBindingKind::Project
                },
                source_id: row.try_get("id")?,
                billing_project_id: row.try_get("billing_project_id")?,
                enabled: row.try_get("enabled")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Json(BillingBindings { bindings }))
}
async fn directory_users(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<contracts::platform::DirectoryQuery>,
) -> Result<Json<Vec<contracts::platform::DirectoryUser>>, Error> {
    s.store.authorize_directory(&a).await?;
    Ok(Json(s.directory.search(&q.query).await?))
}
