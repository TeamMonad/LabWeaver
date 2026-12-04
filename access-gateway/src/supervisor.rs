//! Supervisor facts the gateway enforces or reports with its own service JWT:
//! account standing and policy consent of interactive users, and connection
//! audit events.
use crate::{Error, State as App, browser::Identity, store};
use auth::caller::VerifiedCaller;
use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{HeaderMap, StatusCode, request::Parts},
};
use contracts::platform::{AuditActorKind, EffectiveProjectRole};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Source address of the client connection. This is the only place that reads it;
/// M12 replaces the TCP peer with the PROXY v2 source of the public listener.
#[derive(Clone, Copy, Debug)]
pub struct ClientIp(pub Option<IpAddr>);
impl ClientIp {
    #[must_use]
    pub fn of(extensions: &http::Extensions) -> Self {
        Self(
            extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|peer| peer.0.ip()),
        )
    }
}
impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::of(&parts.extensions))
    }
}

fn invoke() -> BTreeSet<String> {
    BTreeSet::from(["invoke".to_owned()])
}
async fn service_headers(app: &App) -> Result<(&crate::config::Route, HeaderMap), Error> {
    let route = app.config.supervisor()?;
    let mut headers = HeaderMap::new();
    app.tokens
        .bearer_auth_for(&mut headers, &route.audience, &invoke())
        .await
        .map_err(|_| crate::unavailable())?;
    Ok((route, headers))
}

/// Paths a user may call before accepting the current policies: reading and accepting
/// them, the identity/consent summary and public site settings. Gateway auth routes
/// (`/api/v1/auth/*`, `/auth/*` including logout) never reach the check.
#[must_use]
pub fn consent_exempt(path: &str) -> bool {
    !path.starts_with("/api/v1/")
        || matches!(
            path,
            "/api/v1/me" | "/api/v1/site" | "/api/v1/site/logo" | "/api/v1/policies"
        )
        || path.starts_with("/api/v1/policies/")
}

/// Per-subject Supervisor answers "accepted the current policies", reused for
/// `consentCacheSeconds`. Account standing is never cached: see [`require_consent`].
#[derive(Default)]
pub struct ConsentCache(Mutex<HashMap<Uuid, (bool, Instant)>>);
const CONSENT_CACHE_LIMIT: usize = 65_536;
impl ConsentCache {
    fn get(&self, key: Uuid, ttl: Duration) -> Option<bool> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .filter(|(_, at)| at.elapsed() < ttl)
            .map(|(accepted, _)| *accepted)
    }
    fn put(&self, key: Uuid, accepted: bool, ttl: Duration) {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= CONSENT_CACHE_LIMIT {
            entries.retain(|_, (_, at)| at.elapsed() < ttl);
        }
        entries.insert(key, (accepted, Instant::now()));
    }
    /// Drops a subject's answer after it accepted through this gateway replica.
    pub fn forget(&self, issuer: &str, subject: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&store::actor_id(issuer, subject));
    }
}

/// Outcome of the interactive-user gate for one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Allow,
    Disabled,
    ConsentRequired,
}
/// `accepted` is `None` when consent was not asked (disabled account or exempt path).
const fn verdict(disabled: bool, accepted: Option<bool>) -> Verdict {
    match (disabled, accepted) {
        (true, _) => Verdict::Disabled,
        (false, Some(false)) => Verdict::ConsentRequired,
        (false, _) => Verdict::Allow,
    }
}

