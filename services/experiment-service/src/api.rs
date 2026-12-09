use crate::{
    Error,
    client::Clients,
    store::{Actor, Store},
};
use auth::{
    ServiceTokenVerifier,
    caller::{CallerTokenVerifier, VerifiedCaller},
};
use axum::{
    Extension, Json, Router,
    extract::{Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get},
};
use contracts::{
    experiment_catalog::{EXPERIMENT_ROUTES, Route},
    platform::ListQuery,
};
use http::StatusCode;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub callers: CallerTokenVerifier,
    pub services: ServiceTokenVerifier,
    pub clients: Clients,
    pub resource_service_client_id: String,
}
#[derive(Clone)]
struct Identity {
    actor: Option<Actor>,
    caller: Option<VerifiedCaller>,
}
pub fn router(state: Arc<ApiState>) -> Router {
    let mut api = Router::new();
    for route in EXPERIMENT_ROUTES {
        let handler = match route.method {
            "get" => MethodRouter::new().get(dispatch),
            "post" => MethodRouter::new().post(dispatch),
            _ => continue,
        }
        .layer(Extension(route));
        api = api.route(route.path, handler);
    }
    api.route_layer(middleware::from_fn_with_state(
        Arc::clone(&state),
        authenticate,
    ))
    .route("/internal/v1/billing-bindings", get(billing_bindings))
    .route("/healthz", get(|| async { Json(serde_json::json!({"service":"experiment-service","status":"ok"})) }))
    .with_state(state)
}
async fn authenticate(
    State(s): State<Arc<ApiState>>,
    mut req: Request,
    next: Next,
) -> Result<Response, Error> {
    let unauthorized = || {
        Error::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "A valid caller and service token are required",
        )
    };
    let service_read = req.method() == http::Method::GET
        && req
            .uri()
            .path()
            .starts_with("/api/v1/experiments/operations/")
        && !req.headers().contains_key(auth::caller::CALLER_TOKEN);
    if service_read
        && s.services
            .authenticate_with_permission(req.headers(), "invoke")
            .await
            .is_ok()
    {
        req.extensions_mut().insert(Identity {
            actor: None,
            caller: None,
        });
        return Ok(next.run(req).await);
    }
    let caller = if req.headers().contains_key(auth::caller::CALLER_TOKEN) {
        s.callers
            .authenticate_forwarded(&s.services, req.headers())
            .await
            .map_err(|_| unauthorized())?
            .1
    } else {
        s.callers
            .authenticate(req.headers())
            .await
            .map_err(|_| unauthorized())?
    };
    auth::caller::delegation_headers(req.headers(), false).map_err(|_| Error::forbidden())?;
    let actor = s.clients.actor(&caller).await?;
    req.extensions_mut().insert(Identity {
        actor: Some(actor),
        caller: Some(caller),
    });
    let response = next.run(req).await;
    if [StatusCode::BAD_REQUEST, StatusCode::UNPROCESSABLE_ENTITY].contains(&response.status())
        && response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            != Some("application/problem+json")
    {
        return Ok(Error::invalid("Path, query or body violates the contract").into_response());
    }
    Ok(response)
}
async fn dispatch(
    State(s): State<Arc<ApiState>>,
    Extension(route): Extension<&'static Route>,
    Extension(identity): Extension<Identity>,
    Query(q): Query<ListQuery>,
    req: Request,
) -> Result<Response, Error> {
    let mut params = BTreeMap::new();
    for (template, actual) in route.path.split('/').zip(req.uri().path().split('/')) {
        if let Some(name) = template.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
            let id = Uuid::parse_str(actual).map_err(|_| Error::invalid("Invalid UUID"))?;
            if id.get_version_num() != 7 {
                return Err(Error::invalid("Identifiers must be UUIDv7"));
            }
            params.insert(name, id);
        }
    }
    let id = params.get("id").copied();
    if route.id == "experimentGetOperation" {
        return Ok(Json(
            s.store
                .operation(identity.actor.as_ref(), id.ok_or_else(Error::not_found)?)
                .await?,
        )
        .into_response());
    }
    let actor = identity.actor.as_ref().ok_or_else(Error::forbidden)?;
    if route.method == "get" {
        let (kind, object, parent) = match route.id {
            "experimentListCourses" => ("courses", None, None),
            "experimentGetCourse" => ("courses", id, None),
            "experimentListMembers" => ("members", None, id),
            "experimentListGroups" => ("groups", None, id),
            "experimentListSections" => ("sections", None, id),
            "experimentList" => ("experiments", None, None),
            "experimentGet" => ("experiments", id, None),
            "experimentListReleases" => ("releases", None, id),
            "experimentListExtensions" => ("extensions", None, id),
            "experimentListAssignments" => ("assignments", None, id),
            "experimentGetAssignment" => ("assignments", id, None),
            "experimentListSubmissions" => ("submissions", None, id),
            "experimentGradebook" => ("grades", None, id),
            "experimentListEvaluations" => ("evaluations", None, None),
            "experimentGetEvaluation" => ("evaluations", id, None),
            "experimentGetSubmission" => ("submissions", id, None),
            "experimentListAppeals" => ("appeals", None, id),
            "experimentGetInvite" => {
                return Ok(Json(serde_json::json!(
                    s.store
                        .invite_state(actor, id.ok_or_else(Error::not_found)?)
                        .await?
                ))
                .into_response())
            }
            _ => return Err(Error::not_found()),
        };
        if route.id == "experimentExportGradebook" {
            let csv = s
                .store
                .gradebook_csv(actor, parent.ok_or_else(Error::not_found)?)
                .await?;
            return Ok((
                [(http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                csv,
            )
                .into_response());
        }
        if let Some(parent) = parent {
            let parent_kind = if ["members", "groups", "sections"].contains(&kind) {
                "courses"
            } else if kind == "appeals" {
                "submissions"
            } else {
                "experiments"
            };
            s.store
                .read(
                    actor,
                    parent_kind,
                    Some(parent),
                    None,
                    &ListQuery::default(),
                )
                .await?;
        }
        let value = s.store.read(actor, kind, object, parent, &q).await?;
        return Ok(Json(value).into_response());
    }
    let key = persistence::idempotency_key(req.headers())?.to_owned();
    let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| Error::invalid("Body exceeds 2 MiB"))?;
    let mut body = if bytes.is_empty() {
        Value::Null
    } else {
        contracts::parse_strict_json(&bytes)
            .map_err(|_| Error::invalid("Invalid or duplicate-key JSON"))?
    };
    if route.body.is_none() && !body.is_null() {
        return Err(Error::invalid("This operation accepts no body"));
    }
    if route.id == "experimentCreateCourse" {
        body = create_course_body(&s, actor, &key, body).await?;
    }
    if route.id == "experimentCreateAssignment" {
        let mut b: contracts::experiment::CreateAssignment = serde_json::from_value(body.clone())?;
        if b.project_id.is_none() {
            let subject = b.subject.clone().or_else(|| {
                b.group_id
                    .is_none()
                    .then(|| contracts::experiment::Subject {
                        issuer: actor.issuer.clone(),
                        subject_id: actor.subject.clone(),
                    })
            });
            let request = s
                .store
                .student_project_request(actor, b.release_id, subject.as_ref(), b.group_id)
                .await?;
            b.project_id = Some(s.clients.student_project(&request).await?);
            body = serde_json::to_value(&b)?;
        }
    }
    if route.id == "experimentImportRoster" {
        s.store
            .course_staff(actor, id.ok_or_else(Error::not_found)?)
            .await?;
        let b: contracts::experiment::RosterImport = serde_json::from_value(body.clone())?;
        let rows = crate::store::roster_rows(&b.csv)?;
        let usernames: Vec<String> = rows
            .iter()
            .map(|row| row.student_number.clone())
            .collect();
        let users = s.clients.directory_resolve(&usernames).await?;
        let mut value = body.clone();
        value["directory"] = serde_json::json!(users
            .iter()
            .map(|user| serde_json::json!({
                "username": user.username,
                "issuer": user.issuer,
                "subjectId": user.subject_id,
                "name": user.name,
            }))
            .collect::<Vec<_>>());
        body = value;
    }
    if route.id == "experimentSubmit" {
        let b: contracts::experiment::CreateSubmission = serde_json::from_value(body.clone())?;
        let resource = s
            .clients
            .resources
            .get(
                b.resource_id,
                resource_client::Authorization::Caller(
                    identity.caller.as_ref().ok_or_else(Error::forbidden)?,
                ),
            )
            .await?;
        let assignment = s
            .store
            .read(
                actor,
                "assignments",
                Some(b.assignment_id),
                None,
                &ListQuery::default(),
            )
            .await?;
        if resource.owner.owner_service != contracts::resource::OwnerService::Workspace
            || Some(resource.owner.owner_id.to_string())
                != assignment["workspaceId"].as_str().map(str::to_owned)
        {
            return Err(Error::not_found());
        }
    }
    let response = s
        .store
        .change(
            actor,
            route,
            id,
            params.get("attemptId").copied(),
            &key,
            &body,
        )
        .await?;
    if route.id == "experimentCreateCourse" {
        ensure_course_pool(&s, &response.body).await?;
    }
    Ok((
        StatusCode::from_u16(response.status).map_err(|_| crate::downstream())?,
        Json(response.body),
    )
        .into_response())
}
async fn billing_bindings(
    State(s): State<Arc<ApiState>>,
    headers: http::HeaderMap,
) -> Result<Json<contracts::platform::BillingBindings>, Error> {
    use contracts::platform::{BillingBinding, BillingBindingKind, BillingBindings};
    use sqlx::Row;
    let service = s
        .services
        .authenticate_with_permission(&headers, "invoke")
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
    let rows = sqlx::query("SELECT id,billing_project_id FROM experiment.courses ORDER BY id")
        .fetch_all(&s.store.pool)
        .await?;
    let bindings = rows
        .into_iter()
        .map(|row| {
            Ok(BillingBinding {
                source_kind: BillingBindingKind::Course,
                source_id: row.try_get("id")?,
                billing_project_id: row.try_get("billing_project_id")?,
                enabled: true,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Json(BillingBindings { bindings }))
}
/// Enrich a course create with the Supervisor-owned payer project. The supervisor
/// idempotency key is derived from the request key so a retry cannot create a
/// second hidden project.
async fn create_course_body(
    s: &ApiState,
    actor: &Actor,
    key: &str,
    body: Value,
) -> Result<Value, Error> {
    let mut course: contracts::experiment::CreateCourse = serde_json::from_value(body.clone())?;
    if let Some(organization) = course.organization_id {
        if !s
            .clients
            .organization_member(organization, &actor.issuer, &actor.subject)
            .await?
        {
            return Err(Error::forbidden());
        }
        if course.billing_project_id.is_none() {
            course.billing_project_id = Some(
                s.clients
                    .payer_project(&format!("{key}:payer"), organization, &course.name)
                    .await?,
            );
        }
    }
    if course.billing_project_id.is_none() {
        return Err(Error::invalid(
            "billingProjectId or organizationId is required",
        ));
    }
    Ok(serde_json::to_value(&course)?)
}
/// The course pool is created after the course row commits. Resource's unique
/// (kind, owner) constraint makes a retried create harmless.
async fn ensure_course_pool(s: &ApiState, body: &Value) -> Result<(), Error> {
    let parse = |name: &str| {
        body[name]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok())
    };
    let (Some(course), Some(organization), Some(billing)) = (
        parse("id"),
        parse("organizationId"),
        parse("billingProjectId"),
    ) else {
        return Ok(());
    };
    s.clients
        .ensure_course_pool(course, organization, billing)
        .await
}
