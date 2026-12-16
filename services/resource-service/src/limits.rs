use crate::{
    Error,
    api::{ApiState, MutationJson, if_match},
    container::ContainerClient,
    identity::Actor,
    network::{self, ProjectLimits},
    profile::valid_quantity,
    worker::Worker,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::HeaderMap,
};
use contracts::resource::PutProjectLimits;
use k8s_openapi::api::core::v1::Namespace;
use kube::Api;
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::sync::Arc;
use uuid::Uuid;
pub async fn effective(
    pool: &sqlx::PgPool,
    defaults: &ProjectLimits,
    project: Uuid,
) -> Result<(ProjectLimits, u64), Error> {
    let mut conn = pool.acquire().await?;
    effective_on(&mut conn, defaults, project).await
}
pub(crate) async fn effective_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    defaults: &ProjectLimits,
    project: Uuid,
) -> Result<(ProjectLimits, u64), Error> {
    effective_on(&mut **tx, defaults, project).await
}
async fn effective_on(
    conn: &mut PgConnection,
    defaults: &ProjectLimits,
    project: Uuid,
) -> Result<(ProjectLimits, u64), Error> {
    let Some(row) = sqlx::query("SELECT cpu,memory,storage_gib,gpu,vm_count,privileged_containers,revision FROM resource.project_limits WHERE project_id=$1")
        .bind(project)
        .fetch_optional(&mut *conn)
        .await?
    else {
        let inherited = crate::pools::course_limits::inherited(conn, project).await?;
        return Ok((inherited.unwrap_or_else(|| defaults.clone()), 0));
    };
    decode(&row)
}

pub(crate) fn decode(row: &sqlx::postgres::PgRow) -> Result<(ProjectLimits, u64), Error> {
    let count = |name: &str| -> Result<u32, Error> {
        u32::try_from(row.try_get::<i32, _>(name)?).map_err(|_| Error::invalid("Invalid limit"))
    };
    Ok((
        ProjectLimits {
            cpu: row.try_get("cpu")?,
            memory: row.try_get("memory")?,
            storage_gib: count("storage_gib")?,
            gpu: count("gpu")?,
            vm_count: count("vm_count")?,
            privileged_containers: row.try_get("privileged_containers")?,
        },
        u64::try_from(row.try_get::<i64, _>("revision")?)
            .map_err(|_| Error::invalid("Invalid limits revision"))?,
    ))
}
pub(crate) fn contract(
    project: Uuid,
    limits: ProjectLimits,
    revision: u64,
) -> contracts::resource::ProjectLimits {
    contracts::resource::ProjectLimits {
        project_id: project,
        cpu: limits.cpu,
        memory: limits.memory,
        storage_gib: limits.storage_gib,
        gpu: limits.gpu,
        vm_count: limits.vm_count,
        privileged_containers: limits.privileged_containers,
        revision,
        is_default: revision == 0,
    }
}
pub fn expected_revision(h: &HeaderMap) -> Result<i64, Error> {
    if_match(h)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .ok_or_else(|| Error::invalid("If-Match revision required (0 while on defaults)"))
}
pub fn validate(body: &PutProjectLimits) -> Result<(), Error> {
    if !valid_quantity(&body.cpu, false)
        || !valid_quantity(&body.memory, true)
        || body.storage_gib > 1_048_576
        || body.gpu > 64
        || body.vm_count > 1024
    {
        return Err(Error::invalid(
            "cpu/memory must be Kubernetes quantities; storageGiB<=1048576, gpu<=64, vmCount<=1024",
        ));
    }
    Ok(())
}
async fn read(s: &ApiState, project: Uuid) -> Result<contracts::resource::ProjectLimits, Error> {
    let (limits, revision) =
        effective(&s.store.pool, &s.platform.project_defaults, project).await?;
    Ok(contract(project, limits, revision))
}
pub async fn admin_get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Json<contracts::resource::ProjectLimits>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    Ok(Json(read(&s, project).await?))
}
pub async fn member_get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Json<contracts::resource::ProjectLimits>, Error> {
    s.identity
        .authorize(&a, project, crate::identity::Access::View)
        .await?;
    Ok(Json(read(&s, project).await?))
}
pub async fn admin_put(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<PutProjectLimits>,
) -> Result<Json<contracts::resource::ProjectLimits>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let expected = expected_revision(&h)?;
    put_limits(&s.store.pool, project, expected, &body).await?;
    Ok(Json(read(&s, project).await?))
}

