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
pub async fn list_project(
    pool: &PgPool,
    actor: &Actor,
    project: Uuid,
    q: &AuditQuery,
) -> Result<AuditPage, Error> {
    let mut tx = pool.begin().await?;
    store::authorize(&mut tx, actor, project, true).await?;
    // A project role alone must not disclose the identities or addresses of
    // staff to a student, even while course membership is being reconciled.
    if !actor.admin && sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM platform.projects p WHERE p.id=$1 AND p.hidden \
         AND NOT EXISTS(SELECT 1 FROM experiment.course_project_access c \
             WHERE c.project_id=p.id AND c.issuer=$2 AND c.subject_id=$3 \
             AND c.role IN ('teacher','assistant')))",
    ).bind(project).bind(&actor.issuer).bind(&actor.subject).fetch_one(&mut *tx).await? {
        return Err(Error::forbidden());
    }
    tx.commit().await?;
    query(pool, Some(project), q).await
}
const fn actor_kind(kind: AuditActorKind) -> &'static str {
    match kind {
        AuditActorKind::User => "user",
        AuditActorKind::OrgAdmin => "org_admin",
        AuditActorKind::PlatformAdmin => "platform_admin",
        AuditActorKind::Service => "service",
    }
}
/// Only the Gateway reports interactive access. StaffAccess is a derived fact,
/// never a claim that a service (or a forwarded client) may submit.
pub(crate) fn event_source(
    service: &str, resource_service: &str, kind: ConnectionEventKind,
) -> Result<(), Error> {
    let allowed = match kind {
        ConnectionEventKind::StaffAccess => false,
        ConnectionEventKind::ImagePromote => service == resource_service,
        ConnectionEventKind::TerminalConnect | ConnectionEventKind::ConsoleConnect
        | ConnectionEventKind::TunnelConnect | ConnectionEventKind::FileRead
        | ConnectionEventKind::FileWrite => service == "labweaver-access-gateway",
    };
    if allowed { Ok(()) } else { Err(Error::forbidden()) }
}

