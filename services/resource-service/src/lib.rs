//! Resource authority: durable operations, Kubernetes projection and runtime data plane.
#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod access_sync;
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
pub mod purge;
pub mod queues;
pub mod secret;
pub mod settings;
pub mod storage;
pub mod store;
pub mod task;
pub mod tasks;
pub mod vm;
pub mod worker;
use axum::http::StatusCode;
use contracts::UtcTimestamp;
pub use persistence::HttpError as Error;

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
/// A worker step's error as the operation outcome: a permanent Kubernetes
/// rejection ([`kubernetes_rejection`] of the error's `upstream_status`) becomes
/// terminal with the API's answer as detail; every other error is returned unchanged.
#[must_use]
pub fn for_operation(mut error: Error, action: &str, age: time::Duration) -> Error {
    if let Some((status, code)) = error
        .upstream_status
        .and_then(|answer| kubernetes_rejection(answer, &error.detail, action, age))
    {
        error.status = status;
        error.code = code.into();
    }
    error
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
            // makes permanent rejections terminal via [`for_operation`].
            CoreError::Kubernetes(kube::Error::Api(e)) => {
                let mut error = Self::unavailable(format!(
                    "Kubernetes API answered {} {}: {}",
                    e.code,
                    e.reason,
                    e.message.chars().take(300).collect::<String>()
                ));
                error.upstream_status = Some(e.code);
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
/// Object-store failure; Display is a fixed `LW_OBJECT_*` code, never a key or credential.
#[allow(clippy::needless_pass_by_value, reason = "map_err adapter")]
pub fn object_store(error: artifact_store::ObjectStoreError) -> Error {
    tracing::warn!(event = "resource.object_store.failed", code = %error);
    Error::unavailable(format!("Artifact storage unavailable ({error})"))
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
            let error = for_operation(answered(status, reason, denied), "create", FRESH);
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
        let retried = for_operation(answered(403, "Forbidden", rbac), "create", FRESH);
        assert!(retried.status.is_server_error());
        assert_eq!(retried.code, "cluster_unavailable");
        let failed = for_operation(answered(403, "Forbidden", rbac), "create", SETTLED);
        assert_eq!(failed.status, StatusCode::CONFLICT);
        assert_eq!(failed.code, "capability_unavailable");
        let quota = "persistentvolumeclaims is forbidden: exceeded quota: project";
        let failed = for_operation(answered(403, "Forbidden", quota), "create", SETTLED);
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
            let error = for_operation(answered(status, "Failure", "try later"), "create", SETTLED);
            assert!(error.status.is_server_error(), "{status}");
            assert_eq!(error.code, "cluster_unavailable");
        }
        let transport: Error =
            container::CoreError::Kubernetes(kube::Error::LinesCodecMaxLineLengthExceeded).into();
        let error = for_operation(transport, "create", SETTLED);
        assert!(error.status.is_server_error());
        assert_eq!(error.code, "cluster_unavailable");
    }
}
