//! Personal access tokens: an offline `labweaver-pat` Keycloak grant held encrypted by
//! the gateway behind an opaque `lwpat_` secret that is shown exactly once. Requests
//! carrying the secret are forwarded with a fresh Keycloak access token, so owning
//! services keep verifying only Keycloak JWTs.
use crate::{
    Checked, Error, State as App,
    browser::{self, Identity},
    store::{self, Transaction},
    supervisor,
};
use auth::{
    OidcProvider, OidcProviderError, OidcTransaction, ServiceAuthError, caller::VerifiedCaller,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use contracts::auth::{
    PersonalTokenAuthorization, PersonalTokenCreate, PersonalTokenList, PersonalTokenSecret,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use uuid::Uuid;

pub const PREFIX: &str = "lwpat_";
const MAX_DAYS: u32 = 90;
const MAX_ACTIVE: i64 = 50;
/// An access token is reused until this many seconds before its expiry.
const REFRESH_MARGIN: i64 = 30;
const PATH: &str = "/api/v1/me/tokens";

struct Cached {
    token: String,
    caller: VerifiedCaller,
    refresh_at: i64,
}
/// The `labweaver-pat` client and per-replica access tokens of presented secrets.
pub struct Pat {
    pub provider: OidcProvider,
    cache: Mutex<HashMap<Uuid, Cached>>,
}
impl Pat {
    pub fn new(
        provider: &OidcProvider,
        config: &crate::config::Config,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            provider: provider.public_client(
                config.pat_client_id.clone(),
                &config.portal_origin.join("auth/tokens/callback")?,
                vec!["offline_access".into()],
            ),
            cache: Mutex::default(),
        })
    }
    fn cached(&self, id: Uuid, now: i64) -> Option<Identity> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .filter(|c| c.refresh_at > now)
            .map(|c| Identity {
                caller: c.caller.clone(),
                token: c.token.clone(),
                session: None,
            })
    }
    fn remember(&self, id: Uuid, identity: &Identity, now: i64) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= 4096 {
            cache.retain(|_, c| c.refresh_at > now);
        }
        cache.insert(
            id,
            Cached {
                token: identity.token.clone(),
                caller: identity.caller.clone(),
                refresh_at: identity.caller.claims.exp - REFRESH_MARGIN,
            },
        );
    }
    fn forget(&self, id: Uuid) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }
    /// Drops every cached access token of a subject (its account was disabled).
    pub fn forget_subject(&self, issuer: &str, subject: &str) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, c| c.caller.issuer != issuer || c.caller.claims.sub != subject);
    }
}

/// `Authorization: Bearer lwpat_...`: unknown or revoked → 401, expired → 401
/// `token_expired`; a refused refresh → 401 `account_disabled` while the owner's
/// account is disabled (the token is kept for that answer), otherwise it revokes the
/// token → 401 `unauthenticated`. Disabling an account ends its offline sessions, so a
/// token of a re-enabled account is revoked on first use. Provider/JWKS trouble → 503.
pub async fn authenticate(app: &App, secret: &str) -> Result<Identity, Error> {
    let found = store::personal_token(&app.pool, &app.keys, secret)
        .await?
        .filter(|t| !t.revoked)
        .ok_or_else(Error::unauthenticated)?;
    if found.expired {
        return Err(crate::error(StatusCode::UNAUTHORIZED, "token_expired"));
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if let Some(identity) = app.pat.cached(found.id, now) {
        return Ok(identity);
    }
    let refresh = found
        .refresh
        .as_deref()
        .ok_or_else(Error::unauthenticated)?;
    let refused = |class: &'static str| {
        tracing::warn!(event = "gateway.pat.refresh_failed", class, token_id = %found.id);
    };
    let tokens = match tokio::time::timeout(
        Duration::from_secs(10),
        app.pat.provider.refresh_browser_tokens(refresh, &app.http),
    )
    .await
    {
        Ok(Ok(tokens)) => tokens,
        Ok(Err(OidcProviderError::RefreshRejected)) => {
            if store::account_disabled(&app.pool, &found.issuer, &found.subject).await? {
                refused("account_disabled");
                return Err(crate::error(StatusCode::UNAUTHORIZED, "account_disabled"));
            }
            refused("rejected");
            store::revoke_personal_token(&app.pool, found.id).await?;
            return Err(Error::unauthenticated());
        }
        _ => {
            refused("transient");
            return Err(crate::unavailable());
        }
    };
    let caller = match app
        .callers
        .authenticate(&browser::bearer(&tokens.access_token)?)
        .await
    {
        Ok(caller) => caller,
        Err(ServiceAuthError::JwksUnavailable) => {
            refused("transient");
            return Err(crate::unavailable());
        }
        Err(_) => {
            refused("rejected");
            return Err(Error::unauthenticated());
        }
    };
    if caller.issuer != found.issuer
        || caller.claims.sub != found.subject
        || caller.client_id() != app.config.pat_client_id
    {
        refused("identity_mismatch");
        store::revoke_personal_token(&app.pool, found.id).await?;
        return Err(Error::unauthenticated());
    }
    if let Some(rotated) = tokens.refresh_token.as_deref().filter(|r| *r != refresh) {
        store::save_personal_refresh(&app.pool, &app.keys, found.id, rotated).await?;
    }
    let identity = Identity {
        caller,
        token: tokens.access_token,
        session: None,
    };
    app.pat.remember(found.id, &identity, now);
    Ok(identity)
}

