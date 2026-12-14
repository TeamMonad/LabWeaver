use axum::{
    Json,
    extract::{FromRequest, Request},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::{DiagnosticCode, ProblemDetails, Violation};
use serde_json::Value;
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct HttpError {
    pub status: StatusCode,
    pub code: String,
    pub detail: String,
    pub violations: Vec<Violation>,
    pub upstream_status: Option<u16>,
}
impl HttpError {
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
            violations: Vec::new(),
            upstream_status: None,
        }
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    pub fn unprocessable(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, detail)
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
    #[must_use]
    pub fn unauthenticated() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Authentication is required",
        )
    }
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "Action is not allowed")
    }
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster_unavailable",
            detail,
        )
    }
    pub fn capability(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "capability_unavailable", detail)
    }
    fn diagnostic_code(&self) -> DiagnosticCode {
        DiagnosticCode::parse(self.code.clone())
            .unwrap_or_else(|_| DiagnosticCode::registered("cluster_unavailable"))
    }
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
    fn from(error: serde_json::Error) -> Self {
        tracing::warn!(event = "service.contract.decode_failed", error = %error);
        Self::invalid("Invalid contract JSON")
    }
}
impl From<reqwest::Error> for HttpError {
    fn from(_: reqwest::Error) -> Self {
        Self::unavailable("Upstream service unavailable")
    }
}
impl From<std::io::Error> for HttpError {
    fn from(error: std::io::Error) -> Self {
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
    fn into_response(self) -> Response {
        let request_id = uuid::Uuid::now_v7().to_string();
        let diagnostic_code = self.diagnostic_code();
        if self.status.is_server_error() {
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
pub struct MutationJson<T> {
    pub typed: T,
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
/// Accepts an omitted body, `null` or `{}` for mutations that take no arguments.
pub struct EmptyMutation;
impl<S: Send + Sync> FromRequest<S> for EmptyMutation {
    type Rejection = HttpError;
    async fn from_request(request: Request, state: &S) -> Result<Self, HttpError> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| HttpError::invalid("Unexpected request body"))?;
        if !bytes.is_empty() {
            let value: Value = contracts::parse_strict_json(&bytes)
                .map_err(|_| HttpError::invalid("Unexpected request body"))?;
            if !value.is_null() && value != serde_json::json!({}) {
                return Err(HttpError::invalid(
                    "This operation does not accept arguments",
                ));
            }
        }
        Ok(Self)
    }
}
/// Rewrites framework-generated 400/422 non-problem responses into RFC 9457 ProblemDetails.
pub fn problem_details_fallback(response: Response, detail: &'static str) -> Response {
    if matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
    ) && response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/problem+json")
    {
        return HttpError::invalid(detail).into_response();
    }
    response
}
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
#[must_use]
pub fn if_match(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("If-Match")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_matches('"'))
}
pub fn revision(headers: &HeaderMap) -> Result<u64, HttpError> {
    if_match(headers)
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| HttpError::invalid("If-Match must contain the current positive revision"))
}
