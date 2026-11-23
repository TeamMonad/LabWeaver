//! VM kind (M4.1). The API resolves the catalog disk image, volumes, attached
//! networks, GPU passthrough, node pins and project quota into a trusted
//! `VmPlan`; the worker applies policy → system `DataVolume` → Halted VM and
//! drives `runStrategy`. Nothing here is public input except `VmResourceSpec`.
use crate::{
    Error,
    api::ApiState,
    attached_network::Attachment,
    container::{self, CoreError, ResourceRef},
    kubevirt::{
        self, DataDisk, DiskBus, Firmware, Initialization, ResourceContext, SharedDirectory,
        SystemDisk, VmBindings, VmClient, VmDeviceKind, VmGpu, VmInterface, VmPlan, VmSpec,
    },
    network::{self, EgressDefinition, ProjectLimits},
    store::finish,
    worker::Worker,
};
use contracts::resource::{
    CreateResource, EgressMode, OwnerService, Resource, ResourceKind, ResourceObservation,
    ResourceStatus, VmFirmware, VmInterfaceRequest, VmResourceSpec, VolumeBacking,
    VolumeResourceSpec,
};
use http::StatusCode;
use k8s_openapi::api::core::v1::{Node, PersistentVolume, PersistentVolumeClaim, ResourceQuota};
use kube::{Api, ResourceExt, core::DynamicObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const HOSTNAME: &str = "kubernetes.io/hostname";
const EGRESS_DIRECT: &str = "labweaver.io/egress-direct";
const GIB: i64 = 1 << 30;
const SSH_KEY_TYPES: [&str; 7] = [
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// `resource_locations.plan` of a VM: the trusted plan plus worker-only intent.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmRecord {
    pub plan: VmPlan,
    pub start: bool,
    pub egress_policy: String,
    /// Ready link interfaces applied to the VM template (refreshed on start).
    #[serde(default)]
    pub links: Vec<Attachment>,
}
/// Attached-subnet interfaces requested in the VM spec.
fn subnet_attachments(plan: &VmPlan) -> Vec<Attachment> {
    plan.spec
        .interfaces
        .iter()
        .filter_map(|i| {
            i.network_id.map(|network_id| Attachment {
                network_id,
                interface: i.name.clone(),
                address: None,
            })
        })
        .collect()
}
/// The applied plan: the stored plan plus link interfaces, and the Kube-OVN
/// provider annotations (fixed link addresses) of every attached interface.
#[must_use]
pub fn effective(record: &VmRecord) -> VmPlan {
    let mut plan = record.plan.clone();
    let stage = plan.context.stage;
    for link in &record.links {
        plan.spec.interfaces.push(VmInterface {
            name: link.interface.clone(),
            network_id: Some(link.network_id),
            model: "virtio".into(),
        });
        plan.bindings.network_attachments.insert(
            link.network_id,
            crate::attached_network::attachment_name(stage, link.network_id),
        );
    }
    let mut attachments = subnet_attachments(&record.plan);
    attachments.extend(record.links.iter().cloned());
    plan.bindings.template_annotations = crate::attached_network::endpoint_annotations(
        stage,
        plan.context.owner.project_id,
        &attachments,
        false,
    );
    plan
}
async fn save_record(worker: &Worker, id: Uuid, record: &VmRecord) -> Result<(), Error> {
    sqlx::query("UPDATE resource.resource_locations SET plan=$2 WHERE resource_id=$1")
        .bind(id)
        .bind(serde_json::to_value(record)?)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}

/// Scheduling facts of one node for VM placement.
#[derive(Clone, Debug, Default)]
pub struct VmNode {
    pub name: String,
    pub ready: bool,
    pub labels: BTreeMap<String, String>,
    pub allocatable: BTreeMap<String, u64>,
}
impl VmNode {
    #[must_use]
    pub fn from_node(node: &Node) -> Self {
        let facts = crate::profile::NodeFacts::from_node(node);
        Self {
            name: node.name_any(),
            ready: facts.ready,
            labels: facts.labels,
            allocatable: facts.allocatable,
        }
    }
    fn label(&self, key: &str, value: &str) -> bool {
        self.labels.get(key).map(String::as_str) == Some(value)
    }
}
/// KubeVirt-permitted PCI passthrough resources advertised by a node
/// (`nvidia.com/<model>`), never the device-plugin GPU, time-slice or MIG names.
fn passthrough(node: &VmNode, count: u16) -> Option<&str> {
    node.allocatable
        .iter()
        .find(|(name, available)| {
            name.strip_prefix("nvidia.com/")
                .is_some_and(|model| !model.starts_with("gpu") && !model.starts_with("mig-"))
                && **available >= u64::from(count)
        })
        .map(|(name, _)| name.as_str())
}

/// Placement decided before acceptance: no fallback node, GPU mode or runtime.
/// Returns the VM `nodeSelector` and the passthrough device resource name.
pub fn place(
    nodes: &[VmNode],
    node_group: Option<&str>,
    egress_direct: bool,
    gpu: Option<u16>,
    pin: Option<&str>,
) -> Result<(BTreeMap<String, String>, Option<String>), Error> {
    let mut candidates: Vec<&VmNode> = nodes
        .iter()
        .filter(|node| {
            node.ready && node_group.is_none_or(|g| node.label(crate::nodes::GROUP_LABEL, g))
        })
        .collect();
    if candidates.is_empty() {
        return Err(Error::capability(
            "No ready node in the requested node group",
        ));
    }
    if egress_direct {
        candidates.retain(|node| node.label(EGRESS_DIRECT, "true"));
        if candidates.is_empty() {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "egress_unavailable",
                "No direct-egress node in the node group for this egress policy",
            ));
        }
    }
    if let Some(count) = gpu {
        candidates.retain(|node| passthrough(node, count).is_some());
        if candidates.is_empty() {
            return Err(Error::capability(
                "No node in the node group offers the requested GPU passthrough",
            ));
        }
    }
    if let Some(pin) = pin {
        candidates.retain(|node| node.name == pin);
        if candidates.is_empty() {
            return Err(Error::unprocessable(
                "placement_conflict",
                format!(
                    "Local volumes live on node {pin}, which does not satisfy the VM's node group, egress or GPU requirements"
                ),
            ));
        }
    }
    let device = gpu
        .and_then(|count| candidates.iter().find_map(|node| passthrough(node, count)))
        .map(str::to_owned);
    let mut selector = BTreeMap::new();
    if let Some(group) = node_group {
        selector.insert(crate::nodes::GROUP_LABEL.into(), group.into());
    }
    if egress_direct {
        selector.insert(EGRESS_DIRECT.into(), "true".into());
    }
    if let Some(pin) = pin {
        selector.insert(HOSTNAME.into(), pin.into());
    }
    Ok((selector, device))
}
/// All bound `local` volumes must share one node; unbound ones bind where the VM lands.
pub fn local_pin(nodes: impl IntoIterator<Item = String>) -> Result<Option<String>, Error> {
    let nodes: BTreeSet<String> = nodes.into_iter().collect();
    if nodes.len() > 1 {
        return Err(Error::unprocessable(
            "placement_conflict",
            format!(
                "Local volumes live on different nodes: {}",
                nodes.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    Ok(nodes.into_iter().next())
}
/// The node a node-local PV is bound to: its single-valued `In` affinity on a known node.
#[must_use]
pub fn pv_node(pv: &PersistentVolume, nodes: &BTreeSet<String>) -> Option<String> {
    pv.spec
        .as_ref()?
        .node_affinity
        .as_ref()?
        .required
        .as_ref()?
        .node_selector_terms
        .iter()
        .flat_map(|term| term.match_expressions.iter().flatten())
        .find_map(|requirement| {
            let values = requirement.values.as_deref()?;
            (requirement.operator == "In" && values.len() == 1 && nodes.contains(&values[0]))
                .then(|| values[0].clone())
        })
}
pub fn check_quota(
    limits: &ProjectLimits,
    live_vms: u32,
    live_gpus: u32,
    gpu: u16,
) -> Result<(), Error> {
    if live_vms >= limits.vm_count {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "quota_exceeded",
            format!("Project VM limit ({}) reached", limits.vm_count),
        ));
    }
    if gpu > 0 && live_gpus.saturating_add(u32::from(gpu)) > limits.gpu {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "quota_exceeded",
            format!("Project GPU limit ({}) would be exceeded", limits.gpu),
        ));
    }
    Ok(())
}
/// Name of the per-project Namespace `ResourceQuota`.
const PROJECT_QUOTA: &str = "project";
fn format_millis(millis: u64) -> String {
    if millis.is_multiple_of(1000) {
        (millis / 1000).to_string()
    } else {
        format!("{millis}m")
    }
}
/// Exact binary units when possible; otherwise whole Mi rounded down, so an
/// "available" amount is never overstated.
fn format_bytes(bytes: u64) -> String {
    [("Ti", 40_u32), ("Gi", 30), ("Mi", 20), ("Ki", 10)]
        .iter()
        .find(|(_, shift)| bytes != 0 && bytes.is_multiple_of(1_u64 << shift))
        .map_or_else(
            || {
                if bytes < 1 << 20 {
                    bytes.to_string()
                } else {
                    format!("{}Mi", bytes >> 20)
                }
            },
            |(suffix, shift)| format!("{}{suffix}", bytes >> shift),
        )
}
/// Rejects a VM whose declared cpu, memory or system disk certainly cannot fit
/// the remaining Namespace `ResourceQuota`; `KubeVirt` overhead is not counted.
/// Items the quota does not limit, or reports in unparsed units, are skipped.
pub fn check_namespace_quota(
    quota: &ResourceQuota,
    cpu: u32,
    memory: &str,
    system_disk_gib: u32,
) -> Result<(), Error> {
    let Some(status) = quota.status.as_ref() else {
        return Ok(());
    };
    let (Some(hard), used) = (status.hard.as_ref(), status.used.as_ref()) else {
        return Ok(());
    };
    let check = |key: &str,
                 item: &str,
                 parse: fn(&str) -> Option<u64>,
                 format: fn(u64) -> String,
                 requested: Option<u64>|
     -> Result<(), Error> {
        let Some((hard, requested)) = hard.get(key).and_then(|q| parse(&q.0)).zip(requested) else {
            return Ok(());
        };
        let used = used
            .and_then(|u| u.get(key))
            .and_then(|q| parse(&q.0))
            .unwrap_or(0);
        let available = hard.saturating_sub(used);
        if requested > available {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "quota_exceeded",
                format!(
                    "Project {item} quota exceeded: requested {}, available {}",
                    format(requested),
                    format(available)
                ),
            ));
        }
        Ok(())
    };
    let bytes = crate::profile::memory_bytes;
    check(
        "requests.cpu",
        "cpu",
        crate::profile::cpu_millis,
        format_millis,
        u64::from(cpu).checked_mul(1000),
    )?;
    check(
        "requests.memory",
        "memory",
        bytes,
        format_bytes,
        bytes(memory),
    )?;
    check(
        "requests.storage",
        "storage",
        bytes,
        format_bytes,
        u64::from(system_disk_gib).checked_mul(1 << 30),
    )
}
#[must_use]
pub fn valid_ssh_key(key: &str) -> bool {
    let mut parts = key.split(' ');
    key.len() <= 16 * 1024
        && !key.chars().any(char::is_control)
        && parts
            .next()
            .is_some_and(|kind| SSH_KEY_TYPES.contains(&kind))
        && parts.next().is_some_and(|body| {
            !body.is_empty()
                && body
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
        })
}
fn count(row: &sqlx::postgres::PgRow, column: &str) -> Result<u32, Error> {
    u32::try_from(row.try_get::<i64, _>(column)?).map_err(|_| Error::invalid("Invalid count"))
}
/// A same-project, same-cluster, live Volume the caller may mount.
pub async fn authorized_volume(
    s: &ApiState,
    body: &CreateResource,
    id: Uuid,
) -> Result<VolumeBacking, Error> {
    let volume = s.store.resource(id).await?;
    if volume.project_id != body.project_id
        || volume.cluster_id != body.cluster_id
        || volume.kind != ResourceKind::Volume
        || matches!(
            volume.status,
            ResourceStatus::Deleting | ResourceStatus::Deleted | ResourceStatus::Failed
        )
    {
        return Err(Error::not_found());
    }
    let spec: VolumeResourceSpec = serde_json::from_value(volume.spec)?;
    if spec.private
        && (body.owner.owner_service != OwnerService::Workspace
            || volume.owner.owner_service != OwnerService::Workspace
            || volume.owner.owner_id != body.owner.owner_id)
    {
        return Err(Error::forbidden());
    }
    if !spec.shared && volume.owner.owner_id != body.owner.owner_id {
        return Err(Error::forbidden());
    }
    Ok(spec.backing)
}
#[must_use]
pub fn claim_name(volume: Uuid) -> String {
    format!("r-{}", volume.simple())
}
/// Node of an already-bound local claim; `None` while it waits for its first consumer.
async fn bound_node(
    s: &ApiState,
    namespace: &str,
    claim: &str,
    nodes: &BTreeSet<String>,
) -> Result<Option<String>, Error> {
    let claims: Api<PersistentVolumeClaim> = Api::namespaced(s.worker.kube.clone(), namespace);
    let Some(volume) = claims
        .get_opt(claim)
        .await
        .map_err(CoreError::from)?
        .and_then(|pvc| pvc.spec.and_then(|spec| spec.volume_name))
    else {
        return Ok(None);
    };
    let volumes: Api<PersistentVolume> = Api::all(s.worker.kube.clone());
    let pv = volumes.get(&volume).await.map_err(CoreError::from)?;
    pv_node(&pv, nodes)
        .map(Some)
        .ok_or_else(|| Error::unavailable("Local volume has no observable node affinity"))
}
fn interfaces(requested: &[VmInterfaceRequest]) -> Vec<VmInterface> {
    if requested.is_empty() {
        return vec![VmInterface {
            name: "default".into(),
            network_id: None,
            model: "virtio".into(),
        }];
    }
    requested
        .iter()
        .map(|i| VmInterface {
            name: i.name.clone(),
            network_id: i.network_id,
            model: "virtio".into(),
        })
        .collect()
}

