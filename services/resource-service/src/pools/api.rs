use super::{*, reserve::*, windows::course_concurrency_cap};
/// Tell Supervisor that the platform root pool now has a ceiling. The call runs
/// after the pool update commits; a failure is only logged by the caller.
async fn notify_root_pool_configured(s: &ApiState, a: &Actor) -> Result<(), Error> {
    let caller = a.caller.as_ref().ok_or_else(Error::forbidden)?;
    let target = s
        .identity
        .supervisor
        .join("/internal/v1/site-settings/root-pool-configured")
        .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
    let mut headers = HeaderMap::new();
    auth::caller::forward_caller(
        &mut headers,
        caller,
        &s.identity.tokens,
        &target,
        "labweaver-supervisor",
        &std::collections::BTreeSet::from(["invoke".into()]),
    )
    .await
    .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
    let response = s
        .identity
        .http
        .post(target)
        .headers(headers)
        .json(&json!({}))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Error::unavailable(
            "Supervisor root pool notification was refused",
        ));
    }
    Ok(())
}

pub async fn list(State(s): State<Arc<ApiState>>, Extension(a): Extension<Actor>) -> Result<Json<Value>, Error> {
    // Filtering in SQL with the same predicate the single-pool check uses avoids a
    // per-pool helper call, which would run one to three more queries per pool.
    let rows = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools WHERE {MAY_READ_POOL} ORDER BY kind,created_at"
    )))
    .bind(a.admin)
    .bind(a.service.is_some() && a.caller.is_none() && a.continuation.is_none())
    .bind(&a.issuer)
    .bind(&a.subject)
    .bind(a.mapped_project)
    .fetch_all(&s.store.pool)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        items.push(pool_from(row)?);
    }
    Ok(Json(json!({"items": items, "nextCursor": Value::Null})))
}

/// The one pool an owner holds, or the platform root pool. Supervisor and
/// Experiment look a pool up by its owner through this handler, which only an
/// internal caller reaches: the public `list` stays caller-scoped. The platform
/// root has no owner, so it is looked up by kind alone.
pub async fn list_internal(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(query): Query<PoolLookup>,
) -> Result<Json<Value>, Error> {
    if a.service.is_none() {
        return Err(Error::forbidden());
    }
    if query.kind != PoolKind::Platform && query.owner_id.is_none() {
        return Err(Error::invalid(
            "ownerId is required to look up organization and course pools",
        ));
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools \
         WHERE kind=$2 AND ($1::uuid IS NULL OR owner_id=$1)"
    )))
    .bind(query.owner_id)
    .bind(match query.kind {
        PoolKind::Platform => "platform",
        PoolKind::Organization => "organization",
        PoolKind::Course => "course",
    })
    .fetch_all(&s.store.pool)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        items.push(pool_from(row)?);
    }
    Ok(Json(json!({"items": items, "nextCursor": Value::Null})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolLookup {
    owner_id: Option<Uuid>,
    kind: PoolKind,
}

pub async fn get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Pool>, Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(Error::not_found)?;
    if !may_read_allocation(&s, &a, id).await? {
        return Err(Error::forbidden());
    }
    Ok(Json(pool_from(&row)?))
}

/// The same lock as BillingStore::configure. Acquire it before touching a
/// binding, then inspect both settings and balances in a fresh statement.
pub(super) async fn lock_billing(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
    sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// Check the post-change state inside the transaction. A later disable does
/// not cancel an earlier scheduled enable; at equal instants only the highest
/// version wins. A stale historical enable must not prevent cleanup.
pub(super) async fn require_billing_account(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
    let needed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ( \
           SELECT DISTINCT ON (effective_from) billing_enabled FROM resource.billing_settings \
           WHERE effective_from >= COALESCE((SELECT max(effective_from) FROM resource.billing_settings \
             WHERE effective_from <= statement_timestamp()), '-infinity'::timestamptz) \
           ORDER BY effective_from,version DESC \
         ) effective WHERE billing_enabled)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if !needed {
        return Ok(());
    }
    let funded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resource.pools p JOIN resource.credit_accounts a \
           ON a.project_id=p.credits_account_project_id WHERE a.balance>0 FOR SHARE OF a)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if !funded {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "billing_account_required",
            "Active or scheduled billing requires a funded pool account. Bind another funded account first.",
        ));
    }
    Ok(())
}

