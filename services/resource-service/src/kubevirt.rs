//! Concrete KubeVirt/CDI rendering and UID-fenced lifecycle operations.
//! Callers persist plans and returned object identities before the next side effect.

use crate::container::{CoreError, ResourceOwner, ResourceRef, SPEC_MANAGER, Stage};
use crate::network;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams, Preconditions, PropagationPolicy};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Initialization {
    pub user: String,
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
    pub capability_id: Uuid,
    pub count: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedDirectory {
    pub resource_id: Uuid,
    pub name: String,
    pub mount_path: String,
    pub virtiofs: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmSpec {
    pub image_template_id: Uuid,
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
    pub shared_directory: Option<SharedDirectory>,
}
/// Trusted catalog and same-project/same-cluster volume resolutions, never public input.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmBindings {
    pub data_source_name: String,
    pub data_source_namespace: String,
    pub storage_class: String,
    pub architecture: String,
    pub guest_supports_virtiofs: bool,
    pub claims: BTreeMap<Uuid, String>,
    pub network_attachments: BTreeMap<Uuid, String>,
    pub device: Option<(VmDeviceKind, String)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmPlan {
    pub context: ResourceContext,
    pub spec: VmSpec,
    pub bindings: VmBindings,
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
            || !dns_label(&spec.initialization.user)
            || self.bindings.data_source_name.is_empty()
            || !["amd64", "arm64"].contains(&self.bindings.architecture.as_str())
        {
            return Err(CoreError::Invalid(
                "invalid VM sizing, image or initialization",
            ));
        }
        let mut names = BTreeSet::from(["system".to_owned(), "cloudinit".to_owned()]);
        for disk in &spec.data_volumes {
            if !dns_label(&disk.name)
                || !names.insert(disk.name.clone())
                || !self.bindings.claims.contains_key(&disk.resource_id)
            {
                return Err(CoreError::Invalid("unresolved or duplicate VM data volume"));
            }
        }
        if let Some(shared) = &spec.shared_directory
            && (!shared.virtiofs
                || !self.bindings.guest_supports_virtiofs
                || shared.name != "project-work"
                || shared.mount_path != "/workspace"
                || !names.insert(shared.name.clone())
                || !self.bindings.claims.contains_key(&shared.resource_id))
        {
            return Err(CoreError::Invalid(
                "capability_unavailable: authorized virtiofs volume required",
            ));
        }
        let mut interfaces = BTreeSet::new();
        if spec.interfaces.is_empty() {
            return Err(CoreError::Invalid("VM interface required"));
        }
        for interface in &spec.interfaces {
            if !dns_label(&interface.name)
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
        self.validate()?;
        let context = &self.context;
        let name = context.name();
        let root = format!("{name}-system");
        let clone = network::dynamic(
            "cdi.kubevirt.io/v1beta1",
            "DataVolume",
            json!({
            "metadata":context.metadata(&root),"spec":{
                "sourceRef":{"kind":"DataSource","name":self.bindings.data_source_name,"namespace":self.bindings.data_source_namespace},
                "storage":{"storageClassName":self.bindings.storage_class,"volumeMode":"Filesystem","accessModes":["ReadWriteOnce"],
                    "resources":{"requests":{"storage":format!("{}Gi", self.spec.system_disk.size_gi_b)}}}}}),
        )?;
        let mut disks = vec![
            json!({"name":"system","disk":{"bus":self.spec.disk_bus},"bootOrder":1}),
            json!({"name":"cloudinit","disk":{"bus":self.spec.disk_bus}}),
        ];
        let mut volumes = vec![json!({"name":"system","dataVolume":{"name":root}})];
        for disk in &self.spec.data_volumes {
            disks.push(json!({"name":disk.name,"disk":{"bus":self.spec.disk_bus}}));
            volumes.push(json!({"name":disk.name,"persistentVolumeClaim":{"claimName":self.bindings.claims[&disk.resource_id],"readOnly":disk.read_only}}));
        }
        let cloud = cloud_init(self)?;
        volumes.push(
            json!({"name":"cloudinit","cloudInitNoCloud":{"userData":cloud,
            "metaData":format!("instance-id: {}\nlocal-hostname: {}\n",context.resource_id,name)}}),
        );
        let mut devices =
            json!({"disks":disks,"autoattachGraphicsDevice":true,"autoattachSerialConsole":true});
        if let Some(shared) = &self.spec.shared_directory {
            devices["filesystems"] = json!([{"name":shared.name,"virtiofs":{}}]);
            volumes.push(json!({"name":shared.name,"persistentVolumeClaim":{"claimName":self.bindings.claims[&shared.resource_id]}}));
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
            if let Some(id) = interface.network_id {
                networks.push(json!({"name":interface.name,"multus":{"networkName":self.bindings.network_attachments[&id]}}));
                interfaces.push(json!({"name":interface.name,"model":interface.model,"bridge":{}}));
            } else {
                networks.push(json!({"name":interface.name,"pod":{}}));
                interfaces
                    .push(json!({"name":interface.name,"model":interface.model,"masquerade":{}}));
            }
        }
        devices["interfaces"] = json!(interfaces);
        let bootloader = match self.spec.firmware {
            Firmware::Bios => json!({"bios":{}}),
            Firmware::Uefi => json!({"efi":{"secureBoot":false}}),
        };
        let vm = network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachine",
            json!({
            "metadata":context.metadata(&name),"spec":{"runStrategy":"Halted","template":{"metadata":{"labels":context.labels()},
                "spec":{"architecture":self.bindings.architecture,"terminationGracePeriodSeconds":30,
                    "domain":{"cpu":{"cores":self.spec.cpu},"resources":{"requests":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory},"limits":{"cpu":self.spec.cpu.to_string(),"memory":self.spec.memory}},
                        "firmware":{"uuid":context.resource_id,"bootloader":bootloader},"devices":devices},
                    "volumes":volumes,"networks":networks}}}}),
        )?;
        Ok(vec![clone, vm])
    }
}

