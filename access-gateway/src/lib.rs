pub mod browser;
pub mod config;
pub mod console;
pub mod proxy;
pub mod proxy_protocol;
pub mod relay;
pub mod store;
pub mod supervisor;
pub mod terminal;
pub mod tokens;
pub mod tunnel;
use auth::{KeyRing, OidcProvider, ServiceTokenClient, caller::CallerTokenVerifier};
use axum::{
    Router,
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post},
};
use std::sync::Arc;
pub struct State {
    pub config: config::Config,
    pub pool: sqlx::PgPool,
    pub keys: KeyRing,
    pub provider: OidcProvider,
    pub callers: CallerTokenVerifier,
    pub tokens: ServiceTokenClient,
    pub http: reqwest::Client,
    pub web_http: reqwest::Client,
    pub pat: tokens::Pat,
    pub consent: supervisor::ConsentCache,
    pub audit: supervisor::Audit,
    pub ws_tls: Arc<rustls::ClientConfig>,
}
pub use persistence::HttpError as Error;
#[must_use]
pub fn unavailable() -> Error {
    Error::unavailable("A platform dependency is temporarily unavailable; retry shortly")
}
#[must_use]
pub fn invalid() -> Error {
    Error::invalid("Request is invalid")
}
#[must_use]
pub fn error(status: StatusCode, code: &'static str) -> Error {
    let detail = match code {
        "unauthenticated" => "Sign in again or present a valid access token",
        "token_expired" => "The personal access token has expired; create a new one",
        "account_disabled" => "This account is disabled; contact a platform administrator",
        "forbidden" => "The caller is not allowed to perform this action",
        "consent_required" => {
            "Accept the current terms of service and privacy policy before using the platform"
        }
        "LW_AUTH_CSRF_REJECTED" => {
            "The request lacks a valid CSRF token for this browser session; reload the page"
        }
        "not_found" => "The requested object or route was not found",
        "method_not_allowed" => "This HTTP method is not allowed on this path",
        "invalid_argument" => "The request is malformed or has invalid parameters",
        "cluster_unavailable" => "A platform dependency is temporarily unavailable; retry shortly",
        _ => status.canonical_reason().unwrap_or("Request failed"),
    };
    Error::new(status, code, detail)
}
pub struct Checked<E>(pub E);
impl<S, E> axum::extract::FromRequestParts<S> for Checked<E>
where
    S: Send + Sync,
    E: axum::extract::FromRequestParts<S>,
    E::Rejection: IntoResponse,
{
    type Rejection = Error;
    async fn from_request_parts(
        parts: &mut http::request::Parts,
        state: &S,
    ) -> Result<Self, Error> {
        E::from_request_parts(parts, state)
            .await
            .map(Self)
            .map_err(|rejection| {
                let status = rejection.into_response().status();
                let code = if status == StatusCode::METHOD_NOT_ALLOWED {
                    "method_not_allowed"
                } else if status.is_server_error() {
                    "cluster_unavailable"
                } else {
                    "invalid_argument"
                };
                error(status, code)
            })
    }
}
async fn method_not_allowed() -> Error {
    error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
}
pub fn router(state: Arc<State>) -> Router {
    Router::new()
        .route("/auth/login", get(browser::login))
        .route("/auth/callback", get(browser::callback))
        .route("/auth/logout", post(browser::logout))
        .route("/api/v1/auth/session", get(browser::session))
        .route("/api/v1/auth/csrf", get(browser::csrf))
        .route("/api/v1/me/tokens", get(tokens::list).post(tokens::create))
        .route("/api/v1/me/tokens/{id}", delete(tokens::delete))
        .route("/api/v1/me/tokens/{id}/reveal", post(tokens::reveal))
        .route("/auth/tokens/callback", get(tokens::callback))
        .route("/api/v1/terminals/{id}/connect", post(terminal::handoff))
        .route("/connect/terminals/{id}", get(terminal::connect))
        .route("/api/v1/consoles/{id}/connect", post(console::handoff))
        .route("/connect/consoles/{id}", get(console::connect))
        .route("/connect/tunnels/{id}", get(tunnel::connect))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(proxy::forward)
        .layer({
            use tower_http::compression::{CompressionLayer, DefaultPredicate, Predicate};
            let predicate = DefaultPredicate::new().and(
                |status: StatusCode, _ver: http::Version, headers: &http::HeaderMap, _ext: &http::Extensions| {
                    !status.is_informational()
                        && !headers.contains_key(http::header::UPGRADE)
                        && !headers.contains_key(http::header::CONTENT_RANGE)
                },
            );
            CompressionLayer::new().compress_when(predicate)
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            browser::isolate_host,
        ))
        .with_state(state)
}
