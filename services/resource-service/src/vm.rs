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
    ResourceStatus, VmFirmware, VmImageCapabilities, VmInterfaceRequest, VmResourceSpec,
    VolumeBacking, VolumeResourceSpec,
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
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmRecord {
    pub plan: VmPlan,
    pub start: bool,
    pub egress_policy: String,
    #[serde(default)]
    pub links: Vec<Attachment>,
}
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
    if let Some(scope) = &record.plan.bindings.routing_sample {
        for interface in &mut attachments {
            interface.address = scope.role.address(&interface.interface).map(Into::into);
        }
    }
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
const PROJECT_QUOTA: &str = "project";
fn format_millis(millis: u64) -> String {
    if millis.is_multiple_of(1000) {
        (millis / 1000).to_string()
    } else {
        format!("{millis}m")
    }
}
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
fn initialization(
    mut registered: BTreeSet<String>,
    explicit: &[String],
    managed: bool,
) -> Result<Initialization, Error> {
    for line in explicit {
        let key = crate::keys::canonical_public_key(line).ok_or_else(|| {
            Error::unprocessable("invalid_argument", "Expected a single OpenSSH public key per entry")
                .with_field("sshAuthorizedKeys", "Invalid OpenSSH public key")
        })?;
        if managed {
            if !registered.contains(&key) {
                return Err(Error::unprocessable(
                    "invalid_argument",
                    "Guest-agent images use project SSH keys only. Register this key on an owner or editor account and wait for access sync before creating the VM.",
                ).with_field("sshAuthorizedKeys", "Key not registered for this project"));
            }
        } else {
            registered.insert(key);
        }
    }
    // An explicit key on a managed image is a membership check, never a
    // second authorization source that can survive a later revocation.
    Ok(Initialization {
        ssh_authorized_keys: if managed { Vec::new() } else { registered.into_iter().collect() },
    })
}
fn count(row: &sqlx::postgres::PgRow, column: &str) -> Result<u32, Error> {
    u32::try_from(row.try_get::<i64, _>(column)?).map_err(|_| Error::invalid("Invalid count"))
}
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
    // CLI --interface flags describe additional networks. The tunnel always
    // needs one masquerade NIC, even when the caller only listed Multus NICs.
    let implicit = requested.iter().all(|i| i.network_id.is_some());
    let mut interfaces = Vec::with_capacity(requested.len() + usize::from(implicit));
    if implicit {
        interfaces.push(VmInterface {
            name: "default".into(),
            network_id: None,
            model: "virtio".into(),
        });
    }
    interfaces.extend(requested.iter().map(|i| VmInterface {
        name: i.name.clone(),
        network_id: i.network_id,
        model: "virtio".into(),
    }));
    interfaces
}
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
pub async fn authorize_create(
    s: &ApiState,
    actor: &crate::identity::Actor,
    id: Uuid,
    body: &CreateResource,
) -> Result<(Value, Value), Error> {
    let spec: VmResourceSpec = serde_json::from_value(body.spec.clone())?;
    if !(1..=64).contains(&spec.cpu)
        || !crate::profile::valid_quantity(&spec.memory, true)
        || !(1..=4096).contains(&spec.system_disk_gib)
        || spec.ssh_authorized_keys.len() > 32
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
        "SELECT kind,status,project_id,source,data_source,size_bytes,digest FROM resource.images WHERE id=$1",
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
    let mut source: Value = image
        .try_get::<Option<Value>, _>("data_source")?
        .ok_or_else(unusable)?;
    let image_capabilities = source.as_object_mut()
        .and_then(|metadata| metadata.remove("vmCapabilities"))
        .map(serde_json::from_value::<VmImageCapabilities>)
        .transpose()?;
    let (Some(source_namespace), Some(source_name)) =
        (source["namespace"].as_str(), source["name"].as_str())
    else {
        return Err(unusable());
    };
    if source_namespace != crate::catalog::images_namespace(stage) {
        return Err(unusable());
    }
    let digest: Option<&str> = image.try_get("digest")?;
    let routing_sample = crate::vm_probe::enroll(
        s, actor, body, &spec, digest, image_capabilities.as_ref().map(|c| c.default_user.as_str()),
    ).await?;
    let routing_digest = routing_sample.as_ref()
        .and_then(|_| digest?.strip_prefix("sha256:")).map(str::to_owned);
    let managed = image_capabilities.as_ref().is_some_and(|caps| caps.guest_agent);
    let registered = if managed && spec.ssh_authorized_keys.is_empty() {
        BTreeSet::new()
    } else {
        crate::keys::project_keys(pool, body.project_id).await?
    };
    let initialization = initialization(registered, &spec.ssh_authorized_keys, managed)?;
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
    if routing_sample.is_some() && egress != EgressMode::None {
        return Err(Error::forbidden());
    }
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
            in_course_window: false,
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
            initialization,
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
            image_capabilities,
            routing_sample,
            routing_digest,
            claims,
            network_attachments: attachments,
            device: device.map(|d| (VmDeviceKind::HostDevice, d)),
            node_selector,
            template_annotations: BTreeMap::new(),
            access: None,
        },
    };
    plan.validate()?;
    let record = VmRecord {
        plan,
        start: spec.start,
        egress_policy: spec.egress_policy.clone(),
        links: vec![],
    };
    // The enrolled machines use the immutable offline policy, never a mutable
    // policy definition that can later be changed to enable internet access.
    let storage = if record.plan.bindings.routing_sample.is_some() {
        json!({})
    } else {
        json!({"egressPolicy":spec.egress_policy,"egressPolicyRevision":egress_revision})
    };
    Ok((serde_json::to_value(record)?, storage))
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
        in_course_window: false,
    }
}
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
        &worker.platform.model_endpoints,
        egress,
    )?;
    policy.metadata.labels = Some(context.labels());
    Ok(policy)
}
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
    sqlx::query("UPDATE resource.resource_projection SET status=$2,last_observed_at=now() WHERE resource_id=$1")
        .bind(primary.resource_id)
        .bind(lifecycle)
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
fn condition<'a>(object: &'a Value, kind: &str, status: &str) -> Option<&'a Value> {
    object["status"]["conditions"].as_array()?.iter()
        .find(|c| c["type"] == kind && c["status"] == status)
}

