//! Resource, Credits and classroom-reservation requests (M9.2, M9.4).
//!
//! A request is routed to the administrator of the target's organization; when that
//! pool has no remaining capacity it moves to the parent organization and finally to
//! the platform administrator. Approval happens in one transaction: it locks the
//! pools, checks the remaining ceiling, writes the temporary grant, raises the
//! ceiling, and transfers or grants the Credits. The approver's identity is checked
//! against Supervisor on every decision, never from a cache.
use crate::{Error, api::ApiState, identity::Actor, pools};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use contracts::experiment::TemplateCourses;
use contracts::platform::{ListQuery, Page, PagePosition};
use persistence::{
    Domain, MutationJson,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use contracts::resource::{
    CreateReservation, CreateResourceRequest, DecideResourceRequest, RequestKind, RequestStatus,
    RequestTarget, RequestedResources, Reservation, ResourceRequest, TemporaryGrant,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use uuid::Uuid;

/// The grant window a quota request asks for when it names none.
const DEFAULT_GRANT_SECONDS: i64 = 7 * 24 * 3600;

fn request_from(row: &sqlx::postgres::PgRow) -> Result<ResourceRequest, Error> {
    let requested: RequestedResources = serde_json::from_value(row.try_get("requested")?)?;
    let duration: Option<sqlx::postgres::types::PgInterval> = row.try_get("duration")?;
    let decided_at: Option<time::OffsetDateTime> = row.try_get("decided_at")?;
    let created_at: time::OffsetDateTime = row.try_get("created_at")?;
    Ok(ResourceRequest {
        id: row.try_get("id")?,
        kind: match row.try_get::<String, _>("kind")?.as_str() {
            "quota" => RequestKind::Quota,
            "credits" => RequestKind::Credits,
            _ => RequestKind::Reservation,
        },
        target: match row.try_get::<String, _>("target")?.as_str() {
            "project" => RequestTarget::Project,
            "course" => RequestTarget::Course,
            _ => RequestTarget::Organization,
        },
        target_id: row.try_get("target_id")?,
        requested,
        duration_seconds: duration.map(|value| {
            i64::from(value.months) * 30 * 24 * 3600
                + i64::from(value.days) * 24 * 3600
                + i64::from(value.microseconds) / 1_000_000
        }),
        reason: row.try_get("reason")?,
        status: match row.try_get::<String, _>("status")?.as_str() {
            "pending" => RequestStatus::Pending,
            "approved" => RequestStatus::Approved,
            "rejected" => RequestStatus::Rejected,
            _ => RequestStatus::Cancelled,
        },
        routed_to_pool: row.try_get("routed_to_pool")?,
        requested_by: row.try_get("requested_by")?,
        decided_by: row.try_get("decided_by")?,
        decided_at: decided_at.map(crate::timestamp).transpose()?,
        decision_note: row.try_get("decision_note")?,
        created_at: crate::timestamp(created_at)?,
    })
}

const REQUEST_COLUMNS: &str = "id,kind,target,target_id,requested,duration,reason,status,routed_to_pool,requested_by,decided_by,decided_at,decision_note,created_at";

/// The organization a target belongs to, read from the replicated access feed.
async fn organization_of(pool: &PgPool, target: RequestTarget, id: Uuid) -> Result<Option<Uuid>, Error> {
    let sql = match target {
        RequestTarget::Project => {
            "SELECT organization_id FROM resource.access_projects WHERE project_id=$1"
        }
        RequestTarget::Organization => "SELECT $1::uuid AS organization_id",
        // A course's organization is recorded on the course pool's parent.
        RequestTarget::Course => {
            "SELECT p.owner_id AS organization_id FROM resource.pools c \
             JOIN resource.pools p ON p.id=c.parent_pool_id WHERE c.kind='course' AND c.owner_id=$1"
        }
    };
    Ok(sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .flatten())
}

/// Route a pending request. An organization or course target owns exactly one
/// pool, and an approval raises that pool's ceiling inside the parent's remaining
/// capacity, so the route must not walk up to the platform root. A project target
/// has no pool of its own: its grant is charged to the platform root pool and
/// raises the project's ceiling in place.
async fn route(pool: &PgPool, target: RequestTarget, id: Uuid) -> Result<Option<Uuid>, Error> {
    let kind = match target {
        RequestTarget::Project => return Ok(None),
        RequestTarget::Organization => "organization",
        RequestTarget::Course => "course",
    };
    let pool_id: Uuid =
        sqlx::query_scalar("SELECT id FROM resource.pools WHERE kind=$1 AND owner_id=$2")
            .bind(kind)
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| {
                Error::new(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "The request target has no resource pool",
                )
            })?;
    Ok(Some(pool_id))
}

pub async fn create(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Json(body): Json<CreateResourceRequest>,
) -> Result<(StatusCode, Json<ResourceRequest>), Error> {
    if body.reason.trim().is_empty() {
        return Err(Error::invalid("A reason is required"));
    }
    if body.kind == RequestKind::Credits && body.requested.credits.is_none() {
        return Err(Error::invalid("A Credits request must state an amount"));
    }
    if body.kind == RequestKind::Quota
        && pools::Quantities::from_requested(&body.requested)? == pools::Quantities::default()
    {
        return Err(Error::invalid("A quota request must state a quantity"));
    }
    let id = Uuid::now_v7();
    let routed = route(&s.store.pool, body.target, body.target_id).await?;
    let duration = body
        .duration_seconds
        .filter(|seconds| *seconds > 0)
        .unwrap_or(DEFAULT_GRANT_SECONDS);
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "INSERT INTO resource.requests(id,kind,target,target_id,requested,duration,reason,status,routed_to_pool,requested_by) \
         VALUES($1,$2,$3,$4,$5,make_interval(secs=>$6),$7,'pending',$8,$9) RETURNING {REQUEST_COLUMNS}"
    )))
    .bind(id)
    .bind(match body.kind {
        RequestKind::Quota => "quota",
        RequestKind::Credits => "credits",
        RequestKind::Reservation => "reservation",
    })
    .bind(match body.target {
        RequestTarget::Project => "project",
        RequestTarget::Course => "course",
        RequestTarget::Organization => "organization",
    })
    .bind(body.target_id)
    .bind(serde_json::to_value(&body.requested)?)
    .bind(duration)
    .bind(body.reason.trim())
    .bind(routed)
    .bind(&a.subject)
    .fetch_one(&s.store.pool)
    .await?;
    Ok((StatusCode::ACCEPTED, Json(request_from(&row)?)))
}

