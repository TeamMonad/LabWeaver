//! Rust-owned public contracts for the six platform domains.
#![recursion_limit = "256"]
#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::too_many_lines,
    clippy::doc_markdown,
    reason = "wire contracts are documented by generated schemas"
)]
pub mod auth;
pub mod diagnostic;
pub mod experiment;
pub mod experiment_catalog;
pub mod foundation;
pub mod names;
pub mod platform;
pub mod platform_catalog;
pub mod resource;
pub mod resource_catalog;
pub mod sandbox;
pub mod sandbox_catalog;
pub mod schema;
pub mod workspace;
pub use diagnostic::{DiagnosticCode, ProblemDetails, Violation};
pub use foundation::*;
/// Stable public REST major version.
pub const API_VERSION: &str = "v1";

/// Shared response emitted by service health endpoints.
#[derive(Clone, Debug, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub version: &'static str,
    pub service: &'static str,
    pub status: &'static str,
}
