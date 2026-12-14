use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Parameter {
    pub default: Option<Value>,
    pub fields: Vec<ParameterField>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParameterField {
    pub resource: String,
    pub pointer: String,
}
pub use crate::resource::ResourceKind;
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeletePolicy {
    Delete,
    Retain,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateResource {
    pub name: String,
    pub kind: ResourceKind,
    pub spec: Value,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub delete_policy: DeletePolicy,
    #[serde(default)]
    pub guest_supports_virtiofs: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedDirectory {
    pub size_gi_b: u32,
    #[serde(default)]
    pub backing: crate::resource::VolumeBacking,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateInput {
    pub name: String,
    pub version: String,
    /// Omitted for legacy platform publications or to inherit an existing family.
    #[serde(default)]
    pub visibility: TemplateVisibility,
    #[serde(default)]
    pub owner_id: Option<Uuid>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Parameter>,
    pub shared_directory: Option<SharedDirectory>,
    pub resources: Vec<TemplateResource>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TemplateVisibility {
    #[default]
    Platform,
    Project,
    Course,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateVersion {
    pub id: Uuid,
    #[serde(flatten)]
    pub template: TemplateInput,
    pub created_at: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SshEndpoint {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub host_key: String,
    pub credential_secret_ref: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateWorkspace {
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    pub name: String,
    pub template_version_id: Option<Uuid>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Value>,
    #[serde(default)]
    pub ssh_endpoints: Vec<SshEndpoint>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateWorkspace {
    pub name: String,
    pub ssh_endpoints: Vec<SshEndpoint>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceBinding {
    pub logical_name: String,
    pub resource_id: Uuid,
    pub depends_on: Vec<String>,
    pub shared: bool,
    pub delete_policy: DeletePolicy,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workspace {
    pub id: Uuid,
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    pub name: String,
    pub template_version_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_directory_backing: Option<crate::resource::VolumeBacking>,
    /// Native pi launch policy, fixed at creation by the assignment release.
    #[serde(default)]
    pub pi_enabled: bool,
    pub parameters: BTreeMap<String, Value>,
    pub status: String,
    pub revision: u64,
    pub created_at: String,
    pub ssh_endpoints: Vec<SshEndpoint>,
    pub resources: Vec<ResourceBinding>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradePreviewRequest {
    pub target_template_version_id: Uuid,
    pub expected_revision: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeRequest {
    pub preview_id: Uuid,
    pub expected_revision: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceFingerprint {
    pub generation: i64,
    pub spec_sha256: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeChange {
    pub logical_name: String,
    pub action: String,
    pub restart_required: bool,
    pub deletes_resource: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradePreview {
    pub preview_id: Uuid,
    pub workspace_id: Uuid,
    pub target_template_version_id: Uuid,
    pub expected_revision: u64,
    pub expires_at: String,
    pub resource_fingerprints: BTreeMap<String, ResourceFingerprint>,
    pub changes: Vec<UpgradeChange>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceResult {
    pub logical_name: String,
    /// Null while the step has not created its resource yet.
    pub resource_id: Option<Uuid>,
    pub status: String,
    pub operation_id: Option<Uuid>,
    pub diagnostic: Option<Value>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceOperation {
    pub operation_id: Uuid,
    pub workspace_id: Uuid,
    pub status: String,
    pub action: String,
    pub results: Vec<ResourceResult>,
    pub created_at: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PiMode {
    Interactive,
    Rpc,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePiSession {
    pub mode: PiMode,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PiSession {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub mode: PiMode,
    pub terminal_id: Option<Uuid>,
    pub status: String,
    pub created_at: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptedWorkspaceOperation {
    pub workspace_id: Uuid,
    pub operation_id: Uuid,
    pub status: crate::platform::AcceptedStatus,
    pub status_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pi_session_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutingTemplate {
    pub template_version_id: Uuid,
    pub image_id: Uuid,
    pub report_image_id: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutingWorkspace {
    pub workspace_id: Uuid,
    pub assignment_id: Uuid,
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    #[serde(flatten)]
    pub template: RoutingTemplate,
    pub resources: BTreeMap<String, Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationAuthorization {
    pub operation_id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub billing_project_id: Uuid,
    pub scope: Value,
    pub actor: String,
    pub actor_issuer: String,
    pub client_id: String,
    pub action: String,
    pub status: crate::platform::OperationStatus,
}