pub async fn list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    axum::extract::Query(query): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> Result<Json<Value>, Error> {
    let mine = query.get("mine").is_some_and(|v| v != "false");
    let to_approve = query.get("toApprove").is_some_and(|v| v != "false");
    let rows = if to_approve && a.admin {
        sqlx::query(sqlx::AssertSqlSafe(&*format!(
            "SELECT {REQUEST_COLUMNS} FROM resource.requests WHERE status='pending' ORDER BY created_at DESC LIMIT 200"
        )))
        .fetch_all(&s.store.pool)
        .await?
    } else if mine || !a.admin {
        sqlx::query(sqlx::AssertSqlSafe(&*format!(
            "SELECT {REQUEST_COLUMNS} FROM resource.requests WHERE requested_by=$1 ORDER BY created_at DESC LIMIT 200"
        )))
        .bind(&a.subject)
        .fetch_all(&s.store.pool)
        .await?
    } else {
        sqlx::query(sqlx::AssertSqlSafe(&*format!(
            "SELECT {REQUEST_COLUMNS} FROM resource.requests ORDER BY created_at DESC LIMIT 200"
        )))
        .fetch_all(&s.store.pool)
        .await?
    };
    let mut items = Vec::new();
    for row in &rows {
        items.push(request_from(row)?);
    }
    Ok(Json(json!({"items": items, "nextCursor": Value::Null})))
}

/// Supervisor is asked on every decision who may decide; the answer is never cached.
async fn approver_allowed(s: &ApiState, a: &Actor, request: &ResourceRequest) -> Result<bool, Error> {
    if a.admin {
        return Ok(true);
    }
    // An organization administrator may decide for targets in its own organization.
    let Some(organization) = organization_of(&s.store.pool, request.target, request.target_id).await?
    else {
        return Ok(false);
    };
    let admins: Vec<String> = sqlx::query_scalar(
        "SELECT subject_id FROM resource.access_organization_admins WHERE organization_id=$1",
    )
    .bind(organization)
    .fetch_all(&s.store.pool)
    .await?;
    Ok(admins.iter().any(|subject| subject == &a.subject))
}

async fn load(pool: &PgPool, id: Uuid) -> Result<ResourceRequest, Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {REQUEST_COLUMNS} FROM resource.requests WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(Error::not_found)?;
    request_from(&row)
}

