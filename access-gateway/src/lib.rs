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
    Json, Router,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde_json::json;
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

#[derive(Debug, thiserror::Error)]
#[error("{1}")]
pub struct Error(pub StatusCode, pub &'static str);
impl Error {
    #[must_use]
    pub fn unauthenticated() -> Self {
        Self(StatusCode::UNAUTHORIZED, "unauthenticated")
    }
    #[must_use]
    pub fn unavailable() -> Self {
        Self(StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable")
    }
    #[must_use]
    pub fn invalid() -> Self {
        Self(StatusCode::BAD_REQUEST, "invalid_argument")
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::unavailable()
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = (self.0, Json(json!({"status": self.0.as_u16(), "diagnosticCode": self.1, "detail": self.1, "requestId": uuid::Uuid::now_v7(), "violations": []}))).into_response();
        response.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("application/problem+json"),
        );
        response
    }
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
