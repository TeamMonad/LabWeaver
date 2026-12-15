
use crate::container::{CoreError, ResourceOwner, ResourceRef, SPEC_MANAGER, Stage};
use crate::network;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use contracts::{names, resource::VmImageCapabilities};
use kube::api::{DeleteParams, Patch, PatchParams, PostParams, Preconditions, PropagationPolicy};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// KubeVirt's masquerade bridge owns host 1 and DNATs to host 2 in this
// per-launcher network. Pin the range together with the NoCloud addresses.
const MASQUERADE_CIDR: &str = "10.0.2.0/24";
const MASQUERADE_GATEWAY: &str = "10.0.2.1";
const MASQUERADE_GUEST: &str = "10.0.2.2/24";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceContext {
    pub resource_id: Uuid,
    pub cluster_id: Uuid,
    pub stage: Stage,
    pub owner: ResourceOwner,
    /// Whether this resource was created inside an approved classroom reservation.
    /// Plans stored before the field existed default to the ordinary class.
    #[serde(default)]
    pub in_course_window: bool,
}
impl ResourceContext {
    #[must_use]
    pub fn name(&self) -> String {
        format!("r-{}", self.resource_id.simple())
    }
    #[must_use]
    pub fn namespace(&self) -> String {
        network::namespace_name(self.stage, self.owner.project_id)
    }
    #[must_use]
    pub fn labels(&self) -> BTreeMap<String, String> {
        let mut labels = network::project_labels(self.stage, self.owner.project_id);
        labels.extend([
            (
                "labweaver.io/resource-id".into(),
                self.resource_id.to_string(),
            ),
            (
                "labweaver.io/owner-service".into(),
                self.owner.owner_service.as_str().into(),
            ),
            (
                "labweaver.io/owner-id".into(),
                self.owner.owner_id.to_string(),
            ),
        ]);
        labels
    }
    #[must_use]
    pub fn metadata(&self, name: &str) -> Value {
        json!({"name":name,"namespace":self.namespace(),"labels":self.labels()})
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Firmware {
    Bios,
    Uefi,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DiskBus {
    Virtio,
    Sata,
    Scsi,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemDisk {
    pub size_gi_b: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataDisk {
    pub resource_id: Uuid,
    pub name: String,
    pub read_only: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmInterface {
    pub name: String,
    pub network_id: Option<Uuid>,
    pub model: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Initialization {
    pub ssh_authorized_keys: Vec<String>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VmDeviceKind {
    HostDevice,
    Gpu,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmGpu {
    pub count: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedDirectory {
    pub resource_id: Uuid,
    pub mount_path: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmSpec {
    pub image_id: Uuid,
    pub cpu: u32,
    pub memory: String,
    pub firmware: Firmware,
    pub disk_bus: DiskBus,
    pub system_disk: SystemDisk,
    #[serde(default)]
    pub data_volumes: Vec<DataDisk>,
    pub interfaces: Vec<VmInterface>,
    pub initialization: Initialization,
    pub gpu: Option<VmGpu>,
    #[serde(default)]
    pub shared_directories: Vec<SharedDirectory>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmAccess {
    pub network_name: String,
    pub route_subnet: String,
    pub gateway: std::net::IpAddr,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmBindings {
    pub data_source_name: String,
    pub data_source_namespace: String,
    pub storage_class: String,
    pub architecture: String,
    /// Snapshot the administrator's declaration. A catalog change must never
    /// switch an existing guest between static and managed keys on restart.
    #[serde(default)]
    pub image_capabilities: Option<VmImageCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) routing_sample: Option<crate::vm_probe::Enrollment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) routing_digest: Option<String>,
    pub claims: BTreeMap<Uuid, String>,
    pub network_attachments: BTreeMap<Uuid, String>,
    pub device: Option<(VmDeviceKind, String)>,
    #[serde(default)]
    pub node_selector: BTreeMap<String, String>,
    #[serde(default)]
    pub template_annotations: BTreeMap<String, String>,
    /// The project's experiment access network, when the VM has an address on it.
    #[serde(default)]
    pub access: Option<VmAccess>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmPlan {
    pub context: ResourceContext,
    pub spec: VmSpec,
    pub bindings: VmBindings,
}
#[must_use]
pub fn share_name(index: usize) -> String {
    format!("share-{index}")
}
#[must_use]
pub fn interface_mac(resource_id: Uuid, interface: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(resource_id.as_bytes());
    hash.update(interface.as_bytes());
    let digest = hash.finalize();
    std::iter::once(0x02)
        .chain(digest[..5].iter().copied())
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}
fn absolute_clean(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 256
        && path != "/"
        && !path.contains(['\0', '\n', ' ', ',', '\\'])
        && path
            .split('/')
            .skip(1)
            .all(|c| !c.is_empty() && c != "." && c != "..")
}
pub(crate) fn validate_guest_user(user: &str) -> Result<(), CoreError> {
    if user.len() > 32
        || user == "root"
        || !user.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        || !user.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    {
        return Err(CoreError::Invalid(
            "defaultUser must be a non-root Linux login matching [a-z_][a-z0-9_-]{0,31}",
        ));
    }
    Ok(())
}

impl VmPlan {
    pub(crate) fn agent_user(&self) -> Option<&str> {
        self.bindings.image_capabilities.as_ref()
            .filter(|caps| caps.guest_agent)
            .map(|caps| caps.default_user.as_str())
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        let spec = &self.spec;
        if let Some(caps) = &self.bindings.image_capabilities {
            validate_guest_user(&caps.default_user)?;
            if caps.guest_agent && !spec.initialization.ssh_authorized_keys.is_empty() {
                return Err(CoreError::Invalid("Managed SSH access cannot include static keys"));
            }
        }
        if spec.cpu == 0
            || spec.memory.is_empty()
            || spec.system_disk.size_gi_b == 0
            || self.bindings.data_source_name.is_empty()
            || !["amd64", "arm64"].contains(&self.bindings.architecture.as_str())
        {
            return Err(CoreError::Invalid("invalid VM sizing or image"));
        }
        let mut names = BTreeSet::from(["system".to_owned(), "cloudinit".to_owned()]);
        for disk in &spec.data_volumes {
            if !names::dns_label(&disk.name)
                || disk.name.starts_with("share-")
                || !names.insert(disk.name.clone())
                || !self.bindings.claims.contains_key(&disk.resource_id)
            {
                return Err(CoreError::Invalid("unresolved or duplicate VM data volume"));
            }
        }
        let mut paths = BTreeSet::new();
        for shared in &spec.shared_directories {
            if !absolute_clean(&shared.mount_path)
                || !paths.insert(&shared.mount_path)
                || !self.bindings.claims.contains_key(&shared.resource_id)
            {
                return Err(CoreError::Invalid(
                    "shared directory needs an authorized volume and a clean absolute path",
                ));
            }
        }
        let mut interfaces = BTreeSet::new();
        if spec.interfaces.is_empty()
            || spec
                .interfaces
                .iter()
                .filter(|i| i.network_id.is_none())
                .count()
                > 1
        {
            return Err(CoreError::Invalid(
                "VM needs interfaces and at most one Pod-network interface",
            ));
        }
        for interface in &spec.interfaces {
            if !names::dns_label(&interface.name)
                || interface.name == "access"
                || interface.name.len() > 15
                || !interfaces.insert(&interface.name)
                || !["virtio", "e1000", "rtl8139"].contains(&interface.model.as_str())
                || interface
                    .network_id
                    .is_some_and(|id| !self.bindings.network_attachments.contains_key(&id))
            {
                return Err(CoreError::Invalid("invalid or unauthorized VM interface"));
            }
        }
        match (&spec.gpu, &self.bindings.device) {
            (None, None) => {}
            (Some(gpu), Some((_, device))) if gpu.count > 0 && device.contains('/') => {}
            _ => {
                return Err(CoreError::Invalid(
                    "capability_unavailable: exact VM device binding required",
                ));
            }
        }
        Ok(())
    }
    pub fn render(&self) -> Result<Vec<DynamicObject>, CoreError> {
        Ok(vec![
            self.render_system_disk()?,
            self.render_cloud_init()?,
            self.render_vm()?,
        ])
    }

    pub(crate) fn render_cloud_init(&self) -> Result<DynamicObject, CoreError> {
        self.validate()?;
        if self.bindings.routing_sample.is_some() {
            return Err(CoreError::Invalid("Managed routing requires a worker-enrolled seed"));
        }
        // KubeVirt limits each inline field to 2048 bytes. A project can
        // legitimately exceed that with a few RSA keys or several networks.
        // Keep the snapshot out of the native VM exposed in resource reads.
        network::dynamic(
            "v1",
            "Secret",
            json!({"metadata":self.context.metadata(&cloud_init_name(&self.context)),
                "type":"Opaque","data":{
                    "userdata":STANDARD.encode(cloud_init(self)?),
                    "networkdata":STANDARD.encode(network_data(self)?),
                }}),
        )
    }
    #[must_use]
    pub fn system_disk_name(&self) -> String {
        format!("{}-system", self.context.name())
    }
    pub fn render_system_disk(&self) -> Result<DynamicObject, CoreError> {
        self.validate()?;
        network::dynamic(
            "cdi.kubevirt.io/v1beta1",
            "DataVolume",
            json!({
            "metadata":self.context.metadata(&self.system_disk_name()),"spec":{
                "sourceRef":{"kind":"DataSource","name":self.bindings.data_source_name,"namespace":self.bindings.data_source_namespace},
                "storage":{"storageClassName":self.bindings.storage_class,"volumeMode":"Filesystem","accessModes":["ReadWriteOnce"],
                    "resources":{"requests":{"storage":format!("{}Gi", self.spec.system_disk.size_gi_b)}}}}}),
        )
    }
    pub fn render_vm(&self) -> Result<DynamicObject, CoreError> {
        self.validate()?;
        let context = &self.context;
        let name = context.name();
        let mut system_disk =
            json!({"name":"system","disk":{"bus":self.spec.disk_bus},"bootOrder":1});
        if self.bindings.storage_class == "lw-nfs-data" {
            // Default QEMU threaded I/O exhausts the pod PID limit on NFS load.
            system_disk["io"] = json!("native");
        }
        let mut disks = vec![
            system_disk,
            json!({"name":"cloudinit","disk":{"bus":self.spec.disk_bus}}),
        ];
        let mut volumes =
            vec![json!({"name":"system","dataVolume":{"name":self.system_disk_name()}})];
        for disk in &self.spec.data_volumes {
            disks.push(json!({"name":disk.name,"disk":{"bus":self.spec.disk_bus}}));
            volumes.push(json!({"name":disk.name,"persistentVolumeClaim":{"claimName":self.bindings.claims[&disk.resource_id],"readOnly":disk.read_only}}));
        }
        let seed = cloud_init_name(context);
        volumes.push(json!({"name":"cloudinit","cloudInitNoCloud":{
            "secretRef":{"name":seed},"networkDataSecretRef":{"name":seed}
        }}));
        let console = self.bindings.routing_sample.is_none();
        let mut devices =
            json!({"disks":disks,"autoattachGraphicsDevice":console,"autoattachSerialConsole":console});
        if !self.spec.shared_directories.is_empty() {
            let mut filesystems = Vec::new();
            for (index, shared) in self.spec.shared_directories.iter().enumerate() {
                filesystems.push(json!({"name":share_name(index),"virtiofs":{}}));
                volumes.push(json!({"name":share_name(index),"persistentVolumeClaim":{"claimName":self.bindings.claims[&shared.resource_id]}}));
            }
            devices["filesystems"] = json!(filesystems);
        }
        if let (Some(gpu), Some((kind, device))) = (&self.spec.gpu, &self.bindings.device) {
            let entries: Vec<_> = (0..gpu.count)
                .map(|index| json!({"name":format!("device-{index}"),"deviceName":device}))
                .collect();
            devices[match kind {
                VmDeviceKind::HostDevice => "hostDevices",
                VmDeviceKind::Gpu => "gpus",
            }] = json!(entries);
        }
        let mut networks = Vec::new();
        let mut interfaces = Vec::new();
        for interface in &self.spec.interfaces {
            let mac = interface_mac(context.resource_id, &interface.name);
            if let Some(id) = interface.network_id {
                networks.push(json!({"name":interface.name,"multus":{"networkName":self.bindings.network_attachments[&id]}}));
                interfaces.push(json!({"name":interface.name,"model":interface.model,"macAddress":mac,"bridge":{}}));
            } else {
                networks.push(json!({"name":interface.name,"pod":{"vmNetworkCIDR":MASQUERADE_CIDR}}));
                interfaces.push(json!({"name":interface.name,"model":interface.model,"macAddress":mac,"masquerade":{}}));
            }
        }
        if let Some(access) = &self.bindings.access {
            networks.push(json!({"name":"access","multus":{"networkName":access.network_name}}));
            interfaces.push(json!({"name":"access","model":"virtio",
                "macAddress":interface_mac(context.resource_id, "access"),"bridge":{}}));
        }
        devices["interfaces"] = Value::Array(interfaces);
        let bootloader = match self.spec.firmware {
            Firmware::Bios => json!({"bios":{}}),
            Firmware::Uefi => json!({"efi":{"secureBoot":false}}),
        };
        let mut template_metadata = json!({
            "labels":context.labels(),"annotations":self.bindings.template_annotations
        });
        template_metadata["annotations"]["labweaver.io/ssh-key-mode"] =
            json!(if self.agent_user().is_some() { "guest-agent" } else { "cloud-init" });
        if let Some(caps) = &self.bindings.image_capabilities {
            template_metadata["annotations"]["labweaver.io/ssh-user"] = json!(caps.default_user);
        }
        let mut template_spec = json!({"architecture":self.bindings.architecture,"terminationGracePeriodSeconds":30,
            "domain":{"cpu":{"cores":self.spec.cpu},"resources":{"requests":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory},"limits":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory}},
                "firmware":{"uuid":context.resource_id,"bootloader":bootloader},"devices":devices},
            "volumes":volumes,"networks":networks});
        if let Some(user) = self.agent_user() {
            template_spec["accessCredentials"] = json!([{"sshPublicKey":{
                "source":{"secret":{"secretName":crate::keys::SECRET_NAME}},
                "propagationMethod":{"qemuGuestAgent":{"users":[user]}}
            }}]);
        }
        if !self.bindings.node_selector.is_empty() {
            template_spec["nodeSelector"] = json!(self.bindings.node_selector);
        }
        template_spec["priorityClassName"] =
            json!(crate::container::priority_class(context.stage, context.in_course_window));
        network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachine",
            json!({"metadata":context.metadata(&name),"spec":{"runStrategy":"Halted",
                "template":{"metadata":template_metadata,"spec":template_spec}}}),
        )
    }
}
pub(crate) fn cloud_init_name(context: &ResourceContext) -> String {
    format!("{}-cloudinit", context.name())
}

pub(crate) fn network_data(plan: &VmPlan) -> Result<String, CoreError> {
    // Predictable names (ens*, enp*, eth*) vary between images. Match the
    // same MACs we send to KubeVirt, not the interface enumeration order.
    let mut ethernets = serde_json::Map::new();
    for interface in &plan.spec.interfaces {
        let mac = interface_mac(plan.context.resource_id, &interface.name);
        let nic = if interface.network_id.is_none() {
            // Port-forward must work even before a DHCP exchange succeeds.
            // Keep the lease for DNS and MTU, not for the default route.
            json!({
                "match":{"macaddress":mac},"optional":true,
                "addresses":[MASQUERADE_GUEST],
                "routes":[{"to":"0.0.0.0/0","via":MASQUERADE_GATEWAY,"metric":100}],
                "dhcp4":true,"dhcp6":false,"dhcp-identifier":"mac",
                "dhcp4-overrides":{"use-routes":false}
            })
        } else if let Some(scope) = &plan.bindings.routing_sample {
            let ip = scope.role.address(&interface.name).ok_or(CoreError::Invalid("Unexpected routing network"))?;
            let mut nic = json!({"match":{"macaddress":mac},"set-name":interface.name,"optional":true,
                "addresses":[format!("{ip}/24")],"dhcp4":false,"dhcp6":false,"accept-ra":false});
            if scope.role == crate::vm_probe::Role::Server {
                nic["routes"] = json!([{"to":"192.168.40.0/24","via":"192.168.50.2"}]);
            }
            nic
        } else {
            json!({
                "match":{"macaddress":mac},"optional":true,"dhcp4":true,"dhcp6":true,
                "dhcp4-overrides":{"route-metric":500},"dhcp6-overrides":{"route-metric":500}
            })
        };
        ethernets.insert(interface.name.clone(), nic);
    }
    if let Some(access) = &plan.bindings.access {
        // The bridge may receive KubeVirt's delegated lease instead of OVN's
        // DHCP options. Never let that lease replace the masquerade return path.
        ethernets.insert("access".into(), json!({
            "match":{"macaddress":interface_mac(plan.context.resource_id, "access")},
            "dhcp4":true,"dhcp6":false,"dhcp-identifier":"mac","accept-ra":false,"optional":true,
            "dhcp4-overrides":{"use-routes":false,"use-dns":false},
            "routes":[{"to":access.route_subnet,"via":access.gateway,"on-link":true}]
        }));
    }
    serde_yaml::to_string(&json!({"version":2,"ethernets":ethernets}))
        .map_err(|_| CoreError::Invalid("cloud-init network serialization"))
}

fn cloud_init(plan: &VmPlan) -> Result<String, CoreError> {
    let mut config = json!({"ssh_pwauth":false,"disable_root":true,"allow_public_ssh_keys":false,
        "ssh_deletekeys":true,"ssh_genkeytypes":["ed25519","rsa"],
        "bootcmd":[["cloud-init-per","instance","machine-id","sh","-c","rm -f /etc/machine-id /var/lib/dbus/machine-id; systemd-machine-id-setup"]]});
    if let Some(caps) = &plan.bindings.image_capabilities {
        config["user"] = json!(caps.default_user);
    }
    if !plan.spec.initialization.ssh_authorized_keys.is_empty() {
        config["ssh_authorized_keys"] = json!(plan.spec.initialization.ssh_authorized_keys);
    }
    if !plan.spec.shared_directories.is_empty() {
        let mut mounts = Vec::new();
        let mut runcmd = Vec::new();
        for (index, shared) in plan.spec.shared_directories.iter().enumerate() {
            mounts.push(json!([
                share_name(index),
                shared.mount_path,
                "virtiofs",
                "defaults,nofail",
                "0",
                "0"
            ]));
            runcmd.push(json!(["mkdir", "-p", shared.mount_path]));
            runcmd.push(json!([
                "mount",
                "-t",
                "virtiofs",
                share_name(index),
                shared.mount_path
            ]));
        }
        config["mounts"] = json!(mounts);
        config["runcmd"] = json!(runcmd);
    }
    Ok(format!(
        "#cloud-config\n{}",
        serde_yaml::to_string(&config)
            .map_err(|_| CoreError::Invalid("cloud-init serialization"))?
    ))
}
pub(crate) fn target_api(client: &Client, target: &ResourceRef) -> Api<DynamicObject> {
    Api::namespaced_with(
        client.clone(),
        &target.namespace,
        &network::api_resource(&target.api_version, &target.kind),
    )
}
pub(crate) async fn observe(
    client: &Client,
    target: &ResourceRef,
) -> Result<Option<DynamicObject>, CoreError> {
    let actual = target_api(client, target).get_opt(&target.name).await?;
    if actual
        .as_ref()
        .is_some_and(|object| object.uid().as_deref() != Some(&target.uid))
    {
        return Err(CoreError::IdentityChanged);
    }
    Ok(actual)
}
pub(crate) async fn create_owned(
    client: &Client,
    context: &ResourceContext,
    object: &DynamicObject,
    recorded_uid: Option<&str>,
) -> Result<ResourceRef, CoreError> {
    let types = object
        .types
        .as_ref()
        .ok_or(CoreError::Invalid("missing GVK"))?;
    if object.namespace().as_deref() != Some(&context.namespace()) {
        return Err(CoreError::IdentityChanged);
    }
    let api: Api<DynamicObject> = Api::namespaced_with(
        client.clone(),
        &context.namespace(),
        &network::api_resource(&types.api_version, &types.kind),
    );
    let actual = if let Some(existing) = api.get_opt(&object.name_any()).await? {
        if !context
            .labels()
            .iter()
            .all(|(key, value)| existing.labels().get(key) == Some(value))
            || recorded_uid.is_some_and(|uid| existing.uid().as_deref() != Some(uid))
        {
            return Err(CoreError::IdentityChanged);
        }
        existing
    } else {
        if recorded_uid.is_some() {
            return Err(CoreError::IdentityChanged);
        }
        api.create(
            &PostParams {
                field_manager: Some(SPEC_MANAGER.into()),
                ..PostParams::default()
            },
            object,
        )
        .await?
    };
    Ok(ResourceRef {
        resource_id: context.resource_id,
        cluster_id: context.cluster_id,
        api_version: types.api_version.clone(),
        kind: types.kind.clone(),
        namespace: context.namespace(),
        name: actual.name_any(),
        uid: actual.uid().ok_or(CoreError::IdentityChanged)?,
    })
}
pub(crate) async fn delete_observed(
    client: &Client,
    target: &ResourceRef,
) -> Result<bool, CoreError> {
    let Some(actual) = observe(client, target).await? else {
        return Ok(true);
    };
    let params = DeleteParams {
        preconditions: Some(Preconditions {
            uid: Some(target.uid.clone()),
            resource_version: actual.resource_version(),
        }),
        propagation_policy: Some(PropagationPolicy::Foreground),
        ..DeleteParams::default()
    };
    match target_api(client, target)
        .delete(&target.name, &params)
        .await
    {
        Ok(_) => {}
        Err(kube::Error::Api(error)) if error.code == 404 => {}
        Err(error) => return Err(error.into()),
    }
    Ok(false)
}
#[derive(Clone)]
pub struct VmClient {
    client: Client,
}
impl VmClient {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    pub async fn create_step(
        &self,
        plan: &VmPlan,
        object: &DynamicObject,
        uid: Option<&str>,
    ) -> Result<ResourceRef, CoreError> {
        plan.validate()?;
        create_owned(&self.client, &plan.context, object, uid).await
    }
    pub async fn observe(&self, target: &ResourceRef) -> Result<Option<DynamicObject>, CoreError> {
        observe(&self.client, target).await
    }
    pub async fn vmi(&self, vm: &ResourceRef) -> Result<Option<DynamicObject>, CoreError> {
        let api: Api<DynamicObject> = Api::namespaced_with(
            self.client.clone(),
            &vm.namespace,
            &network::api_resource("kubevirt.io/v1", "VirtualMachineInstance"),
        );
        let vmi = api.get_opt(&vm.name).await?;
        if vmi.as_ref().is_some_and(|v| {
            !v.metadata
                .owner_references
                .as_ref()
                .is_some_and(|owners| owners.iter().any(|o| o.uid == vm.uid))
        }) {
            return Err(CoreError::IdentityChanged);
        }
        Ok(vmi)
    }
    pub async fn set_running(
        &self,
        vm: &ResourceRef,
        running: bool,
    ) -> Result<DynamicObject, CoreError> {
        if vm.kind != "VirtualMachine" || vm.api_version != "kubevirt.io/v1" {
            return Err(CoreError::Invalid("VM required"));
        }
        let actual = observe(&self.client, vm)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        Ok(target_api(&self.client,vm).patch(&vm.name,&PatchParams::default(),&Patch::Merge(json!({
            "metadata":{"uid":vm.uid,"resourceVersion":actual.resource_version()},"spec":{"runStrategy":if running {"RerunOnFailure"} else {"Halted"}}}))).await?)
    }
    pub async fn advance_delete(
        &self,
        progress: &VmDeleteProgress,
    ) -> Result<VmDeleteProgress, CoreError> {
        let mut next = progress.clone();
        if next.next_entry < next.entries.len() {
            if delete_observed(&self.client, &next.entries[next.next_entry]).await? {
                next.next_entry += 1;
            }
        } else if !next.vm_gone {
            next.vm_gone = delete_observed(&self.client, &next.vm).await?;
        } else if !next.vmi_gone {
            next.vmi_gone = self.vmi(&next.vm).await?.is_none();
        } else if next.next_volume < next.exclusive_volumes.len()
            && delete_observed(&self.client, &next.exclusive_volumes[next.next_volume]).await?
        {
            next.next_volume += 1;
        }
        Ok(next)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmDeleteProgress {
    pub entries: Vec<ResourceRef>,
    pub next_entry: usize,
    pub vm: ResourceRef,
    pub vm_gone: bool,
    pub vmi_gone: bool,
    pub exclusive_volumes: Vec<ResourceRef>,
    pub next_volume: usize,
}
impl VmDeleteProgress {
    #[must_use]
    pub fn complete(&self) -> bool {
        self.next_entry == self.entries.len()
            && self.vm_gone
            && self.vmi_gone
            && self.next_volume == self.exclusive_volumes.len()
    }
}