pub async fn approve(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Json(body): Json<DecideResourceRequest>,
) -> Result<Json<ResourceRequest>, Error> {
    let request = load(&s.store.pool, id).await?;
    if request.status != RequestStatus::Pending {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "The request has already been decided",
        ));
    }
    if !approver_allowed(&s, &a, &request).await? {
        return Err(Error::forbidden());
    }
    let mut tx = s.store.pool.begin().await?;
    // Re-read under the row lock so two approvals cannot both apply.
    let locked: String = sqlx::query_scalar(
        "SELECT status FROM resource.requests WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if locked != "pending" {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "The request has already been decided",
        ));
    }
    let delta = pools::Quantities::from_requested(&request.requested)?;
    if request.kind == RequestKind::Quota {
        let binding = if request.target == RequestTarget::Project {
            pools::course_limits::lock_project(&mut tx, request.target_id).await?
        } else {
            None
        };
        if request.target == RequestTarget::Project {
            let pool = match request.routed_to_pool {
                Some(pool) => pool,
                None => pools::platform_pool(&s.store.pool).await?,
            };
            pools::reserve(&mut tx, pool, &delta).await?;
        }
        // An organization or course grant raises that pool's own ceiling inside its
        // parent's remaining capacity; a project grant raises the project ceiling
        // inside the pool reserved above.
        apply_ceiling(&mut tx, request.target, request.target_id, &request.requested).await?;
        pools::course_limits::refresh_grant(&mut tx, binding, request.target_id, true).await?;
    }
    if request.kind == RequestKind::Credits {
        let amount = request
            .requested
            .credits
            .clone()
            .ok_or_else(|| Error::invalid("A Credits request must state an amount"))?;
        // One grant per approved request, keyed by the request id so a retried
        // approval cannot credit the project twice.
        let billing_actor = crate::billing::BillingActor {
            scope: a.scope.clone(),
            actor: a.subject.clone(),
            client_id: a.client_id.clone(),
            platform_admin: a.admin,
        };
        crate::billing::grant_in_tx(
            &mut tx,
            &billing_actor,
            &format!("request:{id}"),
            request.target_id,
            &amount,
            &request.reason,
        )
        .await
        .map_err(billing_error)?;
    }
    let expires: time::OffsetDateTime = sqlx::query_scalar(
        "SELECT now() + COALESCE(duration, make_interval(secs=>$2)) FROM resource.requests WHERE id=$1",
    )
    .bind(id)
    .bind(DEFAULT_GRANT_SECONDS)
    .fetch_one(&mut *tx)
    .await?;
    if request.kind != RequestKind::Credits {
        sqlx::query(
            "INSERT INTO resource.temporary_grants(id,request_id,target,target_id,delta,expires_at) \
             VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(match request.target {
            RequestTarget::Project => "project",
            RequestTarget::Course => "course",
            RequestTarget::Organization => "organization",
        })
        .bind(request.target_id)
        .bind(serde_json::to_value(&request.requested)?)
        .bind(expires)
        .execute(&mut *tx)
        .await?;
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "UPDATE resource.requests SET status='approved',decided_by=$2,decided_at=now(),decision_note=$3 WHERE id=$1 RETURNING {REQUEST_COLUMNS}"
    )))
    .bind(id)
    .bind(&a.subject)
    .bind(body.note.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    let decided = request_from(&row)?;
    tx.commit().await?;
    Ok(Json(decided))
}

