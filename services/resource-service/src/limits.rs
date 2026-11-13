//! Per-project limits: deployment defaults unless an administrator override exists.
use crate::{Error, network::ProjectLimits};
use sqlx::Row;
use uuid::Uuid;

/// Effective limits and their revision (`0` while the deployment default applies).
pub async fn effective(
    pool: &sqlx::PgPool,
    defaults: &ProjectLimits,
    project: Uuid,
) -> Result<(ProjectLimits, u64), Error> {
    let Some(row) = sqlx::query("SELECT cpu,memory,storage_gib,gpu,vm_count,privileged_containers,revision FROM resource.project_limits WHERE project_id=$1")
        .bind(project)
        .fetch_optional(pool)
        .await?
    else {
        return Ok((defaults.clone(), 0));
    };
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
