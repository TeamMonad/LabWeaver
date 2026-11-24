//! Audit: monthly-partitioned events (Keycloak logins, gateway connections)
//! merged with the user-operation projection, both retained for 365 days.
use crate::{
    Error,
    accounts::page_cursor,
    identity::Actor,
    keycloak::KeycloakAdmin,
    store::{self, timestamp},
};
use contracts::platform::{
    AuditActorKind, AuditEvent, AuditPage, AuditQuery, ConnectionAuditEvent, ConnectionEventKind,
    ListQuery,
};
use http::StatusCode;
use persistence::mutation;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

const RETENTION_DAYS: i32 = 365;
const EVENT_CURSOR: &str = "keycloak_events";

fn event(row: &PgRow) -> Result<AuditEvent, Error> {
    Ok(AuditEvent {
        id: row.try_get("id")?,
        at: timestamp(row.try_get("at")?)?,
        actor_issuer: row.try_get("actor_issuer")?,
        actor_subject: row.try_get("actor_subject")?,
        actor_username: row.try_get("actor_username")?,
        actor_display_name: row.try_get("actor_display_name")?,
        actor_kind: serde_json::from_value(json!(row.try_get::<String, _>("actor_kind")?))?,
        client_id: row.try_get("client_id")?,
        client_ip: row.try_get("client_ip")?,
        kind: row.try_get("kind")?,
        project_id: row.try_get("project_id")?,
        object: row.try_get("object")?,
        detail: row.try_get("detail")?,
    })
}

async fn query(pool: &PgPool, project: Option<Uuid>, q: &AuditQuery) -> Result<AuditPage, Error> {
    let limit = ListQuery {
        cursor: None,
        limit: q.limit,
    }
    .limit()
    .map_err(Error::invalid)?;
    if q.kind.as_ref().is_some_and(|k| k.len() > 64)
        || q.subject.as_ref().is_some_and(|s| s.len() > 2048)
    {
        return Err(Error::invalid("kind or subject filter is too long"));
    }
    let position = q
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()?;
    let rows = sqlx::query("SELECT e.*,a.username AS actor_username,NULLIF(a.display_name,'') AS actor_display_name FROM (SELECT id,at,actor_issuer,actor_subject,actor_kind,client_id,host(client_ip) AS client_ip,kind,project_id,object,detail FROM platform.audit_events UNION ALL SELECT source_operation_id,created_at,actor_issuer,actor,actor_kind,client_id,NULL,'operation',project_id,object_id::text,jsonb_build_object('sourceService',source_service,'action',action,'status',status) FROM platform.user_operations) e LEFT JOIN platform.accounts a ON a.issuer=e.actor_issuer AND a.subject=e.actor_subject WHERE ($1::uuid IS NULL OR e.project_id=$1) AND ($2::text IS NULL OR e.kind=$2) AND ($3::text IS NULL OR e.actor_subject=$3) AND ($4::timestamptz IS NULL OR e.at>=$4) AND ($5::timestamptz IS NULL OR e.at<$5) AND ($6::timestamptz IS NULL OR (e.at,e.id)<($6,$7)) AND ($9::text IS NULL OR e.actor_kind=$9) ORDER BY e.at DESC,e.id DESC LIMIT $8")
        .bind(project).bind(&q.kind).bind(&q.subject)
        .bind(q.from.map(contracts::UtcTimestamp::get)).bind(q.to.map(contracts::UtcTimestamp::get))
        .bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id))
        .bind(i64::from(limit) + 1)
        .bind(q.actor_kind.map(actor_kind))
        .fetch_all(pool).await?;
    let mut items = rows.iter().map(event).collect::<Result<Vec<_>, _>>()?;
    let next_cursor = page_cursor(&mut items, limit, |e| (e.at, e.id))?;
    Ok(AuditPage { items, next_cursor })
}

pub async fn list_all(pool: &PgPool, actor: &Actor, q: &AuditQuery) -> Result<AuditPage, Error> {
    store::require_admin(actor)?;
    query(pool, None, q).await
}
/// Project owners (and platform administrators) see their project's events.
pub async fn list_project(
    pool: &PgPool,
    actor: &Actor,
    project: Uuid,
    q: &AuditQuery,
) -> Result<AuditPage, Error> {
    let mut tx = pool.begin().await?;
    store::authorize(&mut tx, actor, project, true).await?;
    tx.commit().await?;
    query(pool, Some(project), q).await
}

