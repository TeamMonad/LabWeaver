use crate::Error;
use contracts::platform::{AccessSnapshot, ProjectRole, SubjectAccessState};
use http::HeaderMap;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeSet;
use uuid::Uuid;
pub const INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
pub struct Feed<'a> {
    pub http: &'a reqwest::Client,
    pub tokens: &'a auth::ServiceTokenClient,
    pub supervisor: &'a url::Url,
}
/// Fetches and applies the supervisor access snapshot (project memberships and
/// subject SSH keys) without republishing every project's Kubernetes Secret.
/// Callers that are about to freeze or validate credentials use this to avoid
/// waiting for the periodic [`INTERVAL`] tick.
pub async fn refresh(pool: &PgPool, feed: &Feed<'_>) -> Result<u64, Error> {
    let since: i64 = sqlx::query_scalar("SELECT revision FROM resource.access_cursor")
        .fetch_one(pool)
        .await?;
    let snapshot = fetch(
        feed,
        u64::try_from(since).map_err(|_| Error::invalid("Invalid stored access revision"))?,
    )
    .await?;
    let mut tx = pool.begin().await?;
    apply(&mut tx, &snapshot).await?;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM resource.access_cursor")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    u64::try_from(revision).map_err(|_| Error::invalid("Invalid stored access revision"))
}

