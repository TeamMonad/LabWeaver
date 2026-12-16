use super::*;
/// Lock a set of pools in ascending id order so concurrent allocations serialize
/// without deadlocking.
pub(super) async fn lock_pools(tx: &mut Transaction<'_, Postgres>, ids: &[Uuid]) -> Result<(), Error> {
    let mut ordered = ids.to_vec();
    ordered.sort_unstable();
    ordered.dedup();
    for id in ordered {
        sqlx::query("SELECT id FROM resource.pools WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
    }
    Ok(())
}

/// A pool and all of its ancestors, so a reservation can lock the whole chain in
/// one ascending pass and never acquire an earlier id while holding a later one.
pub(super) async fn pool_chain(
    tx: &mut Transaction<'_, Postgres>,
    pool: Uuid,
) -> Result<Vec<Uuid>, Error> {
    let rows = sqlx::query(
        "WITH RECURSIVE chain AS ( \
           SELECT id,parent_pool_id FROM resource.pools WHERE id=$1 \
           UNION ALL \
           SELECT p.id,p.parent_pool_id FROM resource.pools p JOIN chain c ON p.id=c.parent_pool_id \
         ) SELECT id FROM chain",
    )
    .bind(pool)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(|row| Ok(row.try_get("id")?)).collect()
}

pub(super) async fn ceiling_of(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Quantities, Error> {
    let row = sqlx::query("SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Quantities::parse(
        row.try_get("cpu")?,
        row.try_get("memory")?,
        row.try_get("storage_gib")?,
        row.try_get("gpu")?,
        i64::from(row.try_get::<i32, _>("vm_count")?),
    )
}

/// The ceiling already allocated inside a pool: child pool ceilings plus the
/// ceilings of the projects that draw from it.
pub(super) async fn allocated_in(
    tx: &mut Transaction<'_, Postgres>,
    pool: Uuid,
    owner_id: Option<Uuid>,
) -> Result<Quantities, Error> {
    let mut total = Quantities::default();
    // New child pools have a zero ceiling until a grant. They cannot
    // consume parent capacity, and "0" is not a positive resource request.
    for row in sqlx::query(
        "SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE parent_pool_id=$1 \
         AND (cpu<>'0' OR memory<>'0' OR storage_gib>0 OR gpu<>'0' OR vm_count>0)",
    )
        .bind(pool)
        .fetch_all(&mut **tx)
        .await?
    {
        total = total.add(&Quantities::parse(
            row.try_get("cpu")?,
            row.try_get("memory")?,
            row.try_get("storage_gib")?,
            row.try_get("gpu")?,
            i64::from(row.try_get::<i32, _>("vm_count")?),
        )?);
    }
    if sqlx::query_scalar::<_, bool>("SELECT kind='course' FROM resource.pools WHERE id=$1")
        .bind(pool).fetch_one(&mut **tx).await? {
        total = total.add(&course_limits::allocated(tx, pool).await?);
    } else {
        total = total.add(&project_limits_in(tx, owner_id).await?);
    }
    Ok(total)
}

/// The ceilings of the projects that draw from a pool. An organization pool carries
/// its own organization's projects; the platform pool has no owner, so it carries
/// the projects that have no organization.
pub(super) async fn project_limits_in(
    tx: &mut Transaction<'_, Postgres>,
    organization: Option<Uuid>,
) -> Result<Quantities, Error> {
    let rows = match organization {
        Some(owner) => {
            sqlx::query(
                "SELECT l.cpu,l.memory,l.storage_gib,l.gpu,l.vm_count FROM resource.project_limits l \
                 LEFT JOIN resource.access_projects p ON p.project_id=l.project_id \
                 LEFT JOIN platform.course_quota_projects h ON h.project_id=l.project_id \
                 WHERE COALESCE(h.organization_id,p.organization_id)=$1",
            )
            .bind(owner)
            .fetch_all(&mut **tx)
            .await?
        }
        None => {
            sqlx::query(
                "SELECT l.cpu,l.memory,l.storage_gib,l.gpu,l.vm_count FROM resource.project_limits l \
                 JOIN resource.access_projects p ON p.project_id=l.project_id \
                 LEFT JOIN platform.course_quota_projects h ON h.project_id=l.project_id \
                 WHERE p.organization_id IS NULL AND h.project_id IS NULL",
            )
            .fetch_all(&mut **tx)
            .await?
        }
    };
    let mut total = Quantities::default();
    for row in rows {
        // project_limits stores storage, GPU and VM count as integer columns while
        // Quantities works in i64; decode the narrower type and widen explicitly.
        total = total.add(&Quantities::parse(
            row.try_get("cpu")?,
            row.try_get("memory")?,
            i64::from(row.try_get::<i32, _>("storage_gib")?),
            &row.try_get::<i32, _>("gpu")?.to_string(),
            i64::from(row.try_get::<i32, _>("vm_count")?),
        )?);
    }
    Ok(total)
}

/// Reserve `delta` inside `pool`, refusing when the pool's own ceiling or its
/// parent's remaining ceiling cannot hold it. Runs in the caller's transaction so a
/// request approval and its ceiling change commit together.
pub async fn reserve(
    tx: &mut Transaction<'_, Postgres>,
    pool: Uuid,
    delta: &Quantities,
) -> Result<(), Error> {
    let row = sqlx::query("SELECT parent_pool_id,owner_id FROM resource.pools WHERE id=$1")
        .bind(pool)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let parent: Option<Uuid> = row.try_get("parent_pool_id")?;
    let owner: Option<Uuid> = row.try_get("owner_id")?;
    let mut chain = vec![pool];
    if let Some(parent) = parent {
        chain.push(parent);
    }
    lock_pools(tx, &chain).await?;
    let ceiling = ceiling_of(tx, pool).await?;
    let allocated = allocated_in(tx, pool, owner).await?;
    if !allocated.add(delta).fits_within(&ceiling) {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "organization_pool_exhausted",
            "The pool has no remaining capacity for this allocation",
        ));
    }
    if let Some(parent) = parent {
        let parent_row = sqlx::query("SELECT owner_id FROM resource.pools WHERE id=$1")
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
        let parent_ceiling = ceiling_of(tx, parent).await?;
        let parent_allocated = allocated_in(tx, parent, parent_row.try_get("owner_id")?).await?;
        if !parent_allocated.add(delta).fits_within(&parent_ceiling) {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "organization_pool_exhausted",
                "The parent pool has no remaining capacity for this allocation",
            ));
        }
    }
    Ok(())
}