fn connection_detail(e: &ConnectionAuditEvent) -> Result<Value, Error> {
    if !e.detail.is_object() {
        return Err(Error::invalid("detail must be a JSON object"));
    }
    // Do not persist file paths, terminal input, tickets, or user claims.
    let mut detail = match e.kind {
        ConnectionEventKind::ImagePromote => e.detail.clone(),
        ConnectionEventKind::ConsoleConnect => match e.detail["channel"].as_str() {
            Some(channel @ ("vnc" | "serial")) => json!({"channel":channel}),
            _ => json!({}),
        },
        _ => json!({}),
    };
    if let Some(resource) = e.resource_id {
        detail["resourceId"] = json!(resource);
    }
    Ok(detail)
}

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
    let detail = connection_detail(e)?;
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
        ConnectionEventKind::StaffAccess => return Err(Error::forbidden()),
        ConnectionEventKind::ImagePromote => "image_promote",
    };
    let file = matches!(
        e.kind,
        ConnectionEventKind::FileRead | ConnectionEventKind::FileWrite
    );
    let sandbox = (file && e.resource_id.is_none())
        .then(|| e.object.parse::<Uuid>().ok())
        .flatten();
    // RETURNING fences retries: a duplicate cannot acquire a second staff
    // entry, even if course roles change before the Gateway retries delivery.
    // Both rows commit together, using one snapshot of the owning services'
    // read-only projections. The Gateway does not decide who is course staff.
    sqlx::query(
        "WITH machine AS (
             SELECT project_id,kind FROM resource.project_references
             WHERE object_id=$11 AND kind IN ('container','vm')
         ), target AS (
             SELECT COALESCE((SELECT project_id FROM machine), $8::uuid,
                 (SELECT project_id FROM sandbox.project_references
                  WHERE object_id=$12 AND kind='sandbox' LIMIT 1)) AS project_id
         ), recorded AS (
             INSERT INTO platform.audit_events
                 (id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,project_id,object,detail)
             SELECT $1,$2,$3,$4,COALESCE($13,platform.actor_kind($3,$4,$5,t.project_id)),
                    $5,$6::text::inet,$7,t.project_id,$9,$10 FROM target t
             ON CONFLICT DO NOTHING RETURNING *
         )
         INSERT INTO platform.audit_events
             (id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,project_id,object,detail)
         SELECT $14,e.at,e.actor_issuer,e.actor_subject,e.actor_kind,e.client_id,e.client_ip,
                'staff_access',e.project_id,e.object,
                e.detail || jsonb_build_object('sourceEventId',e.id,'accessKind',e.kind,
                    'resourceKind',r.kind,'courseId',c.course_id,'role',c.role)
         FROM recorded e
         JOIN machine r ON r.project_id=e.project_id
         JOIN platform.projects p ON p.id=e.project_id AND p.hidden AND p.deleted_at IS NULL
         JOIN platform.accounts a ON a.issuer=e.actor_issuer AND a.subject=e.actor_subject
             AND a.status='active' AND NOT a.platform_admin
         JOIN experiment.course_project_access c ON c.project_id=e.project_id
             AND c.issuer=e.actor_issuer AND c.subject_id=e.actor_subject
         WHERE e.actor_kind='user' AND c.role IN ('teacher','assistant')
             AND ($8::uuid IS NULL OR $8=e.project_id)
             AND e.kind IN ('terminal_connect','console_connect','tunnel_connect','file_read','file_write')
         LIMIT 1",
    )
    .bind(e.event_id).bind(e.at.get()).bind(&e.actor_issuer).bind(&e.actor_subject).bind(&e.actor_client_id)
    .bind(client_ip).bind(kind).bind(e.project_id).bind(&e.object).bind(&detail)
    .bind(e.resource_id).bind(sandbox).bind(e.actor_kind.map(actor_kind)).bind(Uuid::now_v7())
    .execute(pool).await?;
    Ok(())
}
fn provider_event_id(event: &Value) -> Uuid {
    let identity = event["id"]
        .as_str()
        .map_or_else(|| event.to_string(), str::to_owned);
    let digest = Sha256::digest(identity.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}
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
        let mut ids = Vec::with_capacity(count);
        let mut ats = Vec::with_capacity(count);
        let mut subjects = Vec::with_capacity(count);
        let mut client_ids: Vec<Option<String>> = Vec::with_capacity(count);
        let mut ips: Vec<Option<String>> = Vec::with_capacity(count);
        let mut kinds = Vec::with_capacity(count);
        let mut details = Vec::with_capacity(count);
        let mut logins: std::collections::BTreeMap<String, time::OffsetDateTime> =
            std::collections::BTreeMap::new();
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
            let subject = e["userId"].as_str().unwrap_or("").to_owned();
            let ip = e["ipAddress"]
                .as_str()
                .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
                .map(|ip| ip.to_string());
            let mut detail = json!({"type": e["type"], "username": e["details"]["username"]});
            if let Some(error) = e["error"].as_str() {
                detail["error"] = json!(error);
            }
            if kind == "auth.login" && !subject.is_empty() {
                logins
                    .entry(subject.clone())
                    .and_modify(|latest| {
                        if at > *latest {
                            *latest = at;
                        }
                    })
                    .or_insert(at);
            }
            ids.push(provider_event_id(e));
            ats.push(at);
            subjects.push(subject);
            client_ids.push(e["clientId"].as_str().map(str::to_owned));
            ips.push(ip);
            kinds.push(kind);
            details.push(detail);
        }
        if !ids.is_empty() {
            let bulk = sqlx::query(
                "INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,detail) \
                 SELECT e.id,e.at,$1,e.subject,'user',e.client_id,e.client_ip::inet,e.kind,e.detail \
                 FROM unnest($2::uuid[],$3::timestamptz[],$4::text[],$5::text[],$6::text[],$7::text[],$8::jsonb[]) \
                 AS e(id,at,subject,client_id,client_ip,kind,detail) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(issuer)
            .bind(&ids)
            .bind(&ats)
            .bind(&subjects)
            .bind(&client_ids)
            .bind(&ips)
            .bind(&kinds)
            .bind(&details)
            .execute(pool)
            .await;
            match bulk {
                Ok(result) => {
                    stored += usize::try_from(result.rows_affected()).unwrap_or(0);
                }
                Err(error)
                    if error
                        .as_database_error()
                        .and_then(sqlx::error::DatabaseError::code)
                        .as_deref()
                        == Some("23514") =>
                {
                    // Fallback row-by-row when a page contains an out-of-partition timestamp.
                    logins.clear();
                    for i in 0..ids.len() {
                        let inserted = sqlx::query(
                            "INSERT INTO platform.audit_events(id,at,actor_issuer,actor_subject,actor_kind,client_id,client_ip,kind,detail) \
                             VALUES($1,$2,$3,$4,'user',$5,$6::inet,$7,$8) ON CONFLICT DO NOTHING",
                        )
                        .bind(ids[i])
                        .bind(ats[i])
                        .bind(issuer)
                        .bind(&subjects[i])
                        .bind(client_ids[i].as_deref())
                        .bind(ips[i].as_deref())
                        .bind(kinds[i])
                        .bind(&details[i])
                        .execute(pool)
                        .await;
                        match inserted {
                            Ok(result) => {
                                stored += usize::try_from(result.rows_affected()).unwrap_or(0);
                                if kinds[i] == "auth.login" && !subjects[i].is_empty() {
                                    logins
                                        .entry(subjects[i].clone())
                                        .and_modify(|latest| {
                                            if ats[i] > *latest {
                                                *latest = ats[i];
                                            }
                                        })
                                        .or_insert(ats[i]);
                                }
                            }
                            Err(err)
                                if err
                                    .as_database_error()
                                    .and_then(sqlx::error::DatabaseError::code)
                                    .as_deref()
                                    == Some("23514") =>
                            {
                                continue;
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        if !logins.is_empty() {
            let (login_subjects, login_ats): (Vec<String>, Vec<time::OffsetDateTime>) =
                logins.into_iter().unzip();
            sqlx::query(
                "UPDATE platform.accounts a SET last_login_at=GREATEST(a.last_login_at,u.at) \
                 FROM unnest($2::text[],$3::timestamptz[]) AS u(subject,at) \
                 WHERE a.issuer=$1 AND a.subject=u.subject",
            )
            .bind(issuer)
            .bind(&login_subjects)
            .bind(&login_ats)
            .execute(pool)
            .await?;
        }
        if count < 500 {
            break;
        }
    }
    sqlx::query("INSERT INTO platform.worker_cursors(name,value) VALUES($1,$2) ON CONFLICT (name) DO UPDATE SET value=GREATEST(platform.worker_cursors.value,EXCLUDED.value),updated_at=now()")
        .bind(EVENT_CURSOR).bind(newest).execute(pool).await?;
    Ok(stored)
}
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
    use super::{connection_detail, event_source, provider_event_id};
    use contracts::platform::{ConnectionAuditEvent, ConnectionEventKind};
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn staff_access_cannot_be_asserted_by_any_event_sender() {
        use ConnectionEventKind::*;
        for service in ["labweaver-access-gateway", "labweaver-resource", "labweaver-workspace"] {
            assert!(event_source(service, "labweaver-resource", StaffAccess).is_err());
            assert_eq!(event_source(service, "labweaver-resource", ImagePromote).is_ok(),
                service == "labweaver-resource");
            for kind in [TerminalConnect, ConsoleConnect, TunnelConnect, FileRead, FileWrite] {
                assert_eq!(event_source(service, "labweaver-resource", kind).is_ok(),
                    service == "labweaver-access-gateway");
            }
        }
    }

    #[test]
    fn staff_access_details_never_copy_claims_paths_or_connection_payloads() -> Result<(), Box<dyn std::error::Error>> {
        let resource = Uuid::from_u128(1);
        let mut event: ConnectionAuditEvent = serde_json::from_value(json!({
            "eventId":Uuid::from_u128(2),"at":"2026-01-01T00:00:00.000Z","kind":"file_read",
            "actorIssuer":"issuer","actorSubject":"subject","actorClientId":"client",
            "resourceId":resource,"object":resource.to_string(),
            "detail":{"resourceId":Uuid::from_u128(3),"role":"teacher","channel":"vnc","path":"private","ticket":"sensitive"}
        }))?;
        assert_eq!(connection_detail(&event)?, json!({"resourceId":resource}));
        event.kind = ConnectionEventKind::ConsoleConnect;
        assert_eq!(connection_detail(&event)?, json!({"resourceId":resource,"channel":"vnc"}));
        event.detail["channel"] = json!("untrusted");
        assert_eq!(connection_detail(&event)?, json!({"resourceId":resource}));
        event.kind = ConnectionEventKind::FileWrite;
        assert_eq!(connection_detail(&event)?, json!({"resourceId":resource}));
        Ok(())
    }
    #[test]
    fn provider_event_ids_are_stable() {
        let a = provider_event_id(&json!({"id":"e-1","time":1}));
        assert_eq!(a, provider_event_id(&json!({"id":"e-1","time":2})));
        assert_ne!(a, provider_event_id(&json!({"id":"e-2"})));
    }
}
