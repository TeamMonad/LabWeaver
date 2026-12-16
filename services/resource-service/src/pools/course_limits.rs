//! An approved payer sets the size of one reservation, not a general billing
//! inheritance rule. A course owns the sum; its parents already own its ceiling.
use super::{Quantities, allocated_in, ceiling_of, lock_pools, pool_chain, quantities_json};
use crate::{Error, api::ApiState, identity::Actor, limits, network::ProjectLimits};
use axum::{Extension, Json, extract::{Path, State}};
use contracts::resource::{CourseLimits, CourseStudentLimits};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;
use uuid::Uuid;

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Clone, Copy)]
pub(crate) struct Binding {
    course: Uuid,
    pool: Uuid,
    payer: Uuid,
    cap: i32,
}

// Hidden, same-organization, independently billed payer created by Supervisor;
// the student's project must also be backed by a current teaching assignment.
// No access-feed membership, name, caller-supplied payer or template is proof.
async fn binding(tx: &mut Tx<'_>, course: Option<Uuid>, project: Option<Uuid>) -> Result<Option<Binding>, Error> {
    let row = sqlx::query(
        "SELECT c.course_id,c.payer_id,c.concurrency_cap,p.id
         FROM experiment.course_quota_courses c
         JOIN platform.course_quota_projects h ON h.payer_id=c.payer_id AND h.organization_id=c.organization_id
         JOIN resource.pools p ON p.kind='course' AND p.owner_id=c.course_id AND p.credits_account_project_id=c.payer_id
         JOIN resource.pools org ON org.id=p.parent_pool_id AND org.kind='organization' AND org.owner_id=c.organization_id
         WHERE ($1::uuid IS NULL OR c.course_id=$1) AND h.project_id=coalesce($2::uuid,c.payer_id)
           AND (h.project_id=c.payer_id OR EXISTS (SELECT FROM experiment.course_quota_projects e
                WHERE e.project_id=h.project_id AND e.course_id=c.course_id))",
    ).bind(course).bind(project).fetch_optional(&mut **tx).await?;
    row.map(|r| Ok(Binding { course:r.try_get("course_id")?, pool:r.try_get("id")?,
        payer:r.try_get("payer_id")?, cap:r.try_get("concurrency_cap")? })).transpose()
}

pub(crate) async fn lock_project(tx: &mut Tx<'_>, project: Uuid) -> Result<Option<Binding>,Error> {
    let Some(b) = binding(tx, None, Some(project)).await? else { return Ok(None) };
    let chain = pool_chain(tx,b.pool).await?;
    lock_pools(tx,&chain).await?;
    Ok(Some(b))
}

