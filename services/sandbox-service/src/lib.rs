pub mod api;
mod lifecycle;
pub mod mcp;
pub mod profiles;
pub mod secrets;
pub mod store;
pub mod upstream;
pub mod usage;
pub mod worker;
pub use persistence::HttpError as Error;
pub(crate) fn known_code(code: Option<&str>) -> &'static str {
    code.and_then(|code| {
        contracts::diagnostic::PLATFORM_DIAGNOSTICS
            .iter()
            .copied()
            .find(|known| *known == code)
    })
    .unwrap_or("cluster_unavailable")
}