fn cloud_init(plan: &VmPlan) -> Result<String, CoreError> {
    // cloud-init regenerates host keys once per unique instance-id, including
    // image exports with old cloud-init state. machine-id is reset on first boot.
    let mut config = json!({"users":[{"name":plan.spec.initialization.user,"lock_passwd":true,"shell":"/bin/bash",
        "ssh_authorized_keys":plan.spec.initialization.ssh_authorized_keys}],"ssh_deletekeys":true,"ssh_genkeytypes":["ed25519","rsa"],
        "bootcmd":[["cloud-init-per","instance","machine-id","sh","-c","rm -f /etc/machine-id /var/lib/dbus/machine-id; systemd-machine-id-setup"]]});
    if plan.spec.shared_directory.is_some() {
        config["mounts"] = json!([[
            "project-work",
            "/workspace",
            "virtiofs",
            "defaults,nofail",
            "0",
            "0"
        ]]);
        config["runcmd"] = json!([
            ["mkdir", "-p", "/workspace"],
            ["mount", "-t", "virtiofs", "project-work", "/workspace"]
        ]);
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
mod tests {
    use super::*;
    use crate::container::OwnerService;
    pub(super) fn plan() -> VmPlan {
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
                image_template_id: id,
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
                    user: "student".into(),
                    ssh_authorized_keys: vec![],
                },
                gpu: Some(VmGpu {
                    capability_id: id,
                    count: 1,
                }),
                shared_directory: Some(SharedDirectory {
                    resource_id: id,
                    name: "project-work".into(),
                    mount_path: "/workspace".into(),
                    virtiofs: true,
                }),
            },
            bindings: VmBindings {
                data_source_name: "base".into(),
                data_source_namespace: "lw-test".into(),
                storage_class: "local-path".into(),
                architecture: "amd64".into(),
                guest_supports_virtiofs: true,
                claims: BTreeMap::from([(id, "shared-work".into())]),
                network_attachments: BTreeMap::new(),
                device: Some((VmDeviceKind::HostDevice, "nvidia.com/Tesla_V100".into())),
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
            Some(&json!({"name":"project-work","virtiofs":{}}))
        );
        assert_eq!(
            vm.pointer("/spec/template/spec/domain/devices/hostDevices/0/deviceName"),
            Some(&json!("nvidia.com/Tesla_V100"))
        );
        assert!(cloud_init(&plan)?.contains("ssh_deletekeys"));
        plan.spec.firmware = Firmware::Bios;
        plan.spec.disk_bus = DiskBus::Sata;
        assert!(
            plan.render()?[1]
                .data
                .pointer("/spec/template/spec/domain/firmware/bootloader/bios")
                .is_some()
        );
        plan.bindings.guest_supports_virtiofs = false;
        assert!(plan.render().is_err());
        Ok(())
    }
}