pub(super) async fn allocated(tx: &mut Tx<'_>, pool: Uuid) -> Result<Quantities,Error> {
    let rows = sqlx::query("SELECT cpu,memory,storage_gib,vm_count,gpu FROM resource.course_execution_reservations
        WHERE pool_id=$1 AND released_at IS NULL").bind(pool).fetch_all(&mut **tx).await?;
    let mut total = Quantities::default();
    for row in rows {
        total = total.add(&Quantities::parse(row.try_get("cpu")?,row.try_get("memory")?,
            i64::from(row.try_get::<i32,_>("storage_gib")?), &row.try_get::<i32,_>("gpu")?.to_string(),
            i64::from(row.try_get::<i32,_>("vm_count")?))?);
    }
    Ok(total)
}

fn exhausted() -> Error {
    Error::new(http::StatusCode::CONFLICT,"organization_pool_exhausted",
        "The course or an ancestor pool cannot cover the student project reservation")
}

// Check after the tentative write while holding the ordered pool locks. Never
// add the same delta to a parent which already includes the full child pool.
async fn remaining(tx: &mut Tx<'_>, b: Binding) -> Result<Option<Quantities>, Error> {
    let mut free = None;
    let mut root = false;
    for id in pool_chain(tx,b.pool).await? {
        let owner: Option<Uuid> = sqlx::query_scalar("SELECT owner_id FROM resource.pools WHERE id=$1")
            .bind(id).fetch_one(&mut **tx).await?;
        root |= owner.is_none();
        let ceiling = ceiling_of(tx,id).await?;
        let used = allocated_in(tx,id,owner).await?;
        if !used.fits_within(&ceiling) { return Ok(None); }
        if id == b.pool {
            free = Some(Quantities {
                cpu_milli:ceiling.cpu_milli-used.cpu_milli, memory_bytes:ceiling.memory_bytes-used.memory_bytes,
                storage_gib:ceiling.storage_gib-used.storage_gib, gpu:ceiling.gpu-used.gpu,
                vm_count:ceiling.vm_count-used.vm_count,
            });
        }
    }
    Ok(free.filter(|_|root))
}

// Called only by the platform-admin PUT, never by default provisioning or
// temporary grants. Capture the approved amount so later grants cannot leak.
pub(crate) async fn approved_put(tx: &mut Tx<'_>, b: Binding, project: Uuid) -> Result<(), Error> {
    if project == b.payer {
        sqlx::query("INSERT INTO resource.course_limit_approvals(course_id,payer_id,approved_revision,cpu,memory,storage_gib,vm_count)
            SELECT $1,project_id,revision,cpu,memory,storage_gib,vm_count FROM resource.project_limits WHERE project_id=$2
            ON CONFLICT(course_id) DO UPDATE SET approved_revision=excluded.approved_revision,cpu=excluded.cpu,
            memory=excluded.memory,storage_gib=excluded.storage_gib,vm_count=excluded.vm_count,updated_at=now()
            WHERE resource.course_limit_approvals.payer_id=excluded.payer_id")
            .bind(b.course).bind(project).execute(&mut **tx).await?;
    }
    // Already occupied projects must be included when an administrator first
    // enables the policy. Roster entries and shared volumes do not reserve seats.
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM resource.course_limit_approvals WHERE course_id=$1 AND payer_id=$2)")
        .bind(b.course).bind(b.payer).fetch_one(&mut **tx).await? {
        let projects: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT l.project_id FROM resource.resource_locations l
            JOIN experiment.course_quota_projects e ON e.project_id=l.project_id AND e.course_id=l.course_id
            JOIN platform.course_quota_projects h ON h.project_id=l.project_id AND h.payer_id=l.billing_project_id
            WHERE l.course_id=$1 AND l.billing_project_id=$2 AND l.lifecycle NOT IN ('deleted','failed')
              AND ($3=$2 OR l.project_id=$3) ORDER BY l.project_id")
            .bind(b.course).bind(b.payer).bind(project).fetch_all(&mut **tx).await?;
        for id in projects { write_reservation(tx,b,id).await?; }
    }
    remaining(tx,b).await?.ok_or_else(exhausted)?;
    Ok(())
}

/// An independent grant may change an occupied student's ceiling, but is never
/// authority to enable lending on the payer. Expiry must always be able to lower
/// a reservation even when another pool in the hierarchy is overcommitted.
pub(crate) async fn refresh_grant(
    tx: &mut Tx<'_>, binding: Option<Binding>, project: Uuid, increasing: bool,
) -> Result<(), Error> {
    let Some(b) = binding else { return Ok(()) };
    if project == b.payer { return Ok(()); }
    let occupied = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM resource.course_execution_reservations
         WHERE project_id=$1 AND pool_id=$2 AND released_at IS NULL FOR UPDATE",
    ).bind(project).bind(b.pool).fetch_optional(&mut **tx).await?;
    if occupied.is_some() {
        write_reservation(tx, b, project).await?;
        if increasing { remaining(tx, b).await?.ok_or_else(exhausted)?; }
    }
    Ok(())
}

