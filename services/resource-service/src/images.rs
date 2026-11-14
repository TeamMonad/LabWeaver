//! Image import/export steps. No catalog write is claimed until CDI, disk
//! verification and publication have been observed; callers persist each step.

pub mod registry;
use crate::container::{CoreError, ResourceRef};
use crate::kubevirt::{self, DiskBus, Firmware, Initialization, ResourceContext, VmClient};
use crate::network;
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
pub use registry::{
    RegistryLocation, publish_oci_digest, publish_oci_layout, verify_platform_manifest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("image verification failed")]
    Verification,
    #[error("image is not a single linux/amd64 image")]
    Platform,
    #[error("image operation cancelled")]
    Cancelled,
    #[error("VM must be explicitly stopped and its VMI must disappear before export")]
    VmRunning,
    #[error("disk transfer failed")]
    Transfer,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DiskFormat {
    Qcow2,
    Raw,
}
impl DiskFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qcow2 => "qcow2",
            Self::Raw => "raw",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishMetadata {
    pub architecture: String,
    pub firmware: Firmware,
    pub disk_bus: DiskBus,
    pub nic_model: String,
    pub boot_order: Vec<String>,
    pub initialization: Initialization,
    pub image_ref: String,
    pub digest: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum ImportSource {
    Oci {
        image: String,
    },
    /// URL must be Resource-issued for a previously hash-verified immutable
    /// upload; public clients submit an artifact ID, never an arbitrary URL.
    Disk {
        url: String,
        sha256: String,
        size: u64,
        format: DiskFormat,
    },
    Clone {
        namespace: String,
        name: String,
        uid: String,
    },
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ImportPlan {
    pub context: ResourceContext,
    pub source: ImportSource,
    pub storage_class: String,
    pub size_gi_b: u32,
    pub task_io_image: String,
    pub metadata: PublishMetadata,
}
#[must_use]
pub fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
#[must_use]
pub fn digest_image(image: &str) -> bool {
    image
        .rsplit_once('@')
        .is_some_and(|(repository, digest)| !repository.is_empty() && valid_digest(digest))
}
impl ImportPlan {
    pub fn render_data_volume(&self) -> Result<DynamicObject, ImageError> {
        if self.size_gi_b == 0
            || self.storage_class.is_empty()
            || !digest_image(&self.task_io_image)
        {
            return Err(ImageError::Verification);
        }
        let source = match &self.source {
            ImportSource::Oci { image } if digest_image(image) => {
                json!({"registry":{"url":format!("docker://{image}"),"pullMethod":"node"}})
            }
            ImportSource::Disk {
                url, sha256, size, ..
            } if valid_digest(&format!("sha256:{sha256}")) && *size > 0 => {
                let url = url::Url::parse(url).map_err(|_| ImageError::Verification)?;
                if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
                {
                    return Err(ImageError::Verification);
                }
                json!({"http":{"url":url.as_str()}})
            }
            ImportSource::Clone {
                namespace,
                name,
                uid,
            } if !namespace.is_empty() && !name.is_empty() && !uid.is_empty() => {
                json!({"pvc":{"namespace":namespace,"name":name}})
            }
            _ => return Err(ImageError::Verification),
        };
        let document = json!({
            "metadata": self.context.metadata(&self.context.name()),
            "spec": {
                "source": source,
                "storage": {
                    "storageClassName": self.storage_class,
                    "volumeMode": "Filesystem",
                    "accessModes": ["ReadWriteOnce"],
                    "resources": {"requests": {"storage": format!("{}Gi", self.size_gi_b)}}
                }
            }
        });
        Ok(network::dynamic(
            "cdi.kubevirt.io/v1beta1",
            "DataVolume",
            document,
        )?)
    }
    pub fn render_verification_job(&self) -> Result<DynamicObject, ImageError> {
        disk_job(
            &self.context,
            &format!("{}-verify", self.context.name()),
            &self.task_io_image,
            &json!(["verify-disk", "/disk/disk.img", "raw"]),
            &[
                json!({"name":"disk","persistentVolumeClaim":{"claimName":self.context.name(),"readOnly":true}}),
            ],
            &[json!({"name":"disk","mountPath":"/disk","readOnly":true})],
        )
    }
    pub fn render_data_source(
        &self,
        volume: &DynamicObject,
        receipt: &DiskReceipt,
    ) -> Result<DynamicObject, ImageError> {
        if volume.data.pointer("/status/phase").and_then(Value::as_str) != Some("Succeeded")
            || volume.name_any() != self.context.name()
            || volume.namespace().as_deref() != Some(&self.context.namespace())
            || !valid_digest(&format!("sha256:{}", receipt.sha256))
            || receipt.size == 0
        {
            return Err(ImageError::Verification);
        }
        let uid = volume.uid().ok_or(ImageError::Verification)?;
        let mut metadata = self.context.metadata(&self.context.name());
        metadata["ownerReferences"] = json!([{"apiVersion":"cdi.kubevirt.io/v1beta1","kind":"DataVolume","name":volume.name_any(),"uid":uid,"controller":true,"blockOwnerDeletion":true}]);
        metadata["annotations"] = json!({"labweaver.io/disk-sha256":receipt.sha256,"labweaver.io/image-metadata":serde_json::to_string(&self.published_metadata(receipt)?) .map_err(|_|ImageError::Verification)?});
        Ok(network::dynamic(
            "cdi.kubevirt.io/v1beta1",
            "DataSource",
            json!({"metadata":metadata,
            "spec":{"source":{"pvc":{"namespace":self.context.namespace(),"name":self.context.name()}}}}),
        )?)
    }
    pub fn published_metadata(&self, receipt: &DiskReceipt) -> Result<PublishMetadata, ImageError> {
        if !valid_digest(&format!("sha256:{}", receipt.sha256)) {
            return Err(ImageError::Verification);
        }
        let mut metadata = self.metadata.clone();
        metadata.image_ref = format!("cdi://{}/{}", self.context.namespace(), self.context.name());
        metadata.digest = format!("sha256:{}", receipt.sha256);
        Ok(metadata)
    }
}

/// Bounded stream/hash verification for imported disk bytes,
/// without the candidate/approval chain or an in-memory disk-sized Vec. Caller
/// owns a new staging path, and publishes it to immutable storage only on Ok.
pub async fn verify_disk_download(
    client: &reqwest::Client,
    url: &str,
    expected_size: u64,
    expected_sha256: &str,
    destination: &Path,
    mut cancel: watch::Receiver<bool>,
) -> Result<(), ImageError> {
    if *cancel.borrow() {
        return Err(ImageError::Cancelled);
    }
    if !valid_digest(&format!("sha256:{expected_sha256}")) || expected_size == 0 {
        return Err(ImageError::Verification);
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .await
        .map_err(|_| ImageError::Transfer)?;
    let transfer = async {
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|_| ImageError::Transfer)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|s| s != expected_size)
        {
            return Err(ImageError::Verification);
        }
        let mut size = 0_u64;
        let mut hash = Sha256::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
            size = size
                .checked_add(u64::try_from(chunk.len()).map_err(|_| ImageError::Verification)?)
                .ok_or(ImageError::Verification)?;
            if size > expected_size {
                return Err(ImageError::Verification);
            }
            hash.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|_| ImageError::Transfer)?;
        }
        if size != expected_size || format!("{:x}", hash.finalize()) != expected_sha256 {
            return Err(ImageError::Verification);
        }
        file.sync_all().await.map_err(|_| ImageError::Transfer)?;
        Ok(())
    };
    let result = tokio::select! { result=transfer=>result, _=cancel.wait_for(|value|*value)=>Err(ImageError::Cancelled) };
    if result.is_err() {
        let _ = tokio::fs::remove_file(destination).await;
    }
    result
}