/// Persist an administrator's conditional replacement and any resulting course
/// authorization together. Project creation and temporary grants do not call this.
pub async fn put_limits(
    pool: &sqlx::PgPool,
    project: Uuid,
    expected: i64,
    body: &PutProjectLimits,
) -> Result<(), Error> {
    validate(body)?;
    let mut tx = pool.begin().await?;
    let binding = crate::pools::course_limits::lock_project(&mut tx, project).await?;
    let int = |value: u32| i32::try_from(value).map_err(|_| Error::invalid("Limit too large"));
    let query = if expected == 0 {
        "INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count,privileged_containers)
         SELECT $1,$2,$3,$4,$5,$6,$7 WHERE $8::bigint=0 ON CONFLICT (project_id) DO NOTHING"
    } else {
        "UPDATE resource.project_limits SET cpu=$2,memory=$3,storage_gib=$4,gpu=$5,vm_count=$6,privileged_containers=$7,revision=revision+1,updated_at=now() WHERE project_id=$1 AND revision=$8"
    };
    let result = sqlx::query(query)
        .bind(project)
        .bind(&body.cpu)
        .bind(&body.memory)
        .bind(int(body.storage_gib)?)
        .bind(int(body.gpu)?)
        .bind(int(body.vm_count)?)
        .bind(body.privileged_containers)
        .bind(expected)
        .execute(&mut *tx)
        .await;
    let affected = match result {
        Ok(done) => done.rows_affected(),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation) =>
        {
            return Err(Error::not_found());
        }
        Err(error) => return Err(error.into()),
    };
    if affected == 0 {
        return Err(Error::conflict("If-Match revision is stale"));
    }
    if let Some(binding) = binding {
        crate::pools::course_limits::approved_put(&mut tx, binding, project).await?;
    }
    tx.commit().await?;
    Ok(())
}
pub async fn reprovision(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query(
        "SELECT project_id,revision,NULL::uuid AS apply_token,updated_at FROM resource.project_limits
         WHERE provisioned_revision<revision AND ($1::uuid IS NULL OR project_id=$1)
         UNION ALL
         SELECT project_id,0,apply_token,reserved_at FROM resource.course_execution_reservations
         WHERE apply_token IS NOT NULL AND ($1::uuid IS NULL OR project_id=$1)
         ORDER BY updated_at LIMIT 16",
    ).bind(worker.project_scope)
        .fetch_all(&worker.store.pool)
        .await?;
    let namespaces: Api<Namespace> = Api::all(worker.kube.clone());
    for row in rows {
        let project: Uuid = row.try_get("project_id")?;
        let revision: i64 = row.try_get("revision")?;
        let name = network::namespace_name(worker.stage, project);
        if namespaces
            .get_opt(&name)
            .await
            .map_err(crate::container::CoreError::from)?
            .is_some()
        {
            let (limits, _) = effective(
                &worker.store.pool,
                &worker.platform.project_defaults,
                project,
            )
            .await?;
            let objects = network::project_objects(
                worker.stage,
                project,
                &limits,
                &worker.worker_service_account,
            )?;
            ContainerClient::new(worker.kube.clone())
                .provision_project(&objects)
                .await?;
        }
        if let Some(token) = row.try_get::<Option<Uuid>,_>("apply_token")? {
            sqlx::query("UPDATE resource.course_execution_reservations SET apply_token=NULL WHERE project_id=$1 AND apply_token=$2")
                .bind(project).bind(token).execute(&worker.store.pool).await?;
        } else {
            sqlx::query("UPDATE resource.project_limits SET provisioned_revision=$2 WHERE project_id=$1 AND provisioned_revision<$2")
                .bind(project).bind(revision).execute(&worker.store.pool).await?;
        }
    }
    Ok(())
}

/// A gigabyte, the unit of `project_limits.storageGib`.
const GIB: u64 = 1 << 30;

#[must_use]
pub(crate) fn storage_fits(limit_gib: u32, used_bytes: u64, additional: u64) -> bool {
    u128::from(used_bytes).saturating_add(u128::from(additional))
        <= u128::from(limit_gib) * u128::from(GIB)
}

pub(crate) fn storage_exceeded(limit_gib: u32) -> Error {
    Error::new(
        axum::http::StatusCode::CONFLICT,
        "quota_exceeded",
        format!("Project storage limit ({limit_gib} GiB) would be exceeded by this image"),
    )
}

/// Refuse a VM disk image when the project's recorded image bytes plus the new
/// disk would pass `project_limits.storageGib`. The advisory lock serializes
/// concurrent uploads of the same project; `excluding` re-checks an image whose
/// own size is about to change. Failed images no longer occupy storage.
pub(crate) async fn ensure_image_storage(
    tx: &mut Transaction<'_, Postgres>,
    default_gib: u32,
    project: Uuid,
    additional: u64,
    excluding: Option<Uuid>,
) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,0))")
        .bind(project)
        .execute(&mut **tx)
        .await?;
    let configured: Option<i32> =
        sqlx::query_scalar("SELECT storage_gib FROM resource.project_limits WHERE project_id=$1")
            .bind(project)
            .fetch_optional(&mut **tx)
            .await?;
    let limit = configured.map_or(default_gib, |value| {
        u32::try_from(value.max(0)).unwrap_or(default_gib)
    });
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(size_bytes),0)::bigint FROM resource.images \
         WHERE project_id=$1 AND kind='vm_disk' AND status<>'failed' \
           AND ($2::uuid IS NULL OR id<>$2)",
    )
    .bind(project)
    .bind(excluding)
    .fetch_one(&mut **tx)
    .await?;
    let used = u64::try_from(used.max(0)).unwrap_or(0);
    if storage_fits(limit, used, additional) {
        Ok(())
    } else {
        Err(storage_exceeded(limit))
    }
}
#[cfg(test)]
mod storage_tests {
    use super::{GIB, storage_exceeded, storage_fits};
    #[test]
    fn image_storage_counts_against_the_project_ceiling() {
        assert!(storage_fits(50, 49 * GIB, GIB));
        assert!(!storage_fits(50, 49 * GIB, GIB + 1));
        assert!(!storage_fits(0, 0, 1));
        assert!(storage_fits(0, 0, 0));
        let error = storage_exceeded(7);
        assert_eq!(error.code, "quota_exceeded");
        assert_eq!(error.status, axum::http::StatusCode::CONFLICT);
    }
}
