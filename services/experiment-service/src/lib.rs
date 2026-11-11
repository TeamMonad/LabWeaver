//! Teaching authority; Resource owns physical artifacts/Jobs and Workspace owns environments.
#![allow(missing_docs, clippy::missing_errors_doc, clippy::too_many_lines)]
pub mod api;
pub mod client;
pub mod store;
pub mod validation;
pub mod worker;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct Error {
    pub status: StatusCode,
    pub code: String,
    pub detail: String,
}
impl Error {
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
        }
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Action is not permitted",
        )
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
    #[must_use]
    pub fn unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "capability_unavailable",
            "Required downstream capability is unavailable",
        )
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if e.as_database_error().is_some_and(|d| {
            d.is_unique_violation() || d.is_foreign_key_violation() || d.is_check_violation()
        }) {
            Self::conflict("Referenced object or unique binding changed")
        } else {
            tracing::error!(event = "experiment.database.failed");
            Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "database_unavailable",
                "Database operation failed",
            )
        }
    }
}
impl From<persistence::PersistenceError> for Error {
    fn from(_: persistence::PersistenceError) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "persistence_unavailable",
            "Persistence operation failed",
        )
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::invalid("JSON violates the contract")
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let body = serde_json::json!({"status":self.status.as_u16(),"diagnosticCode":self.code,"detail":self.detail,"requestId":uuid::Uuid::now_v7(),"violations":[]});
        (
            self.status,
            [(http::header::CONTENT_TYPE, "application/problem+json")],
            Json(body),
        )
            .into_response()
    }
}
