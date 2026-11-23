//! General resource-platform wire types. Native specs are interpreted by kind;
//! unsupported kinds must fail with capability_unavailable, never fake success.
use crate::UtcTimestamp;
pub use crate::platform::{AcceptedOperation, ListQuery, OperationStatus, Page};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
mod admin;
pub use admin::*;

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Container,
    Vm,
    Task,
    Volume,
    Network,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerService {
    Sandbox,
    Workspace,
    Experiment,
    Project,
}
impl OwnerService {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Workspace => "workspace",
            Self::Experiment => "experiment",
            Self::Project => "project",
        }
    }
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceOwner {
    pub project_id: Uuid,
    pub owner_service: OwnerService,
    pub owner_id: Uuid,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceRef {
    pub resource_id: Uuid,
    pub cluster_id: Uuid,
    pub api_version: String,
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub uid: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateResource {
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    pub owner: ResourceOwner,
    pub kind: ResourceKind,
    pub spec: Value,
}
/// Every profile is validated by Resource with the same rules regardless of owner.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerResourceSpec {
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// Write-only: accepted on create, never returned. Values are encrypted by Resource.
    #[serde(default, skip_serializing)]
    pub secret_env: std::collections::BTreeMap<String, String>,
    /// Server-assigned names of the stored `secretEnv` values; rejected on create.
    #[serde(default)]
    pub secret_env_names: Vec<String>,
    #[serde(default)]
    pub ports: Vec<u16>,
    #[serde(default)]
    pub volumes: Vec<VolumeMount>,
    /// Attached subnet interfaces (Multus); `networkId` must name a subnet network.
    #[serde(default)]
    pub interfaces: Vec<ContainerInterfaceRequest>,
    pub profile: ContainerProfile,
    pub max_expires_at: Option<UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerProfile {
    pub name: String,
    pub image_id: Uuid,
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "diskGiB")]
    pub disk_gib: u32,
    #[serde(default)]
    pub sudo: bool,
    #[serde(default)]
    pub docker_mode: DockerMode,
    #[serde(default)]
    pub gpu: Option<GpuRequest>,
    #[serde(default)]
    pub node_group: Option<String>,
    pub egress_policy: String,
    pub max_timeout_seconds: u64,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeDeletePolicy {
    Delete,
    Retain,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeResourceSpec {
    pub shared: bool,
    pub private: bool,
    #[serde(rename = "diskGiB")]
    pub disk_gib: u32,
    pub delete_policy: VolumeDeletePolicy,
    #[serde(default)]
    pub backing: VolumeBacking,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeMount {
    pub resource_id: Uuid,
    pub mount_path: String,
    pub sub_path: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateResource {
    pub spec: Value,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStatus {
    Creating,
    Ready,
    Stopped,
    Deleting,
    Deleted,
    Failed,
    Unknown,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resource {
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub billing_project_id: Uuid,
    pub cluster_id: Uuid,
    pub owner: ResourceOwner,
    pub kind: ResourceKind,
    pub status: ResourceStatus,
    pub spec: Value,
    pub native_config: Option<Value>,
    pub references: Vec<ResourceRef>,
    pub conditions: Vec<ResourceCondition>,
    pub last_observed_at: Option<UtcTimestamp>,
    pub created_at: UtcTimestamp,
    pub revision: u64,
    pub diagnostic_code: Option<String>,
    /// Live facts of the native objects: VMI phase/node/IPs, Task phase and queue reason.
    #[serde(default)]
    pub observation: Option<ResourceObservation>,
}
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceObservation {
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub node_name: Option<String>,
    #[serde(default)]
    pub ip_addresses: Vec<String>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmFirmware {
    #[default]
    Bios,
    Uefi,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmGpuMode {
    VmPassthrough,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmGpuRequest {
    pub mode: VmGpuMode,
    pub count: u16,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmDataVolume {
    pub resource_id: Uuid,
    pub name: String,
    #[serde(default)]
    pub read_only: bool,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmSharedDirectory {
    pub resource_id: Uuid,
    pub mount_path: String,
}
/// `networkId` absent: the Pod network (masquerade, egress policy applies).
/// Present: an attached `network` resource of the same project (bridge).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmInterfaceRequest {
    pub name: String,
    #[serde(default)]
    pub network_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkRoute {
    pub destination: String,
    pub gateway: String,
}
/// Project subnet (Kube-OVN, isolated VPC). No NAT or egress in V0.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubnetSpec {
    pub cidr: String,
    /// Defaults to the first usable address.
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub dns: Vec<String>,
    #[serde(default)]
    pub routes: Vec<NetworkRoute>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkEndpointRef {
    pub resource_id: Uuid,
    pub interface_name: String,
}
/// Point-to-point /29 between two existing containers/VMs of the project; the
/// endpoints receive the new interface on their next (re)start.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkSpec {
    pub endpoints: [LinkEndpointRef; 2],
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum NetworkResourceSpec {
    Subnet(SubnetSpec),
    Link(LinkSpec),
}
/// KubeVirt VM from a ready catalog `vm_disk` image. The system disk is cloned
/// on the deployment VM-disk class; `local` volumes pin the VM to their node.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmResourceSpec {
    pub image_id: Uuid,
    pub cpu: u32,
    pub memory: String,
    #[serde(rename = "systemDiskGiB")]
    pub system_disk_gib: u32,
    #[serde(default)]
    pub firmware: VmFirmware,
    #[serde(default)]
    pub data_volumes: Vec<VmDataVolume>,
    #[serde(default)]
    pub shared_directories: Vec<VmSharedDirectory>,
    #[serde(default)]
    pub interfaces: Vec<VmInterfaceRequest>,
    #[serde(default)]
    pub ssh_authorized_keys: Vec<String>,
    #[serde(default)]
    pub gpu: Option<VmGpuRequest>,
    #[serde(default)]
    pub node_group: Option<String>,
    pub egress_policy: String,
    #[serde(default)]
    pub start: bool,
}
/// Additional container interface on an attached subnet `network` resource.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerInterfaceRequest {
    pub name: String,
    pub network_id: Uuid,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskClass {
    #[default]
    Batch,
    /// Builds a Containerfile from the input artifacts into a project image.
    Build,
}
/// A ready artifact of the same project, placed at `path` under `/workspace`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskInputArtifact {
    pub artifact_id: Uuid,
    pub path: String,
}
/// Kueue-queued gVisor Job. GPU tasks are refused with `capability_unavailable`.
/// `batch` runs `argv` in the ready container image `imageId`; `outputPaths`
/// are published as artifacts. `build` runs the deployment's rootless `BuildKit`
/// on the `Containerfile` among the inputs (no `imageId`, `argv` or `outputPaths`)
/// and registers the result as project image `imageName`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskResourceSpec {
    #[serde(default)]
    pub image_id: Option<Uuid>,
    /// `build` only: name of the registered project image.
    #[serde(default)]
    pub image_name: Option<String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    pub cpu: String,
    pub memory: String,
    #[serde(default)]
    pub gpu: Option<GpuRequest>,
    /// 1..=86400.
    pub timeout_seconds: u32,
    #[serde(default)]
    pub input_artifacts: Vec<TaskInputArtifact>,
    #[serde(default)]
    pub output_paths: Vec<String>,
    #[serde(default)]
    pub node_group: Option<String>,
    pub egress_policy: String,
    #[serde(default)]
    pub class: TaskClass,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleKind {
    Vnc,
    Serial,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateConsole {
    pub kind: ConsoleKind,
}
/// `connectUrl` is a Gateway path; the browser first calls `POST /api/v1/consoles/{id}/connect`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Console {
    pub console_id: Uuid,
    pub connect_url: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTunnel {
    pub port: u16,
}
/// `ticket` is shown once: valid 30 s, one use, bound to the requesting actor.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Tunnel {
    pub tunnel_id: Uuid,
    pub ticket: String,
    pub connect_url: String,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceCondition {
    pub r#type: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceManifest {
    pub manifest: Value,
    pub resource_version: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceOperation {
    pub operation_id: Uuid,
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub action: String,
    pub status: OperationStatus,
    pub result: Option<Value>,
    pub diagnostic_code: Option<String>,
    pub detail: Option<String>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u16>,
    pub project_id: Option<Uuid>,
    pub cluster_id: Option<Uuid>,
    pub owner_id: Option<Uuid>,
    pub kind: Option<ResourceKind>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateExecution {
    pub execution_id: Option<Uuid>,
    pub argv: Option<Vec<String>>,
    pub shell: Option<String>,
    #[serde(default = "workspace")]
    pub cwd: String,
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
}
fn workspace() -> String {
    "/workspace".into()
}
const fn timeout() -> u64 {
    120
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    Interrupted,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    SessionDeleted,
    MaxLifetime,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CancelExecution {
    pub cancel_reason: Option<CancelReason>,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutputPreview {
    pub text: String,
    pub next_offset: u64,
    pub truncated: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Execution {
    pub execution_id: Uuid,
    pub resource_id: Uuid,
    pub state: ExecutionState,
    pub argv: Option<Vec<String>>,
    pub shell: Option<String>,
    pub cwd: String,
    pub timeout_seconds: u64,
    pub created_at: UtcTimestamp,
    pub started_at: Option<UtcTimestamp>,
    pub finished_at: Option<UtcTimestamp>,
    pub exit_code: Option<i32>,
    pub cancel_requested: bool,
    pub cancel_reason: Option<CancelReason>,
    pub diagnostic_code: Option<String>,
    pub stdout: OutputPreview,
    pub stderr: OutputPreview,
    pub output_available: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ExecutionEvent {
    Stdout {
        id: String,
        offset: u64,
        data: String,
    },
    Stderr {
        id: String,
        offset: u64,
        data: String,
    },
    State {
        id: String,
        state: ExecutionState,
        exit_code: Option<i32>,
        diagnostic_code: Option<String>,
        cancel_reason: Option<CancelReason>,
    },
    Result {
        id: String,
        state: ExecutionState,
        exit_code: Option<i32>,
        diagnostic_code: Option<String>,
        cancel_reason: Option<CancelReason>,
    },
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    pub r#type: String,
    pub size: u64,
    pub modified_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileList {
    pub entries: Vec<FileEntry>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileText {
    pub path: String,
    pub text: String,
    pub sha256: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileWrite {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishArtifacts {
    pub paths: Vec<String>,
    pub retention_seconds: Option<u64>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub artifact_id: Uuid,
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub media_type: String,
    pub size: u64,
    pub sha256: String,
    pub created_at: UtcTimestamp,
    pub expires_at: UtcTimestamp,
    pub download_url: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishedArtifacts {
    pub items: Vec<Artifact>,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTerminal {}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Terminal {
    pub terminal_id: Uuid,
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub session: String,
    pub created_at: UtcTimestamp,
}
/// Answer of the internal terminal/console/tunnel `authorize` checks: the
/// endpoint's owning resource and project and the caller's effective role in
/// that project (Gateway connection audit events).
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizedEndpoint {
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub role: crate::platform::EffectiveProjectRole,
}
/// Gateway-issued, cookie-bound one-use terminal connection location (never a credential URL).
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalHandoff {
    pub connect_url: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceMetrics {
    pub available: bool,
    pub cpu_cores: Option<f64>,
    pub memory_bytes: Option<f64>,
    pub observed_at: Option<UtcTimestamp>,
}

/// Registered physical cluster identity; credential locators are never public.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cluster {
    pub id: Uuid,
    pub name: String,
    pub kube_system_uid: String,
    pub api_server: String,
    pub access_base_url: String,
    pub labels: std::collections::BTreeMap<String, String>,
    /// Last worker observation of the cluster's API reachability.
    pub status: ClusterStatus,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterStatus {
    Ready,
    Unknown,
}
