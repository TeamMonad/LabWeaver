//! Teaching authority; Resource owns physical artifacts/Jobs and Workspace owns environments.
#![allow(missing_docs, clippy::missing_errors_doc, clippy::too_many_lines)]
pub mod api;
pub mod client;
pub mod store;
pub mod validation;
pub mod worker;
pub use persistence::HttpError as Error;

/// 503 `cluster_unavailable`: Resource, Workspace or Supervisor could not be reached or
/// answered something that is not a contract response.
#[must_use]
pub fn downstream() -> Error {
    Error::unavailable("Downstream service unavailable")
}