/// A pool ceiling raised by `delta`. A parent pool accounts its children's
/// ceilings as allocation, so the increase must fit the parent's remaining
/// capacity. The pool's own allocation is deliberately not consulted: raising a
/// ceiling is what grants capacity to allocations the old ceiling refused.
pub(crate) fn raised_ceiling(
    current: &Quantities,
    delta: &Quantities,
    parent: Option<(&Quantities, &Quantities)>,
) -> Result<Quantities, Error> {
    if let Some((parent_ceiling, parent_allocated)) = parent
        && !parent_allocated.add(delta).fits_within(parent_ceiling)
    {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "organization_pool_exhausted",
            "The parent pool has no remaining capacity for this allocation",
        ));
    }
    Ok(current.add(delta))
}

pub(super) struct OwnedPool {
    id: Uuid,
    parent: Option<Uuid>,
    owner: Option<Uuid>,
    ceiling: Quantities,
}

/// The organization or course pool owned by `owner`, with its whole ancestor
/// chain locked so a concurrent reservation never observes a half-applied
/// ceiling change. The chain is locked in ascending id order; a missing pool is
/// reported as `None`.
pub(super) async fn lock_owned_pool(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    owner: Uuid,
) -> Result<Option<OwnedPool>, Error> {
    let Some(id): Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM resource.pools WHERE kind=$1 AND owner_id=$2")
            .bind(kind)
            .bind(owner)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Ok(None);
    };
    let chain = pool_chain(tx, id).await?;
    lock_pools(tx, &chain).await?;
    let row = sqlx::query(
        "SELECT parent_pool_id,owner_id,cpu,memory,storage_gib,gpu,vm_count \
         FROM resource.pools WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(Error::not_found)?;
    Ok(Some(OwnedPool {
        id,
        parent: row.try_get("parent_pool_id")?,
        owner: row.try_get("owner_id")?,
        ceiling: Quantities::parse(
            row.try_get("cpu")?,
            row.try_get("memory")?,
            row.try_get("storage_gib")?,
            row.try_get("gpu")?,
            i64::from(row.try_get::<i32, _>("vm_count")?),
        )?,
    }))
}