/// Raise the target's ceiling by the granted delta.
async fn apply_ceiling(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    target: RequestTarget,
    target_id: Uuid,
    requested: &RequestedResources,
) -> Result<(), Error> {
    let delta = pools::Quantities::from_requested(requested)?;
    if target != RequestTarget::Project {
        // An organization or course quota grant raises that pool's own ceiling; the
        // parent's remaining capacity is checked while the pool chain is locked.
        let kind = match target {
            RequestTarget::Course => "course",
            _ => "organization",
        };
        return pools::raise_pool_ceiling(tx, kind, target_id, &delta).await;
    }
    let current: Option<(String, String, i32, i32, i32)> = sqlx::query_as(
        "SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.project_limits WHERE project_id=$1 FOR UPDATE",
    )
    .bind(target_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (cpu, memory, storage, gpu, vms) =
        current.unwrap_or_else(|| ("0".into(), "0".into(), 0, 0, 0));
    let base = pools::Quantities::parse(
        &cpu,
        &memory,
        i64::from(storage),
        &gpu.to_string(),
        i64::from(vms),
    )?;
    let total = base.add(&delta);
    sqlx::query(
        "INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count) VALUES($1,$2,$3,$4,$5,$6) \
         ON CONFLICT (project_id) DO UPDATE SET cpu=EXCLUDED.cpu,memory=EXCLUDED.memory,storage_gib=EXCLUDED.storage_gib,\
         gpu=EXCLUDED.gpu,vm_count=EXCLUDED.vm_count,revision=resource.project_limits.revision+1,updated_at=now()",
    )
    .bind(target_id)
    .bind(format!("{}m", total.cpu_milli))
    .bind(format!("{}", total.memory_bytes))
    .bind(
        i32::try_from(total.storage_gib)
            .map_err(|_| Error::invalid("Project storage ceiling exceeds range"))?,
    )
    .bind(
        i32::try_from(total.gpu)
            .map_err(|_| Error::invalid("Project GPU ceiling exceeds range"))?,
    )
    .bind(
        i32::try_from(total.vm_count)
            .map_err(|_| Error::invalid("Project VM ceiling exceeds range"))?,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Map a ledger refusal onto the platform's diagnostic codes.
pub fn billing_error(error: crate::billing::BillingError) -> Error {
    use crate::billing::BillingError;
    match error {
        BillingError::Forbidden => Error::forbidden(),
        BillingError::NotFound => Error::not_found(),
        BillingError::InsufficientCredits => Error::new(
            StatusCode::CONFLICT,
            "insufficient_credits",
            "The paying account has insufficient Credits for this allocation or transfer",
        ),
        BillingError::MissingMeter { meter, class } => Error::new(
            StatusCode::CONFLICT,
            "rate_missing",
            format!("No effective rate exists for {meter} / {class}"),
        ),
        BillingError::RateMissing => Error::new(
            StatusCode::CONFLICT,
            "rate_missing",
            "No effective rate exists for a meter this resource uses",
        ),
        BillingError::Conflict | BillingError::IdempotencyConflict => {
            Error::conflict("The Credits operation conflicts with an existing one")
        }
        BillingError::Invalid | BillingError::Json(_) => {
            Error::invalid("The Credits operation is not valid")
        }
        BillingError::EnablePrerequisites(missing) => Error::new(
            StatusCode::CONFLICT,
            "conflict",
            format!("Billing cannot be enabled yet: {}", missing.join(", ")),
        ),
        BillingError::BindingServiceUnavailable => Error::unavailable(
            "The billing binding service is unavailable",
        ),
        BillingError::Database(_) | BillingError::Persistence(_) => {
            Error::unavailable("The Credits ledger is unavailable")
        }
    }
}

pub async fn reject(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Json(body): Json<DecideResourceRequest>,
) -> Result<Json<ResourceRequest>, Error> {
    let request = load(&s.store.pool, id).await?;
    if request.status != RequestStatus::Pending {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "The request has already been decided",
        ));
    }
    if !approver_allowed(&s, &a, &request).await? {
        return Err(Error::forbidden());
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "UPDATE resource.requests SET status='rejected',decided_by=$2,decided_at=now(),decision_note=$3 \
         WHERE id=$1 AND status='pending' RETURNING {REQUEST_COLUMNS}"
    )))
    .bind(id)
    .bind(&a.subject)
    .bind(body.note.as_deref())
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(|| {
        Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "The request has already been decided",
        )
    })?;
    Ok(Json(request_from(&row)?))
}

pub async fn cancel(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ResourceRequest>, Error> {
    let request = load(&s.store.pool, id).await?;
    if request.requested_by != a.subject && !a.admin {
        return Err(Error::forbidden());
    }
    if request.status != RequestStatus::Pending {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "Only a pending request can be cancelled",
        ));
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "UPDATE resource.requests SET status='cancelled',decided_at=now() \
         WHERE id=$1 AND status='pending' RETURNING {REQUEST_COLUMNS}"
    )))
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(|| {
        Error::new(
            StatusCode::CONFLICT,
            "request_not_pending",
            "Only a pending request can be cancelled",
        )
    })?;
    Ok(Json(request_from(&row)?))
}

