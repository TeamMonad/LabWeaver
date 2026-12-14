//! Resource pools (M9.1). A platform pool and an organization pool account by
//! allocated ceiling: child pool ceilings plus project ceilings may not exceed the
//! pool's own ceiling, and allocation and the check happen in one transaction that
//! locks pools in ascending id order. A course pool accounts by what is running in
//! the course's student projects and queues starts beyond its concurrency cap.
//!
//! Lowering a ceiling below what is already allocated is allowed: the pool is marked
//! overcommitted and only new allocations are refused; nothing already allocated is
//! taken back.
use crate::{Error, api::ApiState, identity::Actor};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreatePool, Pool, PoolAllocation, PoolKind, RequestedResources, ReserveProject, UpdatePool,
};
use persistence::{
    Domain, MutationJson,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::{Arc, Once};
use time::{OffsetDateTime, Time, UtcOffset};
use uuid::Uuid;

pub mod course_limits;

/// The concurrency cap a course pool enforces on running student environments.
pub const COURSE_CONCURRENCY_CAP: i32 = 100;

fn pool_from(row: &sqlx::postgres::PgRow) -> Result<Pool, Error> {
    let created_at: time::OffsetDateTime = row.try_get("created_at")?;
    let updated_at: time::OffsetDateTime = row.try_get("updated_at")?;
    Ok(Pool {
        id: row.try_get("id")?,
        kind: match row.try_get::<String, _>("kind")?.as_str() {
            "platform" => PoolKind::Platform,
            "organization" => PoolKind::Organization,
            _ => PoolKind::Course,
        },
        owner_id: row.try_get("owner_id")?,
        parent_pool_id: row.try_get("parent_pool_id")?,
        cpu: row.try_get("cpu")?,
        memory: row.try_get("memory")?,
        storage_gib: row.try_get("storage_gib")?,
        gpu: row.try_get("gpu")?,
        vm_count: row.try_get("vm_count")?,
        credits_account_project_id: row.try_get("credits_account_project_id")?,
        overcommitted: row.try_get("overcommitted")?,
        revision: row.try_get("revision")?,
        created_at: crate::timestamp(created_at)?,
        updated_at: crate::timestamp(updated_at)?,
    })
}

const POOL_COLUMNS: &str = "id,kind,owner_id,parent_pool_id,cpu,memory,storage_gib,gpu,vm_count,credits_account_project_id,overcommitted,revision,created_at,updated_at";

/// Parse a Kubernetes quantity into a comparable number of milli-units so ceilings
/// and allocations can be summed. CPU is in millicores, memory in bytes, GPU in
/// whole devices (its own text keeps the device name).
pub(crate) fn cpu_milli(value: &str) -> Result<i64, Error> {
    if !crate::profile::valid_quantity(value, false) {
        return Err(Error::invalid("Invalid CPU quantity"));
    }
    let trimmed = value.trim();
    let (number, scale) = match trimmed.strip_suffix('m') {
        Some(rest) => (rest, 1_i64),
        None => (trimmed, 1000_i64),
    };
    let parsed: f64 = number
        .parse()
        .map_err(|_| Error::invalid("Invalid CPU quantity"))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(Error::invalid("Invalid CPU quantity"));
    }
    Ok((parsed * scale as f64).round() as i64)
}

pub(crate) fn memory_bytes(value: &str) -> Result<i64, Error> {
    if !crate::profile::valid_quantity(value, true) {
        return Err(Error::invalid("Invalid memory quantity"));
    }
    let trimmed = value.trim();
    let suffixes: [(&str, f64); 10] = [
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0_f64.powi(4)),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("k", 1e3),
        ("", 1.0),
    ];
    for (suffix, scale) in suffixes {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            let parsed: f64 = rest
                .trim()
                .parse()
                .map_err(|_| Error::invalid("Invalid memory quantity"))?;
            if !parsed.is_finite() || parsed < 0.0 {
                return Err(Error::invalid("Invalid memory quantity"));
            }
            return Ok((parsed * scale).round() as i64);
        }
    }
    Err(Error::invalid("Invalid memory quantity"))
}

fn gpu_count(value: &str) -> Result<i64, Error> {
    let parsed: i64 = value
        .trim()
        .parse()
        .map_err(|_| Error::invalid("Invalid GPU quantity"))?;
    if parsed < 0 {
        return Err(Error::invalid("Invalid GPU quantity"));
    }
    Ok(parsed)
}

/// A comparable form of a ceiling or an allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quantities {
    pub cpu_milli: i64,
    pub memory_bytes: i64,
    pub storage_gib: i64,
    pub gpu: i64,
    pub vm_count: i64,
}

