use crate::{Error, State as App, browser::Identity, store};
use auth::caller::VerifiedCaller;
use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{HeaderMap, StatusCode, request::Parts},
};
use contracts::platform::{AuditActorKind, EffectiveProjectRole};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use uuid::Uuid;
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
#[must_use]
pub fn consent_exempt(path: &str) -> bool {
    !path.starts_with("/api/v1/")
        || matches!(
            path,
            "/api/v1/me" | "/api/v1/site" | "/api/v1/site/logo" | "/api/v1/policies"
        )
        || path.starts_with("/api/v1/policies/")
}
/// Presence means Supervisor confirmed consent for this issuer and subject.
/// A refusal can race acceptance on any replica, so it is never cached.
pub struct ConsentCache(moka::sync::Cache<Uuid, Instant>);
impl Default for ConsentCache {
    fn default() -> Self {
        Self(moka::sync::Cache::new(65_536))
    }
}
impl ConsentCache {
    async fn accepted(
        &self,
        issuer: &str,
        subject: &str,
        ttl: Duration,
        check: impl Future<Output = Result<bool, Error>>,
    ) -> Result<bool, Error> {
        let key = store::actor_id(issuer, subject);
        if self.0.get(&key).is_some_and(|at| at.elapsed() < ttl) {
            return Ok(true);
        }
        let started = Instant::now();
        let accepted = check.await?;
        if accepted {
            self.0.insert(key, started);
        }
        Ok(accepted)
    }
    pub fn forget(&self, issuer: &str, subject: &str) {
        self.0.invalidate(&store::actor_id(issuer, subject));
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Allow,
    Disabled,
    ConsentRequired,
}
const fn verdict(disabled: bool, accepted: Option<bool>) -> Verdict {
    match (disabled, accepted) {
        (true, _) => Verdict::Disabled,
        (false, Some(false)) => Verdict::ConsentRequired,
        (false, _) => Verdict::Allow,
    }
}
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
        let ttl = Duration::from_secs(u64::from(app.config.consent_cache_seconds));
        Some(app.consent.accepted(issuer, subject, ttl, fetch_consent(app, issuer, subject)).await?)
    };
    match verdict(disabled, accepted) {
        Verdict::Allow => Ok(()),
        Verdict::ConsentRequired => Err(crate::error(StatusCode::FORBIDDEN, "consent_required")),
        Verdict::Disabled => Err(disabled_account(app, identity).await),
    }
}
pub async fn refuse_disabled(app: &App, identity: &Identity) -> Result<(), Error> {
    if disabled_identity(app, identity).await? {
        return Err(disabled_account(app, identity).await);
    }
    Ok(())
}
pub async fn is_disabled(app: &App, identity: &Identity) -> Result<bool, Error> {
    disabled_identity(app, identity).await
}
async fn disabled_identity(app: &App, identity: &Identity) -> Result<bool, Error> {
    let caller = &identity.caller;
    disabled_subject(app, &caller.issuer, &caller.claims.sub, caller.client_id()).await
}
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
#[cfg(test)]
mod consent_tests {
    use super::{ConsentCache, Verdict, store, verdict};
    use std::{future::ready, time::{Duration, Instant}};

    const TTL: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn acceptance_on_another_replica_does_not_leave_a_cached_refusal() {
        let first = ConsentCache::default();
        let second = ConsentCache::default();
        for replica in [&first, &second] {
            assert!(!replica.accepted("issuer", "student", TTL, ready(Ok(false))).await.unwrap());
        }
        first.forget("issuer", "student");
        for replica in [&second, &first] {
            assert!(replica.accepted("issuer", "student", TTL, ready(Ok(true))).await.unwrap());
        }
    }

    #[tokio::test]
    async fn a_late_refusal_denies_its_request_but_cannot_overwrite_new_consent() {
        let cache = ConsentCache::default();
        let (finish, response) = tokio::sync::oneshot::channel();
        let prior = cache.accepted("issuer", "teacher", TTL, async {
            response.await.unwrap()
        });
        let accept = async {
            cache.forget("issuer", "teacher");
            assert!(cache.accepted("issuer", "teacher", TTL, ready(Ok(true))).await.unwrap());
            finish.send(Ok(false)).unwrap();
        };
        let (original, ()) = tokio::join!(biased; prior, accept);
        assert!(!original.unwrap());
        assert!(cache.accepted("issuer", "teacher", TTL, ready(Err(crate::unavailable()))).await.unwrap());
    }

    #[tokio::test]
    async fn approvals_are_isolated_expire_and_never_override_disabled_accounts() {
        let cache = ConsentCache::default();
        assert!(cache.accepted("a", "bc", TTL, ready(Ok(true))).await.unwrap());
        for (issuer, subject) in [("a", "other"), ("other", "bc"), ("ab", "c")] {
            assert!(!cache.accepted(issuer, subject, TTL, ready(Ok(false))).await.unwrap());
        }
        assert_eq!(verdict(true, Some(true)), Verdict::Disabled);
        assert_eq!(verdict(true, None), Verdict::Disabled);
        cache.0.insert(store::actor_id("a", "bc"), Instant::now() - TTL);
        assert!(cache.accepted("a", "bc", TTL, ready(Err(crate::unavailable()))).await.is_err());
        let expired = cache.accepted("a", "bc", TTL, ready(Ok(false))).await.unwrap();
        assert_eq!(verdict(false, Some(expired)), Verdict::ConsentRequired);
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
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionEvent {
    event_id: Uuid,
    at: contracts::UtcTimestamp,
    pub kind: ConnectionKind,
    actor_issuer: String,
    actor_subject: String,
    actor_client_id: String,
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
#[must_use]
pub fn actor_kind(
    app: &App,
    caller: &VerifiedCaller,
    role: Option<EffectiveProjectRole>,
) -> Option<AuditActorKind> {
    if !app.config.interactive(caller.client_id()) {
        return Some(AuditActorKind::Service);
    }
    if caller.platform_admin() {
        return Some(AuditActorKind::PlatformAdmin);
    }
    role.map(|role| match role {
        EffectiveProjectRole::Owner
        | EffectiveProjectRole::Editor
        | EffectiveProjectRole::Viewer => AuditActorKind::User,
        EffectiveProjectRole::OrgAdmin => AuditActorKind::OrgAdmin,
        EffectiveProjectRole::PlatformAdmin => AuditActorKind::PlatformAdmin,
    })
}
pub struct Audit(Arc<Semaphore>);
impl Default for Audit {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(256)))
    }
}
const AUDIT_ATTEMPTS: u32 = 5;
pub async fn audit(app: &Arc<App>, event: ConnectionEvent) {
    // Apply backpressure rather than lose a successful access at the queue limit.
    let Ok(permit) = Arc::clone(&app.audit.0).acquire_owned().await else {
        tracing::warn!(event = "gateway.audit.closed", kind = ?event.kind, event_id = %event.event_id);
        return;
    };
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let _permit = permit;
        let mut delay = Duration::from_secs(1);
        for attempt in 1..=AUDIT_ATTEMPTS {
            match post(&app, &event).await {
                Ok(()) => return,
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
