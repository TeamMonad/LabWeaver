//! In-portal notifications, the SMTP outbox and site announcements.
use crate::{
    Error,
    accounts::page_cursor,
    foundation::object_result,
    identity::Actor,
    mutations::ChangeResult,
    store::{self, optional_timestamp, timestamp},
};
use contracts::platform::{
    Announcement, CreateAnnouncement, CreateNotification, ListQuery, MarkNotificationsRead,
    MarkedRead, Notification, NotificationPage, NotificationQuery, NotificationReceipt, Page,
};
use http::StatusCode;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Certificate, Tls, TlsParameters},
    },
};
use persistence::mutation;
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

const MAX_EMAIL_ATTEMPTS: i32 = 10;

pub struct NewNotification<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub link: Option<&'a str>,
    pub dedupe_key: &'a str,
    pub email: bool,
}
fn validate(n: &NewNotification<'_>) -> Result<(), Error> {
    store::valid_subject(n.issuer)?;
    store::valid_subject(n.subject)?;
    let kind_ok = n.kind.len() <= 64
        && n.kind
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
        && n.kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.".contains(&b));
    if !kind_ok
        || n.title.trim().is_empty()
        || n.title.chars().count() > 200
        || n.body.chars().count() > 10_000
        || n.link
            .is_some_and(|l| !l.starts_with('/') || l.starts_with("//") || l.len() > 2048)
        || n.dedupe_key.is_empty()
        || n.dedupe_key.len() > 512
    {
        return Err(Error::invalid(
            "Invalid notification kind, title, body, link or dedupe key",
        ));
    }
    Ok(())
}

/// Inserts once per `dedupe_key`; the outbox row is written only when SMTP is configured.
pub(crate) async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    n: &NewNotification<'_>,
    smtp: bool,
) -> Result<NotificationReceipt, Error> {
    validate(n)?;
    let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO platform.notifications(id,issuer,subject,kind,title,body,link,dedupe_key) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (dedupe_key) DO NOTHING RETURNING id")
        .bind(Uuid::now_v7()).bind(n.issuer).bind(n.subject).bind(n.kind).bind(n.title.trim()).bind(n.body).bind(n.link).bind(n.dedupe_key)
        .fetch_optional(&mut **tx).await?;
    if let Some(id) = inserted {
        if n.email && smtp {
            sqlx::query("INSERT INTO platform.email_outbox(notification_id) VALUES($1)")
                .bind(id)
                .execute(&mut **tx)
                .await?;
        }
        return Ok(NotificationReceipt { id, created: true });
    }
    let (id, issuer, subject): (Uuid, String, String) =
        sqlx::query_as("SELECT id,issuer,subject FROM platform.notifications WHERE dedupe_key=$1")
            .bind(n.dedupe_key)
            .fetch_one(&mut **tx)
            .await?;
    if issuer != n.issuer || subject != n.subject {
        return Err(Error::conflict(
            "dedupeKey already belongs to another recipient",
        ));
    }
    Ok(NotificationReceipt { id, created: false })
}

pub async fn create_internal(
    pool: &PgPool,
    body: &CreateNotification,
    smtp: bool,
) -> Result<NotificationReceipt, Error> {
    let mut tx = pool.begin().await?;
    let receipt = insert(
        &mut tx,
        &NewNotification {
            issuer: &body.issuer,
            subject: &body.subject,
            kind: &body.kind,
            title: &body.title,
            body: &body.body,
            link: body.link.as_deref(),
            dedupe_key: &body.dedupe_key,
            email: body.email,
        },
        smtp,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

fn notification(row: &PgRow) -> Result<Notification, Error> {
    Ok(Notification {
        id: row.try_get("id")?,
        kind: row.try_get("kind")?,
        title: row.try_get("title")?,
        body: row.try_get("body")?,
        link: row.try_get("link")?,
        created_at: timestamp(row.try_get("created_at")?)?,
        read_at: optional_timestamp(row.try_get("read_at")?)?,
    })
}

pub async fn list(
    pool: &PgPool,
    actor: &Actor,
    query: &NotificationQuery,
) -> Result<NotificationPage, Error> {
    actor.require_person()?;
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
    let rows = sqlx::query("SELECT * FROM platform.notifications WHERE issuer=$1 AND subject=$2 AND (NOT $3 OR read_at IS NULL) AND ($4::timestamptz IS NULL OR (created_at,id)<($4,$5)) ORDER BY created_at DESC,id DESC LIMIT $6")
        .bind(&actor.issuer).bind(&actor.subject).bind(query.unread.unwrap_or(false))
        .bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id)).bind(i64::from(limit) + 1)
        .fetch_all(pool).await?;
    let mut items = rows
        .iter()
        .map(notification)
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |n| (n.created_at, n.id))?;
    let unread: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.notifications WHERE issuer=$1 AND subject=$2 AND read_at IS NULL")
        .bind(&actor.issuer).bind(&actor.subject).fetch_one(pool).await?;
    Ok(NotificationPage {
        items,
        next_cursor,
        unread_count: u64::try_from(unread).unwrap_or(0),
    })
}