/// Refuses VM disks imported from Linux Containers: they ship no
/// `openssh-server` and are UEFI-only GPT, so the VM has no usable access.
/// Uses the recorded import source (`{"lxc":{…}}`), never the image name.
fn check_image_source(source: &Value) -> Result<(), Error> {
    if source.get("lxc").is_some() {
        return Err(Error::unprocessable(
            "capability_unavailable",
            "LXC VM images ship no SSH server and need UEFI; import the official Ubuntu cloud image instead",
        )
        .with_field("imageId", "LXC images cannot boot a VM"));
    }
    Ok(())
}

/// Authorizes a VM create and returns `(plan, storage)` for acceptance.
#[allow(clippy::too_many_lines, reason = "one linear authorization sequence")]
pub async fn authorize_create(
    s: &ApiState,
    id: Uuid,
    body: &CreateResource,
) -> Result<(Value, Value), Error> {
    let spec: VmResourceSpec = serde_json::from_value(body.spec.clone())?;
    if !(1..=64).contains(&spec.cpu)
        || !crate::profile::valid_quantity(&spec.memory, true)
        || !(1..=4096).contains(&spec.system_disk_gib)
        || spec.ssh_authorized_keys.len() > 32
        || !spec.ssh_authorized_keys.iter().all(|k| valid_ssh_key(k))
        || spec
            .node_group
            .as_deref()
            .is_some_and(|g| !contracts::names::node_group(g))
        || spec.gpu.is_some_and(|g| !(1..=8).contains(&g.count))
    {
        return Err(Error::invalid(
            "VM needs cpu 1..64, a memory quantity, systemDiskGiB 1..4096, at most 32 valid SSH keys, a valid node group and GPU count 1..8",
        ));
    }
    let pool = &s.store.pool;
    let stage = s.worker.stage;
    let image = sqlx::query(
        "SELECT kind,status,project_id,source,data_source,size_bytes FROM resource.images WHERE id=$1",
    )
    .bind(spec.image_id)
    .fetch_optional(pool)
    .await?;
    let unusable = || {
        Error::unprocessable(
            "invalid_argument",
            "Image is not a ready VM disk visible to this project",
        )
    };
    let image = image.ok_or_else(unusable)?;
    if image.try_get::<String, _>("kind")? != "vm_disk"
        || image.try_get::<String, _>("status")? != "ready"
        || image
            .try_get::<Option<Uuid>, _>("project_id")?
            .is_some_and(|owner| owner != body.project_id)
    {
        return Err(unusable());
    }
    check_image_source(&image.try_get::<Value, _>("source")?)?;
    let source: Value = image
        .try_get::<Option<Value>, _>("data_source")?
        .ok_or_else(unusable)?;
    let (Some(source_namespace), Some(source_name)) =
        (source["namespace"].as_str(), source["name"].as_str())
    else {
        return Err(unusable());
    };
    if source_namespace != crate::catalog::images_namespace(stage) {
        return Err(unusable());
    }
    if image
        .try_get::<Option<i64>, _>("size_bytes")?
        .is_some_and(|size| size > i64::from(spec.system_disk_gib) * GIB)
    {
        return Err(Error::unprocessable(
            "invalid_argument",
            "systemDiskGiB is smaller than the image's virtual size",
        ));
    }
    let (egress, egress_revision) = crate::profile::egress_mode(pool, &spec.egress_policy)
        .await?
        .ok_or_else(|| Error::unprocessable("invalid_argument", "Egress policy does not exist"))?;
    let (limits, _) =
        crate::limits::effective(pool, &s.platform.project_defaults, body.project_id).await?;
    let live = sqlx::query("SELECT count(*)::bigint AS vms,COALESCE(sum((plan->'plan'->'spec'->'gpu'->>'count')::int),0)::bigint AS gpus FROM resource.resource_locations WHERE project_id=$1 AND kind='vm' AND lifecycle NOT IN ('deleted','failed')")
        .bind(body.project_id)
        .fetch_one(pool)
        .await?;
    check_quota(
        &limits,
        count(&live, "vms")?,
        count(&live, "gpus")?,
        spec.gpu.map_or(0, |g| g.count),
    )?;
    let namespace = network::namespace_name(stage, body.project_id);
    // The project Namespace (with its quota and the worker RoleBinding) is created by
    // the first resource; before that only `check_quota`'s project limits apply.
    let bootstrapped = Api::<k8s_openapi::api::core::v1::Namespace>::all(s.worker.kube.clone())
        .get_opt(&namespace)
        .await
        .map_err(CoreError::from)?
        .is_some();
    if bootstrapped
        && let Some(quota) = Api::<ResourceQuota>::namespaced(s.worker.kube.clone(), &namespace)
            .get_opt(PROJECT_QUOTA)
            .await
            .map_err(CoreError::from)?
    {
        check_namespace_quota(&quota, spec.cpu, &spec.memory, spec.system_disk_gib)?;
    }
    let node_list: Api<Node> = Api::all(s.worker.kube.clone());
    let nodes: Vec<VmNode> = node_list
        .list(&kube::api::ListParams::default())
        .await
        .map_err(CoreError::from)?
        .items
        .iter()
        .map(VmNode::from_node)
        .collect();
    let names: BTreeSet<String> = nodes.iter().map(|n| n.name.clone()).collect();
    let mut claims = BTreeMap::new();
    let mut pins = Vec::new();
    let volumes = spec
        .data_volumes
        .iter()
        .map(|v| v.resource_id)
        .chain(spec.shared_directories.iter().map(|d| d.resource_id));
    for volume in volumes {
        if claims.contains_key(&volume) {
            return Err(Error::invalid("A volume may be attached only once"));
        }
        let claim = claim_name(volume);
        if authorized_volume(s, body, volume).await? == VolumeBacking::Local
            && let Some(node) = bound_node(s, &namespace, &claim, &names).await?
        {
            pins.push(node);
        }
        claims.insert(volume, claim);
    }
    let pin = local_pin(pins)?;
    let mut attachments = BTreeMap::new();
    for network in spec.interfaces.iter().filter_map(|i| i.network_id) {
        attachments.insert(
            network,
            crate::attached_network::subnet_attachment(s, body, network).await?,
        );
    }
    let (node_selector, device) = place(
        &nodes,
        spec.node_group.as_deref(),
        egress != EgressMode::None,
        spec.gpu.map(|g| g.count),
        pin.as_deref(),
    )?;
    let plan = VmPlan {
        context: ResourceContext {
            resource_id: id,
            cluster_id: body.cluster_id,
            stage,
            owner: container::ResourceOwner {
                project_id: body.project_id,
                owner_service: body.owner.owner_service,
                owner_id: body.owner.owner_id,
            },
        },
        spec: VmSpec {
            image_id: spec.image_id,
            cpu: spec.cpu,
            memory: spec.memory.clone(),
            firmware: match spec.firmware {
                VmFirmware::Bios => Firmware::Bios,
                VmFirmware::Uefi => Firmware::Uefi,
            },
            disk_bus: DiskBus::Virtio,
            system_disk: SystemDisk {
                size_gi_b: spec.system_disk_gib,
            },
            data_volumes: spec
                .data_volumes
                .iter()
                .map(|v| DataDisk {
                    resource_id: v.resource_id,
                    name: v.name.clone(),
                    read_only: v.read_only,
                })
                .collect(),
            interfaces: interfaces(&spec.interfaces),
            initialization: Initialization {
                ssh_authorized_keys: spec.ssh_authorized_keys.clone(),
            },
            gpu: spec.gpu.map(|g| VmGpu { count: g.count }),
            shared_directories: spec
                .shared_directories
                .iter()
                .map(|d| SharedDirectory {
                    resource_id: d.resource_id,
                    mount_path: d.mount_path.clone(),
                })
                .collect(),
        },
        bindings: VmBindings {
            data_source_name: source_name.into(),
            data_source_namespace: source_namespace.into(),
            storage_class: s.platform.vm_disk_storage_class.clone(),
            architecture: "amd64".into(),
            claims,
            network_attachments: attachments,
            device: device.map(|d| (VmDeviceKind::HostDevice, d)),
            node_selector,
            template_annotations: BTreeMap::new(),
        },
    };
    plan.validate()?;
    let record = VmRecord {
        plan,
        start: spec.start,
        egress_policy: spec.egress_policy.clone(),
        links: vec![],
    };
    Ok((
        serde_json::to_value(record)?,
        json!({"egressPolicy":spec.egress_policy,"egressPolicyRevision":egress_revision}),
    ))
}

