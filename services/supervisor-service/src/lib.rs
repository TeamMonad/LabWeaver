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

/// 409 under `code` (`conflict` for projects, `organization_not_empty` for
/// organizations) naming every object that still refers to the project or organization.
pub(crate) fn still_referenced(
    code: &'static str,
    detail: &'static str,
    references: &[contracts::platform::ProjectReference],
) -> Error {
    let mut error = Error::new(http::StatusCode::CONFLICT, code, detail);
    let code = contracts::DiagnosticCode::registered(code);
    error.violations = references
        .iter()
        .map(|reference| reference.violation(&code))
        .collect();
    error
}