/// Interactive users on `/api/v1/*` (service clients, consumers and their delegated
/// end users are the application's responsibility):
/// - a disabled account is 401 `account_disabled` on every path from the moment
///   Supervisor commits the disable (read uncached from its `platform.disabled_accounts`
///   view); its browser session is revoked and its cached personal-token access tokens
///   are dropped;
/// - otherwise 403 `consent_required` unless `path` is exempt or the subject accepted
///   the current policies (Supervisor's answer, cached per subject).
///
/// An unreachable database or Supervisor is 503: the check never fails open.
pub async fn require_consent(app: &App, path: &str, identity: &Identity) -> Result<(), Error> {
    let caller = &identity.caller;
    if !path.starts_with("/api/v1/") || !app.config.interactive(caller.client_id()) {
        return Ok(());
    }
    let (issuer, subject) = (&caller.issuer, &caller.claims.sub);
    let disabled = store::account_disabled(&app.pool, issuer, subject).await?;
    let accepted = if disabled || consent_exempt(path) {
        None
    } else {
        Some(accepted(app, issuer, subject).await?)
    };
    match verdict(disabled, accepted) {
        Verdict::Allow => Ok(()),
        Verdict::ConsentRequired => Err(crate::error(StatusCode::FORBIDDEN, "consent_required")),
        Verdict::Disabled => Err(disabled_account(app, identity).await),
    }
}
/// The account check alone, for connections that are not `/api/v1` requests: opening
/// and every periodic recheck of a terminal, console or tunnel stream. Interactive
/// users of a disabled account → 401 `account_disabled` (session revoked, cached
/// personal-token access tokens dropped); a database error → 503.
pub async fn refuse_disabled(app: &App, identity: &Identity) -> Result<(), Error> {
    if disabled_identity(app, identity).await? {
        return Err(disabled_account(app, identity).await);
    }
    Ok(())
}
/// The read alone, without the reaction (revoking the browser session, dropping cached
/// personal-token access tokens): a caller that already knows the account is disabled
/// uses this to decide whether a stream must close for that reason.
pub async fn is_disabled(app: &App, identity: &Identity) -> Result<bool, Error> {
    disabled_identity(app, identity).await
}
async fn disabled_identity(app: &App, identity: &Identity) -> Result<bool, Error> {
    let caller = &identity.caller;
    disabled_subject(app, &caller.issuer, &caller.claims.sub, caller.client_id()).await
}
/// Whether an interactive account is listed as disabled, by its own verified identity
/// (a stream's or a handoff ticket's), without revoking anything.
pub async fn disabled_subject(
    app: &App,
    issuer: &str,
    subject: &str,
    client: &str,
) -> Result<bool, Error> {
    Ok(app.config.interactive(client)
        && store::account_disabled(&app.pool, issuer, subject).await?)
}
async fn disabled_account(app: &App, identity: &Identity) -> Error {
    let (issuer, subject) = (&identity.caller.issuer, &identity.caller.claims.sub);
    if let Some(session) = &identity.session
        && let Err(error) = store::revoke(&app.pool, session.id).await
    {
        return error;
    }
    app.pat.forget_subject(issuer, subject);
    let actor_id = store::actor_id(issuer, subject);
    tracing::warn!(event = "gateway.account_disabled", actor_id = %actor_id);
    crate::error(StatusCode::UNAUTHORIZED, "account_disabled")
}
async fn accepted(app: &App, issuer: &str, subject: &str) -> Result<bool, Error> {
    let key = store::actor_id(issuer, subject);
    let ttl = Duration::from_secs(u64::from(app.config.consent_cache_seconds));
    if let Some(accepted) = app.consent.get(key, ttl) {
        return Ok(accepted);
    }
    let accepted = fetch_consent(app, issuer, subject).await?;
    app.consent.put(key, accepted, ttl);
    Ok(accepted)
}
async fn fetch_consent(app: &App, issuer: &str, subject: &str) -> Result<bool, Error> {
    #[derive(Deserialize)]
    struct Consent {
        accepted: bool,
    }
    let (route, headers) = service_headers(app).await?;
    let mut target = route
        .base_url
        .join("internal/v1/consent")
        .map_err(|_| crate::unavailable())?;
    target
        .query_pairs_mut()
        .append_pair("issuer", issuer)
        .append_pair("subject", subject);
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        let response = app.http.get(target).headers(headers).send().await?;
        let status = response.status();
        if status != StatusCode::OK {
            return Ok(Err(status));
        }
        response.json::<Consent>().await.map(Ok)
    })
    .await;
    match outcome {
        Ok(Ok(Ok(consent))) => Ok(consent.accepted),
        failure => {
            let (class, status) = match failure {
                Ok(Ok(Err(status))) => ("status", Some(status.as_u16())),
                Ok(Err(_)) => ("transport", None),
                _ => ("timeout", None),
            };
            tracing::warn!(event = "gateway.consent.check_failed", class, status);
            Err(crate::unavailable())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    TerminalConnect,
    ConsoleConnect,
    TunnelConnect,
    FileRead,
    FileWrite,
}
/// Body of Supervisor `POST /internal/v1/audit-events`; `eventId` makes retries idempotent.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionEvent {
    event_id: Uuid,
    at: contracts::UtcTimestamp,
    pub kind: ConnectionKind,
    actor_issuer: String,
    actor_subject: String,
    actor_client_id: String,
    /// Absent when no authorization answer named the caller's role (proxied file
    /// access); Supervisor then derives it.
    pub actor_kind: Option<AuditActorKind>,
    client_ip: Option<IpAddr>,
    pub project_id: Option<Uuid>,
    pub resource_id: Option<Uuid>,
    object: String,
    pub detail: serde_json::Value,
}
impl ConnectionEvent {
    pub fn new(
        kind: ConnectionKind,
        caller: &VerifiedCaller,
        client: ClientIp,
        object: String,
    ) -> Result<Self, Error> {
        let now = time::OffsetDateTime::now_utc();
        let at = now
            .replace_nanosecond(now.nanosecond() / 1_000_000 * 1_000_000)
            .ok()
            .and_then(|at| contracts::UtcTimestamp::from_utc(at).ok())
            .ok_or_else(crate::unavailable)?;
        Ok(Self {
            event_id: Uuid::now_v7(),
            at,
            kind,
            actor_issuer: caller.issuer.clone(),
            actor_subject: caller.claims.sub.clone(),
            actor_client_id: caller.client_id().to_owned(),
            actor_kind: None,
            client_ip: client.0,
            project_id: None,
            resource_id: None,
            object,
            detail: serde_json::json!({}),
        })
    }
}

