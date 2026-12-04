//! Port of browser-bound one-time PKCE login, synchronizer CSRF and session rotation.
use crate::{
    Checked, Error, State as App,
    store::{self, Session},
    supervisor,
};
use auth::{
    CsrfToken, OidcProviderError, OidcTransaction, ServiceAuthError, caller::VerifiedCaller,
    provider::BrowserTokens,
};
use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};

pub const SESSION_COOKIE: &str = "__Host-labweaver_session";
pub fn cookie(name: &str, value: &str, ttl: u32) -> Result<HeaderValue, Error> {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={ttl}"
    ))
    .map_err(|_| crate::invalid())
}
pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, Error> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        for part in value
            .to_str()
            .map_err(|_| Error::unauthenticated())?
            .split(';')
        {
            if let Some((key, value)) = part.trim().split_once('=')
                && key == name
            {
                if found.is_some() || value.is_empty() {
                    return Err(Error::unauthenticated());
                }
                found = Some(value);
            }
        }
    }
    found.ok_or_else(Error::unauthenticated)
}
pub fn require_origin(app: &App, headers: &HeaderMap) -> Result<(), Error> {
    if headers.get_all(header::ORIGIN).iter().count() != 1
        || headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            != Some(
                app.config
                    .portal_origin
                    .origin()
                    .ascii_serialization()
                    .as_str(),
            )
    {
        return Err(crate::error(StatusCode::FORBIDDEN, "LW_AUTH_CSRF_REJECTED"));
    }
    Ok(())
}
pub fn require_csrf(app: &App, headers: &HeaderMap, session: &Session) -> Result<(), Error> {
    require_origin(app, headers)?;
    if headers.get_all("x-csrf-token").iter().count() != 1 {
        return Err(crate::error(StatusCode::FORBIDDEN, "LW_AUTH_CSRF_REJECTED"));
    }
    auth::verify_csrf_token(
        &CsrfToken::from_secret(session.secrets.csrf.clone()),
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()),
    )
    .map_err(|_| crate::error(StatusCode::FORBIDDEN, "LW_AUTH_CSRF_REJECTED"))
}
pub struct Identity {
    pub caller: VerifiedCaller,
    pub token: String,
    pub session: Option<Session>,
}
pub fn bearer(token: &str) -> Result<HeaderMap, Error> {
    let mut headers = HeaderMap::new();
    let mut value =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Error::unauthenticated())?;
    value.set_sensitive(true);
    headers.insert(header::AUTHORIZATION, value);
    Ok(headers)
}
pub async fn authenticate(
    app: &App,
    headers: &HeaderMap,
    method: &Method,
) -> Result<Identity, Error> {
    if headers.contains_key(header::AUTHORIZATION) {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let token = match (values.next(), values.next()) {
            (Some(value), None) => value
                .to_str()
                .ok()
                .and_then(|v| v.strip_prefix("Bearer "))
                .filter(|v| !v.is_empty()),
            _ => None,
        }
        .ok_or_else(Error::unauthenticated)?;
        // Personal access token: exchanged here for a Keycloak access token.
        if token.starts_with(crate::tokens::PREFIX) {
            return crate::tokens::authenticate(app, token).await;
        }
        let caller = app
            .callers
            .authenticate(headers)
            .await
            .map_err(|_| Error::unauthenticated())?;
        return Ok(Identity {
            caller,
            token: token.to_owned(),
            session: None,
        });
    }
    let secret = cookie_value(headers, SESSION_COOKIE)?;
    for _ in 0..200 {
        let mut session = match store::load_session(
            &app.pool,
            &app.keys,
            secret,
            app.config.session_idle_seconds,
        )
        .await
        {
            Ok(session) => session,
            // The row exists but is no longer live (a concurrent request already revoked
            // it): the account behind it decides the answer, not the missing credential.
            Err(error) if error.status == StatusCode::UNAUTHORIZED => {
                return Err(ended_session(app, secret).await?);
            }
            Err(error) => return Err(error),
        };
        if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            require_csrf(app, headers, &session)?;
        }
        if let Ok(caller) = app
            .callers
            .authenticate(&bearer(&session.secrets.tokens.access_token)?)
            .await
        {
            if caller.issuer != session.issuer
                || caller.claims.sub != session.subject
                || caller.client_id() != session.client_id
            {
                return Err(Error::unauthenticated());
            }
            return Ok(Identity {
                token: session.secrets.tokens.access_token.clone(),
                caller,
                session: Some(session),
            });
        }
        if !store::claim_refresh(&app.pool, &session).await? {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        let session_id = session.id;
        return match refresh_tokens(app, &session).await {
            Ok((tokens, caller)) => {
                session.secrets.tokens = tokens;
                store::save_tokens(&app.pool, &app.keys, &session).await?;
                Ok(Identity {
                    token: session.secrets.tokens.access_token.clone(),
                    caller,
                    session: Some(session),
                })
            }
            Err(failure) => {
                tracing::warn!(
                    event = "gateway.session.refresh_failed",
                    class = failure.class()
                );
                if failure == RefreshFailure::Transient {
                    store::release_refresh(&app.pool, session_id).await?;
                    Err(crate::unavailable())
                } else {
                    // A definitive refusal is about the provider credential; the account
                    // behind the session still decides which 401 the browser is told.
                    store::revoke(&app.pool, session_id).await?;
                    Err(ended_session(app, secret).await?)
                }
            }
        };
    }
    Err(crate::unavailable())
}