async fn write_reservation(tx: &mut Tx<'_>, b: Binding, project: Uuid) -> Result<(),Error> {
    let changed = sqlx::query("INSERT INTO resource.course_execution_reservations
        (id,project_id,course_id,pool_id,payer_id,cpu,memory,storage_gib,vm_count,gpu)
        SELECT gen_random_uuid(),$1,a.course_id,$2,a.payer_id,coalesce(l.cpu,a.cpu),coalesce(l.memory,a.memory),
               coalesce(l.storage_gib,a.storage_gib),coalesce(l.vm_count,a.vm_count),coalesce(l.gpu,0)
        FROM resource.course_limit_approvals a LEFT JOIN resource.project_limits l ON l.project_id=$1
        WHERE a.course_id=$3 AND a.payer_id=$4
        ON CONFLICT(project_id) WHERE released_at IS NULL DO UPDATE SET cpu=excluded.cpu,memory=excluded.memory,
          storage_gib=excluded.storage_gib,vm_count=excluded.vm_count,gpu=excluded.gpu,
          apply_token=CASE WHEN (resource.course_execution_reservations.cpu,resource.course_execution_reservations.memory,
                      resource.course_execution_reservations.storage_gib,resource.course_execution_reservations.vm_count,
                      resource.course_execution_reservations.gpu)
              IS DISTINCT FROM (excluded.cpu,excluded.memory,excluded.storage_gib,excluded.vm_count,excluded.gpu)
              THEN gen_random_uuid() ELSE resource.course_execution_reservations.apply_token END
        WHERE resource.course_execution_reservations.pool_id=excluded.pool_id
          AND resource.course_execution_reservations.payer_id=excluded.payer_id")
        .bind(project).bind(b.pool).bind(b.course).bind(b.payer).execute(&mut **tx).await?;
    if changed.rows_affected()!=1 { return Err(Error::conflict("Student project already reserved by another course")); }
    Ok(())
}

/// The resource has been bound to the assignment origin in this transaction.
/// No authority is derived from the requested owner alone.
pub async fn reserve_execution(tx: &mut Tx<'_>, resource: Uuid) -> Result<(),Error> {
    let Some((project,course,payer)) = sqlx::query_as::<_,(Uuid,Uuid,Uuid)>(
        "SELECT project_id,course_id,billing_project_id FROM resource.resource_locations
         WHERE resource_id=$1 AND owner_service='workspace' AND kind IN ('container','vm') AND course_id IS NOT NULL
           AND lifecycle NOT IN ('deleted','deleting','failed') AND project_id<>billing_project_id",
    ).bind(resource).fetch_optional(&mut **tx).await? else { return Ok(()) };
    let Some(b) = binding(tx,Some(course),Some(project)).await? else { return Ok(()) };
    if payer!=b.payer { return Err(Error::forbidden()); }
    let chain = pool_chain(tx,b.pool).await?;
    lock_pools(tx,&chain).await?;
    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM resource.course_limit_approvals WHERE course_id=$1 AND payer_id=$2)")
        .bind(course).bind(payer).fetch_one(&mut **tx).await? { return Ok(()); }
    write_reservation(tx,b,project).await?;
    remaining(tx,b).await?.ok_or_else(exhausted)?;
    Ok(())
}