/// Revert the ceilings of expired grants. Running resources are never stopped; only
/// new allocations and restarts are refused once the ceiling is back.
pub async fn revert_expired_grants(pool: &PgPool) -> Result<u64, Error> {
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "SELECT g.id,g.target,g.target_id,g.delta,r.kind FROM resource.temporary_grants g \
         JOIN resource.requests r ON r.id=g.request_id \
         WHERE g.reverted_at IS NULL AND g.expires_at<=now() FOR UPDATE OF g SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut reverted = 0_u64;
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let target: String = row.try_get("target")?;
        let target_id: Uuid = row.try_get("target_id")?;
        let kind: String = row.try_get("kind")?;
        let delta: RequestedResources = serde_json::from_value(row.try_get("delta")?)?;
        // Only a quota request raises a ceiling. A reservation request stores a grant
        // row as part of its approval record but never changed a ceiling, so reverting
        // it must not take capacity away.
        if kind == "quota" {
            let granted = pools::Quantities::from_requested(&delta)?;
            match target.as_str() {
                "project" => {
                    let binding = pools::course_limits::lock_project(&mut tx, target_id).await?;
                    let current: Option<(String, String, i32, i32, i32)> = sqlx::query_as(
                        "SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.project_limits WHERE project_id=$1 FOR UPDATE",
                    )
                    .bind(target_id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some((cpu, memory, storage, gpu, vms)) = current {
                        let base = pools::Quantities::parse(
                            &cpu,
                            &memory,
                            i64::from(storage),
                            &gpu.to_string(),
                            i64::from(vms),
                        )?;
                        // Lowering below zero is refused: an allocation already
                        // consumed by a running resource is not taken back.
                        let lowered = pools::Quantities {
                            cpu_milli: (base.cpu_milli - granted.cpu_milli).max(0),
                            memory_bytes: (base.memory_bytes - granted.memory_bytes).max(0),
                            storage_gib: (base.storage_gib - granted.storage_gib).max(0),
                            gpu: (base.gpu - granted.gpu).max(0),
                            vm_count: (base.vm_count - granted.vm_count).max(0),
                        };
                        sqlx::query(
                            "UPDATE resource.project_limits SET cpu=$2,memory=$3,storage_gib=$4,gpu=$5,vm_count=$6,\
                             revision=revision+1,updated_at=now() WHERE project_id=$1",
                        )
                        .bind(target_id)
                        .bind(format!("{}m", lowered.cpu_milli))
                        .bind(format!("{}", lowered.memory_bytes))
                        .bind(
                            i32::try_from(lowered.storage_gib).map_err(|_| {
                                Error::invalid("Project storage ceiling exceeds range")
                            })?,
                        )
                        .bind(
                            i32::try_from(lowered.gpu)
                                .map_err(|_| Error::invalid("Project GPU ceiling exceeds range"))?,
                        )
                        .bind(
                            i32::try_from(lowered.vm_count).map_err(|_| {
                                Error::invalid("Project VM ceiling exceeds range")
                            })?,
                        )
                        .execute(&mut *tx)
                        .await?;
                        pools::course_limits::refresh_grant(&mut tx, binding, target_id, false).await?;
                    }
                }
                "organization" | "course" => {
                    pools::lower_pool_ceiling(&mut tx, &target, target_id, &granted).await?;
                }
                _ => {}
            }
        }
        sqlx::query("UPDATE resource.temporary_grants SET reverted_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        reverted += 1;
    }
    tx.commit().await?;
    Ok(reverted)
}

pub async fn list_grants(
    pool: &PgPool,
    target: &str,
    target_id: Uuid,
) -> Result<Vec<TemporaryGrant>, Error> {
    let rows = sqlx::query(
        "SELECT id,request_id,target,target_id,delta,expires_at,reverted_at FROM resource.temporary_grants \
         WHERE target=$1 AND target_id=$2 ORDER BY expires_at DESC",
    )
    .bind(target)
    .bind(target_id)
    .fetch_all(pool)
    .await?;
    let mut grants = Vec::new();
    for row in &rows {
        let expires: time::OffsetDateTime = row.try_get("expires_at")?;
        let reverted: Option<time::OffsetDateTime> = row.try_get("reverted_at")?;
        grants.push(TemporaryGrant {
            id: row.try_get("id")?,
            request_id: row.try_get("request_id")?,
            target: match row.try_get::<String, _>("target")?.as_str() {
                "project" => RequestTarget::Project,
                "course" => RequestTarget::Course,
                _ => RequestTarget::Organization,
            },
            target_id: row.try_get("target_id")?,
            delta: serde_json::from_value(row.try_get("delta")?)?,
            expires_at: crate::timestamp(expires)?,
            reverted_at: reverted.map(crate::timestamp).transpose()?,
        });
    }
    Ok(grants)
}

// The course authority verifies both JWTs. A course UUID in a request is not a
// membership grant, and Resource has no read access to Experiment memberships.
async fn reservation_courses(
    state: &ApiState,
    actor: &Actor,
) -> Result<contracts::experiment::TemplateCourses, Error> {
    let target = state.experiment_base.join("/internal/v1/template-courses")
        .map_err(|_| Error::invalid("Invalid Experiment URL"))?;
    if target.scheme() != "https" || target.origin() != state.experiment_base.origin() {
        return Err(Error::invalid("Experiment TLS origin mismatch"));
    }
    let mut headers = actor.delegation.clone();
    auth::caller::forward_caller(
        &mut headers,
        actor.caller.as_ref().ok_or_else(Error::forbidden)?,
        &state.identity.tokens,
        &target,
        "labweaver-experiment",
        &std::collections::BTreeSet::from(["invoke".into()]),
    )
    .await
    .map_err(|_| Error::unavailable("Experiment authentication unavailable"))?;
    let response = state.identity.http.get(target).headers(headers).send().await?;
    if matches!(response.status(), StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) {
        return Err(Error::forbidden());
    }
    if !response.status().is_success() {
        return Err(Error::unavailable("Experiment course authorization unavailable"));
    }
    Ok(response.json().await?)
}

// Classroom reservations (M9.4). A reservation is approved by the platform
// administrator; the worker creates the hold Deployment ten minutes before the
// window and removes it when the window ends.
pub async fn list_reservations(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Reservation>>, Error> {
    let access = reservation_courses(&s, &a).await?;
    let limit = query.limit().map_err(Error::invalid)?;
    let cursor = query.cursor.as_deref().map(mutation::decode_position).transpose()?;
    let rows = sqlx::query(
        "SELECT r.* FROM resource.reservations r
         JOIN workspace.template_versions t ON t.id=r.template_version_id
         WHERE r.course_id=ANY($1) AND
         (t.visibility='platform' OR (t.visibility='course' AND t.owner_id=r.course_id))
         AND ($2::timestamptz IS NULL OR (r.created_at,r.id)<($2,$3))
         ORDER BY r.created_at DESC,r.id DESC LIMIT $4",
    )
    .bind(&access.readable)
    .bind(cursor.as_ref().map(|p| p.created_at.get()))
    .bind(cursor.map(|p| p.id))
    .bind(i64::from(limit) + 1)
    .fetch_all(&s.store.pool)
    .await?;
    let items = rows.iter().take(usize::from(limit))
        .map(reservation_from).collect::<Result<Vec<_>, _>>()?;
    let next_cursor = items.last().filter(|_| rows.len() > items.len())
        .map(|last| mutation::encode_position(&PagePosition {
            created_at: last.created_at,
            id: last.id,
        })).transpose()?;
    Ok(Json(Page { items, next_cursor }))
}

/// A reservation window is a wall-clock time of day, so it is serialized as
/// `HH:MM:SS`. `Rfc3339` cannot format a `time::Time` — it needs date and offset
/// components the type does not carry, and the failure only surfaces once the
/// formatter is monomorphized, which `cargo check` does not do.
fn clock_time(value: time::Time) -> Result<String, Error> {
    let format = time::format_description::parse_borrowed::<2>("[hour]:[minute]:[second]")
        .map_err(|_| {
            Error::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Invalid reservation time format",
            )
        })?;
    value.format(&format).map_err(|_| {
        Error::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Invalid reservation time",
        )
    })
}