impl Quantities {
    pub fn parse(
        cpu: &str,
        memory: &str,
        storage_gib: i64,
        gpu: &str,
        vm_count: i64,
    ) -> Result<Self, Error> {
        Ok(Self {
            cpu_milli: if matches!(cpu, "0" | "0m") { 0 } else { cpu_milli(cpu)? },
            memory_bytes: if memory == "0" { 0 } else { memory_bytes(memory)? },
            storage_gib,
            gpu: gpu_count(gpu)?,
            vm_count,
        })
    }

    pub fn from_requested(requested: &RequestedResources) -> Result<Self, Error> {
        Ok(Self {
            cpu_milli: requested.cpu.as_deref().map(cpu_milli).transpose()?.unwrap_or(0),
            memory_bytes: requested
                .memory
                .as_deref()
                .map(memory_bytes)
                .transpose()?
                .unwrap_or(0),
            storage_gib: requested.storage_gib.unwrap_or(0),
            gpu: requested.gpu.as_deref().map(gpu_count).transpose()?.unwrap_or(0),
            vm_count: i64::from(requested.vm_count.unwrap_or(0)),
        })
    }

    pub fn add(&self, other: &Self) -> Self {
        Self {
            cpu_milli: self.cpu_milli + other.cpu_milli,
            memory_bytes: self.memory_bytes + other.memory_bytes,
            storage_gib: self.storage_gib + other.storage_gib,
            gpu: self.gpu + other.gpu,
            vm_count: self.vm_count + other.vm_count,
        }
    }

    /// Every dimension must fit; an equal value fits.
    pub fn fits_within(&self, ceiling: &Self) -> bool {
        self.cpu_milli <= ceiling.cpu_milli
            && self.memory_bytes <= ceiling.memory_bytes
            && self.storage_gib <= ceiling.storage_gib
            && self.gpu <= ceiling.gpu
            && self.vm_count <= ceiling.vm_count
    }
}