/// Persisted grant in progress: bound to the initiating browser session's subject.
#[derive(Serialize, Deserialize)]
pub struct PatTransaction {
    oidc: OidcTransaction,
    issuer: String,
    subject: String,
    name: String,
    days: u32,
}
impl Transaction for PatTransaction {
    const PURPOSE: &'static str = "personal_token";
    fn oidc(&self) -> &OidcTransaction {
        &self.oidc
    }
}
fn transaction_cookie(state: &str) -> Result<String, Error> {
    browser::transaction_cookie(state).map(|name| name.replacen("_oidc_", "_pat_", 1))
}

/// Interactive user identities only; service clients have no personal tokens.
async fn user(app: &App, headers: &HeaderMap, method: &Method) -> Result<Identity, Error> {
    let identity = browser::authenticate(app, headers, method).await?;
    if !app.config.interactive(identity.caller.client_id()) {
        return Err(Error::forbidden());
    }
    supervisor::require_consent(app, PATH, &identity).await?;
    Ok(identity)
}

/// `GET /api/v1/me/tokens`.
pub async fn list(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<PersonalTokenList>, Error> {
    let identity = user(&app, &headers, &Method::GET).await?;
    Ok(Json(PersonalTokenList {
        items: store::list_personal_tokens(
            &app.pool,
            &identity.caller.issuer,
            &identity.caller.claims.sub,
        )
        .await?,
    }))
}

/// `POST /api/v1/me/tokens`: browser sessions only (CSRF); starts the offline grant.
pub async fn create(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: Result<Json<PersonalTokenCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Error> {
    let identity = user(&app, &headers, &Method::POST).await?;
    if identity.session.is_none() {
        return Err(Error::forbidden());
    }
    let Json(body) = body.map_err(|_| crate::invalid())?;
    let name = body.name.trim();
    if name.is_empty()
        || name.chars().count() > 120
        || name.chars().any(char::is_control)
        || !(1..=MAX_DAYS).contains(&body.expires_in_days)
    {
        return Err(crate::invalid());
    }
    let (issuer, subject) = (&identity.caller.issuer, &identity.caller.claims.sub);
    if store::active_personal_tokens(&app.pool, issuer, subject).await? >= MAX_ACTIVE {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "quota_exceeded",
            "Too many active personal access tokens; revoke one first",
        ));
    }
    let transaction = PatTransaction {
        oidc: OidcTransaction::generate().map_err(|_| crate::unavailable())?,
        issuer: issuer.clone(),
        subject: subject.clone(),
        name: name.to_owned(),
        days: body.expires_in_days,
    };
    let url = app
        .pat
        .provider
        .authorization_url(&transaction.oidc)
        .map_err(|_| crate::unavailable())?;
    store::save_transaction(&app.pool, &app.keys, &transaction).await?;
    let mut response = Json(PersonalTokenAuthorization {
        authorization_url: url.into(),
    })
    .into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        browser::cookie(
            &transaction_cookie(&transaction.oidc.state)?,
            &transaction.oidc.browser_binding,
            300,
        )?,
    );
    Ok(response)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    state: String,
    code: Option<String>,
    error: Option<String>,
}
/// `GET /auth/tokens/callback`: completes the grant for the same browser session and
/// subject, then redirects to `/account/tokens?created=<id>` (or `?error=<code>`).
pub async fn callback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Checked(Query(query)): Checked<Query<CallbackQuery>>,
) -> Result<Response, Error> {
    let name = transaction_cookie(&query.state)?;
    let target = match complete(&app, &headers, &query, &name).await {
        Ok(id) => format!("account/tokens?created={id}"),
        Err(error) => format!("account/tokens?error={}", error.code),
    };
    let target = app
        .config
        .portal_origin
        .join(&target)
        .map_err(|_| crate::unavailable())?;
    let mut response = Redirect::to(target.as_str()).into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, browser::cookie(&name, "", 0)?);
    Ok(response)
}
async fn complete(
    app: &App,
    headers: &HeaderMap,
    query: &CallbackQuery,
    name: &str,
) -> Result<Uuid, Error> {
    let transaction: PatTransaction = store::consume_transaction(
        &app.pool,
        &app.keys,
        &query.state,
        browser::cookie_value(headers, name)?,
    )
    .await?;
    let session = browser::authenticate(app, headers, &Method::GET).await?;
    if session.session.is_none()
        || session.caller.issuer != transaction.issuer
        || session.caller.claims.sub != transaction.subject
    {
        return Err(Error::unauthenticated());
    }
    if query.error.is_some() {
        return Err(Error::forbidden());
    }
    let code = query
        .code
        .as_ref()
        .filter(|s| !s.is_empty())
        .ok_or_else(Error::unauthenticated)?;
    let (identity, tokens) = tokio::time::timeout(
        Duration::from_secs(10),
        app.pat
            .provider
            .exchange_code_with_tokens(code.clone(), &transaction.oidc, &app.http),
    )
    .await
    .map_err(|_| crate::unavailable())?
    .map_err(|_| Error::unauthenticated())?;
    let caller = app
        .callers
        .authenticate(&browser::bearer(&tokens.access_token)?)
        .await
        .map_err(|_| Error::unauthenticated())?;
    if caller.issuer != transaction.issuer
        || caller.claims.sub != transaction.subject
        || identity.subject != transaction.subject
        || caller.client_id() != app.config.pat_client_id
    {
        return Err(Error::unauthenticated());
    }
    let refresh = tokens
        .refresh_token
        .as_deref()
        .ok_or_else(Error::unauthenticated)?;
    let secret = format!("{PREFIX}{}", store::random()?);
    store::create_personal_token(
        &app.pool,
        &app.keys,
        store::NewPersonalToken {
            issuer: &transaction.issuer,
            subject: &transaction.subject,
            name: &transaction.name,
            days: transaction.days,
            refresh,
            secret: &secret,
        },
    )
    .await
}

