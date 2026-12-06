//! The one HTTP error type and request-header readers shared by every service.
//!
//! A service error is a status, a registered diagnostic code, a client-safe detail and
//! optional field violations; `IntoResponse` renders it as RFC 9457 `application/problem+json`.
use axum::{
    Json,
    extract::{FromRequest, Request},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::{DiagnosticCode, ProblemDetails, Violation};
use serde_json::Value;

/// Error of one HTTP operation. `code` is a registered platform diagnostic; an unregistered
/// value still renders but its `diagnosticCode` degrades to `cluster_unavailable`.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct HttpError {
    /// HTTP status of the response.
    pub status: StatusCode,
    /// Registered platform diagnostic (see `contracts::diagnostic::PLATFORM_DIAGNOSTICS`).
    pub code: String,
    /// Client-safe explanation; never secrets or raw upstream payloads.
    pub detail: String,
    /// Field-level references, each under this error's diagnostic code.
    pub violations: Vec<Violation>,
    /// HTTP status of the upstream API answer behind this error (e.g. Kubernetes), if
    /// any; never rendered. Lets a caller decide whether a retry can succeed.
    pub upstream_status: Option<u16>,
}

impl HttpError {
    /// An error under any registered diagnostic.
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
            violations: Vec::new(),
            upstream_status: None,
        }
    }
    /// 400 `invalid_argument`: the request shape or a value is malformed.
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    /// 422 under a registered diagnostic: well-formed but semantically unacceptable.
    pub fn unprocessable(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, detail)
    }
    /// 409 `conflict`: identity, revision or reference conflicts.
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
    #[must_use]
    /// 401 `unauthenticated`: no verified caller.
    pub fn unauthenticated() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Authentication is required",
        )
    }
    #[must_use]
    /// 403 `forbidden`: the verified caller may not perform this action.
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "Action is not allowed")
    }
    #[must_use]
    /// 404 `not_found`; also used instead of 403 when visibility must not leak.
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
    /// 503 `cluster_unavailable`: a dependency failed; the same request may be retried.
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster_unavailable",
            detail,
        )
    }
    /// 409 `capability_unavailable`: the deployment does not provide what was asked for.
    pub fn capability(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "capability_unavailable", detail)
    }
    /// The diagnostic code as the registered newtype, degrading unknown values.
    fn diagnostic_code(&self) -> DiagnosticCode {
        DiagnosticCode::parse(self.code.clone())
            .unwrap_or_else(|_| DiagnosticCode::registered("cluster_unavailable"))
    }
    /// Names the request field this error is about, under this error's diagnostic code.
    #[must_use]
    pub fn with_field(mut self, field: impl Into<String>, message: impl Into<String>) -> Self {
        let code = self.diagnostic_code();
        self.violations.push(Violation {
            field: field.into(),
            code,
            message: message.into(),
        });
        self
    }
    /// Attaches `field -> message` references (e.g. the objects still using a policy)
    /// under this error's diagnostic code, replacing earlier violations.
    #[must_use]
    pub fn with_references(
        mut self,
        references: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let code = self.diagnostic_code();
        self.violations = references
            .into_iter()
            .map(|(field, message)| Violation {
                field,
                code: code.clone(),
                message,
            })
            .collect();
        self
    }
}

impl From<sqlx::Error> for HttpError {
    fn from(error: sqlx::Error) -> Self {
        if error.as_database_error().is_some_and(|e| {
            e.is_unique_violation() || e.is_foreign_key_violation() || e.is_check_violation()
        }) {
            return Self::conflict("Object identity or reference conflicts");
        }
        tracing::error!(
            event = "service.database.failed",
            sqlstate = error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                .unwrap_or("unavailable")
        );
        Self::unavailable("Database unavailable")
    }
}
impl From<crate::PersistenceError> for HttpError {
    fn from(error: crate::PersistenceError) -> Self {
        match error {
            crate::PersistenceError::Database(e) => e.into(),
            crate::PersistenceError::Configuration(detail) => Self::invalid(detail),
            _ => Self::unavailable("Persistence identity unavailable"),
        }
    }
}
impl From<serde_json::Error> for HttpError {
    fn from(_: serde_json::Error) -> Self {
        Self::invalid("Invalid contract JSON")
    }
}
impl From<reqwest::Error> for HttpError {
    fn from(_: reqwest::Error) -> Self {
        // Never the URL: it may name an internal host or carry a query.
        Self::unavailable("Upstream service unavailable")
    }
}
impl From<std::io::Error> for HttpError {
    fn from(error: std::io::Error) -> Self {
        // Kind and OS errno only: io::Error's message may carry a host path.
        let kind = error.kind();
        tracing::warn!(
            event = "service.io.failed",
            kind = ?kind,
            os_error = ?error.raw_os_error()
        );
        Self::unavailable(format!("Streaming storage unavailable ({kind:?})"))
    }
}

impl IntoResponse for HttpError {
    /// Renders problem+json. A 5xx response is also logged once, under the same
    /// `requestId` the client receives, so a reported id can be found in service logs.
    /// 4xx responses are client faults and are not logged.
    fn into_response(self) -> Response {
        let request_id = uuid::Uuid::now_v7().to_string();
        let diagnostic_code = self.diagnostic_code();
        if self.status.is_server_error() {
            // Same request_id as the body: the client-reported id is searchable in logs.
            // `problem_detail` is the client-safe detail, never a body, token or raw error.
            if self.status == StatusCode::SERVICE_UNAVAILABLE {
                tracing::warn!(
                    event = "http.response.failed",
                    outcome = "failed",
                    request_id = %request_id,
                    diagnostic_code = diagnostic_code.as_str(),
                    http_status = self.status.as_u16(),
                    problem_detail = %self.detail,
                    retryable = true,
                );
            } else {
                tracing::error!(
                    event = "http.response.failed",
                    outcome = "failed",
                    request_id = %request_id,
                    diagnostic_code = diagnostic_code.as_str(),
                    http_status = self.status.as_u16(),
                    problem_detail = %self.detail,
                    retryable = true,
                );
            }
        }
        let problem = ProblemDetails {
            problem_type: format!("urn:labweaver:problem:{}", self.code),
            title: self.code,
            status: self.status.as_u16(),
            detail: self.detail,
            instance: format!("urn:labweaver:request:{request_id}"),
            diagnostic_code,
            request_id,
            trace_id: None,
            retryable: self.status.is_server_error(),
            violations: self.violations,
        };
        (
            self.status,
            [(axum::http::header::CONTENT_TYPE, "application/problem+json")],
            Json(problem),
        )
            .into_response()
    }
}

