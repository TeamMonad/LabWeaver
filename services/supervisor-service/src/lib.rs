pub mod access;
pub mod accounts;
pub mod api;
pub mod audit;
mod csv;
pub mod directory;
mod courses;
pub mod foundation;
mod foundation_api;
pub mod identity;
pub mod keycloak;
pub mod m9;
mod mutations;
pub mod notify;
pub mod ops;
pub mod organizations;
pub mod policies;
pub mod profile;
mod sshkeys;
pub mod store;
mod svg;
pub mod workspace_clients;
pub use persistence::HttpError as Error;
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