pub async fn mark_read(
    pool: &PgPool,
    actor: &Actor,
    body: &MarkNotificationsRead,
) -> Result<MarkedRead, Error> {
    actor.require_person()?;
    if body.all != body.ids.is_empty() || body.ids.len() > 200 {
        return Err(Error::invalid(
            "Provide either all=true or 1–200 notification IDs",
        ));
    }
    let updated = sqlx::query("UPDATE platform.notifications SET read_at=now() WHERE issuer=$1 AND subject=$2 AND read_at IS NULL AND ($3 OR id=ANY($4))")
        .bind(&actor.issuer).bind(&actor.subject).bind(body.all).bind(&body.ids)
        .execute(pool).await?;
    Ok(MarkedRead {
        updated: updated.rows_affected(),
    })
}

fn announcement(row: &PgRow) -> Result<Announcement, Error> {
    Ok(Announcement {
        id: row.try_get("id")?,
        title: row.try_get("title")?,
        body: row.try_get("body")?,
        starts_at: timestamp(row.try_get("starts_at")?)?,
        ends_at: timestamp(row.try_get("ends_at")?)?,
        disruptive: row.try_get("disruptive")?,
        emergency_reason: row.try_get("emergency_reason")?,
        created_by: row.try_get("created_by")?,
        created_at: timestamp(row.try_get("created_at")?)?,
        withdrawn_at: optional_timestamp(row.try_get("withdrawn_at")?)?,
    })
}

/// Maintenance that stops or restarts environments must be announced 24 hours
/// ahead unless an emergency reason is recorded. Every active account is notified.
pub(crate) async fn create_announcement(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateAnnouncement,
) -> Result<ChangeResult, Error> {
    let reason = body
        .emergency_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    if body.title.trim().is_empty()
        || body.title.chars().count() > 200
        || body.body.trim().is_empty()
        || body.body.chars().count() > 10_000
        || reason.is_some_and(|r| r.chars().count() > 2000)
    {
        return Err(Error::invalid(
            "Invalid announcement title, body or emergency reason",
        ));
    }
    let now = time::OffsetDateTime::now_utc();
    if body.ends_at <= body.starts_at || body.ends_at.get() <= now {
        return Err(Error::invalid(
            "endsAt must be after startsAt and in the future",
        ));
    }
    if body.disruptive && reason.is_none() && body.starts_at.get() < now + time::Duration::hours(24)
    {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            "Maintenance that stops or restarts environments must start at least 24 hours from now, or give an emergencyReason",
        ));
    }
    let id = Uuid::now_v7();
    let row = sqlx::query("INSERT INTO platform.announcements(id,title,body,starts_at,ends_at,disruptive,emergency_reason,created_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING *")
        .bind(id).bind(body.title.trim()).bind(&body.body).bind(body.starts_at.get()).bind(body.ends_at.get()).bind(body.disruptive).bind(reason).bind(&actor.subject)
        .fetch_one(&mut **tx).await?;
    sqlx::query("INSERT INTO platform.notifications(id,issuer,subject,kind,title,body,link,dedupe_key) SELECT gen_random_uuid(),a.issuer,a.subject,'announcement',$2,$3,'/announcements','announcement:'||$1||':'||a.id FROM platform.accounts a WHERE a.status='active' AND a.subject IS NOT NULL ON CONFLICT (dedupe_key) DO NOTHING")
        .bind(id).bind(body.title.trim()).bind(&body.body).execute(&mut **tx).await?;
    Ok(object_result(id, json!(announcement(&row)?), 201))
}
pub(crate) async fn withdraw_announcement(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<ChangeResult, Error> {
    let row = sqlx::query("UPDATE platform.announcements SET withdrawn_at=COALESCE(withdrawn_at,now()) WHERE id=$1 RETURNING *")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)?;
    Ok(object_result(id, json!(announcement(&row)?), 200))
}
/// Banners currently in effect, or upcoming disruptive maintenance.
pub async fn current_announcements(pool: &PgPool) -> Result<Vec<Announcement>, Error> {
    sqlx::query("SELECT * FROM platform.announcements WHERE withdrawn_at IS NULL AND ends_at>now() AND (starts_at<=now() OR disruptive) ORDER BY starts_at,id LIMIT 20")
        .fetch_all(pool)
        .await?
        .iter()
        .map(announcement)
        .collect()
}
pub async fn list_announcements(
    pool: &PgPool,
    actor: &Actor,
    query: &ListQuery,
) -> Result<Page<Announcement>, Error> {
    store::require_admin(actor)?;
    let limit = query.limit().map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let rows = sqlx::query("SELECT * FROM platform.announcements WHERE ($1::timestamptz IS NULL OR (created_at,id)<($1,$2)) ORDER BY created_at DESC,id DESC LIMIT $3")
        .bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id)).bind(i64::from(limit) + 1)
        .fetch_all(pool).await?;
    let mut items = rows
        .iter()
        .map(announcement)
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |a| (a.created_at, a.id))?;
    Ok(Page { items, next_cursor })
}

