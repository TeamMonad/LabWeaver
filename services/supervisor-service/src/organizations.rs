//! Organizations (colleges and their groups, at most two levels), their
//! members and administrators, and first-login department rules.
use crate::{
    Error,
    accounts::page_cursor,
    foundation::object_result,
    identity::Actor,
    mutations::ChangeResult,
    store::{self, stored_revision, timestamp},
};
use contracts::{
    OperationId,
    platform::{
        AddOrganizationSubject, AssignmentRule, CreateAssignmentRule, CreateOrganization,
        CsvBatchResult, CsvRowResult, CsvRowStatus, ListQuery, Organization, OrganizationKind,
        OrganizationSubject, Page, ProjectReference, UpdateOrganization,
    },
};
use http::StatusCode;
use persistence::mutation;
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

fn validate_name(name: &str) -> Result<(), Error> {
    if name.trim().is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        Err(Error::invalid(
            "Organization name must contain 1–120 printable characters",
        ))
    } else {
        Ok(())
    }
}
fn kind(kind: OrganizationKind) -> &'static str {
    match kind {
        OrganizationKind::College => "college",
        OrganizationKind::Group => "group",
    }
}
pub(crate) fn organization(row: &PgRow) -> Result<Organization, Error> {
    Ok(Organization {
        id: row.try_get("id")?,
        parent_id: row.try_get("parent_id")?,
        name: row.try_get("name")?,
        kind: serde_json::from_value(json!(row.try_get::<String, _>("kind")?))?,
        revision: stored_revision(row)?,
        created_at: timestamp(row.try_get("created_at")?)?,
        updated_at: timestamp(row.try_get("updated_at")?)?,
    })
}
fn subject(row: &PgRow) -> Result<OrganizationSubject, Error> {
    Ok(OrganizationSubject {
        organization_id: row.try_get("org_id")?,
        issuer: row.try_get("issuer")?,
        subject_id: row.try_get("subject")?,
        username: row.try_get("username")?,
        display_name: row.try_get("display_name")?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
fn rule(row: &PgRow) -> Result<AssignmentRule, Error> {
    Ok(AssignmentRule {
        id: row.try_get("id")?,
        organization_id: row.try_get("org_id")?,
        attribute: serde_json::from_value(json!(row.try_get::<String, _>("attribute")?))?,
        value: row.try_get("value")?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
async fn lock(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<PgRow, Error> {
    sqlx::query("SELECT * FROM platform.organizations WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)
}
fn depth_error(error: sqlx::Error) -> Error {
    if error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .as_deref()
        == Some("23514")
    {
        Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            "Organizations are at most two levels deep; the parent must be a top-level organization",
        )
    } else {
        error.into()
    }
}

pub(crate) async fn create(
    tx: &mut Transaction<'_, Postgres>,
    body: CreateOrganization,
) -> Result<ChangeResult, Error> {
    validate_name(&body.name)?;
    let id = Uuid::now_v7();
    let row = sqlx::query("INSERT INTO platform.organizations(id,parent_id,name,kind) VALUES($1,$2,$3,$4) RETURNING *")
        .bind(id).bind(body.parent_id).bind(body.name.trim()).bind(kind(body.kind))
        .fetch_one(&mut **tx).await.map_err(depth_error)?;
    Ok(object_result(id, json!(organization(&row)?), 201))
}
pub(crate) async fn update(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    revision: u64,
    body: UpdateOrganization,
) -> Result<ChangeResult, Error> {
    validate_name(&body.name)?;
    lock(tx, id).await?;
    let row = sqlx::query("UPDATE platform.organizations SET name=$2,revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$3 RETURNING *")
        .bind(id).bind(body.name.trim()).bind(store::revision_i64(revision)?)
        .fetch_optional(&mut **tx).await?
        .ok_or_else(|| Error::conflict("Organization revision changed"))?;
    Ok(object_result(id, json!(organization(&row)?), 200))
}
pub(crate) async fn delete(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    revision: u64,
) -> Result<ChangeResult, Error> {
    let row = lock(tx, id).await?;
    if row.try_get::<i64, _>("revision")? != store::revision_i64(revision)? {
        return Err(Error::conflict("Organization revision changed"));
    }
    let references = sqlx::query("SELECT id,'organization' AS kind FROM platform.organizations WHERE parent_id=$1 UNION ALL SELECT id,'project' FROM platform.projects WHERE organization_id=$1 AND deleted_at IS NULL")
        .bind(id).fetch_all(&mut **tx).await?;
    if !references.is_empty() {
        let references = references
            .iter()
            .map(|r| {
                Ok(ProjectReference {
                    service: "supervisor".into(),
                    object_id: r.try_get("id")?,
                    kind: r.try_get("kind")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        return Err(crate::still_referenced(
            "organization_not_empty",
            "Organization still has groups or projects",
            &references,
        ));
    }
    // Deleted projects keep their history but no longer point at the organization.
    sqlx::query("UPDATE platform.projects SET organization_id=NULL WHERE organization_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM platform.organizations WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(object_result(id, json!({"id":id,"deleted":true}), 200))
}
fn table(admin: bool) -> &'static str {
    if admin {
        "organization_admins"
    } else {
        "organization_members"
    }
}
pub(crate) async fn add_subject(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    admin: bool,
    body: AddOrganizationSubject,
) -> Result<ChangeResult, Error> {
    store::valid_subject(&body.issuer)?;
    store::valid_subject(&body.subject_id)?;
    lock(tx, id).await?;
    let sql = format!(
        "INSERT INTO platform.{} AS t(id,org_id,issuer,subject) VALUES($1,$2,$3,$4) ON CONFLICT (org_id,issuer,subject) DO UPDATE SET org_id=t.org_id RETURNING org_id,issuer,subject,created_at,(SELECT username FROM platform.accounts a WHERE a.issuer=$3 AND a.subject=$4) AS username,(SELECT display_name FROM platform.accounts a WHERE a.issuer=$3 AND a.subject=$4) AS display_name",
        table(admin)
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(&body.issuer)
        .bind(&body.subject_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(object_result(id, json!(subject(&row)?), 200))
}
pub(crate) async fn remove_subject(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    admin: bool,
    issuer: &str,
    subject_id: &str,
) -> Result<ChangeResult, Error> {
    lock(tx, id).await?;
    let sql = format!(
        "DELETE FROM platform.{} WHERE org_id=$1 AND issuer=$2 AND subject=$3",
        table(admin)
    );
    let deleted = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(issuer)
        .bind(subject_id)
        .execute(&mut **tx)
        .await?;
    if deleted.rows_affected() != 1 {
        return Err(Error::not_found());
    }
    Ok(object_result(id, json!({"deleted":true}), 200))
}
pub(crate) async fn create_rule(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    body: CreateAssignmentRule,
) -> Result<ChangeResult, Error> {
    let value = body.value.trim();
    if value.is_empty() || value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(Error::invalid(
            "Rule value must contain 1–255 printable characters",
        ));
    }
    lock(tx, id).await?;
    let rule_id = Uuid::now_v7();
    let row = sqlx::query("INSERT INTO platform.org_assignment_rules(id,attribute,value,org_id) VALUES($1,'department',$2,$3) ON CONFLICT (attribute,value) DO NOTHING RETURNING *")
        .bind(rule_id).bind(value).bind(id).fetch_optional(&mut **tx).await?;
    let Some(row) = row else {
        // A department value maps to exactly one organization platform-wide.
        let owner: Uuid = sqlx::query_scalar("SELECT org_id FROM platform.org_assignment_rules WHERE attribute='department' AND value=$1")
            .bind(value).fetch_one(&mut **tx).await?;
        return Err(Error::new(
            StatusCode::CONFLICT,
            "org_rule_duplicate",
            "This department value is already assigned to an organization",
        )
        .with_field("value", owner.to_string()));
    };
    Ok(object_result(rule_id, json!(rule(&row)?), 201))
}
pub(crate) async fn delete_rule(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    rule_id: Uuid,
) -> Result<ChangeResult, Error> {
    let deleted =
        sqlx::query("DELETE FROM platform.org_assignment_rules WHERE id=$1 AND org_id=$2")
            .bind(rule_id)
            .bind(id)
            .execute(&mut **tx)
            .await?;
    if deleted.rows_affected() != 1 {
        return Err(Error::not_found());
    }
    Ok(object_result(
        rule_id,
        json!({"id":rule_id,"deleted":true}),
        200,
    ))
}
/// CSV `username[,organization]`: the optional second column names this
/// organization or one of its groups.
#[allow(
    clippy::too_many_lines,
    reason = "per-row validation reads top to bottom"
)]
pub(crate) async fn import(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    csv: &str,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let rows = crate::csv::parse(csv)?;
    let root = lock(tx, id).await?;
    let mut targets: Vec<(String, Uuid)> =
        vec![(root.try_get::<String, _>("name")?.to_lowercase(), id)];
    for child in sqlx::query("SELECT id,name FROM platform.organizations WHERE parent_id=$1")
        .bind(id)
        .fetch_all(&mut **tx)
        .await?
    {
        targets.push((
            child.try_get::<String, _>("name")?.to_lowercase(),
            child.try_get("id")?,
        ));
    }
    let names: Vec<String> = rows
        .iter()
        .map(|r| r.cells.first().map_or(String::new(), |c| c.to_lowercase()))
        .collect();
    let accounts: Vec<(String, String, Option<String>, String)> = sqlx::query_as("SELECT lower(username),issuer,subject,status FROM platform.accounts WHERE issuer=$1 AND lower(username)=ANY($2)")
        .bind(&actor.issuer).bind(&names).fetch_all(&mut **tx).await?;
    let mut results = Vec::with_capacity(rows.len());
    let reject = |row: u32, username: &str, code: &str, detail: &str| CsvRowResult {
        row,
        username: username.to_owned(),
        status: CsvRowStatus::Rejected,
        account_id: None,
        diagnostic_code: Some(code.to_owned()),
        detail: Some(detail.to_owned()),
    };
    for (row, username) in rows.iter().zip(&names) {
        if row.cells.len() > 2 || username.is_empty() {
            results.push(reject(
                row.number,
                username,
                "invalid_argument",
                "Expected columns: username, organization",
            ));
            continue;
        }
        let target = match row
            .cells
            .get(1)
            .map(|c| c.to_lowercase())
            .filter(|c| !c.is_empty())
        {
            None => id,
            Some(name) => {
                let Some((_, target)) = targets.iter().find(|(n, _)| *n == name) else {
                    results.push(reject(
                        row.number,
                        username,
                        "not_found",
                        "Organization is neither this organization nor one of its groups",
                    ));
                    continue;
                };
                *target
            }
        };
        let Some((_, issuer, Some(subject_id), status)) =
            accounts.iter().find(|(name, ..)| name == username)
        else {
            results.push(reject(
                row.number,
                username,
                "not_found",
                "No provisioned account has this username",
            ));
            continue;
        };
        if status == "disabled" {
            results.push(reject(
                row.number,
                username,
                "account_disabled",
                "The account is disabled",
            ));
            continue;
        }
        sqlx::query("INSERT INTO platform.organization_members(id,org_id,issuer,subject) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(Uuid::now_v7()).bind(target).bind(issuer).bind(subject_id).execute(&mut **tx).await?;
        results.push(CsvRowResult {
            row: row.number,
            username: username.clone(),
            status: CsvRowStatus::Accepted,
            account_id: None,
            diagnostic_code: None,
            detail: None,
        });
    }
    Ok(object_result(
        operation.as_uuid(),
        json!(CsvBatchResult {
            operation_id: Some(operation),
            status_url: Some(format!("/api/v1/projects/operations/{operation}")),
            rows: results,
        }),
        200,
    ))
}

/// A project may be placed in an organization the caller belongs to or
/// administers (directly or via its parent college); platform administrators may use any.
pub(crate) async fn require_project_organization(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    organization: Uuid,
) -> Result<(), Error> {
    let allowed: Option<bool> = sqlx::query_scalar("SELECT $2 OR EXISTS(SELECT 1 FROM platform.organization_members m WHERE m.org_id=o.id AND m.issuer=$3 AND m.subject=$4) OR EXISTS(SELECT 1 FROM platform.organization_admins a WHERE a.org_id IN (o.id,o.parent_id) AND a.issuer=$3 AND a.subject=$4) FROM platform.organizations o WHERE o.id=$1 FOR SHARE")
        .bind(organization).bind(actor.admin).bind(&actor.issuer).bind(&actor.subject)
        .fetch_optional(&mut **tx).await?;
    if allowed == Some(true) {
        Ok(())
    } else {
        Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            "organizationId must be one of your organizations",
        ))
    }
}

pub async fn list(
    pool: &PgPool,
    actor: &Actor,
    query: &ListQuery,
) -> Result<Page<Organization>, Error> {
    store::require_admin(actor)?;
    let limit = query.limit().map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let rows = sqlx::query("SELECT * FROM platform.organizations WHERE ($1::timestamptz IS NULL OR (created_at,id)<($1,$2)) ORDER BY created_at DESC,id DESC LIMIT $3")
        .bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id)).bind(i64::from(limit) + 1)
        .fetch_all(pool).await?;
    let mut items = rows
        .iter()
        .map(organization)
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |o| (o.created_at, o.id))?;
    Ok(Page { items, next_cursor })
}
pub async fn get(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<Organization, Error> {
    store::require_admin(actor)?;
    organization(
        &sqlx::query("SELECT * FROM platform.organizations WHERE id=$1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(Error::not_found)?,
    )
}
pub async fn list_subjects(
    pool: &PgPool,
    actor: &Actor,
    id: Uuid,
    admin: bool,
    query: &ListQuery,
) -> Result<Page<OrganizationSubject>, Error> {
    get(pool, actor, id).await?;
    let limit = query.limit().map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let sql = format!(
        "SELECT t.id,t.org_id,t.issuer,t.subject,t.created_at,a.username,a.display_name FROM platform.{} t LEFT JOIN platform.accounts a ON a.issuer=t.issuer AND a.subject=t.subject WHERE t.org_id=$1 AND ($2::timestamptz IS NULL OR (t.created_at,t.id)<($2,$3)) ORDER BY t.created_at DESC,t.id DESC LIMIT $4",
        table(admin)
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(position.as_ref().map(|p| p.created_at.get()))
        .bind(position.as_ref().map(|p| p.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(pool)
        .await?;
    let mut keyed = rows
        .iter()
        .map(|row| Ok((row.try_get::<Uuid, _>("id")?, subject(row)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    let next_cursor = page_cursor(&mut keyed, limit, |(id, s)| (s.created_at, *id))?;
    Ok(Page {
        items: keyed.into_iter().map(|(_, s)| s).collect(),
        next_cursor,
    })
}
pub async fn list_rules(
    pool: &PgPool,
    actor: &Actor,
    id: Uuid,
) -> Result<Vec<AssignmentRule>, Error> {
    get(pool, actor, id).await?;
    sqlx::query("SELECT * FROM platform.org_assignment_rules WHERE org_id=$1 ORDER BY value")
        .bind(id)
        .fetch_all(pool)
        .await?
        .iter()
        .map(rule)
        .collect()
}
