use crate::{Error, store::project_id_from_uuid};
use contracts::platform::{
    AccessMember, AccessSnapshot, AccessSshKey, AccessSubjectRef, OrganizationAccessState,
    ProjectAccessState, SubjectAccessState,
};
use serde_json::json;
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use uuid::Uuid;
pub async fn snapshot(pool: &PgPool, since: u64) -> Result<AccessSnapshot, Error> {
    let since = i64::try_from(since).map_err(|_| Error::invalid("since exceeds range"))?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM platform.access_state")
        .fetch_one(&mut *tx)
        .await?;
    let full = since == 0 || since > revision;
    let (projects, organizations, subjects): (Vec<Uuid>, Vec<Uuid>, Vec<(String, String)>) = if full
    {
        (
                sqlx::query_scalar("SELECT id FROM platform.projects WHERE deleted_at IS NULL ORDER BY id")
                    .fetch_all(&mut *tx).await?,
                sqlx::query_scalar("SELECT id FROM platform.organizations ORDER BY id")
                    .fetch_all(&mut *tx).await?,
                sqlx::query_as("SELECT issuer,subject FROM platform.accounts WHERE subject IS NOT NULL UNION SELECT issuer,subject FROM platform.ssh_keys ORDER BY 1,2")
                    .fetch_all(&mut *tx).await?,
            )
    } else {
        (
                sqlx::query_scalar("SELECT DISTINCT project_id FROM platform.access_changes WHERE revision>$1 AND revision<=$2 AND scope='project' ORDER BY 1")
                    .bind(since).bind(revision).fetch_all(&mut *tx).await?,
                sqlx::query_scalar("SELECT DISTINCT org_id FROM platform.access_changes WHERE revision>$1 AND revision<=$2 AND scope='organization' ORDER BY 1")
                    .bind(since).bind(revision).fetch_all(&mut *tx).await?,
                sqlx::query_as("SELECT DISTINCT issuer,subject FROM platform.access_changes WHERE revision>$1 AND revision<=$2 AND scope='subject' ORDER BY 1,2")
                    .bind(since).bind(revision).fetch_all(&mut *tx).await?,
            )
    };
    let mut project_states: BTreeMap<Uuid, ProjectAccessState> = BTreeMap::new();
    for id in &projects {
        project_states.insert(
            *id,
            ProjectAccessState {
                project_id: project_id_from_uuid(*id)?,
                organization_id: None,
                deleted: true,
                members: Vec::new(),
                dns_label: None,
            },
        );
    }
    for row in sqlx::query("SELECT id,CASE WHEN NOT hidden THEN organization_id END AS organization_id,dns_label,deleted_at IS NOT NULL AS deleted FROM platform.projects WHERE id=ANY($1)")
        .bind(&projects).fetch_all(&mut *tx).await?
    {
        if let Some(state) = project_states.get_mut(&row.try_get::<Uuid, _>("id")?) {
            state.organization_id = row.try_get("organization_id")?;
            state.deleted = row.try_get("deleted")?;
            state.dns_label = row.try_get("dns_label")?;
        }
    }
    for row in sqlx::query(concat!("SELECT project_id,issuer,subject_id,role FROM ", crate::store::effective_memberships!(), " m WHERE project_id=ANY($1) ORDER BY project_id,issuer,subject_id"))
        .bind(&projects).fetch_all(&mut *tx).await?
    {
        if let Some(state) = project_states.get_mut(&row.try_get::<Uuid, _>("project_id")?)
            && !state.deleted
        {
            state.members.push(AccessMember {
                issuer: row.try_get("issuer")?,
                subject_id: row.try_get("subject_id")?,
                role: serde_json::from_value(json!(row.try_get::<String, _>("role")?))?,
            });
        }
    }
    let mut org_states: BTreeMap<Uuid, OrganizationAccessState> = organizations
        .iter()
        .map(|id| {
            (
                *id,
                OrganizationAccessState {
                    organization_id: *id,
                    parent_id: None,
                    deleted: true,
                    admins: Vec::new(),
                },
            )
        })
        .collect();
    for row in sqlx::query("SELECT id,parent_id FROM platform.organizations WHERE id=ANY($1)")
        .bind(&organizations)
        .fetch_all(&mut *tx)
        .await?
    {
        if let Some(state) = org_states.get_mut(&row.try_get::<Uuid, _>("id")?) {
            state.parent_id = row.try_get("parent_id")?;
            state.deleted = false;
        }
    }
    for row in sqlx::query("SELECT org_id,issuer,subject FROM platform.organization_admins WHERE org_id=ANY($1) ORDER BY org_id,issuer,subject")
        .bind(&organizations).fetch_all(&mut *tx).await?
    {
        if let Some(state) = org_states.get_mut(&row.try_get::<Uuid, _>("org_id")?) {
            state.admins.push(AccessSubjectRef {
                issuer: row.try_get("issuer")?,
                subject_id: row.try_get("subject")?,
            });
        }
    }
    let issuers: Vec<String> = subjects.iter().map(|(i, _)| i.clone()).collect();
    let subject_ids: Vec<String> = subjects.iter().map(|(_, s)| s.clone()).collect();
    let mut subject_states: BTreeMap<(String, String), SubjectAccessState> = subjects
        .iter()
        .map(|(issuer, subject)| {
            (
                (issuer.clone(), subject.clone()),
                SubjectAccessState {
                    issuer: issuer.clone(),
                    subject_id: subject.clone(),
                    account_status: None,
                    ssh_keys: Vec::new(),
                    username: None,
                    email: None,
                },
            )
        })
        .collect();
    for row in sqlx::query("SELECT a.issuer,a.subject,a.status,a.username,a.email FROM platform.accounts a JOIN unnest($1::text[],$2::text[]) AS s(issuer,subject) ON a.issuer=s.issuer AND a.subject=s.subject")
        .bind(&issuers).bind(&subject_ids).fetch_all(&mut *tx).await?
    {
        if let Some(state) = subject_states.get_mut(&(row.try_get("issuer")?, row.try_get("subject")?)) {
            state.account_status = Some(serde_json::from_value(json!(row.try_get::<String, _>("status")?))?);
            state.username = row.try_get("username")?;
            state.email = row.try_get("email")?;
        }
    }
    for row in sqlx::query("SELECT k.id,k.issuer,k.subject,k.public_key,k.fingerprint FROM platform.ssh_keys k JOIN unnest($1::text[],$2::text[]) AS s(issuer,subject) ON k.issuer=s.issuer AND k.subject=s.subject ORDER BY k.created_at,k.id")
        .bind(&issuers).bind(&subject_ids).fetch_all(&mut *tx).await?
    {
        if let Some(state) = subject_states.get_mut(&(row.try_get("issuer")?, row.try_get("subject")?)) {
            state.ssh_keys.push(AccessSshKey {
                id: row.try_get("id")?,
                public_key: row.try_get("public_key")?,
                fingerprint: row.try_get("fingerprint")?,
            });
        }
    }
    let platform_admins: Vec<AccessSubjectRef> = sqlx::query("SELECT issuer,subject FROM platform.accounts WHERE platform_admin AND status='active' AND subject IS NOT NULL ORDER BY issuer,subject")
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|row| {
            Ok(AccessSubjectRef {
                issuer: row.try_get("issuer")?,
                subject_id: row.try_get("subject")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    tx.commit().await?;
    Ok(AccessSnapshot {
        revision: u64::try_from(revision).map_err(|_| Error::invalid("Invalid access revision"))?,
        full,
        projects: project_states.into_values().collect(),
        organizations: org_states.into_values().collect(),
        subjects: subject_states.into_values().collect(),
        platform_admins,
    })
}
