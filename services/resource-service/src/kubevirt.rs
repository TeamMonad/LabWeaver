//! Concrete KubeVirt/CDI rendering and UID-fenced lifecycle operations.
//! Callers persist plans and returned object identities before the next side effect.

use crate::container::{CoreError, ResourceOwner, ResourceRef, SPEC_MANAGER, Stage};
use crate::network;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams, Preconditions, PropagationPolicy};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceContext {
    pub resource_id: Uuid,
    pub cluster_id: Uuid,
    pub stage: Stage,
    pub owner: ResourceOwner,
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
/// Keys go to the image's default cloud-init user (e.g. `ubuntu`).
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
/// One authorized Resource volume shared into the guest over virtiofs.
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
/// Trusted catalog and same-project/same-cluster volume resolutions, never public input.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmBindings {
    pub data_source_name: String,
    pub data_source_namespace: String,
    pub storage_class: String,
    pub architecture: String,
    pub claims: BTreeMap<Uuid, String>,
    pub network_attachments: BTreeMap<Uuid, String>,
    pub device: Option<(VmDeviceKind, String)>,
    /// Node group, direct egress and local-volume pins; never user-supplied.
    #[serde(default)]
    pub node_selector: BTreeMap<String, String>,
    /// Attached-network (Kube-OVN) annotations of the virt-launcher Pod.
    #[serde(default)]
    pub template_annotations: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmPlan {
    pub context: ResourceContext,
    pub spec: VmSpec,
    pub bindings: VmBindings,
}
/// virtiofs share tag of the n-th shared directory.
#[must_use]
pub fn share_name(index: usize) -> String {
    format!("share-{index}")
}
/// Stable guest MAC of one VM interface: locally administered unicast (`02:…`), the
/// other five octets from SHA-256 of (resource ID, interface name). cloud-init writes
/// the first-boot MAC into the guest netplan, so a per-start random MAC loses the
/// network after a restart. Kube-OVN attachments take it from the Multus `mac`
/// request `KubeVirt` generates, so the OVN port and the guest agree.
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

pub(crate) fn dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

impl VmPlan {
    pub fn validate(&self) -> Result<(), CoreError> {
        let spec = &self.spec;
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
            if !dns_label(&disk.name)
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
            if !dns_label(&interface.name)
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
    /// The independent CDI clone precedes the VM. No `DataVolume` template owner
    /// garbage collection can delete project-shared claims when the VM is removed.
    pub fn render(&self) -> Result<Vec<DynamicObject>, CoreError> {
        Ok(vec![self.render_system_disk()?, self.render_vm()?])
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
        let mut disks = vec![
            json!({"name":"system","disk":{"bus":self.spec.disk_bus},"bootOrder":1}),
            json!({"name":"cloudinit","disk":{"bus":self.spec.disk_bus}}),
        ];
        let mut volumes =
            vec![json!({"name":"system","dataVolume":{"name":self.system_disk_name()}})];
        for disk in &self.spec.data_volumes {
            disks.push(json!({"name":disk.name,"disk":{"bus":self.spec.disk_bus}}));
            volumes.push(json!({"name":disk.name,"persistentVolumeClaim":{"claimName":self.bindings.claims[&disk.resource_id],"readOnly":disk.read_only}}));
        }
        let cloud = cloud_init(self)?;
        // KubeVirt's CloudInitNoCloudSource has no metaData field (server-side apply
        // rejects it); KubeVirt generates instance-id/local-hostname from the VMI.
        volumes.push(json!({"name":"cloudinit","cloudInitNoCloud":{"userData":cloud}}));
        let mut devices =
            json!({"disks":disks,"autoattachGraphicsDevice":true,"autoattachSerialConsole":true});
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
                networks.push(json!({"name":interface.name,"pod":{}}));
                interfaces.push(json!({"name":interface.name,"model":interface.model,"macAddress":mac,"masquerade":{}}));
            }
        }
        devices["interfaces"] = json!(interfaces);
        let bootloader = match self.spec.firmware {
            Firmware::Bios => json!({"bios":{}}),
            Firmware::Uefi => json!({"efi":{"secureBoot":false}}),
        };
        let mut template_metadata = json!({"labels":context.labels()});
        if !self.bindings.template_annotations.is_empty() {
            template_metadata["annotations"] = json!(self.bindings.template_annotations);
        }
        let mut template_spec = json!({"architecture":self.bindings.architecture,"terminationGracePeriodSeconds":30,
            "domain":{"cpu":{"cores":self.spec.cpu},"resources":{"requests":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory},"limits":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory}},
                "firmware":{"uuid":context.resource_id,"bootloader":bootloader},"devices":devices},
            "volumes":volumes,"networks":networks});
        if !self.bindings.node_selector.is_empty() {
            template_spec["nodeSelector"] = json!(self.bindings.node_selector);
        }
        network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachine",
            json!({"metadata":context.metadata(&name),"spec":{"runStrategy":"Halted",
                "template":{"metadata":template_metadata,"spec":template_spec}}}),
        )
    }
}

