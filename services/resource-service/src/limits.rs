//! Per-project limits (M3.9): deployment defaults unless an administrator
//! override exists. The worker re-applies an existing project Namespace's
//! `ResourceQuota` and PSA level after every override change.
use crate::{
    Error,
    api::{ApiState, MutationJson},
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
use sqlx::Row;
use std::sync::Arc;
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
fn contract(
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
/// `If-Match` revision where `0` means "still on deployment defaults".
pub fn expected_revision(h: &HeaderMap) -> Result<i64, Error> {
    h.get("If-Match")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim_matches('"').parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .ok_or_else(|| Error::invalid("If-Match revision required (0 while on defaults)"))
}
/// Quantities follow the profile subset; counts are bounded to sane values.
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
    validate(&body)?;
    let int = |value: u32| i32::try_from(value).map_err(|_| Error::invalid("Limit too large"));
    let query = if expected == 0 {
        "INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count,privileged_containers) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (project_id) DO NOTHING"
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
        .execute(&s.store.pool)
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
    Ok(Json(read(&s, project).await?))
}

/// Re-applies Namespace labels, `ResourceQuota` and PSA level for changed overrides.
/// Projects without a Namespace are marked applied; their first create uses the
/// current limits.
pub async fn reprovision(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query("SELECT project_id,revision FROM resource.project_limits WHERE provisioned_revision<revision ORDER BY updated_at LIMIT 16")
        .fetch_all(&worker.store.pool)
        .await?;
    let namespaces: Api<Namespace> = Api::all(worker.kube.clone());
    for row in rows {
        let project: Uuid = row.try_get("project_id")?;
        if worker.project_scope.is_some_and(|scope| scope != project) {
            continue;
        }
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
        sqlx::query("UPDATE resource.project_limits SET provisioned_revision=$2 WHERE project_id=$1 AND provisioned_revision<$2")
            .bind(project)
            .bind(revision)
            .execute(&worker.store.pool)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body() -> PutProjectLimits {
        PutProjectLimits {
            cpu: "8".into(),
            memory: "16Gi".into(),
            storage_gib: 100,
            gpu: 1,
            vm_count: 2,
            privileged_containers: false,
        }
    }
    #[test]
    fn limits_validation_and_revision_header() {
        assert!(validate(&body()).is_ok());
        let mut bad = body();
        bad.cpu = "eight".into();
        assert!(validate(&bad).is_err());
        let mut bad = body();
        bad.memory = "16GB".into();
        assert!(validate(&bad).is_err());
        let mut headers = HeaderMap::new();
        assert!(expected_revision(&headers).is_err());
        headers.insert(
            "If-Match",
            "\"0\"".parse().unwrap_or_else(|_| unreachable!()),
        );
        assert_eq!(expected_revision(&headers).ok(), Some(0));
        headers.insert("If-Match", "-1".parse().unwrap_or_else(|_| unreachable!()));
        assert!(expected_revision(&headers).is_err());
    }
    #[test]
    fn defaults_report_revision_zero() {
        let limits = ProjectLimits {
            cpu: "4".into(),
            memory: "8Gi".into(),
            storage_gib: 50,
            gpu: 0,
            vm_count: 1,
            privileged_containers: false,
        };
        let view = contract(Uuid::nil(), limits.clone(), 0);
        assert!(view.is_default);
        assert!(!contract(Uuid::nil(), limits, 3).is_default);
    }
}