pub async fn sync(pool: &PgPool, feed: &Feed<'_>) -> Result<u64, Error> {
    let revision = refresh(pool, feed).await?;
    // The Secret is idempotent and cheap to reconcile; a failure here must not
    // undo or block the membership sync above.
    if let Err(error) = crate::keys::sync_bound_project_secrets(pool).await {
        tracing::warn!(
            event = "resource.ssh_keys.failed",
            diagnostic_code = %error.code
        );
    }
    Ok(revision)
}
async fn fetch(feed: &Feed<'_>, since: u64) -> Result<AccessSnapshot, Error> {
    let mut target = feed
        .supervisor
        .join("/internal/v1/access-snapshot")
        .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
    target
        .query_pairs_mut()
        .append_pair("since", &since.to_string());
    let mut headers = HeaderMap::new();
    feed.tokens
        .bearer_auth_for(
            &mut headers,
            "labweaver-supervisor",
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
    let response = feed
        .http
        .get(target)
        .headers(headers)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Error::unavailable(format!(
            "Supervisor access snapshot returned HTTP {}",
            response.status().as_u16()
        )));
    }
    Ok(response.json().await?)
}
pub async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    snapshot: &AccessSnapshot,
) -> Result<(), Error> {
    let revision = i64::try_from(snapshot.revision)
        .map_err(|_| Error::invalid("Access revision exceeds range"))?;
    let stored: i64 = sqlx::query_scalar("SELECT revision FROM resource.access_cursor FOR UPDATE")
        .fetch_one(&mut **tx)
        .await?;
    if !snapshot.full && stored >= revision {
        sqlx::query("UPDATE resource.access_cursor SET synced_at=now()")
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    if snapshot.full {
        sqlx::query("DELETE FROM resource.access_projects")
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM resource.access_organizations")
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM resource.access_subjects")
            .execute(&mut **tx)
            .await?;
    }
    for project in &snapshot.projects {
        let id = project.project_id.as_uuid();
        sqlx::query("DELETE FROM resource.access_projects WHERE project_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        if project.deleted {
            continue;
        }
        sqlx::query(
            "INSERT INTO resource.access_projects(project_id,organization_id) VALUES($1,$2)",
        )
        .bind(id)
        .bind(project.organization_id)
        .execute(&mut **tx)
        .await?;
        let (issuers, subjects, roles): (Vec<&str>, Vec<&str>, Vec<&str>) = project
            .members
            .iter()
            .map(|m| (m.issuer.as_str(), m.subject_id.as_str(), role_text(m.role)))
            .collect();
        sqlx::query("INSERT INTO resource.access_members(project_id,issuer,subject_id,role) SELECT $1,m.issuer,m.subject_id,m.role FROM unnest($2::text[],$3::text[],$4::text[]) AS m(issuer,subject_id,role)")
            .bind(id).bind(&issuers).bind(&subjects).bind(&roles)
            .execute(&mut **tx).await?;
    }
    for organization in &snapshot.organizations {
        sqlx::query("DELETE FROM resource.access_organizations WHERE organization_id=$1")
            .bind(organization.organization_id)
            .execute(&mut **tx)
            .await?;
        if organization.deleted {
            continue;
        }
        sqlx::query(
            "INSERT INTO resource.access_organizations(organization_id,parent_id) VALUES($1,$2)",
        )
        .bind(organization.organization_id)
        .bind(organization.parent_id)
        .execute(&mut **tx)
        .await?;
        let (issuers, subjects): (Vec<&str>, Vec<&str>) = organization
            .admins
            .iter()
            .map(|a| (a.issuer.as_str(), a.subject_id.as_str()))
            .collect();
        sqlx::query("INSERT INTO resource.access_organization_admins(organization_id,issuer,subject_id) SELECT $1,a.issuer,a.subject_id FROM unnest($2::text[],$3::text[]) AS a(issuer,subject_id)")
            .bind(organization.organization_id).bind(&issuers).bind(&subjects)
            .execute(&mut **tx).await?;
    }
    apply_subjects(tx, &snapshot.subjects).await?;
    sqlx::query("UPDATE resource.access_cursor SET revision=$1,synced_at=now()")
        .bind(revision)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
async fn apply_subjects(
    tx: &mut Transaction<'_, Postgres>,
    subjects: &[SubjectAccessState],
) -> Result<(), Error> {
    for subject in subjects {
        sqlx::query("DELETE FROM resource.access_subjects WHERE issuer=$1 AND subject_id=$2")
            .bind(&subject.issuer)
            .bind(&subject.subject_id)
            .execute(&mut **tx)
            .await?;
        if subject.account_status.is_none() && subject.ssh_keys.is_empty() {
            continue;
        }
        let status = subject
            .account_status
            .and_then(|s| json!(s).as_str().map(str::to_owned));
        sqlx::query(
            "INSERT INTO resource.access_subjects(issuer,subject_id,account_status,email) VALUES($1,$2,$3,$4)",
        )
        .bind(&subject.issuer)
        .bind(&subject.subject_id)
        .bind(status)
        .bind(&subject.email)
        .execute(&mut **tx)
        .await?;
        let (ids, keys, fingerprints): (Vec<Uuid>, Vec<&str>, Vec<&str>) = subject
            .ssh_keys
            .iter()
            .map(|k| (k.id, k.public_key.as_str(), k.fingerprint.as_str()))
            .collect();
        sqlx::query("INSERT INTO resource.access_ssh_keys(id,issuer,subject_id,public_key,fingerprint) SELECT k.id,$1,$2,k.public_key,k.fingerprint FROM unnest($3::uuid[],$4::text[],$5::text[]) AS k(id,public_key,fingerprint)")
            .bind(&subject.issuer).bind(&subject.subject_id).bind(&ids).bind(&keys).bind(&fingerprints)
            .execute(&mut **tx).await?;
    }
    Ok(())
}
const fn role_text(role: ProjectRole) -> &'static str {
    match role {
        ProjectRole::Owner => "owner",
        ProjectRole::Editor => "editor",
        ProjectRole::Viewer => "viewer",
    }
}
pub async fn sole_owned(pool: &PgPool, issuer: &str, subject: &str) -> Result<Vec<Uuid>, Error> {
    Ok(sqlx::query_scalar("SELECT project_id FROM resource.access_members WHERE role='owner' GROUP BY project_id HAVING count(*)=1 AND bool_or(issuer=$1 AND subject_id=$2) ORDER BY project_id")
        .bind(issuer)
        .bind(subject)
        .fetch_all(pool)
        .await?)
}
