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
    /// HTTP status of the Kubernetes API answer behind this error, if any; the
    /// worker decides from it whether an operation step can succeed on retry.
    pub kubernetes_status: Option<u16>,
}
/// How long an answer that can be transient stays retryable. A just-provisioned
/// Namespace answers 403/404 for a moment (RBAC propagation, `status unknown for
/// quota`, default `ServiceAccount` not created yet), and an ordered teardown can
/// be refused until a controller has observed the previous step.
const KUBERNETES_SETTLE: time::Duration = time::Duration::minutes(2);
/// Worker retry policy for a Kubernetes API answer to `action`, accepted `age` ago.
/// `Some((status, code))` fails the operation:
/// - 400/422 (malformed or rejected, incl. admission webhook denials): at once,
///   except a delete, which is terminal only after [`KUBERNETES_SETTLE`];
/// - 403 (RBAC, policy, terminating Namespace; `quota_exceeded` for a
///   `ResourceQuota` denial) and, for a create, 404 (unserved kind or absent
///   parent): after [`KUBERNETES_SETTLE`].
///
/// Conflicts (409), throttling (429), 5xx and any other answer are retried.
#[must_use]
pub fn kubernetes_rejection(
    status: u16,
    message: &str,
    action: &str,
    age: time::Duration,
) -> Option<(StatusCode, &'static str)> {
    let settled = age >= KUBERNETES_SETTLE;
    match status {
        400 | 422 if settled || action != "delete" => {
            Some((StatusCode::UNPROCESSABLE_ENTITY, "invalid_argument"))
        }
        403 if settled && message.contains("exceeded quota") => {
            Some((StatusCode::CONFLICT, "quota_exceeded"))
        }
        403 if settled => Some((StatusCode::CONFLICT, "capability_unavailable")),
        404 if settled && action == "create" => {
            Some((StatusCode::CONFLICT, "capability_unavailable"))
        }
        _ => None,
    }
}
impl Error {
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
            violations: Vec::new(),
            kubernetes_status: None,
        }
    }
    /// A worker step's error as the operation outcome: a permanent Kubernetes
    /// rejection ([`kubernetes_rejection`]) becomes terminal with the API's
    /// answer as detail; every other error is returned unchanged.
    #[must_use]
    pub fn for_operation(mut self, action: &str, age: time::Duration) -> Self {
        if let Some((status, code)) = self
            .kubernetes_status
            .and_then(|answer| kubernetes_rejection(answer, &self.detail, action, age))
        {
            self.status = status;
            self.code = code.into();
        }
        self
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
            // The operation detail names the API answer (status, reason, message;
            // never request bodies or credentials). Retryable here; the worker
            // makes permanent rejections terminal via `Error::for_operation`.
            CoreError::Kubernetes(kube::Error::Api(e)) => {
                let mut error = Self::unavailable(format!(
                    "Kubernetes API answered {} {}: {}",
                    e.code,
                    e.reason,
                    e.message.chars().take(300).collect::<String>()
                ));
                error.kubernetes_status = Some(e.code);
                error
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    const FRESH: time::Duration = time::Duration::seconds(1);
    const SETTLED: time::Duration = KUBERNETES_SETTLE;

    fn answered(code: u16, reason: &str, message: &str) -> Error {
        container::CoreError::Kubernetes(kube::Error::Api(kube::core::ErrorResponse {
            status: "Failure".into(),
            message: message.into(),
            reason: reason.into(),
            code,
        }))
        .into()
    }

    #[test]
    fn rejected_requests_fail_at_once_with_the_api_message() {
        let denied =
            "admission webhook denied the request: Host Devices feature gate is not enabled";
        for (status, reason) in [(400, "BadRequest"), (422, "Invalid")] {
            let error = answered(status, reason, denied).for_operation("create", FRESH);
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(error.code, "invalid_argument");
            assert!(error.detail.contains(denied), "{}", error.detail);
            assert!(
                error.detail.contains(&status.to_string()),
                "{}",
                error.detail
            );
        }
    }

    #[test]
    fn refusals_are_retried_while_a_new_namespace_settles_then_fail() {
        let rbac = "pods is forbidden: User cannot create resource";
        let retried = answered(403, "Forbidden", rbac).for_operation("create", FRESH);
        assert!(retried.status.is_server_error());
        assert_eq!(retried.code, "cluster_unavailable");
        let failed = answered(403, "Forbidden", rbac).for_operation("create", SETTLED);
        assert_eq!(failed.status, StatusCode::CONFLICT);
        assert_eq!(failed.code, "capability_unavailable");
        let quota = "persistentvolumeclaims is forbidden: exceeded quota: project";
        let failed = answered(403, "Forbidden", quota).for_operation("create", SETTLED);
        assert_eq!(failed.status, StatusCode::CONFLICT);
        assert_eq!(failed.code, "quota_exceeded");
    }

    #[test]
    fn not_found_is_permanent_only_for_create() {
        let gone = "the server could not find the requested resource";
        assert_eq!(
            kubernetes_rejection(404, gone, "create", SETTLED),
            Some((StatusCode::CONFLICT, "capability_unavailable"))
        );
        assert_eq!(kubernetes_rejection(404, gone, "create", FRESH), None);
        for action in ["start", "stop", "update", "manifest", "delete"] {
            assert_eq!(kubernetes_rejection(404, gone, action, SETTLED), None);
        }
    }

    #[test]
    fn teardown_refusals_are_retried_until_settled() {
        for status in [400, 422] {
            assert_eq!(kubernetes_rejection(status, "busy", "delete", FRESH), None);
            assert_eq!(
                kubernetes_rejection(status, "busy", "delete", SETTLED),
                Some((StatusCode::UNPROCESSABLE_ENTITY, "invalid_argument"))
            );
        }
    }

    #[test]
    fn conflicts_throttling_server_and_transport_errors_stay_retryable() {
        for status in [409, 429, 500, 502, 503, 504] {
            let error = answered(status, "Failure", "try later").for_operation("create", SETTLED);
            assert!(error.status.is_server_error(), "{status}");
            assert_eq!(error.code, "cluster_unavailable");
        }
        let transport: Error =
            container::CoreError::Kubernetes(kube::Error::LinesCodecMaxLineLengthExceeded).into();
        let error = transport.for_operation("create", SETTLED);
        assert!(error.status.is_server_error());
        assert_eq!(error.code, "cluster_unavailable");
    }
}