pub(super) fn account_scope(kind: PoolKind, owner: Option<Uuid>) -> Result<Option<Uuid>, Error> {
    match (kind, owner) {
        (PoolKind::Platform, _) => Ok(None),
        (PoolKind::Organization, Some(org)) => Ok(Some(org)),
        _ => Err(Error::invalid("Pool has no assignable Credits account scope")),
    }
}

pub(super) fn pool_account(
    kind: PoolKind,
    current: Option<Uuid>,
    patch: Option<Option<Uuid>>,
) -> Result<Option<Uuid>, Error> {
    if kind == PoolKind::Course && patch.is_some() {
        return Err(Error::invalid(
            "The course manages its own Credits account; omit creditsAccountProjectId",
        ));
    }
    Ok(patch.unwrap_or(current))
}

pub async fn update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<UpdatePool>,
) -> Result<Json<Pool>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let key = crate::api::key(&headers)?;
    if headers.get_all("If-Match").iter().count() != 1 {
        return Err(Error::invalid("Exactly one If-Match revision is required"));
    }
    let revision = i64::try_from(crate::api::revision(&headers)?)
        .map_err(|_| Error::invalid("Invalid pool revision"))?;
    if body.storage_gib < 0 || body.vm_count < 0 {
        return Err(Error::invalid("Storage and VM limits must be non-negative"));
    }
    let quantities = Quantities::parse(
        &body.cpu,
        &body.memory,
        body.storage_gib,
        &body.gpu,
        i64::from(body.vm_count),
    )?;
    const ACTION: &str = "pool.update";
    let digest = MutationRequest {
        method: "PATCH",
        route_template: "/api/v1/pools/{id}",
        path_parameters: &json!({"id":id, "revision":revision}),
        body: &raw,
        byte_sha256: None,
    }.digest()?;
    let mut tx = s.store.pool.begin().await?;
    match mutation::reserve_mutation(&mut tx, Domain::Resource, &a.scope, ACTION, key, digest).await? {
        MutationDecision::Replay(response) => {
            tx.commit().await?;
            return Ok(Json(serde_json::from_value(response.body)?));
        }
        MutationDecision::Conflict => {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "Key was already used for another pool update",
            ));
        }
        MutationDecision::Reserved => {}
    }
    if body.credits_account_project_id.is_some() {
        lock_billing(&mut tx).await?;
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools WHERE id=$1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::not_found)?;
    let previous = pool_from(&row)?;
    if previous.revision != revision {
        return Err(Error::conflict("Pool revision changed"));
    }
    let current = previous.credits_account_project_id;
    let next = pool_account(previous.kind, current, body.credits_account_project_id)?;
    if let Some(project) = next && current != next {
        // Do not disclose whether the requested account exists in another
        // organization, or whether it has a balance.
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM resource.access_projects WHERE project_id=$1 \
             AND organization_id IS NOT DISTINCT FROM $2::uuid FOR SHARE)",
        )
        .bind(project)
        .bind(account_scope(previous.kind, previous.owner_id)?)
        .fetch_one(&mut *tx)
        .await?;
        if !allowed {
            return Err(Error::invalid("Credits account must be a visible project in this pool's scope"));
        }
    }
    let allocated = allocated_in(&mut tx, id, previous.owner_id).await?;
    // A ceiling below the current allocation is allowed; the pool is marked
    // overcommitted and only new allocations are refused.
    let overcommitted = !allocated.fits_within(&quantities);
    let updated = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "UPDATE resource.pools SET cpu=$2,memory=$3,storage_gib=$4,gpu=$5,vm_count=$6,overcommitted=$7,credits_account_project_id=$9,revision=revision+1,updated_at=now() \
         WHERE id=$1 AND revision=$8 RETURNING {POOL_COLUMNS}"
    )))
    .bind(id)
    .bind(&body.cpu)
    .bind(&body.memory)
    .bind(body.storage_gib)
    .bind(&body.gpu)
    .bind(body.vm_count)
    .bind(overcommitted)
    .bind(revision)
    .bind(next)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| Error::conflict("Pool revision changed"))?;
    if current.is_some() && next != current {
        require_billing_account(&mut tx).await?;
    }
    let pool = pool_from(&updated)?;
    let operation = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO resource.operations(operation_id,actor,client_id,object_id,action,status,actor_issuer) \
         VALUES($1,$2,$3,$4,$5,'succeeded',$6)",
    )
    .bind(operation)
    .bind(&a.subject)
    .bind(&a.client_id)
    .bind(id)
    .bind(ACTION)
    .bind(&a.issuer)
    .execute(&mut *tx)
    .await?;
    mutation::complete_mutation(
        &mut tx,
        Domain::Resource,
        &a.scope,
        ACTION,
        key,
        id,
        operation,
        &MutationResponse { status: 200, body: serde_json::to_value(&pool)? },
    ).await?;
    let root_configured =
        pool.kind == PoolKind::Platform && quantities != Quantities::default();
    tx.commit().await?;
    if root_configured
        && let Err(error) = notify_root_pool_configured(&s, &a).await
    {
        // The pool update is already committed and effective; the site flag is only
        // a first-run hint, so failing to record it must not undo the ceiling.
        tracing::warn!(
            event = "resource.pool.root_configured_notify_failed",
            pool_id = %id,
            diagnostic_code = error.code,
            detail = %error.detail
        );
    }
    Ok(Json(pool))
}