/// Verify immutable manifest bytes before asking CDI to consume the same OCI
/// digest. `registry_base` is trusted Harbor configuration, not a public URL.
pub async fn verify_oci_manifest(
    client: &reqwest::Client,
    registry_base: &url::Url,
    repository: &str,
    digest: &str,
) -> Result<(), ImageError> {
    registry::verified_manifest(
        client,
        &RegistryLocation {
            base: registry_base.clone(),
            repository: repository.into(),
        },
        digest,
    )
    .await?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportPlan {
    pub context: ResourceContext,
    pub vm: ResourceRef,
    pub system_claim: ResourceRef,
    pub stop_confirmed: bool,
    pub expected_vm_revision: String,
    pub source_format: DiskFormat,
    pub scratch_storage_class: String,
    pub size_gi_b: u32,
    pub task_io_image: String,
}
/// Pure precondition is also applied against fresh apiserver observations by
/// `ImageClient::render_export_job`. A stopped request alone is not proof.
pub fn check_export_preconditions(
    plan: &ExportPlan,
    vm: &DynamicObject,
    vmi: Option<&DynamicObject>,
) -> Result<(), ImageError> {
    if !plan.stop_confirmed
        || vmi.is_some()
        || vm.data.pointer("/spec/runStrategy").and_then(Value::as_str) != Some("Halted")
    {
        return Err(ImageError::VmRunning);
    }
    if vm.uid().as_deref() != Some(&plan.vm.uid)
        || vm.resource_version().as_deref() != Some(&plan.expected_vm_revision)
        || plan.vm.namespace != plan.context.namespace()
        || plan.system_claim.namespace != plan.vm.namespace
        || plan.vm.cluster_id != plan.context.cluster_id
        || plan.system_claim.cluster_id != plan.context.cluster_id
        || plan.vm.kind != "VirtualMachine"
        || plan.vm.api_version != "kubevirt.io/v1"
        || plan.system_claim.kind != "PersistentVolumeClaim"
        || plan.system_claim.api_version != "v1"
    {
        return Err(CoreError::IdentityChanged.into());
    }
    Ok(())
}
impl ExportPlan {
    pub fn render_scratch_pvc(&self) -> Result<DynamicObject, ImageError> {
        if self.size_gi_b == 0 {
            return Err(ImageError::Verification);
        }
        Ok(network::dynamic(
            "v1",
            "PersistentVolumeClaim",
            json!({"metadata":self.context.metadata(&self.context.name()),
            "spec":{"storageClassName":self.scratch_storage_class,"volumeMode":"Filesystem","accessModes":["ReadWriteOnce"],
                "resources":{"requests":{"storage":format!("{}Gi",self.size_gi_b)}}}}),
        )?)
    }
    fn render_job(&self) -> Result<DynamicObject, ImageError> {
        disk_job(
            &self.context,
            &format!("{}-export", self.context.name()),
            &self.task_io_image,
            &json!([
                "convert",
                "/source/disk.img",
                self.source_format.as_str(),
                "/target/disk.img"
            ]),
            &[
                json!({"name":"source","persistentVolumeClaim":{"claimName":self.system_claim.name,"readOnly":true}}),
                json!({"name":"target","persistentVolumeClaim":{"claimName":self.context.name()}}),
            ],
            &[
                json!({"name":"source","mountPath":"/source","readOnly":true}),
                json!({"name":"target","mountPath":"/target"}),
            ],
        )
    }
    /// After the export Job's actual disk receipt, clone its scratch PVC through
    /// CDI. This is a normal independent `DataVolume`, never a snapshot API.
    pub fn import_plan(
        &self,
        context: ResourceContext,
        metadata: PublishMetadata,
        scratch_uid: String,
    ) -> Result<ImportPlan, ImageError> {
        if context.name() == self.context.name()
            || context.namespace() != self.context.namespace()
            || context.cluster_id != self.context.cluster_id
        {
            return Err(CoreError::IdentityChanged.into());
        }
        Ok(ImportPlan {
            context,
            source: ImportSource::Clone {
                namespace: self.context.namespace(),
                name: self.context.name(),
                uid: scratch_uid,
            },
            storage_class: self.scratch_storage_class.clone(),
            size_gi_b: self.size_gi_b,
            task_io_image: self.task_io_image.clone(),
            metadata,
        })
    }
}
fn disk_job(
    context: &ResourceContext,
    name: &str,
    image: &str,
    args: &Value,
    volumes: &[Value],
    mounts: &[Value],
) -> Result<DynamicObject, ImageError> {
    if !digest_image(image) {
        return Err(ImageError::Verification);
    }
    Ok(network::dynamic(
        "batch/v1",
        "Job",
        json!({"metadata":context.metadata(name),"spec":{"backoffLimit":0,"activeDeadlineSeconds":1800,
        "template":{"metadata":{"labels":context.labels()},"spec":{"automountServiceAccountToken":false,"restartPolicy":"Never",
            "containers":[{"name":"disk","image":image,"command":["lw-task-io"],"args":args,"volumeMounts":mounts,
                "resources":{"requests":{"cpu":"1","memory":"256Mi"},"limits":{"cpu":"2","memory":"1Gi"}},
                "securityContext":{"runAsUser":0,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}],"volumes":volumes}}}}),
    )?)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiskReceipt {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
/// Receipt is read only from the known trusted disk container after Job Complete.
/// A Pod's exit status alone never publishes an image.
pub fn verified_disk_receipt(
    job: &DynamicObject,
    pod: &DynamicObject,
) -> Result<DiskReceipt, ImageError> {
    let complete = job
        .data
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|c| c["type"] == "Complete" && c["status"] == "True")
        });
    let owned = pod
        .metadata
        .owner_references
        .as_ref()
        .is_some_and(|owners| {
            owners
                .iter()
                .any(|owner| Some(&owner.uid) == job.metadata.uid.as_ref())
        });
    if !complete || !owned {
        return Err(ImageError::Verification);
    }
    let statuses = pod
        .data
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .ok_or(ImageError::Verification)?;
    let status = statuses
        .iter()
        .find(|s| s["name"] == "disk")
        .ok_or(ImageError::Verification)?;
    if status.pointer("/state/terminated/exitCode") != Some(&json!(0)) {
        return Err(ImageError::Verification);
    }
    let message = status
        .pointer("/state/terminated/message")
        .and_then(Value::as_str)
        .ok_or(ImageError::Verification)?;
    let mut receipts: Vec<DiskReceipt> =
        serde_json::from_str(message).map_err(|_| ImageError::Verification)?;
    if receipts.len() != 1 {
        return Err(ImageError::Verification);
    }
    let receipt = receipts.remove(0);
    if receipt.path != "disk.img"
        || receipt.size == 0
        || !valid_digest(&format!("sha256:{}", receipt.sha256))
    {
        return Err(ImageError::Verification);
    }
    Ok(receipt)
}
#[derive(Clone)]
pub struct ImageClient {
    client: Client,
}
impl ImageClient {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    pub async fn observe(&self, target: &ResourceRef) -> Result<Option<DynamicObject>, ImageError> {
        Ok(kubevirt::observe(&self.client, target).await?)
    }
    pub async fn create_step(
        &self,
        plan: &ImportPlan,
        object: &DynamicObject,
        uid: Option<&str>,
    ) -> Result<ResourceRef, ImageError> {
        if let ImportSource::Clone {
            namespace,
            name,
            uid,
        } = &plan.source
        {
            let api: Api<DynamicObject> = Api::namespaced_with(
                self.client.clone(),
                namespace,
                &network::api_resource("v1", "PersistentVolumeClaim"),
            );
            if api
                .get(name)
                .await
                .map_err(CoreError::from)?
                .uid()
                .as_deref()
                != Some(uid)
            {
                return Err(CoreError::IdentityChanged.into());
            }
        }
        Ok(kubevirt::create_owned(&self.client, &plan.context, object, uid).await?)
    }
    pub async fn create_export_step(
        &self,
        plan: &ExportPlan,
        object: &DynamicObject,
        uid: Option<&str>,
    ) -> Result<ResourceRef, ImageError> {
        if object
            .types
            .as_ref()
            .is_some_and(|types| types.kind == "Job")
        {
            // Recheck immediately before POST; Resource must serialize start and
            // export on this VM until the export Job has completed.
            self.render_export_job(plan).await?;
        }
        Ok(kubevirt::create_owned(&self.client, &plan.context, object, uid).await?)
    }
    pub async fn render_export_job(&self, plan: &ExportPlan) -> Result<DynamicObject, ImageError> {
        let vm_client = VmClient::new(self.client.clone());
        let vm = vm_client
            .observe(&plan.vm)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        let vmi = vm_client.vmi(&plan.vm).await?;
        check_export_preconditions(plan, &vm, vmi.as_ref())?;
        kubevirt::observe(&self.client, &plan.system_claim)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        plan.render_job()
    }
    /// Delete jobs (Foreground), sources and claims in caller-persisted order.
    /// A cursor advances only after a fresh GET yields `NotFound`.
    pub async fn advance_cancel(
        &self,
        targets: &[ResourceRef],
        cursor: usize,
    ) -> Result<usize, ImageError> {
        if let Some(target) = targets.get(cursor)
            && kubevirt::delete_observed(&self.client, target).await?
        {
            return Ok(cursor + 1);
        }
        Ok(cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::{OwnerService, ResourceOwner, Stage};
    use uuid::Uuid;
    #[test]
    fn export_refuses_existing_vmi_even_if_stopped() -> Result<(), CoreError> {
        let id = Uuid::now_v7();
        let project = Uuid::now_v7();
        let context = ResourceContext {
            resource_id: id,
            cluster_id: id,
            stage: Stage::Test,
            owner: ResourceOwner {
                project_id: project,
                owner_service: OwnerService::Project,
                owner_id: id,
            },
        };
        let reference = ResourceRef {
            resource_id: id,
            cluster_id: id,
            api_version: "kubevirt.io/v1".into(),
            kind: "VirtualMachine".into(),
            namespace: context.namespace(),
            name: context.name(),
            uid: "vm-uid".into(),
        };
        let plan = ExportPlan {
            context,
            vm: reference.clone(),
            system_claim: ResourceRef {
                api_version: "v1".into(),
                kind: "PersistentVolumeClaim".into(),
                name: format!("{}-system", reference.name),
                uid: "disk-uid".into(),
                ..reference
            },
            stop_confirmed: true,
            expected_vm_revision: "3".into(),
            source_format: DiskFormat::Raw,
            scratch_storage_class: "local-path".into(),
            size_gi_b: 10,
            task_io_image: format!("io@sha256:{}", "1".repeat(64)),
        };
        let vm = network::dynamic(
            "kubevirt.io/v1",
            "VirtualMachine",
            json!({"metadata":{"uid":"vm-uid","resourceVersion":"3"},"spec":{"runStrategy":"Halted"}}),
        )?;
        assert!(check_export_preconditions(&plan, &vm, Some(&vm)).is_err());
        assert!(check_export_preconditions(&plan, &vm, None).is_ok());
        let mut unconfirmed = plan.clone();
        unconfirmed.stop_confirmed = false;
        assert!(check_export_preconditions(&unconfirmed, &vm, None).is_err());
        Ok(())
    }
}