/// Authority behind a connection: `service` for service clients (consumers and
/// their delegated end users), otherwise the owning service's effective `role`.
#[must_use]
pub fn actor_kind(
    app: &App,
    caller: &VerifiedCaller,
    role: Option<EffectiveProjectRole>,
) -> Option<AuditActorKind> {
    if !app.config.interactive(caller.client_id()) {
        return Some(AuditActorKind::Service);
    }
    role.map(|role| match role {
        EffectiveProjectRole::Owner
        | EffectiveProjectRole::Editor
        | EffectiveProjectRole::Viewer => AuditActorKind::User,
        EffectiveProjectRole::OrgAdmin => AuditActorKind::OrgAdmin,
        EffectiveProjectRole::PlatformAdmin => AuditActorKind::PlatformAdmin,
    })
}

/// Bounds in-flight audit deliveries; a full gateway drops (and logs) instead of queueing.
pub struct Audit(Arc<Semaphore>);
impl Default for Audit {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(256)))
    }
}
const AUDIT_ATTEMPTS: u32 = 5;

/// Delivers `event` in the background with bounded retry; never delays the connection.
pub fn audit(app: &Arc<App>, event: ConnectionEvent) {
    let Ok(permit) = Arc::clone(&app.audit.0).try_acquire_owned() else {
        tracing::warn!(event = "gateway.audit.dropped", kind = ?event.kind, event_id = %event.event_id);
        return;
    };
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let _permit = permit;
        let mut delay = Duration::from_secs(1);
        for attempt in 1..=AUDIT_ATTEMPTS {
            match post(&app, &event).await {
                Ok(()) => return,
                // A definitive refusal (bad body, unknown client) is not retried.
                Err(Some(status))
                    if status.is_client_error()
                        && !matches!(
                            status,
                            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                        ) =>
                {
                    tracing::warn!(event = "gateway.audit.rejected", kind = ?event.kind, event_id = %event.event_id, status = status.as_u16());
                    return;
                }
                Err(_) if attempt < AUDIT_ATTEMPTS => {
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Err(_) => {}
            }
        }
        tracing::warn!(event = "gateway.audit.undelivered", kind = ?event.kind, event_id = %event.event_id, attempts = AUDIT_ATTEMPTS);
    });
}
async fn post(app: &App, event: &ConnectionEvent) -> Result<(), Option<StatusCode>> {
    let (route, headers) = service_headers(app).await.map_err(|_| None)?;
    let target = route
        .base_url
        .join("internal/v1/audit-events")
        .map_err(|_| None)?;
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        app.http.post(target).headers(headers).json(event).send(),
    )
    .await
    .map_err(|_| None)?
    .map_err(|_| None)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(Some(response.status()))
    }
}

