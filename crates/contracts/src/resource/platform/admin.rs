//! Platform governance DTOs: runtime options, egress policies, the image
//! catalog, node/GPU administration and per-project limits.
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
/// Time-slice requests require `count == 1`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GpuRequest {
    pub mode: GpuShareMode,
    pub count: u16,
}
/// `local` uses node-local Rawfile RWO storage; `network` uses NFS and only VMs may mount it.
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
/// Exactly one of `fqdn` or `cidr` is set.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fqdn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    pub ports: Vec<u16>,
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
    /// Live resources compiled from this policy.
    pub affected_resources: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressPolicyList {
    pub items: Vec<EgressPolicy>,
}
/// Member-visible policy facts only.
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
    /// Digest-pinned reference on the platform Harbor.
    pub reference: String,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadImageSource {
    pub format: UploadFormat,
    /// Lowercase hex SHA256 of the uploaded file; the import verifies it.
    pub sha256: String,
    pub size_bytes: u64,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcImageSource {
    /// Simplestreams product key, e.g. `ubuntu:noble:amd64:cloud`.
    pub product: String,
    /// Absent selects the latest version at creation time.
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
    /// Seeded by the worker from deployment settings; never accepted from the API.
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
/// `lw-runtime selftest` output for container images.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImageCapabilities {
    pub user: String,
    pub uid: u32,
    pub home: String,
    pub shell: ShellSource,
    pub sudo: CapabilityState,
    pub docker: CapabilityState,
    pub tmux: CapabilityState,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageFailure {
    pub code: String,
    pub detail: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Image {
    pub image_id: Uuid,
    pub name: String,
    pub kind: ImageKind,
    pub source: ImageSource,
    /// Absent for global images.
    pub project_id: Option<Uuid>,
    pub digest: Option<String>,
    pub status: ImageStatus,
    pub capabilities: Option<ImageCapabilities>,
    pub size_bytes: Option<u64>,
    pub failure: Option<ImageFailure>,
    /// Live resources pinned to this image.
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
}
/// Exact-length presigned PUT; the URL is a credential and is never persisted.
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
/// `status` may only toggle between `ready` and `disabled`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateImage {
    pub name: Option<String>,
    pub status: Option<ImageStatus>,
}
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
/// Internal lookup result for a ready builtin catalog image.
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
/// `requested` is absent when this stage cannot list Pods cluster-wide.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuantityUsage {
    pub allocatable: String,
    pub requested: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RawfileUsage {
    /// Absent when Prometheus has no sample.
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
    /// `nvidia.com/device-plugin.config` label; absent for VM passthrough.
    pub config: Option<String>,
    pub resource_name: String,
    pub allocatable: u64,
    /// Absent when this stage cannot list Pods cluster-wide.
    pub allocated: Option<u64>,
    pub holders: Option<Vec<GpuHolder>>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminNode {
    pub name: String,
    pub node_group: Option<String>,
    pub ready: bool,
    pub cpu: QuantityUsage,
    pub memory: QuantityUsage,
    pub rawfile: RawfileUsage,
    pub egress_direct: bool,
    pub gpu: Vec<NodeGpu>,
    /// Stage holding node/GPU administration.
    pub admin_stage: Option<String>,
    /// Node `resourceVersion`, the `If-Match` value for PATCH.
    pub resource_version: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminNodeList {
    pub items: Vec<AdminNode>,
    /// True when this stage holds node/GPU administration (PATCH allowed).
    pub node_admin: bool,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateNode {
    pub node_group: Option<String>,
    /// `exclusive` or `time-slice-{2,4,8,10,16}`.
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
    /// Zero while the project uses deployment defaults.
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
/// Nominal quota of one node group's flavor in the stage `ClusterQueue`.
/// `ephemeralStorage` is covered because project `LimitRange` defaults give
/// every container an ephemeral-storage request.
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
    /// `true` once the worker applied this revision to the `ClusterQueue`.
    pub applied: bool,
}
/// `If-Match: 0` adds a new node group; otherwise the current revision.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutQueueQuota {
    pub cpu: String,
    pub memory: String,
    pub ephemeral_storage: String,
    pub gpu: u32,
    pub gpu_shared: u32,
}
/// Admitted usage of one flavor (`resource name -> quantity`), from Kueue status.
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
    /// `None` when the `ClusterQueue` status could not be read.
    pub usage: Option<Vec<QueueFlavorUsage>>,
    pub workloads: Vec<QueueWorkload>,
}
/// `POST /internal/v1/subjects/offboard` (Supervisor service identity only):
/// a disabled account's solely owned projects stop consuming resources.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OffboardSubject {
    pub issuer: String,
    pub subject: String,
}
/// Idempotent: stops already requested are replayed, finished ones are not counted again.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OffboardReceipt {
    /// Live projects where the subject is the only owner.
    pub projects: u32,
    /// Stop operations accepted (or replayed) for containers and VMs.
    pub stopped_resources: u32,
    /// Stop operations accepted (or replayed) for queued or running tasks.
    pub cancelled_tasks: u32,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectPurgeStatus {
    /// Deletes are being requested or are still running.
    Running,
    /// No resource of the project is left and every artifact is deleted.
    Succeeded,
}
/// `POST /internal/v1/projects/{id}/purge` (Supervisor service identity only):
/// deletes every resource and published artifact of a project the Supervisor is
/// about to delete. Idempotent: repeated calls return the same purge, and the
/// Resource worker keeps requesting deletes until nothing is left. `statusUrl`
/// (`GET`) reports progress.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPurge {
    pub project_id: Uuid,
    pub operation_id: Uuid,
    pub status: ProjectPurgeStatus,
    pub status_url: String,
    /// Resources of the project that are not yet deleted.
    pub remaining_resources: u32,
    /// Staging or published artifacts of the project not yet deleted.
    pub remaining_artifacts: u32,
    pub requested_at: UtcTimestamp,
    pub completed_at: Option<UtcTimestamp>,
}