pub(super) async fn write_pool_ceiling(
    tx: &mut Transaction<'_, Postgres>,
    pool: &OwnedPool,
    ceiling: &Quantities,
) -> Result<(), Error> {
    let allocated = allocated_in(tx, pool.id, pool.owner).await?;
    sqlx::query(
        "UPDATE resource.pools SET cpu=$2,memory=$3,storage_gib=$4,gpu=$5,vm_count=$6,\
         overcommitted=$7,revision=revision+1,updated_at=now() WHERE id=$1",
    )
    .bind(pool.id)
    .bind(format!("{}m", ceiling.cpu_milli))
    .bind(ceiling.memory_bytes.to_string())
    .bind(ceiling.storage_gib)
    .bind(ceiling.gpu.to_string())
    .bind(
        i32::try_from(ceiling.vm_count)
            .map_err(|_| Error::invalid("Pool VM ceiling exceeds range"))?,
    )
    .bind(!allocated.fits_within(ceiling))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Raise an organization or course pool's ceiling by `delta`, refusing when the
/// parent has no remaining capacity for the increase. Runs in the approval's
/// transaction so the grant and the ceiling change commit together.
pub async fn raise_pool_ceiling(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    owner: Uuid,
    delta: &Quantities,
) -> Result<(), Error> {
    let Some(pool) = lock_owned_pool(tx, kind, owner).await? else {
        return Err(Error::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "The quota target has no resource pool",
        ));
    };
    let parent = match pool.parent {
        Some(parent) => {
            let row = sqlx::query(
                "SELECT owner_id,cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let ceiling = Quantities::parse(
                row.try_get("cpu")?,
                row.try_get("memory")?,
                row.try_get("storage_gib")?,
                row.try_get("gpu")?,
                i64::from(row.try_get::<i32, _>("vm_count")?),
            )?;
            let allocated = allocated_in(tx, parent, row.try_get("owner_id")?).await?;
            Some((ceiling, allocated))
        }
        None => None,
    };
    let raised = raised_ceiling(
        &pool.ceiling,
        delta,
        parent.as_ref().map(|(ceiling, allocated)| (ceiling, allocated)),
    )?;
    write_pool_ceiling(tx, &pool, &raised).await
}

/// Take a granted `delta` back from a pool's ceiling when its request expires.
/// Running allocations are never stopped; a ceiling below them only marks the
/// pool overcommitted, so new allocations and restarts are refused.
pub async fn lower_pool_ceiling(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    owner: Uuid,
    delta: &Quantities,
) -> Result<(), Error> {
    let Some(pool) = lock_owned_pool(tx, kind, owner).await? else {
        return Ok(());
    };
    let lowered = Quantities {
        cpu_milli: (pool.ceiling.cpu_milli - delta.cpu_milli).max(0),
        memory_bytes: (pool.ceiling.memory_bytes - delta.memory_bytes).max(0),
        storage_gib: (pool.ceiling.storage_gib - delta.storage_gib).max(0),
        gpu: (pool.ceiling.gpu - delta.gpu).max(0),
        vm_count: (pool.ceiling.vm_count - delta.vm_count).max(0),
    };
    write_pool_ceiling(tx, &pool, &lowered).await
}

