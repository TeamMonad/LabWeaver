use super::*;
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
pub(super) fn initialization(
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
pub(super) fn interfaces(requested: &[VmInterfaceRequest]) -> Vec<VmInterface> {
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
    // A project's first VM can arrive before the 15 s access tick, right after
    // its owner registered keys or created the project. Refresh the replicated
    // memberships and subject keys from the supervisor snapshot before freezing
    // static keys, validating explicit registered keys or publishing the
    // guest-agent Secret, without fanning out Secret writes to every project
    // namespace.
    crate::access_sync::refresh(
        pool,
        &crate::access_sync::Feed {
            http: &s.identity.http,
            tokens: &s.identity.tokens,
            supervisor: &s.identity.supervisor,
        },
    )
    .await?;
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
