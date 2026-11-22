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
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use contracts::{DiagnosticCode, ProblemDetails};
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
    /// Client-safe explanation for each gateway-generated diagnostic.
    fn detail(&self) -> &'static str {
        match self.1 {
            "unauthenticated" => "Sign in again or present a valid access token",
            "token_expired" => "The personal access token has expired; create a new one",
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
            "quota_exceeded" => {
                "The active personal access token limit is reached; revoke an unused token first"
            }
            "cluster_unavailable" => {
                "A platform dependency is temporarily unavailable; retry shortly"
            }
            _ => self.0.canonical_reason().unwrap_or("Request failed"),
        }
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::unavailable()
    }
}
/// Extractor adapter: an axum `Path`/`Query`/`WebSocketUpgrade` rejection becomes a
/// gateway problem with the rejection's status instead of axum's plain-text body.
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
                Error(status, code)
            })
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let request_id = uuid::Uuid::now_v7().to_string();
        let problem = ProblemDetails {
            problem_type: format!("urn:labweaver:problem:{}", self.1),
            title: self.1.into(),
            status: self.0.as_u16(),
            detail: self.detail().into(),
            instance: format!("urn:labweaver:request:{request_id}"),
            diagnostic_code: DiagnosticCode::registered(self.1),
            request_id,
            trace_id: None,
            retryable: self.0.is_server_error(),
            violations: Vec::new(),
        };
        (
            self.0,
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(problem),
        )
            .into_response()
    }
}

async fn method_not_allowed() -> Error {
    Error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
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
        // axum still adds the `Allow` header to this response.
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(proxy::forward)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            browser::isolate_host,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::Path,
        http::Request,
    };
    use tower::ServiceExt;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    async fn problem(response: Response) -> TestResult<(StatusCode, String, serde_json::Value)> {
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .ok_or("content-type missing")?
            .to_str()?
            .to_owned();
        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        Ok((status, content_type, serde_json::from_slice(&body)?))
    }

    #[tokio::test]
    async fn every_gateway_error_is_a_full_problem() -> TestResult {
        for (status, code) in [
            (StatusCode::UNAUTHORIZED, "unauthenticated"),
            (StatusCode::UNAUTHORIZED, "token_expired"),
            (StatusCode::FORBIDDEN, "forbidden"),
            (StatusCode::FORBIDDEN, "consent_required"),
            (StatusCode::FORBIDDEN, "LW_AUTH_CSRF_REJECTED"),
            (StatusCode::NOT_FOUND, "not_found"),
            (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            (StatusCode::BAD_REQUEST, "invalid_argument"),
            (StatusCode::CONFLICT, "quota_exceeded"),
            (StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable"),
        ] {
            assert!(DiagnosticCode::parse(code).is_ok(), "{code} is registered");
            let error = Error(status, code);
            let detail = error.detail();
            let (actual, content_type, body) = problem(error.into_response()).await?;
            assert_eq!(actual, status);
            assert_eq!(content_type, "application/problem+json");
            assert_eq!(body["type"], format!("urn:labweaver:problem:{code}"));
            assert_eq!(body["title"], code);
            assert_eq!(body["status"], status.as_u16());
            assert_eq!(body["diagnosticCode"], code);
            assert_eq!(body["detail"], detail);
            assert_ne!(detail, code, "{code} needs human text");
            assert_ne!(Some(detail), status.canonical_reason(), "{code}");
            let request_id = body["requestId"].as_str().ok_or("requestId missing")?;
            assert_eq!(uuid::Uuid::parse_str(request_id)?.get_version_num(), 7);
            assert_eq!(
                body["instance"],
                format!("urn:labweaver:request:{request_id}")
            );
            assert_eq!(body["retryable"], status.is_server_error());
        }
        Ok(())
    }

    #[tokio::test]
    async fn extractor_rejections_and_wrong_methods_are_problems() -> TestResult {
        let routes = Router::new()
            .route(
                "/items/{id}",
                get(|Checked(Path(_)): Checked<Path<uuid::Uuid>>| async {}),
            )
            .method_not_allowed_fallback(method_not_allowed);
        let call = |method: &str| {
            Request::builder()
                .method(method)
                .uri("/items/not-a-uuid")
                .body(Body::empty())
        };
        let (status, content_type, body) =
            problem(routes.clone().oneshot(call("GET")?).await?).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type, "application/problem+json");
        assert_eq!(body["diagnosticCode"], "invalid_argument");
        let response = routes.oneshot(call("POST")?).await?;
        assert_eq!(
            response
                .headers()
                .get(header::ALLOW)
                .map(http::HeaderValue::as_bytes),
            Some(&b"GET,HEAD"[..])
        );
        let (status, _, body) = problem(response).await?;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(body["diagnosticCode"], "method_not_allowed");
        Ok(())
    }
}
