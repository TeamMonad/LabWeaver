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

pub use persistence::HttpError as Error;

/// 409 `conflict` naming every object that still refers to the project or organization.
pub(crate) fn still_referenced(
    detail: &'static str,
    references: &[contracts::platform::ProjectReference],
) -> Error {
    let code = contracts::DiagnosticCode::registered("conflict");
    let mut error = Error::conflict(detail);
    error.violations = references
        .iter()
        .map(|reference| reference.violation(&code))
        .collect();
    error
}