/// The answer for a browser session that is no longer live: the credential stays dead
/// (`unauthenticated`), except that an account still listed as disabled keeps
/// `account_disabled`, which is the fact the browser needs for as long as the disable
/// lasts. Once the account is active again the ended session is only `unauthenticated`.
async fn ended_session(app: &App, secret: &str) -> Result<Error, Error> {
    let Some((issuer, subject, client)) = store::ended_session(&app.pool, secret).await? else {
        return Ok(Error::unauthenticated());
    };
    if !app.config.interactive(&client)
        || !store::account_disabled(&app.pool, &issuer, &subject).await?
    {
        return Ok(Error::unauthenticated());
    }
    app.pat.forget_subject(&issuer, &subject);
    tracing::warn!(
        event = "gateway.account_disabled",
        actor_id = %store::actor_id(&issuer, &subject),
        session = "ended"
    );
    Ok(crate::error(StatusCode::UNAUTHORIZED, "account_disabled"))
}

/// Why a browser session could not be refreshed. Only a definitive provider verdict
/// or an identity change ends the session; anything else leaves it to retry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshFailure {
    /// The provider refused the refresh credential or issued an unacceptable token.
    Rejected,
    /// Provider, network or JWKS trouble; the session stays valid.
    Transient,
    /// The refreshed token belongs to another issuer, subject or client.
    IdentityMismatch,
}
impl RefreshFailure {
    fn class(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Transient => "transient",
            Self::IdentityMismatch => "identity_mismatch",
        }
    }
}

async fn refresh_tokens(
    app: &App,
    session: &Session,
) -> Result<(BrowserTokens, VerifiedCaller), RefreshFailure> {
    let refresh = session
        .secrets
        .tokens
        .refresh_token
        .as_deref()
        .ok_or(RefreshFailure::Rejected)?;
    let mut tokens = tokio::time::timeout(
        Duration::from_secs(10),
        app.provider.refresh_browser_tokens(refresh, &app.http),
    )
    .await
    .map_err(|_| RefreshFailure::Transient)?
    .map_err(|error| match error {
        OidcProviderError::RefreshRejected => RefreshFailure::Rejected,
        _ => RefreshFailure::Transient,
    })?;
    let caller = app
        .callers
        .authenticate(&bearer(&tokens.access_token).map_err(|_| RefreshFailure::Rejected)?)
        .await
        .map_err(|error| match error {
            ServiceAuthError::JwksUnavailable => RefreshFailure::Transient,
            _ => RefreshFailure::Rejected,
        })?;
    if caller.issuer != session.issuer
        || caller.claims.sub != session.subject
        || caller.client_id() != session.client_id
    {
        return Err(RefreshFailure::IdentityMismatch);
    }
    if tokens.refresh_token.is_none() {
        tokens.refresh_token = session.secrets.tokens.refresh_token.clone();
    }
    Ok((tokens, caller))
}