// KubeVirt's printable Running is the hypervisor power state. The VM
// controller can still be reporting the previous VMI while its replacement
// is scheduling. Never infer readiness from that stale summary or from IPs.
fn ready(vm: &DynamicObject, vmi: Option<&DynamicObject>) -> bool {
    let Some(vmi) = vmi else { return false };
    vm.metadata.deletion_timestamp.is_none()
        && vm.data["spec"]["runStrategy"] != "Halted"
        && vm.data["status"]["printableStatus"] == "Running"
        && vm.data["status"]["ready"] == true
        && condition(&vm.data, "Failure", "True").is_none()
        && vmi.metadata.deletion_timestamp.is_none()
        && vmi.data["status"]["phase"] == "Running"
        && condition(&vmi.data, "Ready", "True").is_some()
        && condition(&vmi.data, "Synchronized", "False").is_none()
        && condition(&vmi.data, "Paused", "True").is_none()
}
async fn ensure_credentials(worker: &Worker, plan: &VmPlan) -> Result<(), Error> {
    if plan.agent_user().is_some() {
        crate::keys::ensure_vm_keys(
            &worker.store.pool,
            &worker.kube,
            &plan.context.namespace(),
            plan.context.owner.project_id,
        ).await?;
    }
    Ok(())
}
pub async fn create(worker: &Worker, operation: Uuid, id: Uuid) -> Result<(), Error> {
    let (plan, mut refs) = load(worker, id).await?;
    let mut record: VmRecord = serde_json::from_value(plan)?;
    crate::vm_probe::check_start(&worker.platform, &record.plan)?;
    if !refs.iter().any(|r| r.kind == "VirtualMachine") {
        if !crate::networks::subnets_ready(worker, &subnet_attachments(&record.plan)).await? {
            return Ok(());
        }
        // Keep the interfaces in the VM and its already-created NoCloud seed
        // identical. Later link changes are applied together at next start.
        if !refs.iter().any(|r| r.kind == "Secret") {
            let links = crate::networks::link_attachments(worker, id).await?;
            if record.plan.bindings.routing_sample.is_some() && !links.is_empty() {
                return Err(Error::forbidden());
            }
            if links != record.links {
                record.links = links;
                save_record(worker, id, &record).await?;
            }
        }
        let mut plan = effective(&record);
        crate::networks::apply_vm_access(worker, id, &mut plan).await?;
        let access_policy = if plan.bindings.routing_sample.is_some() {
            let mut offline = policy(worker, &plan.context, &EgressDefinition::none())?;
            offline.data["spec"]["egress"] = json!([]);
            offline
        } else {
            let (egress, revision) =
                crate::egress::definition(&worker.store.pool, &record.egress_policy).await?;
            record_egress_revision(worker, id, &refs, revision).await?;
            policy(worker, &plan.context, &egress)?
        };
        let prerequisites = [access_policy, plan.render_system_disk()?];
        if !create_next(worker, &plan.context, &prerequisites, &mut refs).await? {
            return Ok(());
        }
        let seeded = if plan.bindings.routing_sample.is_some() {
            crate::vm_probe::prepare_seed(worker, &plan, &mut refs).await?
        } else {
            create_next(worker, &plan.context, &[plan.render_cloud_init()?], &mut refs).await?
        };
        if seeded {
            ensure_credentials(worker, &plan).await?;
            create_next(worker, &plan.context, &[plan.render_vm()?], &mut refs).await?;
        }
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
        if !ready(&actual, client.vmi(vm).await?.as_ref()) {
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
pub async fn run_state(
    worker: &Worker,
    operation: Uuid,
    id: Uuid,
    running: bool,
) -> Result<(), Error> {
    let (stored, mut refs) = load(worker, id).await?;
    let vm = find(&refs, "VirtualMachine")?;
    let client = VmClient::new(worker.kube.clone());
    let actual = client.observe(vm).await?.ok_or_else(Error::not_found)?;
    let desired = if running { "RerunOnFailure" } else { "Halted" };
    if actual.data["spec"]["runStrategy"] != desired {
        if running {
            let mut record: VmRecord = serde_json::from_value(stored)?;
            crate::vm_probe::check_start(&worker.platform, &record.plan)?;
            ensure_credentials(worker, &record.plan).await?;
            let links = crate::networks::link_attachments(worker, id).await?;
            if record.plan.bindings.routing_sample.is_some() && !links.is_empty() {
                return Err(Error::forbidden());
            }
            let priority = container::priority_class(worker.stage, record.plan.context.in_course_window);
            if links != record.links || actual.data["spec"]["template"]["spec"]["priorityClassName"] != priority {
                record.links = links;
                let mut plan = effective(&record);
                crate::networks::apply_vm_access(worker, id, &mut plan).await?;
                if plan.bindings.routing_sample.is_none() {
                    let seed = plan.render_cloud_init()?;
                    if let Some(target) = refs.iter().find(|r| r.kind == "Secret") {
                        kubevirt::observe(&worker.kube, target).await?.ok_or(CoreError::IdentityChanged)?;
                        reapply_owned(worker, &plan.context, seed).await?;
                    } else {
                        // Older VMs used inline cloud-init, without a seed Secret.
                        create_next(worker, &plan.context, &[seed], &mut refs).await?;
                    }
                }
                reapply_owned(worker, &plan.context, plan.render_vm()?).await?;
                save_record(worker, id, &record).await?;
            }
        }
        client.set_running(find(&refs, "VirtualMachine")?, running).await?;
        return Ok(());
    }
    let vmi = client.vmi(vm).await?;
    let done = if running {
        ready(&actual, vmi.as_ref())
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
        ("v1", "Secret", kubevirt::cloud_init_name(&context)),
        ("v1", "Secret", crate::vm_probe::trust_name(context.resource_id)),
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
    for kind in ["Secret", "DataVolume", "CiliumNetworkPolicy"] {
        for target in refs.iter().filter(|r| r.kind == kind) {
            if !kubevirt::delete_observed(&worker.kube, target).await? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn guest_access_problem(vmi: &Value) -> Option<(&'static str, &'static str)> {
    if vmi["status"]["phase"] != "Running"
        || !vmi["spec"]["accessCredentials"].as_array()?.iter().any(|credential| {
            credential["sshPublicKey"]["propagationMethod"]["qemuGuestAgent"].is_object()
        })
    {
        return None;
    }
    let confirmed = |kind: &str| {
        vmi["status"]["conditions"].as_array().is_some_and(|conditions| {
            conditions.iter().any(|c| c["type"] == kind && c["status"] == "True")
        })
    };
    if !confirmed("AgentConnected") {
        Some(("GuestAgentUnavailable", "Guest agent is not connected; SSH key updates are not confirmed"))
    } else if !confirmed("AccessCredentialsSynchronized") {
        Some(("GuestKeysPending", "Guest agent has not confirmed SSH key synchronization"))
    } else {
        None
    }
}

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
        })
        .collect();
    let blocked = condition(&vmi.data, "PodScheduled", "False")
        .or_else(|| condition(&vmi.data, "Synchronized", "False"))
        .or_else(|| condition(&vmi.data, "Paused", "True"))
        .or_else(|| condition(&vmi.data, "Ready", "False"));
    let (reason, message) = if status["phase"] == "Failed" {
        // The Failed phase alone cannot distinguish a guest panic from a
        // launcher or hypervisor failure.
        (
            text(&status["reason"]).or_else(|| Some("InstanceFailed".into())),
            condition_message(status)
                .or_else(|| blocked.and_then(condition_message))
                .or_else(|| Some("The virtual machine instance failed".into())),
        )
    } else if let Some(c) = blocked {
        (
            text(&c["reason"]).or_else(|| text(&c["type"])),
            condition_message(c),
        )
    } else if let Some((reason, message)) = guest_access_problem(&vmi.data) {
        (Some(reason.into()), Some(message.into()))
    } else {
        (text(&status["reason"]), condition_message(status))
    };
    ResourceObservation {
        phase: text(&status["phase"]),
        reason,
        message,
        node_name: text(&status["nodeName"]),
        ip_addresses: ips.into_iter().collect(),
    }
}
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
fn condition_message(condition: &Value) -> Option<String> {
    let text = condition["message"].as_str().filter(|s| !s.is_empty())?;
    Some(crate::catalog::truncate(
        &crate::diagnostics::redact_urls(text),
        crate::diagnostics::MAX_DETAIL,
    ))
}

#[must_use]
pub fn failure_observation(vm: &Value) -> Option<ResourceObservation> {
    let failure = condition(vm, "Failure", "True");
    if vm["status"]["printableStatus"] == "CrashLoopBackOff" {
        let count = vm["status"]["startFailure"]["consecutiveFailCount"].as_u64();
        return Some(ResourceObservation {
            phase: Some("Failed".into()),
            reason: Some("CrashLoopBackOff".into()),
            message: failure.and_then(condition_message).or_else(|| count.map(|n| {
                format!("KubeVirt is backing off after {n} consecutive instance startup failures")
            })),
            ..ResourceObservation::default()
        });
    }
    let failure = failure?;
    let message = failure["message"].as_str();
    let reason = if message.is_some_and(|m| m.contains("exceeded quota")) {
        Some("quota_exceeded".to_owned())
    } else {
        failure["reason"].as_str().map(str::to_owned)
    };
    Some(ResourceObservation {
        phase: Some("Pending".into()),
        reason,
        message: condition_message(failure),
        node_name: None,
        ip_addresses: Vec::new(),
    })
}
pub const PROJECTED_KINDS: [&str; 3] = ["VirtualMachine", "VirtualMachineInstance", "DataVolume"];
#[must_use]
pub fn vm_status(vm: &DynamicObject, vmi: Option<&DynamicObject>) -> &'static str {
    if ready(vm, vmi) {
        return "ready";
    }
    let phase = vmi.and_then(|v| v.data["status"]["phase"].as_str());
    match vm.data["status"]["printableStatus"].as_str() {
        Some("DataVolumeError" | "ErrorPvcNotFound" | "ErrorDataVolumeNotFound" | "ErrImagePull" | "ImagePullBackOff") => "failed",
        _ if vm.data["spec"]["runStrategy"] == "Halted" => {
            if vmi.is_none() { "stopped" } else { "creating" }
        }
        Some("Stopped") if matches!(phase, None | Some("Succeeded")) => "stopped",
        Some("CrashLoopBackOff") if matches!(phase, None | Some("Failed")) => "failed",
        Some("Unknown") => "unknown",
        // RerunOnFailure can replace a failed VMI without another user
        // operation. Surface the failure in observation, not a terminal write.
        _ => "creating",
    }
}
fn conditions(vm: &Value, vmi: Option<&DynamicObject>) -> Value {
    // Instance conditions must not survive a stop, disconnect or replacement.
    let guest = |c: &Value| matches!(
        c["type"].as_str(),
        Some("AgentConnected" | "AccessCredentialsSynchronized")
    );
    let instance = |c: &Value| guest(c) || matches!(
        c["type"].as_str(),
        Some("Ready" | "Paused" | "Synchronized" | "PodScheduled")
    );
    let mut conditions: Vec<_> = vm["status"]["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| !instance(c))
        .map(|c| json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":condition_message(c)}))
        .collect();
    if let Some(vmi) = vmi {
        conditions.extend(vmi.data["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| instance(c) && !(c["type"] == "Ready" && c["status"] == "True"
                && (vmi.data["status"]["phase"] != "Running" || vmi.metadata.deletion_timestamp.is_some())))
            .map(|c| if guest(c) {
                json!({"type":c["type"],"status":c["status"]})
            } else {
                json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":condition_message(c)})
            }));
    }
    Value::Array(conditions)
}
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
    let quota = vmi
        .as_ref()
        .and_then(|vmi| quota_observation(&vmi.data))
        .or_else(|| quota_observation(&vm_value));
    let status = vm_status(&vm, vmi.as_ref());
    let observation = if quota.is_some() {
        quota
    } else if let Some(vmi) = &vmi {
        let mut observed = vmi_observation(vmi);
        if observed.phase.as_deref() == Some("Failed")
            && update.resource.kind == "VirtualMachineInstance"
            && vmi.metadata.uid.as_deref() == Some(&update.resource.uid)
        {
            tracing::warn!(
                event = "resource.vm.instance_failed",
                resource_id = %id, vm_uid = %vm_ref.uid, vmi_uid = %update.resource.uid,
                node = observed.node_name.as_deref().unwrap_or_default()
            );
        }
        if status != "ready" && observed.reason.is_none()
            && vm_value["status"]["printableStatus"] != "CrashLoopBackOff"
            && let Some(failure) = failure_observation(&vm_value)
        {
            observed.reason = failure.reason;
            observed.message = failure.message;
        }
        Some(observed)
    } else if status == "stopped" {
        None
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
        .bind(status)
        .bind(conditions(&vm_value, vmi.as_ref()))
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
mod guest_access {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use kubevirt::VmAccess;

    fn key(byte: u8) -> String {
        let key = ssh_key::public::Ed25519PublicKey([byte; 32]);
        ssh_key::PublicKey::from(key).to_openssh().unwrap()
    }

    fn plan(capabilities: Option<VmImageCapabilities>, initialization: Initialization) -> VmPlan {
        let context = ResourceContext {
            resource_id: Uuid::from_u128(1),
            cluster_id: Uuid::from_u128(2),
            stage: container::Stage::Dev,
            owner: container::ResourceOwner {
                project_id: Uuid::from_u128(3),
                owner_service: OwnerService::Project,
                owner_id: Uuid::from_u128(3),
            },
            in_course_window: false,
        };
        VmPlan {
            context,
            spec: VmSpec {
                image_id: Uuid::from_u128(4),
                cpu: 2,
                memory: "4Gi".into(),
                firmware: Firmware::Bios,
                disk_bus: DiskBus::Virtio,
                system_disk: SystemDisk { size_gi_b: 20 },
                data_volumes: vec![],
                interfaces: interfaces(&[]),
                initialization,
                gpu: None,
                shared_directories: vec![],
            },
            bindings: VmBindings {
                data_source_name: "disk".into(),
                data_source_namespace: "images".into(),
                storage_class: "network".into(),
                architecture: "amd64".into(),
                image_capabilities: capabilities,
                routing_sample: None,
                routing_digest: None,
                claims: BTreeMap::new(),
                network_attachments: BTreeMap::new(),
                device: None,
                node_selector: BTreeMap::new(),
                template_annotations: BTreeMap::new(),
                access: None,
            },
        }
    }

    fn seed(plan: &VmPlan, field: &str) -> Value {
        let secret = plan.render_cloud_init().unwrap();
        let bytes = STANDARD.decode(secret.data["data"][field].as_str().unwrap()).unwrap();
        serde_yaml::from_slice(&bytes).unwrap()
    }

    #[test]
    fn managed_guest_never_keeps_a_static_copy_of_a_registered_key() -> Result<(), Error> {
        let registered = BTreeSet::from([key(1)]);
        let explicit = format!("{} different-comment", key(1));
        let init = initialization(registered, &[explicit], true)?;
        let mut vm = plan(Some(VmImageCapabilities {
            default_user: "debian".into(),
            guest_agent: true,
        }), init);
        let machine = vm.render_vm()?;
        let spec = &machine.data["spec"]["template"]["spec"];
        let credential = &spec["accessCredentials"][0]["sshPublicKey"];
        assert_eq!(credential["source"]["secret"]["secretName"], crate::keys::SECRET_NAME);
        assert_eq!(credential["propagationMethod"], json!({"qemuGuestAgent":{"users":["debian"]}}));
        let cloud = seed(&vm, "userdata");
        assert_eq!(cloud["user"], "debian");
        assert_eq!(cloud["ssh_pwauth"], false);
        assert!(cloud.get("ssh_authorized_keys").is_none());
        vm.spec.initialization.ssh_authorized_keys.push(key(2));
        assert!(vm.render_cloud_init().is_err());
        Ok(())
    }

    #[test]
    fn unmanaged_or_malformed_cli_keys_cannot_bypass_revocation() {
        let rejected = initialization(BTreeSet::from([key(1)]), &[key(2)], true).unwrap_err();
        assert_eq!(rejected.status, StatusCode::UNPROCESSABLE_ENTITY);
        for line in [
            "ssh-ed25519 AAA".to_owned(),
            format!("{}\n{}", key(1), key(2)),
            format!("command=\"id\" {}", key(1)),
        ] {
            assert!(initialization(BTreeSet::new(), &[line], false).is_err());
        }
    }

    #[test]
    fn undeclared_image_uses_its_own_login_and_a_deduplicated_creation_snapshot() -> Result<(), Error> {
        let registered = BTreeSet::from([key(1)]);
        let init = initialization(registered, &[format!("{} cli", key(1)), key(2)], false)?;
        let vm = plan(None, init);
        let objects = vm.render()?;
        let spec = &objects.last().unwrap().data["spec"]["template"]["spec"];
        assert!(spec.get("accessCredentials").is_none());
        let data = &spec["volumes"][1]["cloudInitNoCloud"];
        assert_eq!(data["secretRef"]["name"], objects[1].name_any());
        let cloud = seed(&vm, "userdata");
        assert!(cloud.get("user").is_none());
        let keys: Vec<String> = serde_json::from_value(cloud["ssh_authorized_keys"].clone())?;
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&key(1)) && keys.contains(&key(2)));
        Ok(())
    }

    #[test]
    fn empty_keys_allow_boot_in_either_mode_without_enabling_passwords() -> Result<(), Error> {
        for guest_agent in [false, true] {
            let vm = plan(Some(VmImageCapabilities {
                default_user: "cloud-user".into(),
                guest_agent,
            }), initialization(BTreeSet::new(), &[], guest_agent)?);
            let machine = vm.render_vm()?;
            let spec = &machine.data["spec"]["template"]["spec"];
            assert_eq!(spec.get("accessCredentials").is_some(), guest_agent);
            let cloud = seed(&vm, "userdata");
            assert_eq!(cloud["user"], "cloud-user");
            assert_eq!(cloud["ssh_pwauth"], false);
            assert!(cloud.get("ssh_authorized_keys").is_none());
        }
        Ok(())
    }

    #[test]
    fn tunnel_and_router_keep_distinct_return_paths_for_multus_guests() -> Result<(), Error> {
        let mut vm = plan(None, initialization(BTreeSet::new(), &[], false)?);
        let subnet = Uuid::from_u128(5);
        vm.spec.interfaces = interfaces(&[VmInterfaceRequest {
            name: "lab".into(),
            network_id: Some(subnet),
        }]);
        vm.bindings.network_attachments.insert(subnet, "lab".into());
        vm.bindings.access = Some(VmAccess {
            network_name: "project/access".into(),
            route_subnet: "172.16.192.0/27".into(),
            gateway: std::net::IpAddr::from([172,16,192,33]),
        });
        let machine = vm.render_vm()?;
        let devices = &machine.data["spec"]["template"]["spec"]["domain"]["devices"];
        let nics = devices["interfaces"].as_array().unwrap();
        assert_eq!(nics.iter().filter(|nic| nic.get("masquerade").is_some()).count(), 1);
        let data = seed(&vm, "networkdata");
        let ethernet = &data["ethernets"];
        for nic in nics {
            let cfg = &ethernet[nic["name"].as_str().unwrap()];
            assert_eq!(cfg["match"]["macaddress"], nic["macAddress"]);
            assert_eq!(cfg["dhcp4"], true);
            assert_eq!(cfg["optional"], true);
        }
        assert_eq!(ethernet["access"]["dhcp4-overrides"]["use-routes"], false);
        assert_eq!(ethernet["access"]["routes"], json!([
            {"to":"172.16.192.0/27","via":"172.16.192.33","on-link":true}
        ]));
        let networks = &machine.data["spec"]["template"]["spec"]["networks"];
        let cidr = networks[0]["pod"]["vmNetworkCIDR"].as_str().unwrap();
        let gateway = crate::attached_network::first_usable(cidr)?;
        let primary = &ethernet["default"];
        assert_eq!(primary["dhcp4-overrides"]["use-routes"], false);
        assert_eq!(primary["routes"][0]["to"], "0.0.0.0/0");
        assert_eq!(primary["routes"][0]["via"], gateway.to_string());
        assert_eq!(primary["addresses"], json!(["10.0.2.2/24"]));
        assert!(primary["routes"][0]["metric"].as_u64().unwrap()
            < ethernet["lab"]["dhcp4-overrides"]["route-metric"].as_u64().unwrap());
        Ok(())
    }

    #[test]
    fn running_is_not_proof_that_the_agent_can_update_keys() {
        let mut vmi = json!({
            "spec":{"accessCredentials":[{"sshPublicKey":{
                "propagationMethod":{"qemuGuestAgent":{"users":["cloud-user"]}}
            }}]},
            "status":{"phase":"Running","conditions":[
                {"type":"AccessCredentialsSynchronized","status":"True"}
            ]}
        });
        assert_eq!(guest_access_problem(&vmi).unwrap().0, "GuestAgentUnavailable");
        vmi["status"]["conditions"] = json!([
            {"type":"AgentConnected","status":"True"},
            {"type":"AccessCredentialsSynchronized","status":"False"}
        ]);
        assert_eq!(guest_access_problem(&vmi).unwrap().0, "GuestKeysPending");
        vmi["status"]["conditions"][1]["status"] = json!("True");
        assert!(guest_access_problem(&vmi).is_none());
    }

    #[test]
    fn power_state_does_not_mask_an_unready_or_replaced_guest() -> Result<(), CoreError> {
        let mut vm = network::dynamic("kubevirt.io/v1", "VirtualMachine", json!({
            "spec":{"runStrategy":"RerunOnFailure"},
            "status":{"printableStatus":"Running","ready":true,
                "conditions":[{"type":"Ready","status":"True"}]}
        }))?;
        let mut vmi = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"phase":"Running","conditions":[
                {"type":"Ready","status":"False","reason":"GuestNotRunning"}
            ]}
        }))?;
        assert_eq!(vm_status(&vm, None), "creating");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vmi_observation(&vmi).reason.as_deref(), Some("GuestNotRunning"));
        assert_eq!(conditions(&vm.data, Some(&vmi))[0]["status"], "False");
        vmi.data["status"]["conditions"] = json!([{"type":"Ready","status":"True"}]);
        assert_eq!(vm_status(&vm, Some(&vmi)), "ready");
        vmi.data["status"]["phase"] = json!("Failed");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vmi_observation(&vmi).reason.as_deref(), Some("InstanceFailed"));
        assert_eq!(conditions(&vm.data, Some(&vmi)), json!([]));
        vm.data["status"]["printableStatus"] = json!("CrashLoopBackOff");
        assert_eq!(vm_status(&vm, None), "failed");
        assert_eq!(failure_observation(&vm.data).unwrap().reason.as_deref(), Some("CrashLoopBackOff"));
        vmi.data["status"]["phase"] = json!("Scheduling");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        vm.data["spec"]["runStrategy"] = json!("Halted");
        vm.data["status"]["printableStatus"] = json!("Running");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vm_status(&vm, None), "stopped");
        vm.data["status"]["printableStatus"] = json!("DataVolumeError");
        assert_eq!(vm_status(&vm, None), "failed");
        Ok(())
    }

    #[test]
    fn sync_failure_is_diagnostic_and_never_exposes_url_parameters() -> Result<(), CoreError> {
        let vm = network::dynamic("kubevirt.io/v1", "VirtualMachine", json!({
            "status":{"printableStatus":"Running","ready":true}
        }))?;
        let vmi = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"phase":"Running","conditions":[
                {"type":"Ready","status":"True"},
                {"type":"Synchronized","status":"False","reason":"SyncFailed",
                 "message":"cannot import https://example.org/disk?query=hidden"}
            ]}
        }))?;
        let observation = vmi_observation(&vmi);
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(observation.reason.as_deref(), Some("SyncFailed"));
        assert_eq!(observation.message.as_deref(), Some("cannot import https://example.org/disk"));
        assert!(!conditions(&vm.data, Some(&vmi)).to_string().contains("hidden"));
        Ok(())
    }

    #[test]
    fn stale_vm_conditions_cannot_claim_an_offline_guest_is_synced() -> Result<(), CoreError> {
        let vm = json!({"status":{"conditions":[
            {"type":"AgentConnected","status":"True"},
            {"type":"AccessCredentialsSynchronized","status":"True"}
        ]}});
        let instance = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"conditions":[{"type":"AccessCredentialsSynchronized","status":"False"}]}
        }))?;
        assert_eq!(conditions(&vm, Some(&instance)), json!([
            {"type":"AccessCredentialsSynchronized","status":"False"}
        ]));
        assert_eq!(conditions(&vm, None), json!([]));
        Ok(())
    }
}
