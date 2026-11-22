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
use contracts::UtcTimestamp;
pub use persistence::HttpError as Error;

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