/// Deployment SMTP settings; the password is read from a protected file.
pub struct MailSettings {
    pub host: String,
    pub port: u16,
    pub from: String,
    pub username: Option<String>,
    pub password: Option<String>,
    /// `true`: TLS from the first byte (SMTPS); `false`: mandatory STARTTLS.
    pub implicit_tls: bool,
    /// Extra trusted root (the stage CA) in addition to the Mozilla roots.
    pub ca_pem: Option<Vec<u8>>,
    /// Absolute links in emails are built from this portal origin.
    pub public_base: reqwest::Url,
}
#[derive(Clone)]
pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    public_base: reqwest::Url,
}
impl Mailer {
    pub fn new(settings: MailSettings) -> Result<Self, Box<dyn std::error::Error>> {
        let mut tls = TlsParameters::builder(settings.host.clone());
        if let Some(pem) = &settings.ca_pem {
            tls = tls.add_root_certificate(Certificate::from_pem(pem)?);
        }
        let tls = tls.build_rustls()?;
        let builder = if settings.implicit_tls {
            AsyncSmtpTransport::<Tokio1Executor>::relay(&settings.host)?.tls(Tls::Wrapper(tls))
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&settings.host)?
                .tls(Tls::Required(tls))
        };
        let mut builder = builder
            .port(settings.port)
            .timeout(Some(std::time::Duration::from_secs(30)));
        if let (Some(user), Some(password)) = (settings.username, settings.password) {
            builder = builder.credentials(Credentials::new(user, password));
        }
        Ok(Self {
            transport: builder.build(),
            from: settings.from.parse()?,
            public_base: settings.public_base,
        })
    }
    /// Sends at most one due outbox message; failures back off exponentially (≤ 10 attempts).
    pub async fn tick(&self, pool: &PgPool) -> Result<bool, Error> {
        let token = Uuid::now_v7();
        let Some(row) = sqlx::query("WITH claimed AS (UPDATE platform.email_outbox SET lease_token=$1,lease_until=now()+interval '120 seconds' WHERE notification_id=(SELECT notification_id FROM platform.email_outbox WHERE status='pending' AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<now()) ORDER BY next_attempt_at FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING notification_id,attempts) SELECT c.notification_id,c.attempts,n.title,n.body,n.link,a.email FROM claimed c JOIN platform.notifications n ON n.id=c.notification_id LEFT JOIN platform.accounts a ON a.issuer=n.issuer AND a.subject=n.subject")
            .bind(token).fetch_optional(pool).await? else { return Ok(false) };
        let id: Uuid = row.try_get("notification_id")?;
        let attempts: i32 = row.try_get::<i32, _>("attempts")? + 1;
        let Some(email) = row.try_get::<Option<String>, _>("email")? else {
            sqlx::query("UPDATE platform.email_outbox SET status='failed',last_error='recipient has no email address',lease_until=NULL WHERE notification_id=$1 AND lease_token=$2")
                .bind(id).bind(token).execute(pool).await?;
            return Ok(true);
        };
        let mut text: String = row.try_get("body")?;
        if let Some(link) = row.try_get::<Option<String>, _>("link")?
            && let Ok(url) = self.public_base.join(link.trim_start_matches('/'))
        {
            text.push_str("\n\n");
            text.push_str(url.as_str());
        }
        let result = match email.parse::<Mailbox>() {
            Ok(to) => match Message::builder()
                .from(self.from.clone())
                .to(to)
                .subject(row.try_get::<String, _>("title")?)
                .header(ContentType::TEXT_PLAIN)
                .body(text)
            {
                Ok(message) => self.transport.send(message).await.map(|_| ()).map_err(|e| {
                    if e.is_permanent() {
                        "permanent SMTP rejection"
                    } else {
                        "SMTP delivery failed"
                    }
                }),
                Err(_) => Err("message could not be built"),
            },
            Err(_) => Err("recipient address is invalid"),
        };
        match result {
            Ok(()) => {
                sqlx::query("UPDATE platform.email_outbox SET status='sent',attempts=$3,last_error=NULL,lease_until=NULL WHERE notification_id=$1 AND lease_token=$2")
                    .bind(id).bind(token).bind(attempts).execute(pool).await?;
            }
            Err(reason) => {
                tracing::warn!(event = "supervisor.email.failed", attempts, reason);
                sqlx::query("UPDATE platform.email_outbox SET status=CASE WHEN $3>=$5 THEN 'failed' ELSE 'pending' END,attempts=$3,last_error=$4,next_attempt_at=now()+make_interval(secs=>least(30*power(2,$3-1),21600)),lease_until=NULL WHERE notification_id=$1 AND lease_token=$2")
                    .bind(id).bind(token).bind(attempts).bind(reason).bind(MAX_EMAIL_ATTEMPTS).execute(pool).await?;
            }
        }
        Ok(true)
    }
}