fn reservation_from(row: &sqlx::postgres::PgRow) -> Result<Reservation, Error> {
    let start: time::Time = row.try_get("start_time")?;
    let end: time::Time = row.try_get("end_time")?;
    let created: time::OffsetDateTime = row.try_get("created_at")?;
    Ok(Reservation {
        id: row.try_get("id")?,
        course_id: row.try_get("course_id")?,
        request_id: row.try_get("request_id")?,
        weekday_mask: row.try_get("weekday_mask")?,
        start_time: clock_time(start)?,
        end_time: clock_time(end)?,
        timezone: row.try_get("timezone")?,
        template_version_id: row.try_get("template_version_id")?,
        count: row.try_get("count")?,
        node_group: row.try_get("node_group")?,
        status: row.try_get("status")?,
        revision: row.try_get("revision")?,
        created_at: crate::timestamp(created)?,
    })
}

pub async fn create_reservation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    headers: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<CreateReservation>,
) -> Result<(StatusCode, Json<Reservation>), Error> {
    let key = crate::api::key(&headers)?;
    let access = reservation_courses(&s, &a).await?;
    let reservation = change_reservation(
        &s.store.pool, &a, &access, key, ReservationChange::Create(&body),
    ).await?;
    Ok((StatusCode::CREATED, Json(reservation)))
}

pub async fn approve_reservation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Reservation>, Error> {
    let revision = reservation_revision(&headers)?;
    let key = crate::api::key(&headers)?;
    let access = reservation_courses(&s, &a).await?;
    change_reservation(&s.store.pool, &a, &access, key, ReservationChange::Approve { id, revision })
        .await.map(Json)
}

pub async fn cancel_reservation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Reservation>, Error> {
    let revision = reservation_revision(&headers)?;
    let key = crate::api::key(&headers)?;
    let access = reservation_courses(&s, &a).await?;
    change_reservation(&s.store.pool, &a, &access, key, ReservationChange::Cancel { id, revision })
        .await.map(Json)
}

fn reservation_revision(headers: &HeaderMap) -> Result<i64, Error> {
    if headers.get_all("If-Match").iter().count() != 1 {
        return Err(Error::invalid("Exactly one If-Match revision is required"));
    }
    i64::try_from(crate::api::revision(headers)?)
        .map_err(|_| Error::invalid("Invalid reservation revision"))
}

#[derive(Clone, Copy)]
pub enum ReservationChange<'a> {
    Create(&'a CreateReservation),
    Approve { id: Uuid, revision: i64 },
    Cancel { id: Uuid, revision: i64 },
}

fn transition(status: &str, approve: bool, admin: bool) -> Result<&'static str, Error> {
    match (status, approve, admin) {
        ("pending", true, true) => Ok("approved"),
        ("pending", false, _) | ("approved" | "active", false, true) => Ok("cancelled"),
        (_, true, false) | ("approved" | "active", false, false) => Err(Error::forbidden()),
        _ => Err(Error::conflict("Reservation no longer allows this action; refresh its status")),
    }
}

