//! Supervisor project, membership, consumer and operation authority.
#![allow(clippy::missing_errors_doc, missing_docs)]
pub mod access;
pub mod accounts;
pub mod api;
pub mod audit;
mod csv;
pub mod directory;
pub mod foundation;
mod foundation_api;
pub mod identity;
pub mod keycloak;
mod mutations;
pub mod notify;
pub mod organizations;
pub mod policies;
pub mod profile;
mod sshkeys;
pub mod store;
mod svg;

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
    pub references: Vec<contracts::platform::ProjectReference>,
}
impl Error {
    pub fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
            references: Vec::new(),
        }
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Action is not allowed in this project",
        )
    }
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation() || e.is_foreign_key_violation())
        {
            return Self::conflict("An object reference or unique identity conflicts");
        }
        tracing::error!(
            event = "supervisor.database.failed",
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
#[derive(serde::Serialize)]
struct ProblemResponse {
    #[serde(flatten)]
    problem: ProblemDetails,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    references: Vec<contracts::platform::ProjectReference>,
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
            Json(ProblemResponse {
                problem,
                references: self.references,
            }),
        )
            .into_response()
    }
}