#[must_use]
pub fn context(stage: container::Stage, resource: &Resource) -> ResourceContext {
    ResourceContext {
        resource_id: resource.resource_id,
        cluster_id: resource.cluster_id,
        stage,
        owner: container::ResourceOwner {
            project_id: resource.project_id,
            owner_service: resource.owner.owner_service,
            owner_id: resource.owner.owner_id,
        },
    }
}
/// The resource's CNP (`network::vm_policy`), labelled as an owned object of `context`.
pub fn policy(
    worker: &Worker,
    context: &ResourceContext,
    egress: &EgressDefinition,
) -> Result<DynamicObject, Error> {
    let mut policy = network::vm_policy(
        context.stage,
        context.owner.project_id,
        context.resource_id,
        &worker.facts,
        &worker.endpoints,
        egress,
    )?;
    policy.metadata.labels = Some(context.labels());
    Ok(policy)
}
/// Server-side apply over an existing object owned by `context`; foreign or missing fails closed.
pub async fn reapply_owned(
    worker: &Worker,
    context: &ResourceContext,
    mut object: DynamicObject,
) -> Result<(), Error> {
    let types = object
        .types
        .as_ref()
        .ok_or_else(|| Error::invalid("GVK absent"))?;
    let api: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &context.namespace(),
        &network::api_resource(&types.api_version, &types.kind),
    );
    let existing = api
        .get_opt(&object.name_any())
        .await
        .map_err(CoreError::from)?
        .ok_or(CoreError::IdentityChanged)?;
    if !context
        .labels()
        .iter()
        .all(|(k, v)| existing.labels().get(k) == Some(v))
    {
        return Err(CoreError::IdentityChanged.into());
    }
    object.metadata.uid = existing.uid();
    api.patch(
        &object.name_any(),
        // Forced like container::reapply_owned: the creating POST's `Update`
        // entry is a separate SSA owner of the same fields.
        &kube::api::PatchParams::apply(container::SPEC_MANAGER).force(),
        &kube::api::Patch::Apply(&object),
    )
    .await
    .map_err(CoreError::from)?;
    Ok(())
}
pub fn find<'a>(refs: &'a [ResourceRef], kind: &str) -> Result<&'a ResourceRef, Error> {
    refs.iter()
        .find(|r| r.kind == kind)
        .ok_or_else(|| Error::conflict(format!("{kind} reference missing")))
}
pub async fn load(worker: &Worker, id: Uuid) -> Result<(Value, Vec<ResourceRef>), Error> {
    let row = sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
        .bind(id)
        .fetch_one(&worker.store.pool)
        .await?;
    Ok((
        row.try_get("plan")?,
        serde_json::from_value(row.try_get("refs")?)?,
    ))
}
/// Creates the next missing object, records its UID and returns `false`;
/// `true` once every object exists with its recorded identity.
pub async fn create_next(
    worker: &Worker,
    context: &ResourceContext,
    objects: &[DynamicObject],
    refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    for object in objects {
        let kind = object.types.as_ref().map_or("", |t| t.kind.as_str());
        let recorded = refs
            .iter()
            .find(|r| r.kind == kind && r.name == object.name_any());
        let target = kubevirt::create_owned(
            &worker.kube,
            context,
            object,
            recorded.map(|r| r.uid.as_str()),
        )
        .await?;
        if recorded.is_none() {
            refs.push(target);
            worker.save_refs(context.resource_id, refs).await?;
            return Ok(false);
        }
    }
    Ok(true)
}
pub async fn complete_create(
    worker: &Worker,
    operation: Uuid,
    primary: &ResourceRef,
    lifecycle: &str,
) -> Result<(), Error> {
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2,uid=$3,name=$4,namespace=$5,api_version=$6 WHERE resource_id=$1 AND lifecycle='creating'")
        .bind(primary.resource_id)
        .bind(lifecycle)
        .bind(&primary.uid)
        .bind(&primary.name)
        .bind(&primary.namespace)
        .bind(&primary.api_version)
        .execute(&mut *tx)
        .await?;
    finish(
        &mut tx,
        operation,
        &json!({"resourceId":primary.resource_id}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
pub async fn record_egress_revision(
    worker: &Worker,
    id: Uuid,
    refs: &[ResourceRef],
    revision: i64,
) -> Result<(), Error> {
    if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
        // This tick creates the CNP from exactly this revision; later edits recompile.
        sqlx::query(
            "UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1",
        )
        .bind(id)
        .bind(revision)
        .execute(&worker.store.pool)
        .await?;
    }
    Ok(())
}
fn vmi_running(vmi: Option<&DynamicObject>) -> bool {
    vmi.is_some_and(|v| v.data["status"]["phase"] == "Running")
}

pub async fn create(worker: &Worker, operation: Uuid, id: Uuid) -> Result<(), Error> {
    let (plan, mut refs) = load(worker, id).await?;
    let mut record: VmRecord = serde_json::from_value(plan)?;
    if !refs.iter().any(|r| r.kind == "VirtualMachine") {
        if !crate::networks::subnets_ready(worker, &subnet_attachments(&record.plan)).await? {
            return Ok(());
        }
        let links = crate::networks::link_attachments(worker, id).await?;
        if links != record.links {
            record.links = links;
            save_record(worker, id, &record).await?;
        }
    }
    let applied = effective(&record);
    let plan = &applied;
    let (egress, revision) =
        crate::egress::definition(&worker.store.pool, &record.egress_policy).await?;
    record_egress_revision(worker, id, &refs, revision).await?;
    let objects = [
        policy(worker, &plan.context, &egress)?,
        plan.render_system_disk()?,
        plan.render_vm()?,
    ];
    if !create_next(worker, &plan.context, &objects, &mut refs).await? {
        return Ok(());
    }
    let client = VmClient::new(worker.kube.clone());
    let disk = client
        .observe(find(&refs, "DataVolume")?)
        .await?
        .ok_or_else(|| Error::conflict("System disk disappeared during creation"))?;
    let disk_phase = disk.data["status"]["phase"].as_str().unwrap_or_default();
    if disk_phase == "Failed" {
        return Err(Error::unprocessable(
            "resource_creation_failed",
            "System disk clone failed",
        ));
    }
    let vm = find(&refs, "VirtualMachine")?;
    let lifecycle = if record.start {
        let actual = client
            .observe(vm)
            .await?
            .ok_or_else(|| Error::conflict("VM disappeared during creation"))?;
        if actual.data["spec"]["runStrategy"] == "Halted" {
            client.set_running(vm, true).await?;
            return Ok(());
        }
        if !vmi_running(client.vmi(vm).await?.as_ref()) {
            return Ok(());
        }
        "ready"
    } else {
        if !matches!(
            disk_phase,
            "Succeeded" | "WaitForFirstConsumer" | "PendingPopulation"
        ) {
            return Ok(());
        }
        "stopped"
    };
    complete_create(worker, operation, vm, lifecycle).await
}
/// Start/stop converge `runStrategy` first, then wait for the VMI to exist/vanish.
pub async fn run_state(
    worker: &Worker,
    operation: Uuid,
    id: Uuid,
    running: bool,
) -> Result<(), Error> {
    let (stored, refs) = load(worker, id).await?;
    let vm = find(&refs, "VirtualMachine")?;
    let client = VmClient::new(worker.kube.clone());
    let actual = client.observe(vm).await?.ok_or_else(Error::not_found)?;
    let desired = if running { "RerunOnFailure" } else { "Halted" };
    if actual.data["spec"]["runStrategy"] != desired {
        if running {
            // Halted VM: links created or deleted since the last start apply now.
            let mut record: VmRecord = serde_json::from_value(stored)?;
            let links = crate::networks::link_attachments(worker, id).await?;
            if links != record.links {
                record.links = links;
                reapply_owned(
                    worker,
                    &record.plan.context,
                    effective(&record).render_vm()?,
                )
                .await?;
                save_record(worker, id, &record).await?;
            }
        }
        client.set_running(vm, running).await?;
        return Ok(());
    }
    let vmi = client.vmi(vm).await?;
    let done = if running {
        vmi_running(vmi.as_ref())
    } else {
        vmi.is_none()
    };
    if !done {
        return Ok(());
    }
    let mut tx = worker.store.pool.begin().await?;
    sqlx::query(
        "UPDATE resource.resource_locations SET lifecycle=$2,revision=revision+1 WHERE resource_id=$1",
    )
    .bind(id)
    .bind(if running { "ready" } else { "stopped" })
    .execute(&mut *tx)
    .await?;
    finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
    tx.commit().await?;
    Ok(())
}
/// Records owned objects that exist but were never recorded (lost create
/// responses). Returns `true` when it recorded one, so the caller re-ticks.
pub async fn capture_named(
    worker: &Worker,
    context: &ResourceContext,
    refs: &mut Vec<ResourceRef>,
    expected: &[(&str, &str, String)],
) -> Result<bool, Error> {
    let namespace = context.namespace();
    for (api_version, kind, name) in expected {
        if refs.iter().any(|r| r.kind == *kind && r.name == *name) {
            continue;
        }
        let api: Api<DynamicObject> = Api::namespaced_with(
            worker.kube.clone(),
            &namespace,
            &network::api_resource(api_version, kind),
        );
        if let Some(actual) = api.get_opt(name).await.map_err(CoreError::from)? {
            if !context
                .labels()
                .iter()
                .all(|(k, v)| actual.labels().get(k) == Some(v))
            {
                return Err(Error::conflict("Cleanup owner changed"));
            }
            refs.push(ResourceRef {
                resource_id: context.resource_id,
                cluster_id: context.cluster_id,
                api_version: (*api_version).into(),
                kind: (*kind).into(),
                namespace: namespace.clone(),
                name: actual.name_any(),
                uid: actual.uid().ok_or(CoreError::IdentityChanged)?,
            });
            worker.save_refs(context.resource_id, refs).await?;
            return Ok(true);
        }
    }
    Ok(false)
}
/// Deletes in order VM → (VMI gone) → system disk → policy. `true` once all are gone.
pub async fn delete(
    worker: &Worker,
    resource: &Resource,
    refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    let context = context(worker.stage, resource);
    let name = context.name();
    let expected = [
        ("kubevirt.io/v1", "VirtualMachine", name.clone()),
        (
            "cdi.kubevirt.io/v1beta1",
            "DataVolume",
            format!("{name}-system"),
        ),
        ("cilium.io/v2", "CiliumNetworkPolicy", name),
    ];
    if capture_named(worker, &context, refs, &expected).await? {
        return Ok(false);
    }
    if let Some(vm) = refs.iter().find(|r| r.kind == "VirtualMachine") {
        if !kubevirt::delete_observed(&worker.kube, vm).await? {
            return Ok(false);
        }
        if VmClient::new(worker.kube.clone()).vmi(vm).await?.is_some() {
            return Ok(false);
        }
    }
    for kind in ["DataVolume", "CiliumNetworkPolicy"] {
        if let Some(target) = refs.iter().find(|r| r.kind == kind)
            && !kubevirt::delete_observed(&worker.kube, target).await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Live VMI facts: phase, node and every reported guest IP.
#[must_use]
pub fn vmi_observation(vmi: &DynamicObject) -> ResourceObservation {
    let status = &vmi.data["status"];
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let ips: BTreeSet<String> = status["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|i| {
            i["ipAddresses"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(std::iter::once(&i["ipAddress"]))
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    // A launcher Pod the scheduler cannot place (for example every passthrough GPU
    // is in use) leaves the VMI in `Scheduling`; `KubeVirt` copies the Pod's
    // `PodScheduled=False` condition, whose message names what is missing. The VM
    // starts by itself once the scheduler finds room.
    let unschedulable = status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["type"] == "PodScheduled" && c["status"] == "False");
    ResourceObservation {
        phase: text(&status["phase"]),
        reason: unschedulable
            .and_then(|c| text(&c["reason"]))
            .or_else(|| text(&status["reason"])),
        message: unschedulable.and_then(|c| text(&c["message"])),
        node_name: text(&status["nodeName"]),
        ip_addresses: ips.into_iter().collect(),
    }
}
/// System disk progress while no VMI exists; `None` once the clone succeeded.
#[must_use]
pub fn disk_observation(disk: &DynamicObject) -> Option<ResourceObservation> {
    let status = &disk.data["status"];
    let phase = status["phase"].as_str().unwrap_or("Pending");
    if phase == "Succeeded" {
        return None;
    }
    let quota = status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["status"] == "False"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("exceeded quota"))
        });
    Some(quota.map_or_else(
        || {
            ResourceObservation {
                phase: Some("Provisioning".into()),
                reason: Some(phase.into()),
                message: status["progress"]
                    .as_str()
                    .map(|p| format!("System disk {phase} {p}")),
                node_name: None,
                ip_addresses: Vec::new(),
            }
        },
        |c| ResourceObservation {
            phase: Some("Pending".into()),
            reason: Some("quota_exceeded".into()),
            message: c["message"].as_str().map(str::to_owned),
            node_name: None,
            ip_addresses: Vec::new(),
        },
    ))
}
/// The launcher Pod refused by the Namespace quota: `KubeVirt` reports it on the
/// VMI (and VM) as `Synchronized=False`/`FailedCreate` while the VMI stays Pending.
#[must_use]
pub fn quota_observation(object: &Value) -> Option<ResourceObservation> {
    let blocked = object["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|c| {
            c["type"] == "Synchronized"
                && c["status"] == "False"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("exceeded quota"))
        })?;
    Some(ResourceObservation {
        phase: Some("Pending".into()),
        reason: Some("quota_exceeded".into()),
        message: blocked["message"].as_str().map(str::to_owned),
        node_name: None,
        ip_addresses: Vec::new(),
    })
}
/// Why a VM without a VMI cannot start (`KubeVirt`'s `Failure` condition, set when
/// the VMI cannot be created); takes precedence over system disk progress.
#[must_use]
pub fn failure_observation(vm: &Value) -> Option<ResourceObservation> {
    let failure = vm["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == "Failure" && c["status"] == "True")?;
    let message = failure["message"].as_str();
    let reason = if message.is_some_and(|m| m.contains("exceeded quota")) {
        Some("quota_exceeded".to_owned())
    } else {
        failure["reason"].as_str().map(str::to_owned)
    };
    Some(ResourceObservation {
        phase: Some("Pending".into()),
        reason,
        message: message.map(str::to_owned),
        node_name: None,
        ip_addresses: Vec::new(),
    })
}

/// Native kinds whose watch events re-project the owning VM row.
pub const PROJECTED_KINDS: [&str; 3] = ["VirtualMachine", "VirtualMachineInstance", "DataVolume"];
/// Resource status from the `KubeVirt` `printableStatus`; transient phases stay `creating`.
#[must_use]
pub fn vm_status(vm: &Value) -> &'static str {
    match vm["status"]["printableStatus"].as_str() {
        Some("Running") => "ready",
        Some("Stopped") => "stopped",
        Some(
            "CrashLoopBackOff"
            | "DataVolumeError"
            | "ErrorPvcNotFound"
            | "ErrorDataVolumeNotFound"
            | "ErrorImagePull"
            | "ImagePullBackOff",
        ) => "failed",
        _ => "creating",
    }
}
/// `{type,status,reason,message}` only, the public `ResourceCondition` shape.
fn conditions(object: &Value) -> Value {
    Value::Array(
        object["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":c["message"]}))
            .collect(),
    )
}
/// Recomposes the VM row from the VM, its VMI and its system disk on any of their events.
pub async fn project(
    worker: &Worker,
    update: &crate::controllers::ProjectionUpdate,
) -> Result<(), Error> {
    use crate::controllers::ObservedStatus;
    let id = update.resource.resource_id;
    let vm_event = update.resource.kind == "VirtualMachine";
    if update.status == ObservedStatus::Unknown
        || (vm_event && update.status == ObservedStatus::Deleted)
    {
        if vm_event {
            let status = if update.status == ObservedStatus::Deleted {
                "deleted"
            } else {
                "unknown"
            };
            sqlx::query("UPDATE resource.resource_projection p SET status=$2,last_observed_at=CASE WHEN $2='unknown' THEN p.last_observed_at ELSE now() END FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='vm' AND l.cluster_id=$3 AND (l.uid IS NULL OR l.uid=$4)")
                .bind(id)
                .bind(status)
                .bind(worker.cluster_id)
                .bind(&update.resource.uid)
                .execute(&worker.store.pool)
                .await?;
        }
        return Ok(());
    }
    let Some(row) = sqlx::query("SELECT refs FROM resource.resource_locations WHERE resource_id=$1 AND kind='vm' AND cluster_id=$2")
        .bind(id)
        .bind(worker.cluster_id)
        .fetch_optional(&worker.store.pool)
        .await?
    else {
        return Ok(());
    };
    let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
    let Some(vm_ref) = refs.iter().find(|r| r.kind == "VirtualMachine") else {
        return Ok(());
    };
    let client = VmClient::new(worker.kube.clone());
    let Some(vm) = client.observe(vm_ref).await? else {
        return Ok(());
    };
    let vm_value = serde_json::to_value(&vm)?;
    let vmi = client.vmi(vm_ref).await?;
    // A quota-refused launcher Pod outranks the (Pending) VMI's own facts.
    let quota = vmi
        .as_ref()
        .and_then(|vmi| quota_observation(&vmi.data))
        .or_else(|| quota_observation(&vm_value));
    let observation = if quota.is_some() {
        quota
    } else if let Some(vmi) = &vmi {
        Some(vmi_observation(vmi))
    } else if let Some(failure) = failure_observation(&vm_value) {
        Some(failure)
    } else if let Some(disk) = refs.iter().find(|r| r.kind == "DataVolume") {
        client
            .observe(disk)
            .await?
            .as_ref()
            .and_then(disk_observation)
    } else {
        None
    };
    sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=now(),resource_version=$4,native_config=$5,observation=$6 FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='vm' AND l.cluster_id=$7 AND (l.uid IS NULL OR l.uid=$8)")
        .bind(id)
        .bind(vm_status(&vm_value))
        .bind(conditions(&vm_value))
        .bind(vm.resource_version())
        .bind(&vm_value)
        .bind(observation.map(serde_json::to_value).transpose()?)
        .bind(worker.cluster_id)
        .bind(&vm_ref.uid)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node(name: &str, labels: &[(&str, &str)], allocatable: &[(&str, u64)]) -> VmNode {
        VmNode {
            name: name.into(),
            ready: true,
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            allocatable: allocatable.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
        }
    }
    fn cluster() -> Vec<VmNode> {
        vec![
            node(
                "n97",
                &[
                    (EGRESS_DIRECT, "true"),
                    (crate::nodes::GROUP_LABEL, "general"),
                ],
                &[("nvidia.com/Tesla_V100", 1)],
            ),
            node(
                "n158",
                &[(crate::nodes::GROUP_LABEL, "general")],
                &[("nvidia.com/gpu", 1)],
            ),
        ]
    }
    #[test]
    fn local_volume_pins_node_and_conflicts_fail_422() -> Result<(), Error> {
        assert_eq!(local_pin(Vec::new())?, None);
        assert_eq!(
            local_pin(["n97".to_owned(), "n97".to_owned()])?,
            Some("n97".into())
        );
        let split = local_pin(["n97".to_owned(), "n158".to_owned()]);
        assert!(split.is_err_and(|e| e.code == "placement_conflict"));
        let (selector, device) = place(&cluster(), None, false, None, Some("n158"))?;
        assert_eq!(selector.get(HOSTNAME).map(String::as_str), Some("n158"));
        assert_eq!(device, None);
        // Local volume on .158, V100 only on .97: no fallback, 422.
        let conflict = place(&cluster(), None, false, Some(1), Some("n158"));
        assert!(conflict.is_err_and(|e| e.code == "placement_conflict" && e.status == 422));
        Ok(())
    }
    #[test]
    fn v100_passthrough_renders_host_device_and_egress_selector() -> Result<(), Error> {
        let (selector, device) = place(&cluster(), Some("general"), true, Some(1), None)?;
        assert_eq!(device.as_deref(), Some("nvidia.com/Tesla_V100"));
        assert_eq!(
            selector.get(EGRESS_DIRECT).map(String::as_str),
            Some("true")
        );
        // Device-plugin GPU and time-slice names are never passthrough devices.
        let p40 = vec![cluster().remove(1)];
        assert!(
            place(&p40, None, false, Some(1), None)
                .is_err_and(|e| e.code == "capability_unavailable")
        );
        assert!(place(&p40, None, true, None, None).is_err_and(|e| e.code == "egress_unavailable"));
        let mut plan = kubevirt::tests::plan();
        plan.bindings.device = device.map(|d| (VmDeviceKind::HostDevice, d));
        plan.bindings.node_selector = selector;
        let vm = plan.render_vm()?;
        assert_eq!(
            vm.data
                .pointer("/spec/template/spec/domain/devices/hostDevices/0/deviceName"),
            Some(&json!("nvidia.com/Tesla_V100"))
        );
        Ok(())
    }
    #[test]
    fn lxc_vm_disk_is_capability_unavailable() -> Result<(), Error> {
        use contracts::resource::{
            BuiltinImageSource, ImageSource, LxcImageSource, UploadFormat, UploadImageSource,
        };
        let lxc = serde_json::to_value(ImageSource::Lxc(LxcImageSource {
            product: "ubuntu:noble:amd64:cloud".into(),
            version: Some("20261101_07:42".into()),
        }))?;
        let refused = check_image_source(&lxc);
        assert!(refused.is_err_and(|e| e.code == "capability_unavailable"
            && e.status == 422
            && e.detail.contains("official Ubuntu cloud image")));
        let upload = serde_json::to_value(ImageSource::Upload(UploadImageSource {
            format: UploadFormat::Qcow2,
            sha256: "0".repeat(64),
            size_bytes: 600 << 20,
        }))?;
        check_image_source(&upload)?;
        check_image_source(&serde_json::to_value(ImageSource::Builtin(
            BuiltinImageSource {
                name: "ubuntu-24.04-cloudimg".into(),
            },
        ))?)
    }
    #[test]
    fn vm_count_and_gpu_quota_are_409() {
        let limits = ProjectLimits {
            cpu: "4".into(),
            memory: "8Gi".into(),
            storage_gib: 50,
            gpu: 1,
            vm_count: 1,
            privileged_containers: false,
        };
        assert!(check_quota(&limits, 0, 0, 1).is_ok());
        let full = check_quota(&limits, 1, 0, 0);
        assert!(full.is_err_and(|e| e.status == 409 && e.code == "quota_exceeded"));
        let gpu = check_quota(&limits, 0, 1, 1);
        assert!(gpu.is_err_and(|e| e.status == 409 && e.code == "quota_exceeded"));
    }
    #[test]
    fn namespace_quota_rejects_only_certain_overflow() -> Result<(), serde_json::Error> {
        let quota: ResourceQuota = serde_json::from_value(json!({
            "metadata": {"name": "project"},
            "status": {
                "hard": {"requests.cpu": "8", "requests.memory": "4Gi", "requests.storage": "50Gi"},
                "used": {"requests.cpu": "2500m", "requests.memory": "2560Mi", "requests.storage": "30Gi"}
            }
        }))?;
        assert!(check_namespace_quota(&quota, 5, "1536Mi", 20).is_ok());
        let memory = check_namespace_quota(&quota, 1, "2Gi", 10);
        assert!(memory.is_err_and(|e| e.status == 409
            && e.code == "quota_exceeded"
            && e.detail == "Project memory quota exceeded: requested 2Gi, available 1536Mi"));
        let cpu = check_namespace_quota(&quota, 6, "1Gi", 10);
        assert!(cpu.is_err_and(|e| e.code == "quota_exceeded"
            && e.detail == "Project cpu quota exceeded: requested 6, available 5500m"));
        let storage = check_namespace_quota(&quota, 1, "1Gi", 21);
        assert!(storage.is_err_and(|e| e.code == "quota_exceeded"
            && e.detail == "Project storage quota exceeded: requested 21Gi, available 20Gi"));
        // Unlimited items, missing usage and unparsed units never reject.
        let partial: ResourceQuota = serde_json::from_value(json!({
            "metadata": {"name": "project"},
            "status": {"hard": {"requests.memory": "4G", "requests.cpu": "2"}}
        }))?;
        assert!(check_namespace_quota(&partial, 2, "64Gi", 4096).is_ok());
        assert!(check_namespace_quota(&partial, 3, "1Gi", 1).is_err());
        assert!(check_namespace_quota(&ResourceQuota::default(), 64, "64Gi", 4096).is_ok());
        // Dev capture: 8Gi limit, 6905104129 bytes used; a 2Gi VM cannot fit.
        let sample: Value = serde_json::from_str(include_str!("vm_quota_sample.json"))?;
        let captured: ResourceQuota = serde_json::from_value(sample["resourceQuota"].clone())?;
        let refused = check_namespace_quota(&captured, 1, "2Gi", 20);
        assert!(refused.is_err_and(|e| e.status == 409
            && e.code == "quota_exceeded"
            && e.detail == "Project memory quota exceeded: requested 2Gi, available 1606Mi"));
        assert!(check_namespace_quota(&captured, 1, "1536Mi", 20).is_ok());
        Ok(())
    }
    #[test]
    fn quota_blocked_vm_and_disk_report_quota_exceeded() -> Result<(), CoreError> {
        // Dev capture: the VMI exists (Pending) and VM/VMI carry Synchronized=False.
        let sample: Value = serde_json::from_str(include_str!("vm_quota_sample.json"))?;
        for object in [&sample["vmi"], &sample["vm"]] {
            let observed = quota_observation(object);
            assert_eq!(
                observed.as_ref().and_then(|o| o.phase.as_deref()),
                Some("Pending")
            );
            assert_eq!(
                observed.as_ref().and_then(|o| o.reason.as_deref()),
                Some("quota_exceeded")
            );
            assert!(
                observed
                    .and_then(|o| o.message)
                    .is_some_and(|m| m.contains("exceeded quota: project"))
            );
            // The captured Pending VMI is not reported as a generic failure.
            assert!(failure_observation(object).is_none());
        }
        let healthy = json!({"status":{"conditions":[{"type":"Synchronized","status":"True"},
            {"type":"Ready","status":"True"}]}});
        assert!(quota_observation(&healthy).is_none());
        let other = json!({"status":{"conditions":[{"type":"Synchronized","status":"False","reason":"FailedCreate","message":"admission webhook denied"}]}});
        assert!(quota_observation(&other).is_none());
        let message = "failed to create virtual machine instance: exceeded quota: project";
        let failed = json!({"status":{"conditions":[{"type":"Failure","status":"True","reason":"FailedCreate","message":message}]}});
        assert_eq!(
            failure_observation(&failed)
                .and_then(|o| o.reason)
                .as_deref(),
            Some("quota_exceeded")
        );
        let other = json!({"status":{"conditions":[{"type":"Failure","status":"True","reason":"FailedCreate","message":"node affinity mismatch"}]}});
        assert_eq!(
            failure_observation(&other)
                .and_then(|o| o.reason)
                .as_deref(),
            Some("FailedCreate")
        );
        let disk = |status: Value| {
            network::dynamic(
                "cdi.kubevirt.io/v1beta1",
                "DataVolume",
                json!({"metadata":{},"status":status}),
            )
        };
        let blocked = disk(json!({"phase":"Pending","conditions":[
            {"type":"Bound","status":"False","reason":"ErrClaimNotValid","message":"persistentvolumeclaims \"r-x-system\" is forbidden: exceeded quota: project, requested: requests.storage=20Gi"}]}))?;
        let observed = disk_observation(&blocked);
        assert_eq!(
            observed.as_ref().and_then(|o| o.reason.as_deref()),
            Some("quota_exceeded")
        );
        assert_eq!(
            observed.as_ref().and_then(|o| o.phase.as_deref()),
            Some("Pending")
        );
        let cloning = disk(json!({"phase":"CloneInProgress","progress":"40.0%"}))?;
        let observed = disk_observation(&cloning);
        assert_eq!(
            observed.as_ref().and_then(|o| o.reason.as_deref()),
            Some("CloneInProgress")
        );
        assert!(disk_observation(&disk(json!({"phase":"Succeeded"}))?).is_none());
        Ok(())
    }
    #[test]
    fn pv_node_reads_single_known_affinity() -> Result<(), serde_json::Error> {
        let pv: PersistentVolume = serde_json::from_value(
            json!({"spec":{"nodeAffinity":{"required":{"nodeSelectorTerms":[{"matchExpressions":[{"key":"openebs.io/nodename","operator":"In","values":["n158"]}]}]}}}}),
        )?;
        let nodes = BTreeSet::from(["n97".to_owned(), "n158".to_owned()]);
        assert_eq!(pv_node(&pv, &nodes).as_deref(), Some("n158"));
        assert_eq!(pv_node(&pv, &BTreeSet::new()), None);
        Ok(())
    }
    #[test]
    fn ssh_keys_and_vmi_observation() -> Result<(), CoreError> {
        assert!(valid_ssh_key(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA user@host"
        ));
        assert!(!valid_ssh_key("ssh-ed25519 AAAA\nssh-rsa B"));
        assert!(!valid_ssh_key("command=\"x\" ssh-rsa AAAA"));
        let vmi = network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachineInstance",
            json!({"metadata":{},"status":{"phase":"Running","nodeName":"n97","interfaces":[{"ipAddress":"10.0.1.5","ipAddresses":["10.0.1.5"]}]}}),
        )?;
        let observed = vmi_observation(&vmi);
        assert_eq!(observed.phase.as_deref(), Some("Running"));
        assert_eq!(observed.ip_addresses, vec!["10.0.1.5".to_owned()]);
        Ok(())
    }
    #[test]
    fn unschedulable_vmi_reports_what_is_missing() -> Result<(), CoreError> {
        let message =
            "0/3 nodes are available: 1 Insufficient nvidia.com/GV100GL_Tesla_V100_SXM2_32GB.";
        let vmi = network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachineInstance",
            json!({"metadata":{},"status":{"phase":"Scheduling","conditions":[
                {"type":"Ready","status":"False","reason":"GuestNotRunning"},
                {"type":"PodScheduled","status":"False","reason":"Unschedulable","message":message}
            ]}}),
        )?;
        let observed = vmi_observation(&vmi);
        assert_eq!(observed.reason.as_deref(), Some("Unschedulable"));
        assert_eq!(observed.message.as_deref(), Some(message));
        Ok(())
    }
}
