//! Workspace and immutable template wire contracts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Parameter {
    pub default: Option<Value>,
    /// JSON pointers into resource specs; only these exact fields are substituted.
    pub fields: Vec<ParameterField>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParameterField {
    pub resource: String,
    pub pointer: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Container,
    Vm,
    Task,
    Volume,
    Network,
}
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
    /// Required and true for a VM that mounts the shared directory.
    #[serde(default)]
    pub guest_supports_virtiofs: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedDirectory {
    pub size_gi_b: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateInput {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub parameters: BTreeMap<String, Parameter>,
    pub shared_directory: Option<SharedDirectory>,
    pub resources: Vec<TemplateResource>,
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
    /// OpenSSH public host key, verified against the remote endpoint on save.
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
    pub resource_id: Uuid,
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
