//! Sandbox scenario authority. Physical resources are owned by Resource REST.
#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod api;
mod lifecycle;
pub mod mcp;
pub mod profiles;
pub mod secrets;
pub mod store;
pub mod upstream;
pub mod usage;
pub mod worker;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use contracts::{DiagnosticCode, ProblemDetails, diagnostic::Violation};
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub detail: String,
    pub violations: Vec<Violation>,
}
impl Error {
    pub fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
            violations: Vec::new(),
        }
    }
    /// Attach `field -> message` references under this error's diagnostic code.
    #[must_use]
    pub fn with_references(
        mut self,
        references: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let code = DiagnosticCode::registered(self.code);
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
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "Action is not allowed")
    }
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation() || e.is_foreign_key_violation())
        {
            return Self::conflict("Unique identity or reference conflicts");
        }
        tracing::error!(
            event = "sandbox.database.failed",
            sqlstate = error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                .unwrap_or("unavailable")
        );
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster_unavailable",
            "Database operation unavailable",
        )
    }
}
impl From<persistence::PersistenceError> for Error {
    fn from(error: persistence::PersistenceError) -> Self {
        match error {
            persistence::PersistenceError::Database(e) => e.into(),
            persistence::PersistenceError::Configuration(detail) => Self::invalid(detail),
            _ => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                "Persistence identity unavailable",
            ),
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::invalid("Invalid contract JSON")
    }
}
impl From<reqwest::Error> for Error {
    fn from(_: reqwest::Error) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster_unavailable",
            "Upstream service unavailable",
        )
    }
}
impl From<resource_client::Error> for Error {
    fn from(error: resource_client::Error) -> Self {
        if let resource_client::Error::Problem { status, problem } = error {
            let code = known_code(problem.as_ref().map(|p| p.diagnostic_code.as_str()));
            return Self::new(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                code,
                problem.map_or_else(|| "Resource rejected request".into(), |p| p.detail),
            );
        }
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster_unavailable",
            "Resource service unavailable",
        )
    }
}
/// Relays any registered platform diagnostic (e.g. Resource's `image_capability_missing`,
/// `capability_unavailable`, `egress_unavailable`) unchanged; anything else is an upstream fault.
pub(crate) fn known_code(code: Option<&str>) -> &'static str {
    code.and_then(|code| {
        contracts::diagnostic::PLATFORM_DIAGNOSTICS
            .iter()
            .copied()
            .find(|known| *known == code)
    })
    .unwrap_or("cluster_unavailable")
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let request_id = uuid::Uuid::now_v7().to_string();
        let problem = ProblemDetails {
            problem_type: format!("urn:labweaver:problem:{}", self.code),
            title: self.code.into(),
            status: self.status.as_u16(),
            detail: self.detail,
            instance: format!("urn:labweaver:request:{request_id}"),
            diagnostic_code: DiagnosticCode::registered(self.code),
            request_id,
            trace_id: None,
            retryable: self.status.is_server_error(),
            violations: self.violations,
        };
        (
            self.status,
            [(http::header::CONTENT_TYPE, "application/problem+json")],
            Json(problem),
        )
            .into_response()
    }
}
