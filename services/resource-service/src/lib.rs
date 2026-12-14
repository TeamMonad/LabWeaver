pub mod access_sync;
pub mod access_audit;
pub mod api;
mod artifact_backup;
pub mod attached_network;
pub mod backup;
pub mod billing;
pub mod billing_routes;
pub mod catalog;
pub mod catalog_import;
pub mod catalog_scan;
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
pub mod keys;
pub mod tailnet;
pub mod kubevirt;
pub mod limits;
pub mod network;
pub mod networks;
pub mod nodes;
pub mod offboard;
mod pi;
mod classroom;
pub mod pools;
pub mod profile;
pub mod project_reclaim;
pub mod prometheus;
pub mod purge;
pub mod queues;
pub mod requests;
pub mod secret;
pub mod settings;
pub mod storage;
pub mod store;
pub mod task;
pub mod tasks;
pub mod vm;
pub mod vm_probe;
pub mod worker;
use axum::http::StatusCode;
use contracts::UtcTimestamp;
pub use persistence::HttpError as Error;
const KUBERNETES_SETTLE: time::Duration = time::Duration::minutes(2);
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
        403 if (action == "create" || settled) && message.contains("exceeded quota") => {
            Some((StatusCode::CONFLICT, "quota_exceeded"))
        }
        403 if settled => Some((StatusCode::CONFLICT, "capability_unavailable")),
        404 if settled && action == "create" => {
            Some((StatusCode::CONFLICT, "capability_unavailable"))
        }
        _ => None,
    }
}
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