/// `(kind, owning id)` of a file read/write path: `/api/v1/resources/{id}/files` or
/// `/api/v1/sandboxes/{id}/files`.
#[must_use]
pub fn file_access(method: &http::Method, path: &str) -> Option<(ConnectionKind, bool, Uuid)> {
    let kind = match *method {
        http::Method::GET => ConnectionKind::FileRead,
        http::Method::PUT | http::Method::POST => ConnectionKind::FileWrite,
        _ => return None,
    };
    let rest = path.strip_prefix("/api/v1/")?;
    let (family, rest) = rest.split_once('/')?;
    let resource = match family {
        "resources" => true,
        "sandboxes" => false,
        _ => return None,
    };
    let id = rest.strip_suffix("/files")?.parse().ok()?;
    Some((kind, resource, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_exempts_only_policy_identity_and_site_paths() {
        for path in [
            "/api/v1/me",
            "/api/v1/site",
            "/api/v1/site/logo",
            "/api/v1/policies",
            "/api/v1/policies/current",
            "/api/v1/policies/accept",
            "/auth/logout",
            "/mcp/sandbox",
        ] {
            assert!(consent_exempt(path), "{path}");
        }
        for path in [
            "/api/v1/resources",
            "/api/v1/me/tokens",
            "/api/v1/me/ssh-keys",
            "/api/v1/policiesx",
            "/api/v1/sites",
            "/api/v1/site/settings",
            "/api/v1/terminals/x/connect",
        ] {
            assert!(!consent_exempt(path), "{path}");
        }
    }

    #[test]
    fn disabled_account_wins_over_consent_and_exemption() {
        for accepted in [None, Some(true), Some(false)] {
            assert_eq!(verdict(true, accepted), Verdict::Disabled, "{accepted:?}");
        }
        assert_eq!(verdict(false, Some(false)), Verdict::ConsentRequired);
        assert_eq!(verdict(false, Some(true)), Verdict::Allow);
        // Exempt paths never ask for consent.
        assert_eq!(verdict(false, None), Verdict::Allow);
    }

    /// The account-status read fails closed: no database answer is 503, never "active".
    #[tokio::test]
    async fn account_status_without_a_database_is_unavailable()
    -> Result<(), Box<dyn std::error::Error>> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://lw@127.0.0.1:1/labweaver")?;
        let error = match store::account_disabled(&pool, "https://issuer.invalid", "subject").await
        {
            Err(error) => error,
            Ok(disabled) => {
                return Err(format!("no database answered disabled={disabled}").into());
            }
        };
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.code, "cluster_unavailable");
        Ok(())
    }

    #[test]
    fn file_paths_map_to_read_and_write_events() {
        let id = Uuid::now_v7();
        assert_eq!(
            file_access(&http::Method::GET, &format!("/api/v1/resources/{id}/files")),
            Some((ConnectionKind::FileRead, true, id))
        );
        assert_eq!(
            file_access(&http::Method::PUT, &format!("/api/v1/sandboxes/{id}/files")),
            Some((ConnectionKind::FileWrite, false, id))
        );
        for (method, path) in [
            (
                http::Method::DELETE,
                format!("/api/v1/resources/{id}/files"),
            ),
            (http::Method::GET, format!("/api/v1/resources/{id}")),
            (
                http::Method::GET,
                "/api/v1/resources/not-a-uuid/files".into(),
            ),
            (http::Method::GET, format!("/api/v1/images/{id}/files")),
        ] {
            assert_eq!(file_access(&method, &path), None, "{method} {path}");
        }
    }
}