fn cloud_init(plan: &VmPlan) -> Result<String, CoreError> {
    // cloud-init regenerates host keys once per unique instance-id, including
    // image exports with old cloud-init state. machine-id is reset on first boot.
    // Keys go to the image's default user; no extra account is created.
    let mut config = json!({"ssh_authorized_keys":plan.spec.initialization.ssh_authorized_keys,
        "ssh_deletekeys":true,"ssh_genkeytypes":["ed25519","rsa"],
        "bootcmd":[["cloud-init-per","instance","machine-id","sh","-c","rm -f /etc/machine-id /var/lib/dbus/machine-id; systemd-machine-id-setup"]]});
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
/// False after DELETE acceptance; true only when a separate GET returns `NotFound`.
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
    /// Entries first, VM second, observe VMI gone, then exclusive disks. Shared
    /// Resource volumes must not be present in `exclusive_volumes`.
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::container::OwnerService;
    pub(crate) fn plan() -> VmPlan {
        let id = Uuid::now_v7();
        VmPlan {
            context: ResourceContext {
                resource_id: id,
                cluster_id: Uuid::now_v7(),
                stage: Stage::Test,
                owner: ResourceOwner {
                    project_id: Uuid::now_v7(),
                    owner_service: OwnerService::Project,
                    owner_id: id,
                },
            },
            spec: VmSpec {
                image_id: id,
                cpu: 2,
                memory: "2Gi".into(),
                firmware: Firmware::Uefi,
                disk_bus: DiskBus::Scsi,
                system_disk: SystemDisk { size_gi_b: 10 },
                data_volumes: vec![],
                interfaces: vec![VmInterface {
                    name: "default".into(),
                    network_id: None,
                    model: "virtio".into(),
                }],
                initialization: Initialization {
                    ssh_authorized_keys: vec!["ssh-ed25519 AAAA test".into()],
                },
                gpu: Some(VmGpu { count: 1 }),
                shared_directories: vec![SharedDirectory {
                    resource_id: id,
                    mount_path: "/workspace".into(),
                }],
            },
            bindings: VmBindings {
                data_source_name: "base".into(),
                data_source_namespace: "lw-test".into(),
                storage_class: "local-path".into(),
                architecture: "amd64".into(),
                claims: BTreeMap::from([(id, "shared-work".into())]),
                network_attachments: BTreeMap::new(),
                device: Some((VmDeviceKind::HostDevice, "nvidia.com/Tesla_V100".into())),
                node_selector: BTreeMap::from([(
                    "kubernetes.io/hostname".into(),
                    "worker-97".into(),
                )]),
                template_annotations: BTreeMap::new(),
            },
        }
    }
    #[test]
    fn firmware_bus_shared_volume_and_exact_device() -> Result<(), CoreError> {
        let mut plan = plan();
        let objects = plan.render()?;
        let vm = &objects[1].data;
        assert_eq!(vm.pointer("/spec/runStrategy"), Some(&json!("Halted")));
        assert_eq!(
            vm.pointer("/spec/template/spec/domain/firmware/bootloader/efi/secureBoot"),
            Some(&json!(false))
        );
        assert_eq!(
            vm.pointer("/spec/template/spec/domain/devices/disks/0/disk/bus"),
            Some(&json!("scsi"))
        );
        assert_eq!(
            vm.pointer("/spec/template/spec/domain/devices/filesystems/0"),
            Some(&json!({"name":"share-0","virtiofs":{}}))
        );
        assert_eq!(
            vm.pointer("/spec/template/spec/domain/devices/hostDevices/0/deviceName"),
            Some(&json!("nvidia.com/Tesla_V100"))
        );
        assert_eq!(
            vm.pointer("/spec/template/spec/nodeSelector/kubernetes.io~1hostname"),
            Some(&json!("worker-97"))
        );
        let cloud = cloud_init(&plan)?;
        assert!(cloud.contains("ssh_deletekeys") && cloud.contains("share-0"));
        assert!(!cloud.contains("users:"));
        plan.spec.firmware = Firmware::Bios;
        plan.spec.disk_bus = DiskBus::Sata;
        assert!(
            plan.render()?[1]
                .data
                .pointer("/spec/template/spec/domain/firmware/bootloader/bios")
                .is_some()
        );
        plan.spec.shared_directories[0].mount_path = "/work/../etc".into();
        assert!(plan.render().is_err());
        plan.spec.shared_directories.clear();
        plan.bindings.device = None;
        assert!(plan.render().is_err(), "GPU without a device binding");
        Ok(())
    }
    #[test]
    fn interface_macs_are_stable_local_unicast_and_distinct() -> Result<(), CoreError> {
        let mut plan = plan();
        let network = Uuid::now_v7();
        plan.bindings
            .network_attachments
            .insert(network, "lw-test-net-x".into());
        plan.spec.interfaces.push(VmInterface {
            name: "lab".into(),
            network_id: Some(network),
            model: "virtio".into(),
        });
        let macs = |plan: &VmPlan| -> Result<Vec<String>, CoreError> {
            let vm = plan.render_vm()?;
            Ok(
                vm.data["spec"]["template"]["spec"]["domain"]["devices"]["interfaces"]
                    .as_array()
                    .map(|all| {
                        all.iter()
                            .map(|i| i["macAddress"].as_str().unwrap_or_default().to_owned())
                            .collect()
                    })
                    .unwrap_or_default(),
            )
        };
        let first = macs(&plan)?;
        assert_eq!(first.len(), 2);
        assert_eq!(first, macs(&plan)?, "re-rendering keeps the MACs");
        assert_ne!(first[0], first[1], "one MAC per interface");
        assert_eq!(first[0], interface_mac(plan.context.resource_id, "default"));
        for mac in &first {
            let octets: Vec<u8> = mac
                .split(':')
                .map(|o| u8::from_str_radix(o, 16))
                .collect::<Result<_, _>>()
                .map_err(|_| CoreError::Invalid("MAC is not hex"))?;
            assert_eq!(octets.len(), 6, "{mac}");
            // Locally administered (bit 1 set), unicast (bit 0 clear).
            assert_eq!(octets[0], 0x02, "{mac}");
        }
        let other = interface_mac(Uuid::now_v7(), "default");
        assert_ne!(other, first[0], "another VM gets another MAC");
        Ok(())
    }
}
