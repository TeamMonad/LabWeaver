//! LabWeaver's versioned, infrastructure-independent public contract source of truth.
//!
//! This crate owns wire types, validation, lifecycle semantics, REST/SSE descriptions,
//! CloudEvents payloads, and generated schemas. It deliberately contains no Axum router,
//! persistence implementation, provider integration, or fallback behavior.
#![recursion_limit = "256"]
#![allow(
    missing_docs,
    reason = "wire fields are normatively documented by generated schemas and formal contract documents"
)]
#![allow(
    clippy::case_sensitive_file_extension_comparisons,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::needless_pass_by_value,
    clippy::too_many_lines,
    reason = "contract catalog and generated-schema APIs favor stable wire terminology and exhaustive colocated declarations"
)]

pub mod access;
pub mod auth;
pub mod authoring;
pub mod course_experiments;
pub mod diagnostic;
pub mod environment;
pub mod evaluation;
pub mod events;
pub mod execution;
pub mod experiment;
pub mod experiment_catalog;
pub mod foundation;
pub mod http;
pub mod manual_templates;
pub mod membership_governance;
pub mod notifications;
pub mod object_authorization;
pub mod platform;
pub mod platform_catalog;
pub mod platform_configuration;
pub mod project;
pub mod resource;
pub mod resource_catalog;
pub mod runtime_authorization;
pub mod sandbox;
pub mod sandbox_catalog;
pub mod schema;
pub mod submission;
pub mod supply_chain;
pub mod workspace;

pub use auth::{
    AuthSession, AuthenticatedActor, AuthorizationDecision, AuthorizationDecisionRequest,
    AuthorizationScope, CourseMembership, CsrfTokenResponse, LogoutBrowserSessionResponse,
    MembershipState, OrganizationUser, OrganizationUserPage, PlatformRole, ProjectMembership,
};
pub use authoring::{AgentRunHistoryItem, AgentRunHistoryPage};
pub use diagnostic::{DiagnosticCode, ProblemDetails, Violation};
pub use foundation::*;
pub use http::{OperationScopeKind, operation_contract};
pub use project::{
    CreateProjectRequest, Project, ProjectError, ProjectState, UpdateProjectRequest,
};

/// Stable public REST major version.
pub const API_VERSION: &str = "v1";

/// Stable health response shared by all service runtime adapters.
#[derive(Clone, Debug, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// Contract version.
    pub version: &'static str,
    /// Stable service identifier.
    pub service: &'static str,
    /// Current health state.
    pub status: &'static str,
}