/// The access snapshot is obtained from Experiment on every HTTP request,
/// including replays. Never infer membership from a caller-supplied course ID.
pub async fn change_reservation(
    pool: &PgPool,
    actor: &Actor,
    access: &TemplateCourses,
    key: &str,
    change: ReservationChange<'_>,
) -> Result<Reservation, Error> {
    use ReservationChange::{Approve, Cancel, Create};
    let mut tx = pool.begin().await?;
    let (action, route, params, body, target) = match change {
        Create(body) => {
            if !access.readable.contains(&body.course_id) {
                return Err(Error::not_found());
            }
            if !access.writable.contains(&body.course_id) {
                return Err(Error::forbidden());
            }
            ("reservation.create", "/api/v1/reservations", json!({}), serde_json::to_value(body)?, None)
        }
        Approve { id, revision } | Cancel { id, revision } => {
            let row = sqlx::query(
                "SELECT r.*, c.archived_at IS NOT NULL AS archived FROM resource.reservations r
                 JOIN experiment.courses c ON c.id=r.course_id
                 JOIN workspace.template_versions t ON t.id=r.template_version_id
                 WHERE r.id=$1 AND r.course_id=ANY($2)
                   AND (t.visibility='platform' OR (t.visibility='course' AND t.owner_id=r.course_id))
                 FOR UPDATE OF r",
            ).bind(id).bind(&access.readable).fetch_optional(&mut *tx).await?
                .ok_or_else(Error::not_found)?;
            let reservation = reservation_from(&row)?;
            let approve = matches!(change, Approve { .. });
            if !access.writable.contains(&reservation.course_id) || row.try_get::<bool,_>("archived")?
                || (approve && !actor.admin)
            {
                return Err(Error::forbidden());
            }
            let (action, route) = if approve {
                ("reservation.approve", "/api/v1/reservations/{reservationId}/approve")
            } else {
                ("reservation.cancel", "/api/v1/reservations/{reservationId}/cancel")
            };
            (action, route, json!({"reservationId":id,"revision":revision}), Value::Null, Some(reservation))
        }
    };
    let digest = MutationRequest {
        method: "POST", route_template: route, path_parameters: &params, body: &body, byte_sha256: None,
    }.digest()?;
    match mutation::reserve_mutation(&mut tx, Domain::Resource, &actor.scope, action, key, digest).await? {
        MutationDecision::Replay(response) => {
            tx.commit().await?;
            return Ok(serde_json::from_value(response.body)?);
        }
        MutationDecision::Conflict => {
            return Err(Error::new(StatusCode::CONFLICT, "idempotency_conflict",
                "Key was already used for a different reservation request"));
        }
        MutationDecision::Reserved => {}
    }
    let (reservation, status) = match change {
        Create(body) => (insert_reservation(&mut tx, actor.admin, body).await?, 201),
        Approve { id, revision } | Cancel { id, revision } => {
            let current = target.ok_or_else(Error::not_found)?;
            if current.revision != revision {
                return Err(Error::conflict("Reservation revision changed; refresh before retrying"));
            }
            let status = transition(&current.status, matches!(change, Approve { .. }), actor.admin)?;
            let row = sqlx::query(
                "UPDATE resource.reservations r SET status=$3,revision=revision+1
                 WHERE id=$1 AND revision=$2 AND EXISTS(SELECT FROM experiment.courses c
                    WHERE c.id=r.course_id AND c.archived_at IS NULL) RETURNING r.*",
            ).bind(id).bind(revision).bind(status).fetch_optional(&mut *tx).await?
                .ok_or_else(|| Error::conflict("Reservation or course changed; refresh before retrying"))?;
            (reservation_from(&row)?, 200)
        }
    };
    let operation = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO resource.operations(operation_id,actor,actor_issuer,client_id,object_id,action,status)
         VALUES($1,$2,$3,$4,$5,$6,'succeeded')",
    ).bind(operation).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id)
        .bind(reservation.id).bind(action).execute(&mut *tx).await?;
    mutation::complete_mutation(
        &mut tx, Domain::Resource, &actor.scope, action, key, reservation.id, operation,
        &MutationResponse { status, body: serde_json::to_value(&reservation)? },
    ).await?;
    persistence::wake::notify_tx(&mut tx, "lw_reservations").await;
    tx.commit().await?;
    Ok(reservation)
}

