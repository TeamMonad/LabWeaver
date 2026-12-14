use crate::UtcTimestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DockerMode {
    #[default]
    None,
    Rootless,
    Privileged,
}
impl DockerMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rootless => "rootless",
            Self::Privileged => "privileged",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuShareMode {
    Exclusive,
    TimeSlice,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GpuRequest {
    pub mode: GpuShareMode,
    pub count: u16,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeBacking {
    #[default]
    Local,
    Network,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressMode {
    Public,
    Allowlist,
    None,
}
impl EgressMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Allowlist => "allowlist",
            Self::None => "none",
        }
    }
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fqdn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    pub ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_model_endpoint: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressPolicy {
    pub name: String,
    pub revision: u64,
    pub mode: EgressMode,
    pub tcp_ports: Vec<u16>,
    pub rules: Vec<EgressRule>,
    pub description: String,
    pub updated_at: UtcTimestamp,
    pub affected_resources: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressPolicyList {
    pub items: Vec<EgressPolicy>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressPolicySummary {
    pub name: String,
    pub mode: EgressMode,
    pub description: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressPolicySummaryList {
    pub items: Vec<EgressPolicySummary>,
}
fn web_ports() -> Vec<u16> {
    vec![80, 443]
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateEgressPolicy {
    pub name: String,
    pub mode: EgressMode,
    #[serde(default = "web_ports")]
    pub tcp_ports: Vec<u16>,
    #[serde(default)]
    pub rules: Vec<EgressRule>,
    #[serde(default)]
    pub description: String,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateEgressPolicy {
    pub mode: Option<EgressMode>,
    pub tcp_ports: Option<Vec<u16>>,
    pub rules: Option<Vec<EgressRule>>,
    pub description: Option<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Container,
    VmDisk,
}
impl ImageKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::VmDisk => "vm_disk",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageStatus {
    Importing,
    Verifying,
    Ready,
    Failed,
    Disabled,
}
impl ImageStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Verifying => "verifying",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Disabled => "disabled",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadFormat {
    DockerArchive,
    OciArchive,
    Qcow2,
    Raw,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarborImageSource {
    pub reference: String,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadImageSource {
    pub format: UploadFormat,
    pub sha256: String,
    pub size_bytes: u64,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcImageSource {
    pub product: String,
    #[serde(default)]
    pub version: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinImageSource {
    pub name: String,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageSource {
    Harbor(HarborImageSource),
    Upload(UploadImageSource),
    Lxc(LxcImageSource),
    Builtin(BuiltinImageSource),
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Ok,
    Unavailable,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellSource {
    Image,
    Toolbox,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImageCapabilities {
    #[serde(default)]
    pub desktop: bool,
    pub user: String,
    pub uid: u32,
    pub home: String,
    pub shell: ShellSource,
    pub sudo: CapabilityState,
    pub docker: CapabilityState,
    pub tmux: CapabilityState,
}
/// Administrator-declared properties of a VM disk, not a live guest health check.
/// Without a declaration cloud-init uses the image's own default user.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmImageCapabilities {
    pub default_user: String,
    pub guest_agent: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageFailure {
    pub code: String,
    pub detail: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageScanStatus {
    Scanned,
    Unscanned,
    Unsupported,
}
impl ImageScanStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scanned => "scanned",
            Self::Unscanned => "unscanned",
            Self::Unsupported => "unsupported",
        }
    }
}
/// Vulnerability scan result shown with an image. A scan never blocks an import;
/// `summary` carries the reason when the status is `unscanned` or `unsupported`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageScan {
    pub status: ImageScanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<u32>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Image {
    pub image_id: Uuid,
    pub name: String,
    pub kind: ImageKind,
    pub source: ImageSource,
    pub project_id: Option<Uuid>,
    pub digest: Option<String>,
    pub status: ImageStatus,
    pub capabilities: Option<ImageCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_capabilities: Option<VmImageCapabilities>,
    pub size_bytes: Option<u64>,
    pub failure: Option<ImageFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<ImageScan>,
    pub references: u64,
    pub created_at: UtcTimestamp,
    pub revision: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageList {
    pub items: Vec<Image>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateImage {
    pub name: String,
    pub kind: ImageKind,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    pub source: ImageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_capabilities: Option<VmImageCapabilities>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadTarget {
    pub url: String,
    pub required_headers: BTreeMap<String, String>,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatedImage {
    pub image: Image,
    pub upload: Option<UploadTarget>,
}
/// The response of a project-scoped image upload. The presigned target is present
/// only while an upload image waits for its file.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageUpload {
    pub image: Image,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<UploadTarget>,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateImage {
    pub name: Option<String>,
    pub status: Option<ImageStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_capabilities: Option<VmImageCapabilities>,
}
/// Promotion takes no arguments; the empty object keeps the shared mutation
/// extractor and generated clients on the usual JSON body path.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromoteImage {}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcCatalogEntry {
    pub product: String,
    pub os: String,
    pub release: String,
    pub variant: String,
    pub latest_version: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcCatalog {
    pub items: Vec<LxcCatalogEntry>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinImageRef {
    pub image_id: Uuid,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeGpuMode {
    Exclusive,
    TimeSlice,
    VmPassthrough,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuantityUsage {
    pub allocatable: String,
    pub requested: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RawfileUsage {
    pub remaining_bytes: Option<u64>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GpuHolder {
    pub stage: Option<String>,
    pub namespace: String,
    pub pod: String,
    pub resource_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeGpu {
    pub model: String,
    pub mode: NodeGpuMode,
    pub config: Option<String>,
    pub resource_name: String,
    pub allocatable: u64,
    pub allocated: Option<u64>,
    pub holders: Option<Vec<GpuHolder>>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminNode {
    pub maintenance_allowed: bool,
    pub name: String,
    pub node_group: Option<String>,
    pub ready: bool,
    pub cpu: QuantityUsage,
    pub memory: QuantityUsage,
    pub rawfile: RawfileUsage,
    pub egress_direct: bool,
    pub gpu: Vec<NodeGpu>,
    pub admin_stage: Option<String>,
    pub resource_version: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminNodeList {
    pub items: Vec<AdminNode>,
    pub node_admin: bool,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateNode {
    pub node_group: Option<String>,
    pub gpu_config: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeGroupGpu {
    pub model: String,
    pub mode: NodeGpuMode,
    pub allocatable: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeGroup {
    pub name: String,
    pub nodes: Vec<String>,
    pub gpu: Vec<NodeGroupGpu>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeGroupList {
    pub items: Vec<NodeGroup>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLimits {
    pub project_id: Uuid,
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "storageGiB")]
    pub storage_gib: u32,
    pub gpu: u32,
    pub vm_count: u32,
    pub privileged_containers: bool,
    pub revision: u64,
    pub is_default: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutProjectLimits {
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "storageGiB")]
    pub storage_gib: u32,
    pub gpu: u32,
    pub vm_count: u32,
    pub privileged_containers: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueQuota {
    pub node_group: String,
    pub cpu: String,
    pub memory: String,
    pub ephemeral_storage: String,
    pub gpu: u32,
    pub gpu_shared: u32,
    pub revision: u64,
    pub applied: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutQueueQuota {
    pub cpu: String,
    pub memory: String,
    pub ephemeral_storage: String,
    pub gpu: u32,
    pub gpu_shared: u32,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueFlavorUsage {
    pub node_group: String,
    pub usage: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueWorkload {
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub phase: Option<String>,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueOverview {
    pub cluster_queue: String,
    pub quotas: Vec<QueueQuota>,
    pub usage: Option<Vec<QueueFlavorUsage>>,
    pub workloads: Vec<QueueWorkload>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OffboardSubject {
    pub issuer: String,
    pub subject: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OffboardReceipt {
    pub projects: u32,
    pub stopped_resources: u32,
    pub cancelled_tasks: u32,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectPurgeStatus {
    Running,
    Succeeded,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPurge {
    pub project_id: Uuid,
    pub operation_id: Uuid,
    pub status: ProjectPurgeStatus,
    pub status_url: String,
    pub remaining_resources: u32,
    pub remaining_artifacts: u32,
    pub requested_at: UtcTimestamp,
    pub completed_at: Option<UtcTimestamp>,
}
