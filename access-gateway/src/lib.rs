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
    Error::unavailable("A platform dependency is temporarily unavailable; retry shortly")
}
/// 400 `invalid_argument`: the gateway never echoes what it could not parse.
#[must_use]
pub fn invalid() -> Error {
    Error::invalid("Request is invalid")
}
/// A gateway-decided answer under a registered diagnostic, with its client-safe explanation.
#[must_use]
pub fn error(status: StatusCode, code: &'static str) -> Error {
    let detail = match code {
        "unauthenticated" => "Sign in again or present a valid access token",
        "token_expired" => "The personal access token has expired; create a new one",
        "account_disabled" => {
            "This account is disabled; contact a platform administrator"
        }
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
        http::{Request, header},
        response::Response,
    };
    use contracts::DiagnosticCode;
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
        // Every constructor the gateway answers with, shared or gateway-specific.
        for gateway_error in [
            Error::unauthenticated(),
            error(StatusCode::UNAUTHORIZED, "unauthenticated"),
            error(StatusCode::UNAUTHORIZED, "token_expired"),
            error(StatusCode::UNAUTHORIZED, "account_disabled"),
            Error::forbidden(),
            error(StatusCode::FORBIDDEN, "forbidden"),
            error(StatusCode::FORBIDDEN, "consent_required"),
            error(StatusCode::FORBIDDEN, "LW_AUTH_CSRF_REJECTED"),
            Error::not_found(),
            error(StatusCode::NOT_FOUND, "not_found"),
            error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            invalid(),
            error(StatusCode::BAD_REQUEST, "invalid_argument"),
            Error::new(
                StatusCode::CONFLICT,
                "quota_exceeded",
                "Too many active personal access tokens; revoke one first",
            ),
            unavailable(),
            error(StatusCode::SERVICE_UNAVAILABLE, "cluster_unavailable"),
        ] {
            let status = gateway_error.status;
            let code = gateway_error.code.clone();
            let detail = gateway_error.detail.clone();
            let (code, detail) = (code.as_str(), detail.as_str());
            assert!(DiagnosticCode::parse(code).is_ok(), "{code} is registered");
            let (actual, content_type, body) = problem(gateway_error.into_response()).await?;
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