async fn insert_reservation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    admin: bool,
    body: &CreateReservation,
) -> Result<Reservation, Error> {
    if !(1..=127).contains(&body.weekday_mask) {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "reservation_window_invalid",
            "weekdayMask must select at least one weekday",
        ));
    }
    if !body.node_group.is_empty() && !contracts::names::node_group(&body.node_group) {
        return Err(Error::invalid("Invalid classroom node group"));
    }
    if body.count < 1 || body.count > 1000 {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "reservation_window_invalid",
            "count must be between 1 and 1000",
        ));
    }
    let start = reservation_time(&body.start_time)?;
    let end = reservation_time(&body.end_time)?;
    if start >= end || !matches!(body.timezone.as_str(),"UTC"|"Asia/Shanghai") {
        return Err(Error::unprocessable("reservation_window_invalid", "Expected an increasing UTC or Asia/Shanghai time range"));
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,24))")
        .bind(body.course_id).execute(&mut **tx).await?;
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM experiment.courses c JOIN workspace.template_versions t ON t.id=$2
         WHERE c.id=$1 AND c.archived_at IS NULL
           AND (t.visibility='platform' OR (t.visibility='course' AND t.owner_id=c.id)))",
    ).bind(body.course_id).bind(body.template_version_id).fetch_one(&mut **tx).await?;
    if !eligible {
        return Err(Error::not_found());
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM resource.reservations WHERE course_id=$1 AND weekday_mask=$2 AND start_time=$3
         AND end_time=$4 AND timezone=$5 AND template_version_id=$6 AND count=$7 AND node_group=$8
         AND status IN ('pending','approved','active'))",
    ).bind(body.course_id).bind(body.weekday_mask).bind(start).bind(end).bind(&body.timezone)
        .bind(body.template_version_id).bind(body.count).bind(&body.node_group).fetch_one(&mut **tx).await?;
    if exists {
        return Err(Error::conflict("A matching reservation exists. Use the existing reservation to approve or cancel it."));
    }
    let status = if admin { "approved" } else { "pending" };
    let id = Uuid::now_v7();
    let row = sqlx::query(
        "INSERT INTO resource.reservations(id,course_id,weekday_mask,start_time,end_time,timezone,template_version_id,count,node_group,status) \
         VALUES($1,$2,$3,$4::time,$5::time,$6,$7,$8,$9,$10) \
         RETURNING id,course_id,request_id,weekday_mask,start_time,end_time,timezone,template_version_id,count,node_group,status,revision,created_at",
    )
    .bind(id)
    .bind(body.course_id)
    .bind(body.weekday_mask)
    .bind(start)
    .bind(end)
    .bind(&body.timezone)
    .bind(body.template_version_id)
    .bind(body.count)
    .bind(&body.node_group)
    .bind(status)
    .fetch_one(&mut **tx).await?;
    reservation_from(&row)
}

fn reservation_time(value: &str) -> Result<time::Time,Error> {
    let format = if value.len()==5 { "[hour]:[minute]" } else { "[hour]:[minute]:[second]" };
    let format = time::format_description::parse_borrowed::<2>(format)
        .map_err(|_| Error::invalid("Invalid clock format"))?;
    time::Time::parse(value,&format).map_err(|_| Error::unprocessable("reservation_window_invalid","Expected HH:mm or HH:mm:ss"))
}

#[cfg(test)]
#[test]
fn reservation_actions_require_one_positive_revision() {
    let mut headers = HeaderMap::new();
    assert_eq!(reservation_revision(&headers).unwrap_err().status, StatusCode::BAD_REQUEST);
    for invalid in ["*", "-1", "0", "9223372036854775808"] {
        headers.insert("If-Match", invalid.parse().unwrap());
        assert!(reservation_revision(&headers).is_err());
    }
    headers.insert("If-Match", "\"7\"".parse().unwrap());
    assert_eq!(reservation_revision(&headers).unwrap(), 7);
    headers.append("If-Match", "9".parse().unwrap());
    assert!(reservation_revision(&headers).is_err());
}

#[cfg(test)]
#[test]
fn reservation_withdrawal_never_promotes_or_reopens_a_window() {
    assert_eq!(transition("pending", false, false).unwrap(), "cancelled");
    assert_eq!(transition("pending", true, false).unwrap_err().status, StatusCode::FORBIDDEN);
    assert_eq!(transition("pending", true, true).unwrap(), "approved");
    for status in ["approved", "active"] {
        assert_eq!(transition(status, false, false).unwrap_err().status, StatusCode::FORBIDDEN);
        assert_eq!(transition(status, false, true).unwrap(), "cancelled");
    }
    for status in ["cancelled", "completed", "rejected"] {
        for approve in [false, true] {
            assert_eq!(transition(status, approve, true).unwrap_err().status, StatusCode::CONFLICT);
        }
    }
}

#[cfg(test)]
#[test]
fn reservation_time_round_trips_without_dates_or_offsets() -> Result<(), Error> {
    for value in ["09:05", "09:05:00"] {
        assert_eq!(clock_time(reservation_time(value)?)?, "09:05:00");
    }
    for value in ["24:00", "10:60", "09:05:00Z", "now", "09:05+08:00"] {
        assert!(reservation_time(value).is_err());
    }
    Ok(())
}