/// Lock a set of pools in ascending id order so concurrent allocations serialize
/// without deadlocking.
async fn lock_pools(tx: &mut Transaction<'_, Postgres>, ids: &[Uuid]) -> Result<(), Error> {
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
async fn pool_chain(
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

async fn ceiling_of(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Quantities, Error> {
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
async fn allocated_in(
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
async fn project_limits_in(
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

struct OwnedPool {
    id: Uuid,
    parent: Option<Uuid>,
    owner: Option<Uuid>,
    ceiling: Quantities,
}

/// The organization or course pool owned by `owner`, with its whole ancestor
/// chain locked so a concurrent reservation never observes a half-applied
/// ceiling change. The chain is locked in ascending id order; a missing pool is
/// reported as `None`.
async fn lock_owned_pool(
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

async fn write_pool_ceiling(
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

fn pool_unconfigured() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "pool_unconfigured",
        "The platform root pool has no ceiling yet",
    )
}

/// The platform root pool, or `pool_unconfigured` when an administrator has not
/// filled in its ceiling yet.
pub async fn platform_pool(pool: &PgPool) -> Result<Uuid, Error> {
    let row = sqlx::query("SELECT id,cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE kind='platform'")
        .fetch_optional(pool)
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
    let root = match platform_pool(&s.store.pool).await {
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
async fn project_organization(s: &ApiState, project: Uuid) -> Result<Option<Uuid>, Error> {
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

async fn access_project_organization(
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
async fn lock_billing(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
    sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// Check the post-change state inside the transaction. A later disable does
/// not cancel an earlier scheduled enable; at equal instants only the highest
/// version wins. A stale historical enable must not prevent cleanup.
async fn require_billing_account(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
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

fn account_scope(kind: PoolKind, owner: Option<Uuid>) -> Result<Option<Uuid>, Error> {
    match (kind, owner) {
        (PoolKind::Platform, _) => Ok(None),
        (PoolKind::Organization, Some(org)) => Ok(Some(org)),
        _ => Err(Error::invalid("Pool has no assignable Credits account scope")),
    }
}

fn pool_account(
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
fn quantities_json(quantities: &Quantities) -> RequestedResources {
    RequestedResources {
        cpu: Some(format!("{}m", quantities.cpu_milli)),
        memory: Some(format!("{}", quantities.memory_bytes)),
        storage_gib: Some(quantities.storage_gib),
        gpu: Some(quantities.gpu.to_string()),
        vm_count: Some(i32::try_from(quantities.vm_count).unwrap_or(i32::MAX)),
        credits: None,
    }
}

/// Requests of the containers and VMs actually running in a course's student
/// projects. Stopped resources do not count against a course pool.
pub async fn running_in_course(
    pool: &PgPool,
    course: Option<Uuid>,
) -> Result<Quantities, Error> {
    let Some(course) = course else {
        return Ok(Quantities::default());
    };
    let rows = sqlx::query(
        "SELECT kind,plan,spec FROM resource.resource_locations WHERE course_id=$1 AND lifecycle='ready'",
    ).bind(course).fetch_all(pool).await?;
    let mut total = Quantities::default();
    for row in rows {
        let plan: Value = row.try_get("plan")?;
        let spec: Value = row.try_get("spec")?;
        if row.try_get::<&str,_>("kind")? == "vm" {
            total.vm_count += 1;
            total.cpu_milli += spec["cpu"].as_i64().unwrap_or_default() * 1000;
            total.memory_bytes += memory_bytes(spec["memory"].as_str().unwrap_or_default())?;
            total.storage_gib += spec["systemDiskGiB"].as_i64().unwrap_or_default();
            total.gpu += spec["gpu"]["count"].as_i64().unwrap_or_default();
        } else {
            let profile = &plan["profile"];
            total.cpu_milli += cpu_milli(profile["cpu"].as_str().unwrap_or_default())?;
            total.memory_bytes += memory_bytes(profile["memory"].as_str().unwrap_or_default())?;
            total.storage_gib += profile["disk_gib"].as_i64().unwrap_or_default();
            total.gpu += profile["gpu"]["count"].as_i64().unwrap_or_default();
        }
    }
    Ok(total)
}

fn reservation_default_offset() -> UtcOffset {
    UtcOffset::from_hms(8, 0, 0).unwrap_or(UtcOffset::UTC)
}

/// The wall-clock offset of a reservation's `timezone`. Only the two values the
/// platform writes are understood; anything else is treated as the platform's
/// Asia/Shanghai default and reported once, so a bad row cannot disable a hold.
pub fn reservation_offset(timezone: &str) -> UtcOffset {
    match timezone {
        "UTC" => UtcOffset::UTC,
        "Asia/Shanghai" => reservation_default_offset(),
        other => {
            static WARN: Once = Once::new();
            WARN.call_once(|| {
                tracing::warn!(
                    event = "resource.reservation.timezone_unsupported",
                    timezone = other
                );
            });
            reservation_default_offset()
        }
    }
}

fn wall_seconds(value: Time) -> i64 {
    i64::from(value.hour()) * 3600 + i64::from(value.minute()) * 60 + i64::from(value.second())
}

/// Whether `local` falls inside a recurring window selected by `weekday_mask`
/// (bit 0 Monday … bit 6 Sunday), widened by `lead_seconds` before `start`.
/// `end` is exclusive; windows never cross midnight because the schema requires
/// `end > start`, though a wide lead can begin on the previous day.
#[must_use]
pub fn window_active(
    weekday_mask: i32,
    start: Time,
    end: Time,
    local: OffsetDateTime,
    lead_seconds: i64,
) -> bool {
    let today = i64::from(local.weekday().number_days_from_monday());
    let next = (today + 1) % 7;
    let now = wall_seconds(local.time());
    let start = wall_seconds(start);
    let end = wall_seconds(end);
    let lead = start - lead_seconds;
    let selected = |day: i64| weekday_mask & (1_i32 << day) != 0;
    if lead >= 0 {
        selected(today) && now >= lead && now < end
    } else {
        // The lead begins yesterday, before midnight; the window itself is
        // tomorrow, so yesterday's hold belongs to tomorrow's weekday bit.
        (selected(next) && now >= lead + 86_400) || (selected(today) && now < end)
    }
}

/// Whether a course-created resource start at `at` falls inside one of the
/// course's approved reservation windows. A resource with no course never does.
pub(crate) async fn in_course_window(
    pool: &PgPool,
    course_id: Uuid,
    workspace: Uuid,
    at: OffsetDateTime,
) -> Result<bool, Error> {
    let rows = sqlx::query(
        "SELECT r.weekday_mask,r.start_time,r.end_time,r.timezone FROM resource.reservations r
         JOIN experiment.courses c ON c.id=r.course_id AND c.archived_at IS NULL
         JOIN workspace.classroom_origins w ON w.template_version_id=r.template_version_id
         WHERE r.course_id=$1 AND w.workspace_id=$2 AND r.status IN ('approved','active')",
    )
    .bind(course_id)
    .bind(workspace)
    .fetch_all(pool)
    .await?;
    for row in &rows {
        if window_active(
            row.try_get("weekday_mask")?,
            row.try_get("start_time")?,
            row.try_get("end_time")?,
            at.to_offset(reservation_offset(
                row.try_get::<String, _>("timezone")?.as_str(),
            )),
            0,
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn course_concurrency_cap(
    tx: &mut Transaction<'_, Postgres>,
    course: Uuid,
) -> Result<i32, Error> {
    Ok(sqlx::query_scalar("SELECT concurrency_cap FROM experiment.courses WHERE id=$1")
        .bind(course).fetch_one(&mut **tx).await?)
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

#[cfg(test)]
mod ceiling_tests {
    use super::{PoolKind, Quantities, account_scope, pool_account, raised_ceiling};
    use http::StatusCode;
    use uuid::Uuid;

    #[test]
    fn an_orphaned_organization_cannot_bind_a_platform_project() {
        assert_eq!(account_scope(PoolKind::Organization, None).unwrap_err().status, StatusCode::BAD_REQUEST);
        assert_eq!(account_scope(PoolKind::Platform, None).unwrap(), None);
        let owner = Some(Uuid::from_u128(1));
        assert_eq!(account_scope(PoolKind::Organization, owner).unwrap(), owner);
    }

    #[test]
    fn quota_only_patch_preserves_all_bindings_and_courses_reject_reassignment() {
        let current = Some(Uuid::from_u128(1));
        let other = Some(Uuid::from_u128(2));
        for kind in [PoolKind::Organization, PoolKind::Platform, PoolKind::Course] {
            assert_eq!(pool_account(kind, current, None).unwrap(), current);
            if kind == PoolKind::Course {
                for patch in [Some(None), Some(other)] {
                    let error = pool_account(kind, current, patch).unwrap_err();
                    assert_eq!(error.status, StatusCode::BAD_REQUEST);
                    assert_eq!(error.code, "invalid_argument");
                }
            } else {
                assert_eq!(pool_account(kind, current, Some(None)).unwrap(), None);
                assert_eq!(pool_account(kind, current, Some(other)).unwrap(), other);
            }
        }
    }

    fn quantities(cpu: &str, memory: &str, storage: i64, gpu: &str, vm: i64) -> Quantities {
        Quantities::parse(cpu, memory, storage, gpu, vm).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn an_organization_ceiling_can_be_raised_inside_the_parent_remaining_capacity() {
        // The organization pool is fully allocated against its own ceiling; a grant
        // raises the ceiling itself, so only the parent has to have room.
        let current = quantities("4", "8Gi", 50, "0", 1);
        let delta = quantities("4", "8Gi", 50, "0", 1);
        let parent_ceiling = quantities("8", "16Gi", 100, "0", 2);
        let parent_allocated = quantities("4", "8Gi", 50, "0", 1);
        let raised = raised_ceiling(&current, &delta, Some((&parent_ceiling, &parent_allocated)))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(raised, quantities("8", "16Gi", 100, "0", 2));
    }

    #[test]
    fn a_raise_beyond_the_parent_remaining_capacity_is_refused() {
        let current = quantities("4", "8Gi", 50, "0", 1);
        let delta = quantities("4", "8Gi", 50, "0", 1);
        let parent_ceiling = quantities("7", "16Gi", 100, "0", 2);
        let parent_allocated = quantities("4", "8Gi", 50, "0", 1);
        let error = raised_ceiling(&current, &delta, Some((&parent_ceiling, &parent_allocated)))
            .err()
            .unwrap_or_else(|| panic!("the raise must be refused"));
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "organization_pool_exhausted");
    }
}

#[cfg(test)]
mod reservation_window_tests {
    use super::window_active;
    use time::{Date, Month, OffsetDateTime, Time};

    fn monday(hour: u8, minute: u8) -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 7)
            .unwrap()
            .with_hms(hour, minute, 0)
            .unwrap()
            .assume_utc()
    }

    fn sunday(hour: u8, minute: u8) -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 6)
            .unwrap()
            .with_hms(hour, minute, 0)
            .unwrap()
            .assume_utc()
    }

    #[test]
    fn window_uses_monday_first_bits_and_excludes_the_end() {
        let start = Time::from_hms(9, 0, 0).unwrap();
        let end = Time::from_hms(11, 0, 0).unwrap();
        assert!(window_active(1 << 0, start, end, monday(9, 0), 0));
        assert!(window_active(1 << 0, start, end, monday(10, 59), 0));
        assert!(!window_active(1 << 0, start, end, monday(11, 0), 0));
        assert!(!window_active(1 << 1, start, end, monday(9, 30), 0));
    }

    #[test]
    fn lead_crossing_midnight_belongs_to_the_next_day() {
        let start = Time::from_hms(0, 5, 0).unwrap();
        let end = Time::from_hms(2, 0, 0).unwrap();
        assert!(window_active(1 << 0, start, end, sunday(23, 55), 600));
        assert!(!window_active(1 << 0, start, end, sunday(23, 54), 600));
        assert!(window_active(1 << 0, start, end, monday(0, 4), 600));
        assert!(!window_active(1 << 0, start, end, monday(2, 0), 600));
        // Sunday's own window must not hold on Sunday night; its lead is Saturday.
        assert!(!window_active(1 << 6, start, end, sunday(23, 55), 600));
    }
}
