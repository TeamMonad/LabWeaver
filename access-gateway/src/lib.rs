//! TLS BFF and streaming gateway. Business authorization remains in each owning service.
#![allow(clippy::missing_errors_doc, missing_docs)]
pub mod browser;
pub mod config;
pub mod console;
pub mod proxy;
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
    /// Personal access token client and access-token cache.
    pub pat: tokens::Pat,
    pub consent: supervisor::ConsentCache,
    pub audit: supervisor::Audit,
    pub ws_tls: Arc<rustls::ClientConfig>,
}

pub use persistence::HttpError as Error;
/// 503 `cluster_unavailable`: a gateway dependency (database, identity provider,
/// owning service) did not answer; the gateway never names which one to the browser.
#[must_use]
pub fn unavailable() -> Error {
    Error::unavailable("Gateway dependency unavailable")
}
/// 400 `invalid_argument`: the gateway never echoes what it could not parse.
#[must_use]
pub fn invalid() -> Error {
    Error::invalid("Request is invalid")
}
/// A gateway-decided answer whose detail is the diagnostic itself.
#[must_use]
pub fn error(status: StatusCode, code: &'static str) -> Error {
    Error::new(status, code, code)
}

pub fn router(state: Arc<State>) -> Router {
    Router::new()
        .route("/auth/login", get(browser::login))
        .route("/auth/callback", get(browser::callback))
        .route("/auth/logout", post(browser::logout))
        .route("/api/v1/auth/session", get(browser::session))
        .route("/api/v1/auth/csrf", get(browser::csrf))
        // Served here before route matching: Supervisor owns the `/api/v1/me` prefix.
        .route("/api/v1/me/tokens", get(tokens::list).post(tokens::create))
        .route("/api/v1/me/tokens/{id}", delete(tokens::delete))
        .route("/api/v1/me/tokens/{id}/reveal", post(tokens::reveal))
        .route("/auth/tokens/callback", get(tokens::callback))
        .route("/api/v1/terminals/{id}/connect", post(terminal::handoff))
        .route("/connect/terminals/{id}", get(terminal::connect))
        .route("/api/v1/consoles/{id}/connect", post(console::handoff))
        .route("/connect/consoles/{id}", get(console::connect))
        .route("/connect/tunnels/{id}", get(tunnel::connect))
        .fallback(proxy::forward)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            browser::isolate_host,
        ))
        .with_state(state)
}
