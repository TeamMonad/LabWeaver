//! Accounts mirror realm users by (issuer, subject). Administrators create,
//! import, disable and enable them; a durable command per account advances the
//! Keycloak and offboarding side effects outside the request transaction.
use crate::{
    Error,
    foundation::AccountAction,
    identity::Actor,
    keycloak::KeycloakAdmin,
    mutations::ChangeResult,
    store::{self, optional_timestamp, stored_revision, timestamp},
};
use auth::ServiceTokenClient;
use contracts::{
    OperationId,
    platform::{
        Account, AccountQuery, AccountRole, CreateAccount, CsvBatchResult, CsvRowResult,
        CsvRowStatus, Page, PagePosition, UpdateAccount,
    },
    resource::{ProjectPurge, ProjectPurgeStatus},
};
use http::StatusCode;
use persistence::mutation;
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const RETENTION_DAYS: i32 = 90;
const MAX_ATTEMPTS: i32 = 10;
/// Disable command step reached once the realm user is disabled and logged out
/// everywhere (offline sessions included).
const DISABLE_LOGGED_OUT: i16 = 2;

/// 401 like the gateway: the caller's credential belongs to a disabled account.
fn disabled() -> Error {
    Error::new(
        StatusCode::UNAUTHORIZED,
        "account_disabled",
        "This account is disabled; contact a platform administrator",
    )
}

