//! Axum endpoints driven by the same operation catalog used for `OpenAPI`.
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
    .route(
        "/healthz",
        get(|| async { Json(serde_json::json!({"service":"experiment-service","status":"ok"})) }),
    )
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
            "experimentListMembers" => ("members", None, id),
            "experimentListGroups" => ("groups", None, id),
            "experimentList" => ("experiments", None, None),
            "experimentGet" => ("experiments", id, None),
            "experimentListReleases" => ("releases", None, id),
            "experimentListAssignments" => ("assignments", None, id),
            "experimentListSubmissions" => ("submissions", None, id),
            "experimentGradebook" | "experimentExportGradebook" => ("grades", None, id),
            "experimentListEvaluations" => ("evaluations", None, None),
            "experimentGetEvaluation" => ("evaluations", id, None),
            "experimentGetSubmission" => ("submissions", id, None),
            "experimentListAppeals" => ("appeals", None, id),
            _ => return Err(Error::not_found()),
        };
        // An empty child collection must not reveal existence of an invisible parent.
        if let Some(parent) = parent {
            let parent_kind = if ["members", "groups"].contains(&kind) {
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
        if route.id == "experimentExportGradebook" {
            let mut csv = String::from(
                "assignmentId,submissionId,attemptId,earned,max,pending,adjustmentId\r\n",
            );
            if let Some(rows) = value["items"].as_array() {
                for row in rows {
                    let fields = [
                        row["assignmentId"].as_str().unwrap_or(""),
                        row["submissionId"].as_str().unwrap_or(""),
                        row["attemptId"].as_str().unwrap_or(""),
                        row["score"]["earned"].as_str().unwrap_or(""),
                        row["score"]["max"].as_str().unwrap_or(""),
                        if row["pending"].as_bool() == Some(true) {
                            "true"
                        } else {
                            "false"
                        },
                        row["adjustmentId"].as_str().unwrap_or(""),
                    ];
                    csv.push_str(&fields.join(","));
                    csv.push_str("\r\n");
                }
            }
            let mut response = (
                [(http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                csv,
            )
                .into_response();
            if let Some(cursor) = value["nextCursor"].as_str() {
                response.headers_mut().insert(
                    "x-next-cursor",
                    http::HeaderValue::from_str(cursor).map_err(|_| Error::unavailable())?,
                );
            }
            return Ok(response);
        }
        return Ok(Json(value).into_response());
    }
    let key = req
        .headers()
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .ok_or_else(|| Error::invalid("Idempotency-Key is required"))?
        .to_owned();
    let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| Error::invalid("Body exceeds 2 MiB"))?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        contracts::parse_strict_json(&bytes)
            .map_err(|_| Error::invalid("Invalid or duplicate-key JSON"))?
    };
    if route.body.is_none() && !body.is_null() {
        return Err(Error::invalid("This operation accepts no body"));
    }
    // Cross-service read checks happen before the short receipt transaction.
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
    Ok((
        StatusCode::from_u16(response.status).map_err(|_| Error::unavailable())?,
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
