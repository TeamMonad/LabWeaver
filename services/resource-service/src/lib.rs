//! Resource authority: durable operations, Kubernetes projection and runtime data plane.
#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod api;
pub mod attached_network;
pub mod billing;
pub mod catalog;
pub mod catalog_import;
pub mod clusters;
pub mod console;
pub mod container;
pub mod controllers;
pub mod data;
pub mod diagnostics;
pub mod egress;
pub mod execution;
pub mod gpu;
pub mod identity;
pub mod images;
pub mod kubevirt;
pub mod limits;
pub mod network;
pub mod networks;
pub mod nodes;
pub mod offboard;
pub mod profile;
pub mod project_reclaim;
pub mod prometheus;
pub mod queues;
pub mod secret;
pub mod settings;
pub mod storage;
pub mod store;
pub mod task;
pub mod tasks;
pub mod vm;
pub mod worker;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use contracts::{DiagnosticCode, ProblemDetails, UtcTimestamp, Violation};
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct Error {
    pub status: StatusCode,
    pub code: String,
    pub detail: String,
    /// Structured details, e.g. the resources still referencing a policy.
    pub violations: Vec<Violation>,
}
impl Error {
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
            violations: Vec::new(),
        }
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    /// Semantically invalid request; `code` must be a registered diagnostic.
    pub fn unprocessable(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, detail)
    }
    /// Attach `field -> message` references under this error's diagnostic code.
    #[must_use]
    pub fn with_references(
        mut self,
        references: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let code = DiagnosticCode::parse(self.code.clone())
            .unwrap_or_else(|_| DiagnosticCode::registered("conflict"));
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
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Action not allowed for this owner/project",
        )
    }
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object not found")
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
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
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation() || e.is_foreign_key_violation())
        {
            return Self::conflict("Object identity or reference conflicts");
        }
        tracing::error!(
            event = "resource.database.failed",
            sqlstate = error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                .unwrap_or("unavailable")
        );
        Self::unavailable("Database unavailable")
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::invalid("Invalid contract JSON")
    }
}
impl From<persistence::PersistenceError> for Error {
    fn from(error: persistence::PersistenceError) -> Self {
        match error {
            persistence::PersistenceError::Database(e) => e.into(),
            persistence::PersistenceError::Configuration(detail) => Self::invalid(detail),
            _ => Self::unavailable("Persistence identity unavailable"),
        }
    }
}
impl From<container::CoreError> for Error {
    fn from(error: container::CoreError) -> Self {
        use container::CoreError;
        match error {
            CoreError::Invalid(message) => Self::invalid(message),
            CoreError::Conflict => Self::conflict("Native configuration changed"),
            CoreError::IdentityChanged => Self::conflict("Native object identity changed"),
            // Kept retryable, but the operation detail names the API answer
            // (status, reason, message; never request bodies or credentials).
            CoreError::Kubernetes(kube::Error::Api(e)) => Self::unavailable(format!(
                "Kubernetes operation unavailable: {} {}: {}",
                e.code,
                e.reason,
                e.message.chars().take(300).collect::<String>()
            )),
            _ => Self::unavailable("Kubernetes operation unavailable"),
        }
    }
}
impl From<execution::TransportError> for Error {
    fn from(_: execution::TransportError) -> Self {
        Self::unavailable("Runtime transport unavailable")
    }
}
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        // Kind and OS errno only: io::Error's message may carry a host path.
        let kind = error.kind();
        let os = error.raw_os_error();
        tracing::warn!(event = "resource.io.failed", kind = ?kind, os_error = ?os);
        Self::unavailable(format!("Streaming storage unavailable ({kind:?})"))
    }
}
impl From<reqwest::Error> for Error {
    fn from(_: reqwest::Error) -> Self {
        Self::unavailable("Service transport unavailable")
    }
}
impl From<artifact_store::ObjectStoreError> for Error {
    fn from(error: artifact_store::ObjectStoreError) -> Self {
        // Display is a fixed LW_OBJECT_* code; never a key, URL or credential.
        tracing::warn!(event = "resource.object_store.failed", code = %error);
        Self::unavailable(format!("Artifact storage unavailable ({error})"))
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let id = uuid::Uuid::now_v7().to_string();
        let diagnostic_code = DiagnosticCode::parse(self.code.clone())
            .unwrap_or_else(|_| DiagnosticCode::registered("cluster_unavailable"));
        let problem = ProblemDetails {
            problem_type: format!("urn:labweaver:problem:{}", self.code),
            title: self.code,
            status: self.status.as_u16(),
            detail: self.detail,
            instance: format!("urn:labweaver:request:{id}"),
            diagnostic_code,
            request_id: id,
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
pub fn timestamp(value: time::OffsetDateTime) -> Result<UtcTimestamp, Error> {
    let value = value
        .replace_nanosecond(value.nanosecond() / 1_000_000 * 1_000_000)
        .map_err(|_| Error::invalid("Invalid timestamp"))?;
    UtcTimestamp::from_utc(value).map_err(|_| Error::invalid("Invalid UTC timestamp"))
}
pub fn now() -> Result<UtcTimestamp, Error> {
    timestamp(time::OffsetDateTime::now_utc())
}
pub fn parse_time(value: &str) -> Result<UtcTimestamp, Error> {
    timestamp(
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::invalid("Invalid runtime timestamp"))?,
    )
}