/// Stored form of an actor kind.
const fn actor_kind(kind: AuditActorKind) -> &'static str {
    match kind {
        AuditActorKind::User => "user",
        AuditActorKind::OrgAdmin => "org_admin",
        AuditActorKind::PlatformAdmin => "platform_admin",
        AuditActorKind::Service => "service",
    }
}

/// Gateway connection events; `eventId` makes retries idempotent. Without a
/// project the event's resource (or, for file access, sandbox) supplies it;
/// without an `actorKind` the authority is derived for that project.
pub async fn record_connection(pool: &PgPool, e: &ConnectionAuditEvent) -> Result<(), Error> {
    if e.event_id.get_version_num() != 7 {
        return Err(Error::invalid("eventId must be UUIDv7"));
    }
    store::valid_subject(&e.actor_issuer)?;
    store::valid_subject(&e.actor_subject)?;
    let now = time::OffsetDateTime::now_utc();
    if e.at.get() > now + time::Duration::minutes(5) || e.at.get() < now - time::Duration::days(7) {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            "at must be within the last 7 days",
        ));
    }
    let client_ip = e
        .client_ip
        .as_deref()
        .map(|ip| {
            ip.parse::<std::net::IpAddr>()
                .map(|ip| ip.to_string())
                .map_err(|_| Error::invalid("clientIp must be an IP address"))
        })
        .transpose()?;
    let Value::Object(mut detail) = e.detail.clone() else {
        return Err(Error::invalid("detail must be a JSON object"));
    };
    if let Some(resource) = e.resource_id {
        detail.insert("resourceId".into(), json!(resource));
    }
    let detail = Value::Object(detail);
    if e.object.is_empty()
        || e.object.len() > 512
        || e.actor_client_id.len() > 255
        || serde_json::to_vec(&detail)?.len() > 8192
    {
        return Err(Error::invalid(
            "object, actorClientId or detail exceeds its limit",
        ));
    }
    let kind = match e.kind {
        ConnectionEventKind::TerminalConnect => "terminal_connect",
        ConnectionEventKind::ConsoleConnect => "console_connect",
        ConnectionEventKind::TunnelConnect => "tunnel_connect",
        ConnectionEventKind::FileRead => "file_read",
        ConnectionEventKind::FileWrite => "file_write",
        ConnectionEventKind::StaffAccess => "staff_access",
    };
    let file = matches!(
        e.kind,
        ConnectionEventKind::FileRead | ConnectionEventKind::FileWrite
    );
    let sandbox = (file && e.resource_id.is_none())
        .then(|| e.object.parse::<Uuid>().ok())
        .flatten();
    sqlx::query("WITH target AS (SELECT COALESCE($8::uuid,(SELECT project_id FROM resource.project_references WHERE object_id=$11 AND kind IN ('container','vm','task','volume','network') LIMIT 1),(SELECT project_id FROM sandbox.project_references WHERE object_id=$12 AND kind='sandbox' LIMIT 1)) AS project_id) INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,project_id,object,detail) SELECT $1,$2,$3,$4,COALESCE($13,platform.actor_kind($3,$4,$5,t.project_id)),$5,$6::inet,$7,t.project_id,$9,$10 FROM target t ON CONFLICT DO NOTHING")
        .bind(e.event_id).bind(e.at.get()).bind(&e.actor_issuer).bind(&e.actor_subject).bind(&e.actor_client_id)
        .bind(client_ip).bind(kind).bind(e.project_id).bind(&e.object).bind(&detail)
        .bind(e.resource_id).bind(sandbox).bind(e.actor_kind.map(actor_kind))
        .execute(pool).await?;
    Ok(())
}