pub(super) fn pool_unconfigured() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "pool_unconfigured",
        "The platform root pool has no ceiling yet",
    )
}

/// The platform root pool, or `pool_unconfigured` when an administrator has not
/// filled in its ceiling yet.
pub async fn platform_pool(tx: &mut Transaction<'_, Postgres>) -> Result<Uuid, Error> {
    let row = sqlx::query("SELECT id,cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE kind='platform'")
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(pool_unconfigured)?;
    let configured = Quantities::parse(
        row.try_get("cpu")?,
        row.try_get("memory")?,
        row.try_get("storage_gib")?,
        row.try_get("gpu")?,
        i64::from(row.try_get::<i32, _>("vm_count")?),
    )?;
    if configured == Quantities::default() {
        return Err(pool_unconfigured());
    }
    Ok(row.try_get("id")?)
}

/// Reserve a new project's default ceiling. Supervisor calls this once after it
/// creates a project; a retried create finds the limits row and only reports it.
pub async fn reserve_project(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Json(body): Json<ReserveProject>,
) -> Result<Json<Value>, Error> {
    if a.service.is_none() {
        return Err(Error::forbidden());
    }
    let organization = project_organization(&s, body.project_id).await?;
    if body.organization_id != organization {
        return Err(Error::conflict(
            "Project organization does not match the access feed",
        ));
    }
    // A retried create already holds its ceiling; report it without reserving twice.
    if let Some(row) = sqlx::query(
        "SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.project_limits WHERE project_id=$1",
    )
    .bind(body.project_id)
    .fetch_optional(&s.store.pool)
    .await?
    {
        let reserved = Quantities::parse(
            row.try_get("cpu")?,
            row.try_get("memory")?,
            i64::from(row.try_get::<i32, _>("storage_gib")?),
            &row.try_get::<i32, _>("gpu")?.to_string(),
            i64::from(row.try_get::<i32, _>("vm_count")?),
        )?;
        let org_pool: Option<Uuid> = match organization {
            Some(org) => sqlx::query_scalar(
                "SELECT id FROM resource.pools WHERE kind='organization' AND owner_id=$1",
            )
            .bind(org)
            .fetch_optional(&s.store.pool)
            .await?,
            None => None,
        };
        return Ok(Json(json!({
            "projectId": body.project_id,
            "poolId": org_pool,
            "reserved": quantities_json(&reserved),
        })));
    }
    let mut tx = s.store.pool.begin().await?;
    let org_pool: Option<Uuid> = match organization {
        Some(org) => sqlx::query_scalar(
            "SELECT id FROM resource.pools WHERE kind='organization' AND owner_id=$1",
        )
        .bind(org)
        .fetch_optional(&mut *tx)
        .await?,
        None => None,
    };
    // An organization pool can stand alone until the first-run wizard configures the
    // platform root; a project with no organization has nowhere else to reserve.
    let root = match platform_pool(&mut tx).await {
        Ok(root) => Some(root),
        Err(error) if error.code == "pool_unconfigured" && org_pool.is_some() => None,
        Err(error) => return Err(error),
    };
    let mut pools = Vec::new();
    pools.extend(root);
    if let Some(org_pool) = org_pool {
        pools.extend(pool_chain(&mut tx, org_pool).await?);
    }
    lock_pools(&mut tx, &pools).await?;
    let root = match root {
        Some(root) if ceiling_of(&mut tx, root).await? != Quantities::default() => Some(root),
        Some(_) if org_pool.is_some() => None,
        Some(_) => return Err(pool_unconfigured()),
        None => None,
    };
    let defaults = &s.platform.project_defaults;
    let delta = Quantities::parse(
        &defaults.cpu,
        &defaults.memory,
        i64::from(defaults.storage_gib),
        &defaults.gpu.to_string(),
        i64::from(defaults.vm_count),
    )?;
    let hidden_payer: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM platform.course_quota_projects
                       WHERE project_id=$1 AND payer_id=project_id)",
    ).bind(body.project_id).fetch_one(&mut *tx).await?;
    if hidden_payer {
        let pool = org_pool.ok_or_else(pool_unconfigured)?;
        // The parent's allocation includes this organization's full ceiling.
        // Count the payer inside that ceiling, not again against the root.
        let occupied = allocated_in(&mut tx, pool, organization).await?;
        if !occupied.add(&delta).fits_within(&ceiling_of(&mut tx, pool).await?) {
            return Err(Error::new(StatusCode::CONFLICT, "organization_pool_exhausted",
                "Organization pool cannot cover the course payer"));
        }
        if let Some(root) = root {
            reserve(&mut tx, root, &Quantities::default()).await?;
        }
    } else {
        if let Some(pool) = org_pool {
            reserve(&mut tx, pool, &delta).await?;
        }
        if let Some(root) = root {
            reserve(&mut tx, root, &delta).await?;
        }
    }
    sqlx::query(
        "INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count) \
         VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT (project_id) DO NOTHING",
    )
    .bind(body.project_id)
    .bind(&defaults.cpu)
    .bind(&defaults.memory)
    .bind(
        i32::try_from(defaults.storage_gib)
            .map_err(|_| Error::invalid("Project default storage is too large"))?,
    )
    .bind(
        i32::try_from(defaults.gpu)
            .map_err(|_| Error::invalid("Project default GPU count is too large"))?,
    )
    .bind(
        i32::try_from(defaults.vm_count)
            .map_err(|_| Error::invalid("Project default VM count is too large"))?,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "projectId": body.project_id,
        "poolId": org_pool.or(root),
        "reserved": quantities_json(&delta),
    })))
}