/// Keep stopped machines reserved. Failed provisioning with native objects is
/// still charged until cleanup; a failed transaction never consumes capacity.
pub async fn release_execution(tx: &mut Tx<'_>, resource: Uuid) -> Result<(),Error> {
    let Some(project): Option<Uuid> = sqlx::query_scalar("SELECT r.project_id FROM resource.course_execution_reservations r
        JOIN resource.resource_locations l ON l.project_id=r.project_id AND l.course_id=r.course_id
        WHERE l.resource_id=$1 AND r.released_at IS NULL FOR UPDATE OF r")
        .bind(resource).fetch_optional(&mut **tx).await? else { return Ok(()) };
    sqlx::query("UPDATE resource.course_execution_reservations r SET released_at=now(),apply_token=gen_random_uuid() WHERE project_id=$1
        AND released_at IS NULL AND NOT EXISTS(SELECT FROM resource.resource_locations l
          WHERE l.project_id=r.project_id AND l.course_id=r.course_id AND l.lifecycle<>'deleted'
          AND (l.lifecycle<>'failed' OR l.refs<>'[]'))")
        .bind(project).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn inherited(conn: &mut sqlx::PgConnection, project: Uuid) -> Result<Option<ProjectLimits>,Error> {
    let row = sqlx::query("SELECT r.cpu,r.memory,r.storage_gib,r.vm_count
        FROM resource.course_execution_reservations r
        JOIN platform.course_quota_projects h ON h.project_id=r.project_id AND h.payer_id=r.payer_id
        JOIN experiment.course_quota_courses c ON c.course_id=r.course_id AND c.payer_id=h.payer_id AND c.organization_id=h.organization_id
        JOIN experiment.course_quota_projects e ON e.course_id=r.course_id AND e.project_id=r.project_id
        WHERE r.project_id=$1 AND r.released_at IS NULL")
        .bind(project).fetch_optional(&mut *conn).await?;
    row.map(|r| Ok(ProjectLimits {
        cpu:r.try_get("cpu")?,memory:r.try_get("memory")?,storage_gib:r.try_get::<i32,_>("storage_gib")? as u32,
        vm_count:r.try_get::<i32,_>("vm_count")? as u32,gpu:0,privileged_containers:false,
    })).transpose()
}

pub(crate) async fn read(State(s):State<Arc<ApiState>>,Extension(a):Extension<Actor>,Path(course):Path<Uuid>)
    -> Result<Json<CourseLimits>,Error> {
    if !a.admin || a.caller.is_none() || a.continuation.is_some() { return Err(Error::forbidden()); }
    Ok(Json(snapshot(&s.store.pool,&s.platform.project_defaults,course).await?))
}

pub async fn snapshot(pool:&PgPool,defaults:&ProjectLimits,course:Uuid) -> Result<CourseLimits,Error> {
    let mut tx=pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
    let b=binding(&mut tx,Some(course),None).await?.ok_or_else(Error::not_found)?;
    let approval=sqlx::query("SELECT cpu,memory,storage_gib,vm_count,approved_revision FROM resource.course_limit_approvals
        WHERE course_id=$1 AND payer_id=$2").bind(course).bind(b.payer).fetch_optional(&mut *tx).await?;
    let approved=approval.is_some();
    let mut base=defaults.clone();
    let mut revision=0;
    if let Some(row)=approval {
        base.cpu=row.try_get("cpu")?;
        base.memory=row.try_get("memory")?;
        base.storage_gib=row.try_get::<i32,_>("storage_gib")? as u32;
        base.vm_count=row.try_get::<i32,_>("vm_count")? as u32;
        base.gpu=0;
        base.privileged_containers=false;
        revision=row.try_get::<i64,_>("approved_revision")? as u64;
    }
    let rows=sqlx::query("SELECT h.project_id,l.cpu,l.memory,l.storage_gib,l.vm_count,l.gpu,l.privileged_containers,l.revision,
        r.id IS NOT NULL AS reserved FROM platform.course_quota_projects h
        JOIN experiment.course_quota_projects e ON e.project_id=h.project_id AND e.course_id=$1
        LEFT JOIN resource.project_limits l ON l.project_id=h.project_id
        LEFT JOIN resource.course_execution_reservations r ON r.project_id=h.project_id AND r.pool_id=$3 AND r.released_at IS NULL
        WHERE h.payer_id=$2 AND h.project_id<>h.payer_id
          AND EXISTS (SELECT FROM experiment.course_individual_projects i
                      WHERE i.course_id=e.course_id AND h.project_id=ANY(i.projects))
        ORDER BY h.project_id")
        .bind(course).bind(b.payer).bind(b.pool).fetch_all(&mut *tx).await?;
    let mut students=Vec::with_capacity(rows.len());
    let mut projects=Vec::with_capacity(rows.len());
    for row in rows {
        let project_id=row.try_get("project_id")?;
        projects.push(project_id);
        let (effective,rev)=if row.try_get::<Option<i64>,_>("revision")?.is_some() {
            limits::decode(&row)?
        } else { (base.clone(),0) };
        students.push(CourseStudentLimits{project_id,limits:limits::contract(project_id,effective,rev),reserved:row.try_get("reserved")?});
    }
    let missing_individual_projects=sqlx::query_scalar("SELECT count(*) FROM experiment.course_individual_projects
        WHERE course_id=$1 AND NOT (projects && $2::uuid[])")
        .bind(course).bind(&projects).fetch_one(&mut *tx).await?;
    let remaining = remaining(&mut tx,b).await?;
    tx.commit().await?;
    Ok(CourseLimits {
        course_id: course,
        course_pool_id: b.pool,
        payer_project_id: b.payer,
        approved,
        overcommitted: remaining.is_none(),
        limits: limits::contract(b.payer,base,revision),
        available: quantities_json(&remaining.unwrap_or_default()),
        concurrency_cap: b.cap,
        missing_individual_projects,
        students,
    })
}