pub async fn allocation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<PoolAllocation>, Error> {
    let row = sqlx::query("SELECT kind,owner_id FROM resource.pools WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    let kind: String = row.try_get("kind")?;
    let owner: Option<Uuid> = row.try_get("owner_id")?;
    if !may_read_allocation(&s, &a, id).await? {
        return Err(Error::forbidden());
    }
    let mut tx = s.store.pool.begin().await?;
    let allocated = allocated_in(&mut tx, id, owner).await?;
    tx.commit().await?;
    let (running, waiting, concurrency_cap, running_environments) = if kind == "course" {
        let running = running_in_course(&s.store.pool, owner).await?;
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT l.owner_id) FROM resource.start_queue q \
             JOIN resource.resource_locations l USING(resource_id) \
             WHERE l.course_id=$1 AND q.admitted_at IS NULL",
        )
        .bind(owner)
        .fetch_one(&s.store.pool)
        .await?;
        let cap = match owner {
            Some(course) => {
                let mut tx = s.store.pool.begin().await?;
                let cap = course_concurrency_cap(&mut tx, course).await?;
                tx.commit().await?;
                cap
            }
            None => COURSE_CONCURRENCY_CAP,
        };
        let active = sqlx::query_scalar(
            "SELECT count(DISTINCT l.owner_id) FROM resource.resource_locations l
             LEFT JOIN resource.start_queue q USING(resource_id)
             WHERE l.course_id=$1 AND (l.lifecycle IN ('ready','deleting') OR q.admitted_at IS NOT NULL)",
        ).bind(owner).fetch_one(&s.store.pool).await?;
        (Some(running), Some(waiting), Some(cap), Some(active))
    } else {
        (None, None, None, None)
    };
    Ok(Json(PoolAllocation {
        pool_id: id,
        allocated: quantities_json(&allocated),
        running: running.as_ref().map(quantities_json),
        concurrency_cap,
        waiting,
        running_environments,
    }))
}

/// Who may read a pool: platform administrators and service callers see every
/// pool; an organization administrator sees its organization's pool and the course
/// pools it parents; a course pool is visible to a member of a project charged to
/// that course. One predicate backs both the single-pool check and the list filter,
/// so a pool the list hides is a pool the caller cannot read.
///
/// Actor parameters: `$1` platform administrator, `$2` service caller, `$3` issuer,
/// `$4` subject, `$5` mapped project.
const MAY_READ_POOL: &str = "($1::boolean OR $2::boolean \
     OR (resource.pools.kind='organization' AND resource.pools.owner_id IS NOT NULL \
         AND EXISTS(SELECT 1 FROM resource.access_organization_admins oa \
                    WHERE oa.organization_id=resource.pools.owner_id \
                      AND oa.issuer=$3 AND oa.subject_id=$4)) \
     OR (resource.pools.kind='course' AND resource.pools.owner_id IS NOT NULL \
         AND (EXISTS(SELECT FROM experiment.classroom_staff t WHERE t.course_id=resource.pools.owner_id \
                      AND t.issuer=$3 AND t.subject_id=$4 AND $5::uuid IS NULL) \
              OR EXISTS(SELECT 1 FROM resource.pools parent \
                     JOIN resource.access_organization_admins oa ON oa.organization_id=parent.owner_id \
                     WHERE parent.id=resource.pools.parent_pool_id AND parent.kind='organization' \
                       AND oa.issuer=$3 AND oa.subject_id=$4) \
              OR EXISTS(SELECT 1 FROM resource.pools c \
                        WHERE c.id=resource.pools.id \
                          AND (($5::uuid IS NOT NULL AND c.credits_account_project_id=$5) \
                               OR EXISTS(SELECT 1 FROM resource.resource_locations l \
                                         WHERE l.course_id=c.owner_id AND l.lifecycle<>'deleted' \
                                           AND (($5::uuid IS NOT NULL AND l.project_id=$5) \
                                                OR EXISTS(SELECT 1 FROM resource.access_members m \
                                                          WHERE m.project_id=l.project_id \
                                                            AND m.issuer=$3 AND m.subject_id=$4))))))))";