/// Stable audit ID for a provider event, so overlapping pulls insert once.
fn provider_event_id(event: &Value) -> Uuid {
    let identity = event["id"]
        .as_str()
        .map_or_else(|| event.to_string(), str::to_owned);
    let digest = Sha256::digest(identity.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Pulls `LOGIN`, `LOGIN_ERROR`, `LOGOUT` and `UPDATE_PASSWORD` events after the stored
/// time cursor; LOGIN updates the account's `last_login_at`.
pub async fn pull_login_events(
    pool: &PgPool,
    admin: &KeycloakAdmin,
    issuer: &str,
) -> Result<usize, Error> {
    let now_ms = i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX);
    let cursor: i64 = sqlx::query_scalar("SELECT value FROM platform.worker_cursors WHERE name=$1")
        .bind(EVENT_CURSOR)
        .fetch_optional(pool)
        .await?
        .unwrap_or(now_ms - 86_400_000);
    let mut newest = cursor;
    let mut stored = 0;
    for page in 0..40u32 {
        let events = admin.events(cursor, page * 500).await?;
        let count = events.len();
        for e in &events {
            let Some(time_ms) = e["time"].as_i64() else {
                continue;
            };
            newest = newest.max(time_ms);
            let at =
                time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(time_ms) * 1_000_000)
                    .map_err(|_| Error::invalid("Invalid provider event time"))?;
            let kind = match e["type"].as_str() {
                Some("LOGIN") => "auth.login",
                Some("LOGIN_ERROR") => "auth.login_error",
                Some("LOGOUT") => "auth.logout",
                Some("UPDATE_PASSWORD") => "auth.update_password",
                _ => continue,
            };
            let subject = e["userId"].as_str().unwrap_or("");
            let ip = e["ipAddress"]
                .as_str()
                .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
                .map(|ip| ip.to_string());
            let mut detail = json!({"type": e["type"], "username": e["details"]["username"]});
            if let Some(error) = e["error"].as_str() {
                detail["error"] = json!(error);
            }
            let inserted = sqlx::query("INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,detail) VALUES($1,$2,$3,$4,'user',$5,$6::inet,$7,$8) ON CONFLICT DO NOTHING")
                .bind(provider_event_id(e)).bind(at).bind(issuer).bind(subject).bind(e["clientId"].as_str())
                .bind(ip).bind(kind).bind(&detail).execute(pool).await;
            match inserted {
                Ok(result) => stored += usize::try_from(result.rows_affected()).unwrap_or(0),
                // Events older than the retained partitions are outside the audit window.
                Err(error)
                    if error
                        .as_database_error()
                        .and_then(sqlx::error::DatabaseError::code)
                        .as_deref()
                        == Some("23514") =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            if kind == "auth.login" && !subject.is_empty() {
                sqlx::query("UPDATE platform.accounts SET last_login_at=GREATEST(last_login_at,$3) WHERE issuer=$1 AND subject=$2")
                    .bind(issuer).bind(subject).bind(at).execute(pool).await?;
            }
        }
        if count < 500 {
            break;
        }
    }
    sqlx::query("INSERT INTO platform.worker_cursors(name,value) VALUES($1,$2) ON CONFLICT (name) DO UPDATE SET value=GREATEST(platform.worker_cursors.value,EXCLUDED.value),updated_at=now()")
        .bind(EVENT_CURSOR).bind(newest).execute(pool).await?;
    Ok(stored)
}

/// Daily: future partitions, 365-day retention of audit partitions and user operations.
pub async fn maintain(pool: &PgPool) -> Result<(), Error> {
    sqlx::query("SELECT platform.ensure_audit_partitions(2)")
        .execute(pool)
        .await?;
    sqlx::query("SELECT platform.drop_audit_partitions($1)")
        .bind(RETENTION_DAYS)
        .execute(pool)
        .await?;
    sqlx::query(
        "DELETE FROM platform.user_operations WHERE created_at<now()-make_interval(days=>$1)",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::provider_event_id;
    use serde_json::json;

    #[test]
    fn provider_event_ids_are_stable() {
        let a = provider_event_id(&json!({"id":"e-1","time":1}));
        assert_eq!(a, provider_event_id(&json!({"id":"e-1","time":2})));
        assert_ne!(a, provider_event_id(&json!({"id":"e-2"})));
    }
}