#[derive(Deserialize)]
pub struct LoginQuery {
    return_to: Option<String>,
}
fn return_url(app: &App, path: Option<&str>) -> Result<url::Url, Error> {
    let path = path.unwrap_or("/");
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(crate::invalid());
    }
    let url = app
        .config
        .portal_origin
        .join(path)
        .map_err(|_| crate::invalid())?;
    if url.origin() != app.config.portal_origin.origin() {
        return Err(crate::invalid());
    }
    Ok(url)
}
pub(crate) fn transaction_cookie(state: &str) -> Result<String, Error> {
    if state.len() != 64
        || !state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::unauthenticated());
    }
    Ok(format!("__Host-labweaver_oidc_{}", store::digest(state)))
}
pub async fn login(
    State(app): State<Arc<App>>,
    Checked(Query(query)): Checked<Query<LoginQuery>>,
) -> Result<Response, Error> {
    return_url(&app, query.return_to.as_deref())?;
    let mut transaction = OidcTransaction::generate().map_err(|_| crate::unavailable())?;
    transaction.return_to = query.return_to;
    let url = app
        .provider
        .authorization_url(&transaction)
        .map_err(|_| crate::unavailable())?;
    store::save_transaction(&app.pool, &app.keys, &transaction).await?;
    let mut response = Redirect::temporary(url.as_str()).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        cookie(
            &transaction_cookie(&transaction.state)?,
            &transaction.browser_binding,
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
pub async fn callback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Checked(Query(query)): Checked<Query<CallbackQuery>>,
) -> Result<Response, Error> {
    let name = transaction_cookie(&query.state)?;
    let result = complete_login(&app, &headers, &query, &name).await;
    let mut response = result.into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, cookie(&name, "", 0)?);
    Ok(response)
}
async fn complete_login(
    app: &App,
    headers: &HeaderMap,
    query: &CallbackQuery,
    name: &str,
) -> Result<Response, Error> {
    let transaction: OidcTransaction = store::consume_transaction(
        &app.pool,
        &app.keys,
        &query.state,
        cookie_value(headers, name)?,
    )
    .await?;
    if query.error.is_some() {
        return Err(Error::unauthenticated());
    }
    let code = query
        .code
        .as_ref()
        .filter(|s| !s.is_empty())
        .ok_or_else(Error::unauthenticated)?;
    let (identity, tokens) = tokio::time::timeout(
        Duration::from_secs(10),
        app.provider
            .exchange_code_with_tokens(code.clone(), &transaction, &app.http),
    )
    .await
    .map_err(|_| crate::unavailable())?
    .map_err(|_| Error::unauthenticated())?;
    let caller = app
        .callers
        .authenticate(&bearer(&tokens.access_token)?)
        .await
        .map_err(|_| Error::unauthenticated())?;
    if caller.claims.sub != identity.subject || caller.client_id() != app.config.browser_client_id {
        return Err(Error::unauthenticated());
    }
    let secret = store::create_session(
        &app.pool,
        &app.keys,
        store::NewSession {
            issuer: &caller.issuer,
            subject: &identity.subject,
            client: caller.client_id(),
            sid: identity.sid.as_deref(),
            ttl: app.config.session_ttl_seconds,
            idle: app.config.session_idle_seconds,
            secrets: store::Secrets {
                tokens,
                csrf: store::random()?,
                logout_hint: identity.logout_hint,
            },
        },
    )
    .await?;
    // Rotation never leaves the previous browser session active.
    if let Ok(old) = cookie_value(headers, SESSION_COOKIE)
        && let Ok(session) =
            store::load_session(&app.pool, &app.keys, old, app.config.session_idle_seconds).await
    {
        store::revoke(&app.pool, session.id).await?;
    }
    let mut response =
        Redirect::temporary(return_url(app, transaction.return_to.as_deref())?.as_str())
            .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie(SESSION_COOKIE, &secret, app.config.session_ttl_seconds)?,
    );
    Ok(response)
}
fn timestamp(value: time::OffsetDateTime) -> Result<String, Error> {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| crate::unavailable())
}
pub async fn session(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Error> {
    let identity = authenticate(&app, &headers, &Method::GET).await?;
    // The gateway's own auth routes never reach the consent gate, but a disabled
    // account is refused here too: every `/api/v1/*` answer names the disable.
    supervisor::refuse_disabled(&app, &identity).await?;
    let expires = identity.session.as_ref().map_or_else(
        || {
            time::OffsetDateTime::from_unix_timestamp(identity.caller.claims.exp)
                .map_err(|_| Error::unauthenticated())
        },
        |s| Ok(s.expires_at),
    )?;
    let actor = store::actor_id(&identity.caller.issuer, &identity.caller.claims.sub);
    let roles = if identity.caller.platform_admin() {
        vec!["platform_admin"]
    } else {
        vec![]
    };
    Ok(Json(
        json!({"actor":{"actorId":actor,"roles":roles,"expiresAt":timestamp(expires)?},"authorizationRevision":1,"scopes":[{"kind":"global"}],"expiresAt":timestamp(expires)?}),
    ))
}
pub async fn csrf(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Error> {
    let identity = authenticate(&app, &headers, &Method::GET).await?;
    supervisor::refuse_disabled(&app, &identity).await?;
    let session = identity.session.ok_or_else(Error::unauthenticated)?;
    Ok(Json(
        json!({"actorId":session.actor_id,"csrfToken":session.secrets.csrf,"expiresAt":timestamp(session.expires_at)?}),
    ))
}
pub async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Error> {
    let identity = authenticate(&app, &headers, &Method::POST).await?;
    let session = identity.session.ok_or_else(Error::unauthenticated)?;
    let url = app
        .provider
        .logout_url(
            &session.secrets.logout_hint,
            app.config.portal_origin.as_str(),
        )
        .map_err(|_| crate::unavailable())?;
    store::revoke(&app.pool, session.id).await?;
    let mut response = Json(json!({"logoutUrl":url.as_str()})).into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie(SESSION_COOKIE, "", 0)?);
    Ok(response)
}
/// The request's target authority: HTTP/2 carries it as `:authority`, which hyper
/// exposes only as the URI authority (no `Host` header); HTTP/1.1 uses `Host`.
#[must_use]
pub fn request_authority(request: &Request<Body>) -> Option<http::uri::Authority> {
    request.uri().authority().cloned().or_else(|| {
        request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<http::uri::Authority>().ok())
    })
}
pub async fn isolate_host(
    State(app): State<Arc<App>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let expected = app.config.portal_origin.host_str().unwrap_or("");
    let host = request_authority(&request);
    if host.as_ref().is_none_or(|h| {
        !h.host().eq_ignore_ascii_case(expected)
            || h.port_u16().unwrap_or(443)
                != app
                    .config
                    .portal_origin
                    .port_or_known_default()
                    .unwrap_or(443)
    }) {
        return Error::not_found().into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_comes_from_h2_uri_or_http1_host() -> Result<(), http::Error> {
        let h2 = Request::builder()
            .version(http::Version::HTTP_2)
            .uri("https://dev.example.org/runtime-config.json")
            .body(Body::empty())?;
        assert_eq!(
            request_authority(&h2).map(|a| a.to_string()),
            Some("dev.example.org".into())
        );
        let h1 = Request::builder()
            .uri("/runtime-config.json")
            .header(header::HOST, "dev.example.org:8443")
            .body(Body::empty())?;
        assert_eq!(
            request_authority(&h1).map(|a| a.to_string()),
            Some("dev.example.org:8443".into())
        );
        let none = Request::builder().uri("/x").body(Body::empty())?;
        assert!(request_authority(&none).is_none());
        Ok(())
    }
}