/// Whether the caller may read this pool. The pool id is bound as `$6` because the
/// shared predicate owns `$1` through `$5`.
async fn may_read_allocation(s: &ApiState, a: &Actor, id: Uuid) -> Result<bool, Error> {
    Ok(sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(&*format!(
        "SELECT EXISTS(SELECT 1 FROM resource.pools WHERE id=$6 AND {MAY_READ_POOL})"
    )))
    .bind(a.admin)
    .bind(a.service.is_some() && a.caller.is_none() && a.continuation.is_none())
    .bind(&a.issuer)
    .bind(&a.subject)
    .bind(a.mapped_project)
    .bind(id)
    .fetch_one(&s.store.pool)
    .await?)
}

/// The contract carries the comparable numbers directly so a client never has to
/// re-parse Kubernetes quantities to compare a ceiling with an allocation.
pub(super) fn quantities_json(quantities: &Quantities) -> RequestedResources {
    RequestedResources {
        cpu: Some(format!("{}m", quantities.cpu_milli)),
        memory: Some(format!("{}", quantities.memory_bytes)),
        storage_gib: Some(quantities.storage_gib),
        gpu: Some(quantities.gpu.to_string()),
        vm_count: Some(i32::try_from(quantities.vm_count).unwrap_or(i32::MAX)),
        credits: None,
    }
}

/// Create a pool with a zero ceiling. Supervisor calls this for a new organization
/// and Experiment for a new course; only an internal caller may create one.
pub async fn create_internal(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Json(body): Json<CreatePool>,
) -> Result<Response, Error> {
    if a.service.is_none() {
        return Err(Error::forbidden());
    }
    let id = Uuid::now_v7();
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "INSERT INTO resource.pools(id,kind,owner_id,parent_pool_id,cpu,memory,storage_gib,gpu,vm_count,credits_account_project_id) \
         VALUES($1,$2,$3,$4,'0','0',0,'0',0,$5) RETURNING {POOL_COLUMNS}"
    )))
    .bind(id)
    .bind(match body.kind {
        PoolKind::Platform => "platform",
        PoolKind::Organization => "organization",
        PoolKind::Course => "course",
    })
    .bind(body.owner_id)
    .bind(body.parent_pool_id)
    .bind(body.credits_account_project_id)
    .fetch_one(&s.store.pool)
    .await
    .map_err(|error| {
        if error.as_database_error().is_some_and(|e| e.constraint() == Some("pools_owner")) {
            Error::conflict("A pool already exists for this owner")
        } else {
            Error::from(error)
        }
    })?;
    Ok((StatusCode::CREATED, Json(pool_from(&row)?)).into_response())
}

/// Delete a pool only while nothing is allocated inside it.
pub async fn delete_internal(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Pool>, Error> {
    if a.service.is_none() {
        return Err(Error::forbidden());
    }
    let mut tx = s.store.pool.begin().await?;
    lock_billing(&mut tx).await?;
    lock_pools(&mut tx, &[id]).await?;
    let row = sqlx::query("SELECT owner_id FROM resource.pools WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let allocated = allocated_in(&mut tx, id, row.try_get("owner_id")?).await?;
    if allocated != Quantities::default() {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "organization_not_empty",
            "The pool still has allocated capacity",
        ));
    }
    let deleted = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "DELETE FROM resource.pools WHERE id=$1 RETURNING {POOL_COLUMNS}"
    )))
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let pool = pool_from(&deleted)?;
    if pool.kind != PoolKind::Course && pool.credits_account_project_id.is_some() {
        require_billing_account(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(Json(pool))
}

