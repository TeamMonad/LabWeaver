//! General platform contracts. These are the Supervisor-owned v3 facts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{OperationId, ProjectId, Revision, UtcTimestamp};

/// Project roles, independent of course roles.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}

/// Caller-specific role; platform administration is not a stored membership.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveProjectRole {
    Owner,
    Editor,
    Viewer,
    PlatformAdmin,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "PlatformProject")]
pub struct Project {
    pub id: ProjectId,
    pub effective_role: EffectiveProjectRole,
    pub name: String,
    pub description: Option<String>,
    pub billing_project_id: ProjectId,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
    pub updated_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "CreatePlatformProject")]
pub struct CreateProject {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "UpdatePlatformProject")]
pub struct UpdateProject {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectMember {
    pub id: uuid::Uuid,
    pub project_id: ProjectId,
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetProjectMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectReference {
    pub service: String,
    pub object_id: uuid::Uuid,
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetBillingProject {
    pub billing_project_id: ProjectId,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumerSettings {
    pub allowed_tenants: Vec<String>,
    pub allowed_profiles: Vec<String>,
    #[serde(default = "default_consumer_limit")]
    pub max_active_sandboxes: u32,
    pub default_cluster_id: uuid::Uuid,
    pub billing_project_id: ProjectId,
    pub can_delegate_subject: bool,
    pub enabled: bool,
}
const fn default_consumer_limit() -> u32 {
    20
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateConsumer {
    pub client_id: String,
    #[serde(flatten)]
    pub settings: ConsumerSettings,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Consumer {
    pub consumer_id: uuid::Uuid,
    pub client_id: String,
    #[serde(flatten)]
    pub settings: ConsumerSettings,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Accepted,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptedOperation {
    pub operation_id: OperationId,
    pub status: AcceptedStatus,
    pub status_url: String,
}
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptedStatus {
    Accepted,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlatformOperation {
    pub operation_id: OperationId,
    pub project_id: Option<ProjectId>,
    pub actor: String,
    pub client_id: String,
    pub object_id: uuid::Uuid,
    pub action: String,
    pub status: OperationStatus,
    pub result: Option<serde_json::Value>,
    pub created_at: UtcTimestamp,
}

/// Durable source event, retried by its owning service until acknowledged.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserOperationEvent {
    pub source_service: String,
    pub source_operation_id: OperationId,
    pub project_id: Option<ProjectId>,
    pub actor: String,
    pub actor_issuer: String,
    pub client_id: String,
    pub object_id: uuid::Uuid,
    pub action: String,
    pub status: OperationStatus,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}
impl ListQuery {
    pub fn limit(&self) -> Result<u16, &'static str> {
        match self.limit.unwrap_or(50) {
            limit @ 1..=200 => Ok(limit),
            _ => Err("limit must be between 1 and 200"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// The cursor contains only a keyset position, never authorization or filters.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PagePosition {
    pub created_at: UtcTimestamp,
    pub id: uuid::Uuid,
}

/// Object invisibility takes precedence over an action denial.
#[must_use]
pub const fn scope_status(visible: bool, action_allowed: bool) -> u16 {
    if !visible {
        404
    } else if !action_allowed {
        403
    } else {
        200
    }
}

/// Authoritative payer binding, served only to the Resource service identity.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingBinding {
    pub source_kind: BillingBindingKind,
    pub source_id: uuid::Uuid,
    pub billing_project_id: uuid::Uuid,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingBindingKind {
    Consumer,
    Project,
    Course,
}

/// Complete snapshot, not a boolean supplied by an administrator request.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingBindings {
    pub bindings: Vec<BillingBinding>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryUser {
    pub issuer: String,
    pub subject_id: String,
    pub username: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryQuery {
    pub query: String,
}
