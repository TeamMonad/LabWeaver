use crate::{
    Error,
    accounts::page_cursor,
    foundation::object_result,
    identity::Actor,
    mutations::ChangeResult,
    store::{self, optional_timestamp, timestamp},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use contracts::{
    OperationId, Revision,
    platform::{
        AddSshKey, CreateFeedback, Feedback, FeedbackCategory, FeedbackQuery, FeedbackStatus,
        ListQuery, LogoContentType, Me, MeOrganization, Page, ResolveFeedback, Site, SiteSettings,
        SshKey, UpdateSiteSettings,
    },
};
use http::StatusCode;
use persistence::mutation;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;
const MAX_LOGO_BYTES: usize = 256 * 1024;
const MAX_SSH_KEYS: i64 = 50;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
pub async fn me(pool: &PgPool, actor: &Actor) -> Result<Me, Error> {
    actor.require_person()?;
    let account = sqlx::query("SELECT username,display_name,email,status FROM platform.accounts WHERE issuer=$1 AND subject=$2")
        .bind(&actor.issuer).bind(&actor.subject).fetch_optional(pool).await?;
    let organizations = sqlx::query("SELECT o.id,o.name,o.kind,o.parent_id,EXISTS(SELECT 1 FROM platform.organization_members m WHERE m.org_id=o.id AND m.issuer=$1 AND m.subject=$2) AS member,EXISTS(SELECT 1 FROM platform.organization_admins a WHERE a.org_id=o.id AND a.issuer=$1 AND a.subject=$2) AS admin FROM platform.organizations o WHERE EXISTS(SELECT 1 FROM platform.organization_members m WHERE m.org_id=o.id AND m.issuer=$1 AND m.subject=$2) OR EXISTS(SELECT 1 FROM platform.organization_admins a WHERE a.org_id=o.id AND a.issuer=$1 AND a.subject=$2) ORDER BY o.name")
        .bind(&actor.issuer).bind(&actor.subject).fetch_all(pool).await?
        .iter()
        .map(|row| {
            Ok(MeOrganization {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                kind: serde_json::from_value(json!(row.try_get::<String, _>("kind")?))?,
                parent_id: row.try_get("parent_id")?,
                member: row.try_get("member")?,
                admin: row.try_get("admin")?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut roles = Vec::new();
    if actor.admin {
        roles.push("platform_admin".to_owned());
    }
    if actor.teacher {
        roles.push("teacher".to_owned());
    }
    Ok(Me {
        issuer: actor.issuer.clone(),
        subject: actor.subject.clone(),
        username: account
            .as_ref()
            .map(|a| a.try_get("username"))
            .transpose()?,
        display_name: account
            .as_ref()
            .map(|a| a.try_get("display_name"))
            .transpose()?,
        email: account
            .as_ref()
            .map(|a| a.try_get::<Option<String>, _>("email"))
            .transpose()?
            .flatten(),
        roles,
        account_status: account
            .as_ref()
            .map(|a| a.try_get::<String, _>("status"))
            .transpose()?
            .map(|status| serde_json::from_value(json!(status)))
            .transpose()?,
        organizations,
        consent: crate::policies::consent(pool, &actor.issuer, &actor.subject).await?,
    })
}
fn ssh_key(row: &PgRow) -> Result<SshKey, Error> {
    let public_key: String = row.try_get("public_key")?;
    Ok(SshKey {
        id: row.try_get("id")?,
        algorithm: public_key
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned(),
        public_key,
        fingerprint: row.try_get("fingerprint")?,
        comment: row.try_get("comment")?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
pub async fn list_ssh_keys(pool: &PgPool, actor: &Actor) -> Result<Vec<SshKey>, Error> {
    actor.require_person()?;
    sqlx::query(
        "SELECT * FROM platform.ssh_keys WHERE issuer=$1 AND subject=$2 ORDER BY created_at,id",
    )
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .fetch_all(pool)
    .await?
    .iter()
    .map(ssh_key)
    .collect()
}
pub(crate) async fn add_ssh_key(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: AddSshKey,
) -> Result<ChangeResult, Error> {
    let key = crate::sshkeys::admit(&body.public_key)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('platform.ssh_keys:'||$1||':'||$2))")
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .execute(&mut **tx)
        .await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM platform.ssh_keys WHERE issuer=$1 AND subject=$2")
            .bind(&actor.issuer)
            .bind(&actor.subject)
            .fetch_one(&mut **tx)
            .await?;
    if count >= MAX_SSH_KEYS {
        return Err(Error::conflict("At most 50 SSH keys can be registered"));
    }
    let id = Uuid::now_v7();
    let row = sqlx::query("INSERT INTO platform.ssh_keys(id,issuer,subject,public_key,fingerprint,comment) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT (issuer,subject,fingerprint) DO NOTHING RETURNING *")
        .bind(id).bind(&actor.issuer).bind(&actor.subject).bind(&key.public_key).bind(&key.fingerprint).bind(&key.comment)
        .fetch_optional(&mut **tx).await?
        .ok_or_else(|| {
            Error::new(
                StatusCode::CONFLICT,
                "ssh_key_duplicate",
                "This SSH key is already registered",
            )
            .with_field("publicKey", &key.fingerprint)
        })?;
    Ok(object_result(id, json!(ssh_key(&row)?), 201))
}
pub(crate) async fn delete_ssh_key(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
) -> Result<ChangeResult, Error> {
    let deleted =
        sqlx::query("DELETE FROM platform.ssh_keys WHERE id=$1 AND issuer=$2 AND subject=$3")
            .bind(id)
            .bind(&actor.issuer)
            .bind(&actor.subject)
            .execute(&mut **tx)
            .await?;
    if deleted.rows_affected() != 1 {
        return Err(Error::not_found());
    }
    Ok(object_result(id, json!({"id":id,"deleted":true}), 200))
}
async fn settings<'e>(db: impl sqlx::Executor<'e, Database = Postgres>) -> Result<SiteSettings, Error> {
    // One statement gives the values and their versions the same MVCC snapshot.
    // The logo URL needs presence and revision, never the uploaded bytes.
    let rows: Vec<(String, Value, i64)> = sqlx::query_as(
        "SELECT key, CASE WHEN key='logo' AND value<>'null'::jsonb THEN 'true'::jsonb ELSE value END, revision \
         FROM platform.site_settings WHERE key IN ('site_name','footer_contact','teacher_claim_values','logo','course_idle_seconds')",
    ).fetch_all(db).await?;
    let mut site = SiteSettings {
        revision: settings_revision(rows.iter().map(|(_, _, version)| *version))?,
        course_idle_seconds: 3600,
        site_name: "LabWeaver".into(),
        footer_contact: String::new(),
        teacher_claim_values: Vec::new(),
        logo_url: None,
    };
    for (key, value, revision) in rows {
        match key.as_str() {
            "site_name" => value
                .as_str()
                .unwrap_or("LabWeaver")
                .clone_into(&mut site.site_name),
            "footer_contact" => value
                .as_str()
                .unwrap_or_default()
                .clone_into(&mut site.footer_contact),
            "teacher_claim_values" => site.teacher_claim_values = serde_json::from_value(value)?,
            "course_idle_seconds" => site.course_idle_seconds = serde_json::from_value(value)?,
            "logo" if !value.is_null() => {
                site.logo_url = Some(format!("/api/v1/site/logo?v={revision}"));
            }
            _ => {}
        }
    }
    Ok(site)
}
// Every changed row advances independently, even when logo becomes JSON null.
fn settings_revision(mut versions: impl Iterator<Item = i64>) -> Result<Revision, Error> {
    let sum = versions.try_fold(1_u64, |sum, version| {
        sum.checked_add(u64::try_from(version).ok()?)
    }).ok_or_else(|| Error::invalid("Invalid site settings revision"))?;
    Revision::new(sum).map_err(|_| Error::invalid("Invalid site settings revision"))
}
pub async fn site(pool: &PgPool) -> Result<Site, Error> {
    let s = settings(pool).await?;
    Ok(Site {
        name: s.site_name,
        logo_url: s.logo_url,
        footer_contact: s.footer_contact,
    })
}
pub async fn site_settings(pool: &PgPool, actor: &Actor) -> Result<SiteSettings, Error> {
    store::require_admin(actor)?;
    settings(pool).await
}
pub async fn logo(pool: &PgPool) -> Result<(&'static str, Vec<u8>), Error> {
    let value: Option<Value> =
        sqlx::query_scalar("SELECT value FROM platform.site_settings WHERE key='logo'")
            .fetch_optional(pool)
            .await?;
    let value = value
        .filter(|v| !v.is_null())
        .ok_or_else(Error::not_found)?;
    let content_type = match value["contentType"].as_str() {
        Some("image/png") => "image/png",
        Some("image/svg+xml") => "image/svg+xml",
        _ => return Err(Error::not_found()),
    };
    let bytes = STANDARD
        .decode(value["dataBase64"].as_str().unwrap_or_default())
        .map_err(|_| Error::not_found())?;
    Ok((content_type, bytes))
}
fn text_setting(value: &str, max: usize, name: &str, required: bool) -> Result<String, Error> {
    let value = value.trim();
    if (required && value.is_empty())
        || value.chars().count() > max
        || value.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(Error::invalid(format!(
            "{name} must be at most {max} printable characters"
        )));
    }
    Ok(value.to_owned())
}
pub(crate) async fn update_site(
    tx: &mut Transaction<'_, Postgres>,
    revision: u64,
    body: UpdateSiteSettings,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    let name = text_setting(&body.site_name, 80, "siteName", true)?;
    let footer = text_setting(&body.footer_contact, 500, "footerContact", false)?;
    if body.teacher_claim_values.len() > 50
        || body.teacher_claim_values.iter().any(|v| {
            v.trim().is_empty() || v.chars().count() > 64 || v.chars().any(char::is_control)
        })
    {
        return Err(Error::invalid(
            "teacherClaimValues allows at most 50 values of 1–64 characters",
        ));
    }
    let teacher: Vec<String> = body
        .teacher_claim_values
        .iter()
        .map(|v| v.trim().to_owned())
        .collect();
    if body.remove_logo && body.logo.is_some() {
        return Err(Error::invalid("Provide either logo or removeLogo"));
    }
    let logo = match body.logo {
        Some(upload) => {
            let bytes = STANDARD
                .decode(upload.data_base64.trim())
                .map_err(|_| Error::invalid("dataBase64 is not valid base64"))?;
            if bytes.is_empty() || bytes.len() > MAX_LOGO_BYTES {
                return Err(Error::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_argument",
                    "The logo must be at most 256 KiB",
                ));
            }
            let (content_type, bytes) = match upload.content_type {
                LogoContentType::Png if bytes.starts_with(PNG_MAGIC) => ("image/png", bytes),
                LogoContentType::Png => {
                    return Err(Error::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_argument",
                        "The logo is not a PNG image",
                    ));
                }
                LogoContentType::Svg => {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| Error::invalid("SVG logos must be UTF-8"))?;
                    ("image/svg+xml", crate::svg::sanitize(&text)?.into_bytes())
                }
            };
            Some(json!({"contentType": content_type, "dataBase64": STANDARD.encode(bytes)}))
        }
        None if body.remove_logo => Some(Value::Null),
        None => None,
    };
    let mut values = vec![
        ("site_name", json!(name)),
        ("footer_contact", json!(footer)),
        ("teacher_claim_values", json!(teacher)),
    ];
    if let Some(logo) = logo {
        values.push(("logo", logo));
    }
    if let Some(seconds) = body.course_idle_seconds {
        if !matches!(seconds, 0 | 600..=604_800) {
            return Err(Error::invalid("courseIdleSeconds must be 0 (disabled) or 600–604800 seconds"));
        }
        values.push(("course_idle_seconds", json!(seconds)));
    }
    // Serialize before taking the comparison snapshot, including first inserts.
    // The mutation store has already resolved authorized idempotent replays.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('platform.site_settings'))")
        .execute(&mut **tx).await?;
    if settings(&mut **tx).await?.revision.get() != revision {
        return Err(Error::conflict("Site settings changed; reload before saving"));
    }
    for (key, value) in values {
        sqlx::query("INSERT INTO platform.site_settings(key,value) VALUES($1,$2) ON CONFLICT (key) DO UPDATE SET value=EXCLUDED.value,revision=platform.site_settings.revision+1,updated_at=now() WHERE platform.site_settings.value IS DISTINCT FROM EXCLUDED.value")
            .bind(key).bind(value).execute(&mut **tx).await?;
    }
    let saved = settings(&mut **tx).await?;
    Ok(object_result(operation.as_uuid(), json!(saved), 200))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_lower_version_row_invalidates_the_snapshot() -> Result<(), Error> {
        let original = settings_revision([12, 1, 1, 1, 2].into_iter())?;
        let changed = settings_revision([12, 1, 2, 1, 2].into_iter())?;
        let restored = settings_revision([12, 1, 3, 1, 2].into_iter())?;
        assert!(original < changed && changed < restored);
        Ok(())
    }
}
macro_rules! reporter_columns {
    () => {
        "(SELECT a.username FROM platform.accounts a WHERE a.issuer=reporter_issuer AND a.subject=reporter_subject) AS reporter_username,(SELECT NULLIF(a.display_name,'') FROM platform.accounts a WHERE a.issuer=reporter_issuer AND a.subject=reporter_subject) AS reporter_display_name"
    };
}
fn feedback(row: &PgRow) -> Result<Feedback, Error> {
    Ok(Feedback {
        id: row.try_get("id")?,
        reporter_issuer: row.try_get("reporter_issuer")?,
        reporter_subject: row.try_get("reporter_subject")?,
        reporter_username: row.try_get("reporter_username")?,
        reporter_display_name: row.try_get("reporter_display_name")?,
        category: serde_json::from_value(json!(row.try_get::<String, _>("category")?))?,
        page: row.try_get("page")?,
        resource_ref: row.try_get("resource_ref")?,
        body: row.try_get("body")?,
        status: serde_json::from_value(json!(row.try_get::<String, _>("status")?))?,
        resolution: row.try_get("resolution")?,
        resolved_by: row.try_get("resolved_by")?,
        resolved_at: optional_timestamp(row.try_get("resolved_at")?)?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
pub(crate) async fn create_feedback(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateFeedback,
) -> Result<ChangeResult, Error> {
    if body.body.trim().is_empty()
        || body.body.chars().count() > 10_000
        || body.page.as_ref().is_some_and(|p| p.len() > 2048)
        || body.resource_ref.as_ref().is_some_and(|r| r.len() > 512)
    {
        return Err(Error::invalid(
            "Feedback needs 1–10000 characters; page ≤ 2048, resourceRef ≤ 512",
        ));
    }
    let category = match body.category {
        FeedbackCategory::Feedback => "feedback",
        FeedbackCategory::Report => "report",
        FeedbackCategory::PersonalInfo => "personal_info",
    };
    let id = Uuid::now_v7();
    let row = sqlx::query(concat!("INSERT INTO platform.feedback(id,reporter_issuer,reporter_subject,category,page,resource_ref,body) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING *,", reporter_columns!()))
        .bind(id).bind(&actor.issuer).bind(&actor.subject).bind(category).bind(&body.page).bind(&body.resource_ref).bind(body.body.trim())
        .fetch_one(&mut **tx).await?;
    Ok(object_result(id, json!(feedback(&row)?), 201))
}
pub(crate) async fn resolve_feedback(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    body: ResolveFeedback,
    smtp: bool,
) -> Result<ChangeResult, Error> {
    let resolution = body.resolution.trim();
    if resolution.is_empty() || resolution.chars().count() > 10_000 {
        return Err(Error::invalid("Resolution must contain 1–10000 characters"));
    }
    let row = sqlx::query(concat!("UPDATE platform.feedback SET status='resolved',resolution=$2,resolved_by=$3,resolved_at=now() WHERE id=$1 AND status='open' RETURNING *,", reporter_columns!()))
        .bind(id).bind(resolution).bind(&actor.subject)
        .fetch_optional(&mut **tx).await?;
    let Some(row) = row else {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.feedback WHERE id=$1)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        return Err(if exists {
            Error::conflict("Feedback is already resolved")
        } else {
            Error::not_found()
        });
    };
    let item = feedback(&row)?;
    crate::notify::insert(
        tx,
        &crate::notify::NewNotification {
            issuer: &item.reporter_issuer,
            subject: &item.reporter_subject,
            kind: "feedback.resolved",
            title: "你提交的反馈已处理",
            body: resolution,
            link: Some("/notifications"),
            dedupe_key: &format!("feedback:{id}:resolved"),
            email: true,
        },
        smtp,
    )
    .await?;
    Ok(object_result(id, json!(item), 200))
}
pub async fn list_feedback(
    pool: &PgPool,
    actor: &Actor,
    query: &FeedbackQuery,
) -> Result<Page<Feedback>, Error> {
    store::require_admin(actor)?;
    let limit = ListQuery {
        cursor: None,
        limit: query.limit,
    }
    .limit()
    .map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let status = query.status.map(|s| match s {
        FeedbackStatus::Open => "open",
        FeedbackStatus::Resolved => "resolved",
    });
    let rows = sqlx::query(concat!("SELECT *,", reporter_columns!(), " FROM platform.feedback WHERE ($1::text IS NULL OR status=$1) AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) ORDER BY created_at DESC,id DESC LIMIT $4"))
        .bind(status).bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id)).bind(i64::from(limit) + 1)
        .fetch_all(pool).await?;
    let mut items = rows.iter().map(feedback).collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |f| (f.created_at, f.id))?;
    Ok(Page { items, next_cursor })
}