/// The authoritative organization of a project from the replicated access feed.
/// Supervisor calls this immediately after creating a project, so the feed may not
/// have caught up yet; pull it once on demand instead of refusing a valid project.
pub(super) async fn project_organization(s: &ApiState, project: Uuid) -> Result<Option<Uuid>, Error> {
    if let Some(organization) = access_project_organization(&s.store.pool, project).await? {
        return Ok(organization);
    }
    crate::access_sync::sync(
        &s.store.pool,
        &crate::access_sync::Feed {
            http: &s.identity.http,
            tokens: &s.identity.tokens,
            supervisor: &s.identity.supervisor,
        },
    )
    .await?;
    access_project_organization(&s.store.pool, project)
        .await?
        .ok_or_else(Error::not_found)
}

pub(super) async fn access_project_organization(
    pool: &PgPool,
    project: Uuid,
) -> Result<Option<Option<Uuid>>, Error> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE(h.organization_id,p.organization_id)
            FROM resource.access_projects p LEFT JOIN platform.course_quota_projects h USING(project_id)
            WHERE p.project_id=$1")
            .bind(project)
            .fetch_optional(pool)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn platform_pool_reads_through_the_callers_transaction() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let id = Uuid::now_v7();
            sqlx::query("INSERT INTO resource.pools(id,kind,owner_id,parent_pool_id,cpu,memory,storage_gib,gpu,vm_count) VALUES($1,'platform',NULL,NULL,'1','1Gi',1,'0',0)")
                .bind(id).execute(&pool).await?;
            let low = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect_with(pool.connect_options().as_ref().clone())
                .await?;
            let root = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                let mut tx = low.begin().await?;
                let root = platform_pool(&mut tx).await?;
                tx.commit().await?;
                Ok::<_, Error>(root)
            }).await.map_err(|_| "platform_pool borrowed a second pool connection")??;
            assert_eq!(root, id);
            Ok(())
        }).await
    }
}