/// Strict JSON body kept both typed and raw (the raw value feeds the mutation receipt).
pub struct MutationJson<T> {
    /// The contract DTO.
    pub typed: T,
    /// The same body as JSON, for the mutation identity digest.
    pub raw: Value,
}
impl<S: Send + Sync, T: serde::de::DeserializeOwned + Send> FromRequest<S> for MutationJson<T> {
    type Rejection = HttpError;
    async fn from_request(request: Request, state: &S) -> Result<Self, HttpError> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| HttpError::invalid("JSON body is unavailable or exceeds the limit"))?;
        let raw: Value = contracts::parse_strict_json(&bytes)
            .map_err(|_| HttpError::invalid("Invalid or duplicate-key JSON body"))?;
        let typed = T::deserialize(&raw)
            .map_err(|_| HttpError::invalid("JSON body violates the contract"))?;
        Ok(Self { typed, raw })
    }
}

/// Exactly one `Idempotency-Key`, 1..=128 bytes without control characters.
pub fn idempotency_key(headers: &HeaderMap) -> Result<&str, HttpError> {
    if headers.get_all("Idempotency-Key").iter().count() != 1 {
        return Err(HttpError::invalid("Idempotency-Key is required"));
    }
    headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .ok_or_else(|| HttpError::invalid("Invalid Idempotency-Key"))
}

/// The `If-Match` value without its optional quotes; each caller decides what it denotes.
#[must_use]
pub fn if_match(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("If-Match")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_matches('"'))
}

/// `If-Match` as the current positive business revision.
pub fn revision(headers: &HeaderMap) -> Result<u64, HttpError> {
    if_match(headers)
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| HttpError::invalid("If-Match must contain the current positive revision"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn idempotency_key_is_strict() {
        let mut headers = HeaderMap::new();
        assert!(idempotency_key(&headers).is_err());
        headers.insert("Idempotency-Key", HeaderValue::from_static("k-1"));
        assert_eq!(idempotency_key(&headers).ok(), Some("k-1"));
        headers.append("Idempotency-Key", HeaderValue::from_static("k-2"));
        assert!(idempotency_key(&headers).is_err());
        let mut long = HeaderMap::new();
        long.insert(
            "Idempotency-Key",
            HeaderValue::from_str(&"a".repeat(129)).unwrap_or_else(|_| unreachable!()),
        );
        assert!(idempotency_key(&long).is_err());
    }

    #[test]
    fn if_match_strips_quotes_and_revision_is_positive() {
        let mut headers = HeaderMap::new();
        headers.insert("If-Match", HeaderValue::from_static("\"7\""));
        assert_eq!(if_match(&headers), Some("7"));
        assert_eq!(revision(&headers).ok(), Some(7));
        headers.insert("If-Match", HeaderValue::from_static("0"));
        assert!(revision(&headers).is_err());
    }

    #[tokio::test]
    async fn problem_json_carries_registered_code_and_violations() {
        let response = HttpError::unprocessable("quota_exceeded", "Too much")
            .with_field("cpu", "exceeds project limit")
            .into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.headers()["content-type"],
            "application/problem+json"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(body["diagnosticCode"], "quota_exceeded");
        assert_eq!(body["type"], "urn:labweaver:problem:quota_exceeded");
        assert_eq!(body["violations"][0]["field"], "cpu");
        assert_eq!(body["retryable"], false);
    }

    /// Captures JSON events from a scoped subscriber.
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn rendered_with_logs(error: HttpError) -> (Response, Vec<Value>) {
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let response = tracing::subscriber::with_default(subscriber, || error.into_response());
        let bytes = captured.0.lock().map(|b| b.clone()).unwrap_or_default();
        let events = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        (response, events)
    }

    #[tokio::test]
    async fn server_errors_are_logged_under_the_body_request_id() {
        let (response, events) = rendered_with_logs(HttpError::unavailable("Database unavailable"));
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(events.len(), 1, "{events:?}");
        let fields = &events[0]["fields"];
        assert_eq!(events[0]["level"], "WARN");
        assert_eq!(fields["event"], "http.response.failed");
        assert_eq!(fields["request_id"], body["requestId"]);
        assert_eq!(fields["diagnostic_code"], "cluster_unavailable");
        assert_eq!(fields["http_status"], 503);
        assert_eq!(fields["problem_detail"], "Database unavailable");
        assert_eq!(
            body["instance"],
            format!(
                "urn:labweaver:request:{}",
                body["requestId"].as_str().unwrap_or("")
            ),
        );

        let (_, events) = rendered_with_logs(HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cluster_unavailable",
            "Worker crashed",
        ));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["level"], "ERROR");
        assert_eq!(events[0]["fields"]["http_status"], 500);
    }

    #[test]
    fn client_errors_are_not_logged() {
        let (response, events) = rendered_with_logs(HttpError::not_found());
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(events.is_empty(), "{events:?}");
    }
}
