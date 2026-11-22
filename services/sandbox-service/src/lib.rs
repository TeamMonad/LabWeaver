//! Sandbox scenario authority. Physical resources are owned by Resource REST.
#![allow(missing_docs, clippy::missing_errors_doc)]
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

/// Relays any registered platform diagnostic (e.g. Resource's `image_capability_missing`,
/// `capability_unavailable`, `egress_unavailable`) unchanged; anything else is an upstream fault.
pub(crate) fn known_code(code: Option<&str>) -> &'static str {
    code.and_then(|code| {
        contracts::diagnostic::PLATFORM_DIAGNOSTICS
            .iter()
            .copied()
            .find(|known| *known == code)
    })
    .unwrap_or("cluster_unavailable")
}