/// Records the caller's account on first sight and refuses disabled accounts.
/// First provisioning applies department rules and, through the account worker,
/// the `teacher_claim_values` site setting; later changes are administrator-owned,
/// except the email the user maintains in the realm, which follows the token's
/// `email` claim when one is present.
pub async fn ensure_account(
    pool: &PgPool,
    actor: &Actor,
    claims: &Map<String, Value>,
) -> Result<(), Error> {
    let claim = |name: &str| claims.get(name).and_then(Value::as_str).map(str::trim);
    let email = claim("email").filter(|e| valid_email(e));
    let existing: Option<(String, bool, Option<String>)> = sqlx::query_as(
        "SELECT status,platform_admin,email FROM platform.accounts WHERE issuer=$1 AND subject=$2",
    )
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .fetch_optional(pool)
    .await?;
    if let Some((status, admin, stored_email)) = existing {
        if status == "disabled" {
            return Err(disabled());
        }
        let email_changed = email.is_some_and(|e| stored_email.as_deref() != Some(e));
        if admin != actor.admin || email_changed {
            sqlx::query(
                "UPDATE platform.accounts SET platform_admin=$3,email=COALESCE($4,email),updated_at=now() WHERE issuer=$1 AND subject=$2",
            )
            .bind(&actor.issuer)
            .bind(&actor.subject)
            .bind(actor.admin)
            .bind(email)
            .execute(pool)
            .await?;
        }
        return Ok(());
    }
    let username = claim("preferred_username")
        .filter(|v| !v.is_empty())
        .unwrap_or(&actor.subject);
    // Client-credentials service accounts are not people.
    if username.starts_with("service-account-") || username.chars().count() > 255 {
        return Ok(());
    }
    let display: String = claim("name")
        .filter(|v| !v.is_empty())
        .unwrap_or(username)
        .chars()
        .filter(|c| !c.is_control())
        .take(255)
        .collect();
    let mut tx = pool.begin().await?;
    let id = Uuid::now_v7();
    let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO platform.accounts(id,issuer,subject,username,display_name,email,status,teacher,platform_admin,created_by) VALUES($1,$2,$3,$4,$5,$6,'active',$7,$8,'self') ON CONFLICT DO NOTHING RETURNING id")
        .bind(id).bind(&actor.issuer).bind(&actor.subject).bind(username.to_lowercase()).bind(&display).bind(email).bind(actor.teacher).bind(actor.admin)
        .fetch_optional(&mut *tx).await?;
    if inserted.is_none() {
        // Username held by an administrator-created row still provisioning, or a race.
        return Ok(());
    }
    let departments = claim_values(claims.get("department"));
    if !departments.is_empty() {
        sqlx::query("INSERT INTO platform.organization_members(id,org_id,issuer,subject) SELECT gen_random_uuid(),r.org_id,$1,$2 FROM platform.org_assignment_rules r WHERE r.attribute='department' AND r.value=ANY($3) ON CONFLICT DO NOTHING")
            .bind(&actor.issuer).bind(&actor.subject).bind(&departments).execute(&mut *tx).await?;
    }
    if !actor.teacher {
        let staff_types = claim_values(claims.get("staffType"));
        let teacher_values: Value = sqlx::query_scalar(
            "SELECT value FROM platform.site_settings WHERE key='teacher_claim_values'",
        )
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or_else(|| json!([]));
        let grants = teacher_values.as_array().is_some_and(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .any(|v| staff_types.iter().any(|s| s == v))
        });
        if grants {
            sqlx::query("UPDATE platform.accounts SET teacher=true WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO platform.account_commands(id,account_id,username,kind,payload) VALUES($1,$2,$3,'provision','{\"teacher\":true}')")
                .bind(Uuid::now_v7()).bind(id).bind(username.to_lowercase()).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
fn claim_values(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn valid_email(email: &str) -> bool {
    let mut parts = email.split('@');
    matches!((parts.next(), parts.next(), parts.next()), (Some(local), Some(domain), None)
        if !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.'))
        && email.len() <= 254
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}
/// Realm usernames: student or staff numbers, lowercase.
fn normalize_username(value: &str) -> Result<String, String> {
    let value = value.trim().to_lowercase();
    if value.is_empty()
        || value.len() > 64
        || value.starts_with("service-account-")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
    {
        return Err("Username must be 1–64 characters of letters, digits, . _ - or @".into());
    }
    Ok(value)
}
fn validate_display(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 120 || value.chars().any(char::is_control) {
        return Err("Display name must contain 1–120 printable characters".into());
    }
    Ok(value.to_owned())
}

struct NewAccount {
    row: u32,
    username: String,
    display: String,
    email: Option<String>,
    teacher: bool,
}
fn validate_new(row: u32, cells: &[String]) -> Result<NewAccount, String> {
    // Every row names all four columns (cells may be empty), so a shifted or
    // truncated row is rejected instead of silently becoming a student account.
    if cells.len() != 4 {
        return Err("Expected columns: username, display name, email, role".into());
    }
    let cell = |i: usize| cells.get(i).map_or("", String::as_str);
    let username = normalize_username(cell(0))?;
    let display = validate_display(if cell(1).is_empty() { cell(0) } else { cell(1) })?;
    let email = match cell(2) {
        "" => None,
        e if valid_email(e) => Some(e.to_owned()),
        _ => return Err("Email address is invalid".into()),
    };
    let teacher = match cell(3).to_lowercase().as_str() {
        "" | "student" | "学生" => false,
        "teacher" | "教师" => true,
        _ => return Err("Role must be student or teacher".into()),
    };
    Ok(NewAccount {
        row,
        username,
        display,
        email,
        teacher,
    })
}
fn rejected(row: u32, username: &str, code: &str, detail: impl Into<String>) -> CsvRowResult {
    CsvRowResult {
        row,
        username: username.to_owned(),
        status: CsvRowStatus::Rejected,
        account_id: None,
        diagnostic_code: Some(code.to_owned()),
        detail: Some(detail.into()),
    }
}
fn accepted_row(row: u32, username: &str, account: Uuid) -> CsvRowResult {
    CsvRowResult {
        row,
        username: username.to_owned(),
        status: CsvRowStatus::Accepted,
        account_id: Some(account),
        diagnostic_code: None,
        detail: None,
    }
}
fn batch_result(rows: Vec<CsvRowResult>, operation: OperationId, background: bool) -> ChangeResult {
    let body = json!(CsvBatchResult {
        operation_id: Some(operation),
        status_url: Some(format!("/api/v1/projects/operations/{operation}")),
        rows,
    });
    ChangeResult {
        status: 200,
        project_id: None,
        object_id: operation.as_uuid(),
        body,
        background,
    }
}

/// Inserts accounts and their create commands; returns per-row results.
async fn insert_new(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    rows: Vec<NewAccount>,
    operation: OperationId,
    mut results: Vec<CsvRowResult>,
) -> Result<(Vec<CsvRowResult>, usize), Error> {
    let usernames: Vec<String> = rows.iter().map(|r| r.username.clone()).collect();
    let taken: BTreeSet<String> = sqlx::query_scalar(
        "SELECT lower(username) FROM platform.accounts WHERE issuer=$1 AND lower(username)=ANY($2)",
    )
    .bind(&actor.issuer)
    .bind(&usernames)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    let (mut ids, mut names, mut displays, mut emails, mut teachers, mut numbers, mut commands) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    for row in rows {
        if let Some(first) = seen.get(&row.username) {
            results.push(rejected(
                row.row,
                &row.username,
                "username_taken",
                format!("Duplicate username; row {first} already uses it"),
            ));
            continue;
        }
        seen.insert(row.username.clone(), row.row);
        if taken.contains(&row.username) {
            results.push(rejected(
                row.row,
                &row.username,
                "username_taken",
                "The username already has an account",
            ));
            continue;
        }
        let id = Uuid::now_v7();
        results.push(accepted_row(row.row, &row.username, id));
        ids.push(id);
        commands.push(Uuid::now_v7());
        numbers.push(i32::try_from(row.row).unwrap_or(i32::MAX));
        names.push(row.username);
        displays.push(row.display);
        emails.push(row.email);
        teachers.push(row.teacher);
    }
    if !ids.is_empty() {
        sqlx::query("INSERT INTO platform.accounts(id,issuer,username,display_name,email,status,teacher,created_by) SELECT a.id,$1,a.username,a.display_name,a.email,'provisioning',a.teacher,$2 FROM unnest($3::uuid[],$4::text[],$5::text[],$6::text[],$7::boolean[]) AS a(id,username,display_name,email,teacher)")
            .bind(&actor.issuer).bind(&actor.subject).bind(&ids).bind(&names).bind(&displays).bind(&emails).bind(&teachers)
            .execute(&mut **tx).await?;
        sqlx::query("INSERT INTO platform.account_commands(id,operation_id,account_id,username,kind,row_number,payload) SELECT c.id,$1,c.account_id,c.username,'create',c.row_number,jsonb_build_object('teacher',c.teacher) FROM unnest($2::uuid[],$3::uuid[],$4::text[],$5::int[],$6::boolean[]) AS c(id,account_id,username,row_number,teacher)")
            .bind(operation.as_uuid()).bind(&commands).bind(&ids).bind(&names).bind(&numbers).bind(&teachers)
            .execute(&mut **tx).await?;
    }
    results.sort_by_key(|r| r.row);
    Ok((results, ids.len()))
}

pub(crate) async fn create(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateAccount,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let cells = vec![
        body.username,
        body.display_name,
        body.email.unwrap_or_default(),
        match body.role {
            AccountRole::Student => "student".into(),
            AccountRole::Teacher => "teacher".into(),
        },
    ];
    let row = validate_new(1, &cells).map_err(Error::invalid)?;
    let (rows, accepted) = insert_new(tx, actor, vec![row], operation, Vec::new()).await?;
    let first = rows
        .into_iter()
        .next()
        .ok_or_else(|| Error::invalid("No account"))?;
    if accepted == 0 {
        return Err(Error::new(
            http::StatusCode::CONFLICT,
            "username_taken",
            first.detail.unwrap_or_default(),
        )
        .with_field("username", first.username));
    }
    Ok(ChangeResult {
        status: 202,
        project_id: None,
        object_id: first.account_id.unwrap_or_else(|| operation.as_uuid()),
        body: store::accepted(operation),
        background: true,
    })
}

pub(crate) async fn import(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    csv: &str,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let mut results = Vec::new();
    let mut valid = Vec::new();
    for row in crate::csv::parse(csv)? {
        match validate_new(row.number, &row.cells) {
            Ok(account) => valid.push(account),
            Err(detail) => results.push(rejected(
                row.number,
                row.cells.first().map_or("", String::as_str),
                "invalid_argument",
                detail,
            )),
        }
    }
    let (results, accepted) = insert_new(tx, actor, valid, operation, results).await?;
    Ok(batch_result(results, operation, accepted > 0))
}

pub(crate) async fn act(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    action: AccountAction,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let row = sqlx::query("SELECT * FROM platform.accounts WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let username: String = row.try_get("username")?;
    if action == AccountAction::Enable && row.try_get::<String, _>("status")? == "disabled" {
        // Disabling ends every realm session; enabling before that has happened
        // would let the old sessions and personal tokens live on.
        let ending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.account_commands WHERE account_id=$1 AND kind='disable' AND completed_at IS NULL AND step<$2)")
            .bind(id).bind(DISABLE_LOGGED_OUT).fetch_one(&mut **tx).await?;
        if ending {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "account_disabling",
                "The account is still being disabled and its sessions have not been ended yet; retry in a moment",
            ));
        }
    }
    transition(tx, actor, &row, action)
        .await
        .map_err(Error::conflict)?;
    enqueue(tx, operation, id, &username, action, None).await?;
    Ok(ChangeResult {
        status: 202,
        project_id: None,
        object_id: id,
        body: store::accepted(operation),
        background: true,
    })
}

/// Changes the account's `teacher` flag at once; a `set_teacher` command then
/// grants or revokes the realm role. Accounts still provisioning are refused
/// (their create command applies the flag it finds when it runs).
pub(crate) async fn update(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    revision: u64,
    body: &UpdateAccount,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let row = sqlx::query("SELECT * FROM platform.accounts WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)?;
    if row.try_get::<i64, _>("revision")? != store::revision_i64(revision)? {
        return Err(Error::conflict("Account revision changed"));
    }
    if row.try_get::<Option<String>, _>("subject")?.is_none() {
        return Err(Error::conflict(
            "The account is still being provisioned; retry once it is active",
        ));
    }
    let changed = row.try_get::<bool, _>("teacher")? != body.teacher;
    let row = if changed {
        let row = sqlx::query("UPDATE platform.accounts SET teacher=$2,revision=revision+1,updated_at=now() WHERE id=$1 RETURNING *")
            .bind(id).bind(body.teacher).fetch_one(&mut **tx).await?;
        sqlx::query("INSERT INTO platform.account_commands(id,operation_id,account_id,username,kind,payload) VALUES($1,$2,$3,$4,'set_teacher',jsonb_build_object('teacher',$5::boolean))")
            .bind(Uuid::now_v7()).bind(operation.as_uuid()).bind(id)
            .bind(row.try_get::<String, _>("username")?).bind(body.teacher)
            .execute(&mut **tx).await?;
        row
    } else {
        row
    };
    Ok(ChangeResult {
        status: 200,
        project_id: None,
        object_id: id,
        body: json!(account(&row)?),
        background: changed,
    })
}

/// Applies the immediate state change; the error is a conflict explanation.
async fn transition(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    row: &PgRow,
    action: AccountAction,
) -> Result<(), String> {
    let status: String = row.try_get("status").map_err(|e| e.to_string())?;
    let id: Uuid = row.try_get("id").map_err(|e| e.to_string())?;
    let subject: Option<String> = row.try_get("subject").map_err(|e| e.to_string())?;
    let issuer: String = row.try_get("issuer").map_err(|e| e.to_string())?;
    let fail = |e: sqlx::Error| e.to_string();
    match action {
        AccountAction::ResetPassword if status != "active" => {
            Err("Only active accounts can reset their password".into())
        }
        AccountAction::ResetPassword => Ok(()),
        AccountAction::Disable if status != "active" => {
            Err("Only active accounts can be disabled".into())
        }
        AccountAction::Disable
            if subject.as_deref() == Some(actor.subject.as_str()) && issuer == actor.issuer =>
        {
            Err("Administrators cannot disable their own account".into())
        }
        AccountAction::Disable => {
            sqlx::query("UPDATE platform.accounts SET status='disabled',disabled_at=now(),revision=revision+1,updated_at=now() WHERE id=$1")
                .bind(id).execute(&mut **tx).await.map_err(fail)?;
            Ok(())
        }
        AccountAction::Enable if status != "disabled" => {
            Err("Only disabled accounts can be enabled".into())
        }
        AccountAction::Enable => {
            sqlx::query("UPDATE platform.accounts SET status='active',disabled_at=NULL,retain_until=NULL,revision=revision+1,updated_at=now() WHERE id=$1")
                .bind(id).execute(&mut **tx).await.map_err(fail)?;
            // Projects kept for this owner are no longer scheduled for deletion.
            sqlx::query("UPDATE platform.projects p SET retain_until=NULL WHERE p.retain_until IS NOT NULL AND p.deleted_at IS NULL AND EXISTS(SELECT 1 FROM platform.memberships m WHERE m.project_id=p.id AND m.issuer=$1 AND m.subject_id=$2 AND m.role='owner')")
                .bind(&issuer).bind(subject.as_deref().unwrap_or("")).execute(&mut **tx).await.map_err(fail)?;
            Ok(())
        }
    }
}
async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    operation: OperationId,
    account: Uuid,
    username: &str,
    action: AccountAction,
    row: Option<u32>,
) -> Result<(), Error> {
    let kind = match action {
        AccountAction::ResetPassword => "reset_password",
        AccountAction::Disable => "disable",
        AccountAction::Enable => "enable",
    };
    sqlx::query("INSERT INTO platform.account_commands(id,operation_id,account_id,username,kind,row_number) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(Uuid::now_v7()).bind(operation.as_uuid()).bind(account).bind(username).bind(kind)
        .bind(row.map(|r| i32::try_from(r).unwrap_or(i32::MAX)))
        .execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn disable_batch(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    csv: &str,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let rows = crate::csv::parse(csv)?;
    let mut results = Vec::with_capacity(rows.len());
    let mut wanted = Vec::new();
    for row in &rows {
        match normalize_username(row.cells.first().map_or("", String::as_str)) {
            Ok(username) if row.cells.len() == 1 => wanted.push((row.number, username)),
            Ok(username) => results.push(rejected(
                row.number,
                &username,
                "invalid_argument",
                "Expected a single username column",
            )),
            Err(detail) => results.push(rejected(
                row.number,
                row.cells.first().map_or("", String::as_str),
                "invalid_argument",
                detail,
            )),
        }
    }
    let names: Vec<String> = wanted.iter().map(|(_, u)| u.clone()).collect();
    let accounts = sqlx::query("SELECT * FROM platform.accounts WHERE issuer=$1 AND lower(username)=ANY($2) ORDER BY id FOR UPDATE")
        .bind(&actor.issuer).bind(&names).fetch_all(&mut **tx).await?;
    let mut by_name: BTreeMap<String, PgRow> = BTreeMap::new();
    for account in accounts {
        by_name.insert(
            account.try_get::<String, _>("username")?.to_lowercase(),
            account,
        );
    }
    let mut seen = BTreeMap::new();
    let mut accepted = 0usize;
    for (number, username) in wanted {
        if let Some(first) = seen.insert(username.clone(), number) {
            results.push(rejected(
                number,
                &username,
                "conflict",
                format!("Duplicate username; row {first} already uses it"),
            ));
            continue;
        }
        let Some(account) = by_name.get(&username) else {
            results.push(rejected(
                number,
                &username,
                "not_found",
                "No account has this username",
            ));
            continue;
        };
        match transition(tx, actor, account, AccountAction::Disable).await {
            Ok(()) => {
                let id: Uuid = account.try_get("id")?;
                enqueue(
                    tx,
                    operation,
                    id,
                    &username,
                    AccountAction::Disable,
                    Some(number),
                )
                .await?;
                results.push(accepted_row(number, &username, id));
                accepted += 1;
            }
            Err(detail) => results.push(rejected(number, &username, "conflict", detail)),
        }
    }
    results.sort_by_key(|r| r.row);
    Ok(batch_result(results, operation, accepted > 0))
}

pub(crate) fn account(row: &PgRow) -> Result<Account, Error> {
    Ok(Account {
        id: row.try_get("id")?,
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        username: row.try_get("username")?,
        display_name: row.try_get("display_name")?,
        email: row.try_get("email")?,
        status: serde_json::from_value(json!(row.try_get::<String, _>("status")?))?,
        teacher: row.try_get("teacher")?,
        disabled_at: optional_timestamp(row.try_get("disabled_at")?)?,
        retain_until: optional_timestamp(row.try_get("retain_until")?)?,
        last_login_at: optional_timestamp(row.try_get("last_login_at")?)?,
        created_by: row.try_get("created_by")?,
        revision: stored_revision(row)?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}

pub async fn list(
    pool: &PgPool,
    actor: &Actor,
    query: &AccountQuery,
) -> Result<Page<Account>, Error> {
    store::require_admin(actor)?;
    let limit = contracts::platform::ListQuery {
        cursor: None,
        limit: query.limit,
    }
    .limit()
    .map_err(Error::invalid)?;
    if query.inactive_days.is_some_and(|d| d == 0 || d > 3650) {
        return Err(Error::invalid("inactiveDays must be between 1 and 3650"));
    }
    let q = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if q.is_some_and(|q| q.chars().count() > 200) {
        return Err(Error::invalid("q must be at most 200 characters"));
    }
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let pattern = q.map(|q| {
        format!(
            "%{}%",
            q.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        )
    });
    let rows = sqlx::query("SELECT * FROM platform.accounts WHERE ($1::int IS NULL OR (status='active' AND COALESCE(last_login_at,created_at)<now()-make_interval(days=>$1))) AND ($2::text IS NULL OR username ILIKE $2 OR display_name ILIKE $2 OR email ILIKE $2) AND ($3::timestamptz IS NULL OR (created_at,id)<($3,$4)) ORDER BY created_at DESC,id DESC LIMIT $5")
        .bind(query.inactive_days.map(|d| i32::try_from(d).unwrap_or(i32::MAX)))
        .bind(pattern)
        .bind(position.as_ref().map(|p| p.created_at.get()))
        .bind(position.as_ref().map(|p| p.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(pool)
        .await?;
    let mut items = rows.iter().map(account).collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |a| (a.created_at, a.id))?;
    Ok(Page { items, next_cursor })
}
pub async fn get(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<Account, Error> {
    store::require_admin(actor)?;
    account(
        &sqlx::query("SELECT * FROM platform.accounts WHERE id=$1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(Error::not_found)?,
    )
}
/// Truncates to `limit` and returns the keyset cursor of the last item.
pub(crate) fn page_cursor<T>(
    items: &mut Vec<T>,
    limit: u16,
    key: impl Fn(&T) -> (contracts::UtcTimestamp, Uuid),
) -> Result<Option<String>, Error> {
    let more = items.len() > usize::from(limit);
    items.truncate(usize::from(limit));
    if !more {
        return Ok(None);
    }
    items
        .last()
        .map(|item| {
            let (created_at, id) = key(item);
            mutation::encode_position(&PagePosition { created_at, id })
        })
        .transpose()
        .map_err(Error::from)
}

/// Delivers temporary passwords of a finished account operation exactly once.
pub(crate) async fn reveal_passwords(
    tx: &mut Transaction<'_, Postgres>,
    operation: Uuid,
    result: &mut Value,
    keys: &auth::KeyRing,
) -> Result<(), Error> {
    let rows = sqlx::query("SELECT id,account_id,credential_ciphertext,credential_key_id FROM platform.account_commands WHERE operation_id=$1 AND credential_ciphertext IS NOT NULL FOR UPDATE")
        .bind(operation).fetch_all(&mut **tx).await?;
    for row in rows {
        let id: Uuid = row.try_get("id")?;
        let account: Option<Uuid> = row.try_get("account_id")?;
        let secret = keys
            .decrypt(
                &auth::crypto::EncryptedValue {
                    payload: row.try_get("credential_ciphertext")?,
                    key_id: row.try_get("credential_key_id")?,
                },
                id.as_bytes(),
            )
            .map_err(|_| {
                Error::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "capability_unavailable",
                    "Credential decryption failed",
                )
            })?;
        let secret = String::from_utf8(secret)
            .map_err(|_| Error::invalid("Invalid encrypted credential"))?;
        if let Some(rows) = result["rows"].as_array_mut()
            && let Some(target) = rows
                .iter_mut()
                .find(|r| r["accountId"].as_str() == account.map(|a| a.to_string()).as_deref())
        {
            target["temporaryPassword"] = json!(secret);
        }
        sqlx::query("UPDATE platform.account_commands SET credential_ciphertext=NULL,credential_key_id=NULL WHERE id=$1")
            .bind(id).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Resource's offboarding and project purge endpoints, called with the
/// Supervisor service identity.
#[derive(Clone)]
pub struct ResourceClient {
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub base: reqwest::Url,
}
impl ResourceClient {
    /// POSTs `body` to `path`; any answer but 2xx (also 404: a missing endpoint
    /// must not be mistaken for success) is a retryable 503.
    async fn post(
        &self,
        path: &str,
        body: Option<&Value>,
        what: &str,
    ) -> Result<reqwest::Response, Error> {
        let unavailable = |detail: String| {
            Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                detail,
            )
        };
        let url = self
            .base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Resource base URL"))?;
        let mut headers = http::HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut headers,
                "labweaver-resource",
                &BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| unavailable(format!("Resource {what} authentication unavailable")))?;
        let request = self
            .http
            .post(url)
            .headers(headers)
            .timeout(std::time::Duration::from_mins(1));
        let response = match body {
            Some(body) => request.json(body),
            None => request,
        }
        .send()
        .await
        .map_err(|_| unavailable(format!("Resource {what} unreachable")))?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(unavailable(format!(
                "Resource {what} returned HTTP {}",
                response.status().as_u16()
            )))
        }
    }
    pub async fn offboard(&self, issuer: &str, subject: &str) -> Result<(), Error> {
        self.post(
            "internal/v1/subjects/offboard",
            Some(&json!({"issuer": issuer, "subject": subject})),
            "offboarding",
        )
        .await?;
        Ok(())
    }
    /// Requests (idempotently) that Resource delete every resource and artifact of
    /// `project`; the answer says whether anything is left.
    pub async fn purge(&self, project: Uuid) -> Result<ProjectPurge, Error> {
        self.post(
            &format!("internal/v1/projects/{project}/purge"),
            None,
            "project purge",
        )
        .await?
        .json()
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                "Resource project purge answered an invalid body",
            )
        })
    }
}

/// Advances durable account commands; network calls never hold a row lock.
#[derive(Clone)]
pub struct AccountWorker {
    pub admin: KeycloakAdmin,
    pub resource: ResourceClient,
    pub keys: auth::KeyRing,
    pub issuer: String,
    /// Realm SMTP is configured: password links are emailed instead of temporary passwords.
    pub smtp: bool,
}
enum Outcome {
    Accepted(Value),
    Rejected(String, String),
}
impl AccountWorker {
    /// Claims and advances at most one command.
    pub async fn tick(&self, pool: &PgPool) -> Result<bool, Error> {
        let token = Uuid::now_v7();
        let Some(command) = sqlx::query("UPDATE platform.account_commands SET lease_token=$1,lease_until=now()+interval '120 seconds' WHERE id=(SELECT id FROM platform.account_commands WHERE completed_at IS NULL AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<now()) ORDER BY next_attempt_at,created_at FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING *")
            .bind(token).fetch_optional(pool).await? else { return Ok(false) };
        let id: Uuid = command.try_get("id")?;
        let operation: Option<Uuid> = command.try_get("operation_id")?;
        if let Some(operation) = operation {
            sqlx::query("UPDATE platform.operations SET status='running',updated_at=now() WHERE operation_id=$1 AND status='accepted'").bind(operation).execute(pool).await?;
            sqlx::query("UPDATE platform.user_operations SET status='running' WHERE source_service='supervisor' AND source_operation_id=$1 AND status='accepted'").bind(operation).execute(pool).await?;
        }
        match self.run(pool, &command, token).await {
            Ok(outcome) => self.finish(pool, &command, token, outcome).await?,
            Err(error) => {
                let attempts: i32 = command.try_get::<i32, _>("attempts")? + 1;
                let kind: String = command.try_get("kind")?;
                tracing::warn!(
                    event = "supervisor.account_command.retry",
                    kind = kind.as_str(),
                    attempts,
                    diagnostic_code = error.code
                );
                if kind != "disable" && attempts >= MAX_ATTEMPTS {
                    self.finish(
                        pool,
                        &command,
                        token,
                        Outcome::Rejected(error.code, error.detail),
                    )
                    .await?;
                } else {
                    sqlx::query("UPDATE platform.account_commands SET attempts=$3,last_error=$4,next_attempt_at=now()+make_interval(secs=>least(power(2,$3),600)),lease_until=NULL WHERE id=$1 AND lease_token=$2")
                        .bind(id).bind(token).bind(attempts).bind(format!("{}: {}", error.code, error.detail)).execute(pool).await?;
                }
            }
        }
        Ok(true)
    }
    /// Creates (or adopts a just-created) realm user; `Ok(Err(detail))` rejects
    /// the row because another realm user already holds the username.
    async fn create_realm_user(
        &self,
        pool: &PgPool,
        command: &PgRow,
        account: &PgRow,
        username: &str,
    ) -> Result<Result<String, String>, Error> {
        let account_id: Uuid = account.try_get("id")?;
        let created_ms = i64::try_from(
            command
                .try_get::<time::OffsetDateTime, _>("created_at")?
                .unix_timestamp_nanos()
                / 1_000_000,
        )
        .unwrap_or(i64::MAX);
        let display: String = account.try_get("display_name")?;
        let email: Option<String> = account.try_get("email")?;
        match self
            .admin
            .create_user(username, &display, email.as_deref(), created_ms - 60_000)
            .await
        {
            Ok(subject) => {
                sqlx::query("UPDATE platform.accounts SET subject=$2,status='active',updated_at=now() WHERE id=$1 AND subject IS NULL")
                    .bind(account_id).bind(&subject).execute(pool).await?;
                Ok(Ok(subject))
            }
            Err(error) if error.status == StatusCode::CONFLICT => {
                sqlx::query("DELETE FROM platform.accounts WHERE id=$1 AND subject IS NULL")
                    .bind(account_id)
                    .execute(pool)
                    .await?;
                Ok(Err(error.detail))
            }
            Err(error) => Err(error),
        }
    }
    async fn step_done(
        &self,
        pool: &PgPool,
        id: Uuid,
        token: Uuid,
        step: i16,
    ) -> Result<(), Error> {
        let updated = sqlx::query("UPDATE platform.account_commands SET step=$3,lease_until=now()+interval '120 seconds' WHERE id=$1 AND lease_token=$2")
            .bind(id).bind(token).bind(step).execute(pool).await?;
        if updated.rows_affected() == 1 {
            Ok(())
        } else {
            Err(Error::conflict("Account command lease was lost"))
        }
    }
    async fn run(&self, pool: &PgPool, command: &PgRow, token: Uuid) -> Result<Outcome, Error> {
        let id: Uuid = command.try_get("id")?;
        let kind: String = command.try_get("kind")?;
        let username: String = command.try_get("username")?;
        let mut step: i16 = command.try_get("step")?;
        let Some(account_id) = command.try_get::<Option<Uuid>, _>("account_id")? else {
            return Ok(Outcome::Rejected(
                "not_found".into(),
                "The account no longer exists".into(),
            ));
        };
        let account = sqlx::query("SELECT * FROM platform.accounts WHERE id=$1")
            .bind(account_id)
            .fetch_one(pool)
            .await?;
        let subject: Option<String> = account.try_get("subject")?;
        let email: Option<String> = account.try_get("email")?;
        let mut result = json!({"accountId": account_id, "username": username});
        if let Some(row) = command.try_get::<Option<i32>, _>("row_number")? {
            result["row"] = json!(row);
        }
        match kind.as_str() {
            "create" => {
                let subject = match subject {
                    Some(subject) => subject,
                    None => match self
                        .create_realm_user(pool, command, &account, &username)
                        .await?
                    {
                        Ok(subject) => subject,
                        Err(detail) => return Ok(Outcome::Rejected("conflict".into(), detail)),
                    },
                };
                if step < 1 {
                    // The flag as it is now: an administrator may have changed it since import.
                    if account.try_get::<bool, _>("teacher")? {
                        self.admin.grant_realm_role(&subject, "teacher").await?;
                    }
                    step = 1;
                    self.step_done(pool, id, token, step).await?;
                }
                result["delivery"] = json!(
                    self.deliver_password(pool, id, &subject, email.as_deref())
                        .await?
                );
            }
            "reset_password" => {
                let subject =
                    subject.ok_or_else(|| Error::conflict("Account is not provisioned"))?;
                result["delivery"] = json!(
                    self.deliver_password(pool, id, &subject, email.as_deref())
                        .await?
                );
            }
            "provision" => {
                let subject =
                    subject.ok_or_else(|| Error::conflict("Account is not provisioned"))?;
                if account.try_get::<bool, _>("teacher")? {
                    self.admin.grant_realm_role(&subject, "teacher").await?;
                }
            }
            "set_teacher" => {
                let subject =
                    subject.ok_or_else(|| Error::conflict("Account is not provisioned"))?;
                // Commands may run out of order; the account's current flag decides.
                let teacher: bool = account.try_get("teacher")?;
                if teacher {
                    self.admin.grant_realm_role(&subject, "teacher").await?;
                } else {
                    self.admin.revoke_realm_role(&subject, "teacher").await?;
                }
                result["teacher"] = json!(teacher);
            }
            "enable" => {
                let subject =
                    subject.ok_or_else(|| Error::conflict("Account is not provisioned"))?;
                self.admin.set_enabled(&subject, true).await?;
            }
            "disable" => {
                let subject =
                    subject.ok_or_else(|| Error::conflict("Account is not provisioned"))?;
                let issuer: String = account.try_get("issuer")?;
                self.disable(pool, id, token, &mut step, &issuer, &subject, account_id)
                    .await?;
            }
            _ => {
                return Ok(Outcome::Rejected(
                    "invalid_argument".into(),
                    "Unknown account command".into(),
                ));
            }
        }
        Ok(Outcome::Accepted(result))
    }
    #[allow(clippy::too_many_arguments)]
    async fn disable(
        &self,
        pool: &PgPool,
        id: Uuid,
        token: Uuid,
        step: &mut i16,
        issuer: &str,
        subject: &str,
        account: Uuid,
    ) -> Result<(), Error> {
        // The account may have been re-enabled before this command ran.
        let status: String = sqlx::query_scalar("SELECT status FROM platform.accounts WHERE id=$1")
            .bind(account)
            .fetch_one(pool)
            .await?;
        if status != "disabled" {
            return Ok(());
        }
        if *step < 1 {
            self.admin.set_enabled(subject, false).await?;
            *step = 1;
            self.step_done(pool, id, token, *step).await?;
        }
        if *step < DISABLE_LOGGED_OUT {
            self.admin.logout_everywhere(subject).await?;
            *step = DISABLE_LOGGED_OUT;
            self.step_done(pool, id, token, *step).await?;
        }
        if *step < 3 {
            self.resource.offboard(issuer, subject).await?;
            *step = 3;
            self.step_done(pool, id, token, *step).await?;
        }
        let mut tx = pool.begin().await?;
        // Leave other projects; projects this user solely owns are kept for retention.
        sqlx::query("DELETE FROM platform.memberships m WHERE m.issuer=$1 AND m.subject_id=$2 AND NOT (m.role='owner' AND (SELECT count(*) FROM platform.memberships o WHERE o.project_id=m.project_id AND o.role='owner')=1)")
            .bind(issuer).bind(subject).execute(&mut *tx).await?;
        sqlx::query("UPDATE platform.projects p SET retain_until=now()+make_interval(days=>$3) WHERE p.deleted_at IS NULL AND p.retain_until IS NULL AND EXISTS(SELECT 1 FROM platform.memberships m WHERE m.project_id=p.id AND m.issuer=$1 AND m.subject_id=$2 AND m.role='owner')")
            .bind(issuer).bind(subject).bind(RETENTION_DAYS).execute(&mut *tx).await?;
        sqlx::query("UPDATE platform.accounts SET retain_until=now()+make_interval(days=>$2) WHERE id=$1 AND retain_until IS NULL")
            .bind(account).bind(RETENTION_DAYS).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    /// Emails an `UPDATE_PASSWORD` link when SMTP is configured and the account has
    /// an address; otherwise sets an encrypted one-time temporary password.
    async fn deliver_password(
        &self,
        pool: &PgPool,
        command: Uuid,
        subject: &str,
        email: Option<&str>,
    ) -> Result<&'static str, Error> {
        if self.smtp && email.is_some() {
            self.admin.send_password_email(subject).await?;
            return Ok("email");
        }
        let password = temporary_password();
        self.admin
            .set_temporary_password(subject, &password)
            .await?;
        let encrypted = self
            .keys
            .encrypt(password.as_bytes(), command.as_bytes())
            .map_err(|_| {
                Error::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "capability_unavailable",
                    "Credential encryption failed",
                )
            })?;
        sqlx::query("UPDATE platform.account_commands SET credential_ciphertext=$2,credential_key_id=$3 WHERE id=$1")
            .bind(command).bind(encrypted.payload).bind(encrypted.key_id).execute(pool).await?;
        Ok("temporary_password")
    }
    async fn finish(
        &self,
        pool: &PgPool,
        command: &PgRow,
        token: Uuid,
        outcome: Outcome,
    ) -> Result<(), Error> {
        let id: Uuid = command.try_get("id")?;
        let result = match outcome {
            Outcome::Accepted(mut value) => {
                value["status"] = json!("accepted");
                value
            }
            Outcome::Rejected(code, detail) => {
                tracing::warn!(
                    event = "supervisor.account_command.rejected",
                    diagnostic_code = code
                );
                let mut value = json!({"username": command.try_get::<String, _>("username")?, "status": "rejected", "diagnosticCode": code, "detail": detail});
                if let Some(row) = command.try_get::<Option<i32>, _>("row_number")? {
                    value["row"] = json!(row);
                }
                if let Some(account) = command.try_get::<Option<Uuid>, _>("account_id")? {
                    value["accountId"] = json!(account);
                }
                value
            }
        };
        let mut tx = pool.begin().await?;
        let done = sqlx::query("UPDATE platform.account_commands SET completed_at=now(),result=$3,lease_until=NULL WHERE id=$1 AND lease_token=$2 AND completed_at IS NULL")
            .bind(id).bind(token).bind(&result).execute(&mut *tx).await?;
        if done.rows_affected() != 1 {
            return Ok(());
        }
        if let Some(operation) = command.try_get::<Option<Uuid>, _>("operation_id")? {
            let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.account_commands WHERE operation_id=$1 AND completed_at IS NULL)")
                .bind(operation).fetch_one(&mut *tx).await?;
            if !pending {
                sqlx::query("UPDATE platform.operations SET status='succeeded',updated_at=now(),result=(SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(result ORDER BY row_number NULLS FIRST,created_at),'[]'::jsonb)) FROM platform.account_commands WHERE operation_id=$1) WHERE operation_id=$1")
                    .bind(operation).execute(&mut *tx).await?;
                sqlx::query("UPDATE platform.user_operations SET status='succeeded' WHERE source_service='supervisor' AND source_operation_id=$1")
                    .bind(operation).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Retention: warns administrators 14 days before a retained project expires
    /// (and emails its disabled owner); at expiry Resource purges the project's
    /// resources and artifacts, then the project is deleted once nothing refers to it.
    pub async fn retention(&self, pool: &PgPool, smtp: bool) -> Result<(), Error> {
        let warn = sqlx::query("SELECT p.id,p.name,p.retain_until,m.issuer,m.subject_id FROM platform.projects p JOIN platform.memberships m ON m.project_id=p.id AND m.role='owner' WHERE p.deleted_at IS NULL AND p.retain_until IS NOT NULL AND p.retain_until<=now()+interval '14 days' AND p.retain_until>now()")
            .fetch_all(pool).await?;
        let admins: Vec<(String, String)> = sqlx::query_as("SELECT issuer,subject FROM platform.accounts WHERE platform_admin AND status='active' AND subject IS NOT NULL")
            .fetch_all(pool).await?;
        for row in &warn {
            let project: Uuid = row.try_get("id")?;
            let name: String = row.try_get("name")?;
            let until: time::OffsetDateTime = row.try_get("retain_until")?;
            let date = until.date().to_string();
            let mut tx = pool.begin().await?;
            for (issuer, subject) in &admins {
                crate::notify::insert(&mut tx, &crate::notify::NewNotification {
                    issuer, subject, kind: "project.retention",
                    title: &format!("项目“{name}”将于 {date} 删除"),
                    body: "该项目的唯一 owner 已被停用。到期后平台将删除此项目；如需保留，请转移 owner 或重新启用账号。",
                    link: Some(&format!("/projects/{project}")),
                    dedupe_key: &format!("retention:{project}:{date}:{issuer}:{subject}"),
                    email: false,
                }, smtp).await?;
            }
            let owner_issuer: String = row.try_get("issuer")?;
            let owner: String = row.try_get("subject_id")?;
            crate::notify::insert(&mut tx, &crate::notify::NewNotification {
                issuer: &owner_issuer, subject: &owner, kind: "project.retention",
                title: &format!("项目“{name}”将于 {date} 删除"),
                body: "你的账号已停用，你作为唯一 owner 的项目将在到期后删除。如有疑问请联系平台管理员。",
                link: None,
                dedupe_key: &format!("retention:{project}:{date}:owner"),
                email: true,
            }, smtp).await?;
            tx.commit().await?;
        }
        let expired: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM platform.projects WHERE deleted_at IS NULL AND retain_until IS NOT NULL AND retain_until<=now()")
            .fetch_all(pool).await?;
        for project in expired {
            // Resource first deletes everything the project owns; the project is
            // deleted on a later pass once the purge succeeded. A project whose
            // owner was re-enabled meanwhile is no longer expired and is skipped.
            let still_expired: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.projects WHERE id=$1 AND deleted_at IS NULL AND retain_until<=now())")
                .bind(project)
                .fetch_one(pool)
                .await?;
            if !still_expired {
                continue;
            }
            match self.resource.purge(project).await {
                Ok(purge) if purge.status == ProjectPurgeStatus::Succeeded => {}
                Ok(purge) => {
                    tracing::info!(event = "supervisor.retention.purging", project_id = %project, remaining_resources = purge.remaining_resources, remaining_artifacts = purge.remaining_artifacts);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(event = "supervisor.retention.purge_failed", project_id = %project, diagnostic_code = error.code);
                    continue;
                }
            }
            let mut tx = pool.begin().await?;
            let live: Option<Uuid> = sqlx::query_scalar("SELECT id FROM platform.projects WHERE id=$1 AND deleted_at IS NULL AND retain_until<=now() FOR UPDATE")
                .bind(project)
                .fetch_optional(&mut *tx)
                .await?;
            if live.is_none() {
                // Re-enabled owner or concurrent deletion.
                continue;
            }
            let references = store::project_references(&mut tx, project).await?;
            if !references.is_empty() {
                tx.rollback().await?;
                // Left after the purge: unsettled usage, a credit balance, billing
                // bindings of other projects or scenario objects still ending.
                let kinds: BTreeSet<&str> = references.iter().map(|r| r.kind.as_str()).collect();
                tracing::warn!(event = "supervisor.retention.blocked", project_id = %project, references = ?kinds);
                continue;
            }
            let operation = OperationId::new();
            crate::mutations::soft_delete_project(&mut tx, project).await?;
            sqlx::query("INSERT INTO platform.operations(operation_id,project_id,actor,client_id,object_id,action,status,result,sync_pending,actor_issuer) VALUES($1,$2,'supervisor','supervisor-service',$2,'deleteProject','succeeded',$3,false,$4)")
                .bind(operation.as_uuid()).bind(project).bind(json!({"id":project,"deleted":true,"reason":"retention_expired"})).bind(&self.issuer).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO platform.user_operations(source_service,source_operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer) SELECT 'supervisor',operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer FROM platform.operations WHERE operation_id=$1")
                .bind(operation.as_uuid()).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

fn temporary_password() -> String {
    use rand::RngCore;
    // 16 characters from an unambiguous alphabet (≈ 92 bits).
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{normalize_username, temporary_password, valid_email, validate_new};

    #[test]
    fn csv_row_validation() {
        let cells = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let row = validate_new(
            3,
            &cells(&["S2021001", "李雷", "li@example.edu", "teacher"]),
        );
        assert!(
            row.as_ref()
                .is_ok_and(|r| r.username == "s2021001" && r.teacher && r.row == 3)
        );
        assert!(
            validate_new(1, &cells(&["s1", "", "", ""]))
                .is_ok_and(|r| r.display == "s1" && !r.teacher)
        );
        assert!(validate_new(1, &cells(&["s1", "x", "not-mail", ""])).is_err());
        assert!(validate_new(1, &cells(&["s1", "x", "", "admin"])).is_err());
        assert!(validate_new(1, &cells(&["a", "b", "c", "d", "e"])).is_err());
        assert!(validate_new(1, &cells(&["m8b-bad", "only-two-cols"])).is_err());
        assert!(validate_new(1, &cells(&["s1"])).is_err());
        assert!(normalize_username("service-account-x").is_err());
        assert!(normalize_username("bad name").is_err());
        assert!(valid_email("a@b.cn") && !valid_email("a@b") && !valid_email("a b@c.cn"));
        let password = temporary_password();
        assert_eq!(password.len(), 16);
        assert!(password.bytes().all(|b| b.is_ascii_alphanumeric()));
    }
}
