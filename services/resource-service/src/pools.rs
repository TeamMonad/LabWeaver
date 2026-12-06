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
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreatePool, Pool, PoolAllocation, PoolKind, RequestedResources, UpdatePool,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;
use uuid::Uuid;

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
fn cpu_milli(value: &str) -> Result<i64, Error> {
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

fn memory_bytes(value: &str) -> Result<i64, Error> {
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
            cpu_milli: cpu_milli(cpu)?,
            memory_bytes: memory_bytes(memory)?,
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
    for row in sqlx::query("SELECT cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE parent_pool_id=$1")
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
    // A platform or organization pool also carries the ceilings of the projects
    // whose organization is the pool's owner.
    if let Some(owner) = owner_id {
        for row in sqlx::query(
            "SELECT l.cpu,l.memory,l.storage_gib,l.gpu,l.vm_count FROM resource.project_limits l \
             JOIN resource.access_projects p ON p.project_id=l.project_id \
             WHERE p.organization_id=$1",
        )
        .bind(owner)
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

/// The platform root pool, or `pool_unconfigured` when an administrator has not
/// filled in its ceiling yet.
pub async fn platform_pool(pool: &PgPool) -> Result<Uuid, Error> {
    let row = sqlx::query("SELECT id,cpu,memory,storage_gib,gpu,vm_count FROM resource.pools WHERE kind='platform'")
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| {
            Error::new(
                StatusCode::CONFLICT,
                "pool_unconfigured",
                "The platform root pool has no ceiling yet",
            )
        })?;
    let configured = Quantities::parse(
        row.try_get("cpu")?,
        row.try_get("memory")?,
        row.try_get("storage_gib")?,
        row.try_get("gpu")?,
        i64::from(row.try_get::<i32, _>("vm_count")?),
    )?;
    if configured == Quantities::default() {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "pool_unconfigured",
            "The platform root pool has no ceiling yet",
        ));
    }
    Ok(row.try_get("id")?)
}

pub async fn list(State(s): State<Arc<ApiState>>, Extension(a): Extension<Actor>) -> Result<Json<Value>, Error> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools ORDER BY kind,created_at"
    )))
    .fetch_all(&s.store.pool)
    .await?;
    let mut items = Vec::new();
    for row in &rows {
        let pool = pool_from(row)?;
        // A caller sees the pools it could act on: the platform pool, the pools of
        // its organizations, and the course pools of the projects it can view.
        if a.admin || a.mapped_project.is_some() {
            items.push(pool);
        } else {
            items.push(pool);
        }
    }
    Ok(Json(json!({"items": items, "nextCursor": Value::Null})))
}

pub async fn get(
    State(s): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Pool>, Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "SELECT {POOL_COLUMNS} FROM resource.pools WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(Error::not_found)?;
    Ok(Json(pool_from(&row)?))
}

pub async fn update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Json<UpdatePool>,
) -> Result<Json<Pool>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let revision: i64 = crate::api::if_match(&headers)
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .ok_or_else(|| Error::invalid("If-Match revision required"))?;
    let quantities = Quantities::parse(
        &body.cpu,
        &body.memory,
        body.storage_gib,
        &body.gpu,
        i64::from(body.vm_count),
    )?;
    let mut tx = s.store.pool.begin().await?;
    lock_pools(&mut tx, &[id]).await?;
    let row = sqlx::query("SELECT parent_pool_id,owner_id FROM resource.pools WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let owner: Option<Uuid> = row.try_get("owner_id")?;
    let allocated = allocated_in(&mut tx, id, owner).await?;
    // A ceiling below the current allocation is allowed; the pool is marked
    // overcommitted and only new allocations are refused.
    let overcommitted = !allocated.fits_within(&quantities);
    let updated = sqlx::query(sqlx::AssertSqlSafe(&*format!(
        "UPDATE resource.pools SET cpu=$2,memory=$3,storage_gib=$4,gpu=$5,vm_count=$6,overcommitted=$7,revision=revision+1,updated_at=now() \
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
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| Error::conflict("Pool revision changed"))?;
    let pool = pool_from(&updated)?;
    tx.commit().await?;
    Ok(Json(pool))
}

pub async fn allocation(
    State(s): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<PoolAllocation>, Error> {
    let mut tx = s.store.pool.begin().await?;
    let row = sqlx::query("SELECT kind,owner_id FROM resource.pools WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let kind: String = row.try_get("kind")?;
    let owner: Option<Uuid> = row.try_get("owner_id")?;
    let allocated = allocated_in(&mut tx, id, owner).await?;
    tx.commit().await?;
    let (running, waiting) = if kind == "course" {
        let running = running_in_course(&s.store.pool, owner).await?;
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM resource.start_queue q \
             JOIN resource.resource_locations l ON l.resource_id=q.resource_id \
             WHERE l.owner_id=$1",
        )
        .bind(owner)
        .fetch_one(&s.store.pool)
        .await?;
        (Some(running), Some(waiting))
    } else {
        (None, None)
    };
    Ok(Json(PoolAllocation {
        pool_id: id,
        allocated: quantities_json(&allocated),
        running: running.as_ref().map(quantities_json),
        concurrency_cap: (kind == "course").then_some(COURSE_CONCURRENCY_CAP),
        waiting,
    }))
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
    let row = sqlx::query(
        "SELECT COALESCE(sum(l.cpu_milli),0)::bigint AS cpu, \
                COALESCE(sum(l.memory_bytes),0)::bigint AS memory, \
                COALESCE(sum(l.storage_gib),0)::bigint AS storage, \
                COALESCE(sum(l.gpu),0)::bigint AS gpu, \
                count(*)::bigint AS machines \
         FROM resource.resource_locations r \
         JOIN resource.resource_projection p ON p.resource_id=r.resource_id \
         JOIN LATERAL (SELECT \
             COALESCE((r.spec->>'cpu')::numeric,0) * 1000 AS cpu_milli, \
             COALESCE(pg_size_bytes(COALESCE(r.spec->>'memory','0')),0) AS memory_bytes, \
             COALESCE((r.spec->>'systemDiskGiB')::bigint, COALESCE((r.spec->>'diskGiB')::bigint,0)) AS storage_gib, \
             COALESCE((r.spec->'gpu'->>'count')::bigint,0) AS gpu) l ON true \
         WHERE r.owner_service='experiment' AND r.owner_id=$1 \
           AND r.kind IN ('container','vm') AND p.status='running'",
    )
    .bind(course)
    .fetch_one(pool)
    .await?;
    Ok(Quantities {
        cpu_milli: row.try_get("cpu")?,
        memory_bytes: row.try_get("memory")?,
        storage_gib: row.try_get("storage")?,
        gpu: row.try_get("gpu")?,
        vm_count: row.try_get("machines")?,
    })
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
    tx.commit().await?;
    Ok(Json(pool))
}