/// `POST /api/v1/me/tokens/{id}/reveal`: the secret, once, to the creating browser user.
pub async fn reveal(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
) -> Result<Json<PersonalTokenSecret>, Error> {
    let identity = user(&app, &headers, &Method::POST).await?;
    if identity.session.is_none() {
        return Err(Error::forbidden());
    }
    let token = store::reveal_personal_token(
        &app.pool,
        &app.keys,
        id,
        &identity.caller.issuer,
        &identity.caller.claims.sub,
    )
    .await?;
    Ok(Json(PersonalTokenSecret { id, token }))
}

/// `DELETE /api/v1/me/tokens/{id}`: refused at once; the Keycloak offline credential is
/// revoked now or, if Keycloak is unreachable, by the worker.
pub async fn delete(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
) -> Result<StatusCode, Error> {
    let identity = user(&app, &headers, &Method::DELETE).await?;
    let refresh = store::revoke_owned_personal_token(
        &app.pool,
        &app.keys,
        id,
        &identity.caller.issuer,
        &identity.caller.claims.sub,
    )
    .await?
    .ok_or_else(Error::not_found)?;
    app.pat.forget(id);
    if let Some(refresh) = refresh {
        revoke_at_provider(&app, id, &refresh).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn revoke_at_provider(app: &App, id: Uuid, refresh: &str) -> Result<(), Error> {
    let revoked = tokio::time::timeout(
        Duration::from_secs(10),
        app.pat.provider.revoke_refresh_token(refresh, &app.http),
    )
    .await;
    if let Ok(Ok(())) = revoked {
        return store::forget_personal_refresh(&app.pool, id).await;
    }
    tracing::warn!(event = "gateway.pat.provider_revocation_failed", token_id = %id);
    Ok(())
}

/// Worker: revokes the Keycloak credential of revoked and expired tokens.
pub async fn revoke_due(app: &App) -> Result<(), Error> {
    for (id, refresh) in store::pending_provider_revocations(&app.pool, &app.keys).await? {
        store::revoke_personal_token(&app.pool, id).await?;
        app.pat.forget(id);
        revoke_at_provider(app, id, &refresh).await?;
    }
    Ok(())
}
