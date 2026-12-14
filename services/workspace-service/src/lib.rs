//! Workspace orchestration over the Resource REST authority.
#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod error;
pub mod store;
pub mod template;
pub mod upstream;
pub use error::Error;
pub mod api;
pub mod mcp;
mod managed_network;
mod pi_api;
mod routing_sample;
mod templates_api;
pub mod worker;
