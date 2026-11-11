//! Sandbox scenario authority. Physical resources are owned by Resource REST.
#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod api;
mod lifecycle;
pub mod mcp;
pub mod profiles;
pub mod store;
pub mod upstream;
pub mod worker;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use contracts::{DiagnosticCode, ProblemDetails};
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub detail: String,
}
impl Error {
    pub fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
        }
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
pub(crate) fn known_code(code: Option<&str>) -> &'static str {
    match code {
        Some("unauthenticated") => "unauthenticated",
        Some("forbidden") => "forbidden",
        Some("not_found") => "not_found",
        Some("conflict") => "conflict",
        Some("idempotency_conflict") => "idempotency_conflict",
        Some("invalid_argument") => "invalid_argument",
        Some("quota_exceeded") => "quota_exceeded",
        Some("insufficient_credits") => "insufficient_credits",
        Some("rate_missing") => "rate_missing",
        Some("capability_unavailable") => "capability_unavailable",
        Some("path_outside_workspace") => "path_outside_workspace",
        Some("output_limit_exceeded") => "output_limit_exceeded",
        Some("resource_creation_failed") => "resource_creation_failed",
        _ => "cluster_unavailable",
    }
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
            violations: Vec::new(),
        };
        (
            self.status,
            [(http::header::CONTENT_TYPE, "application/problem+json")],
            Json(problem),
        )
            .into_response()
    }
}
