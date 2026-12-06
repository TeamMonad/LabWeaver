use k8s_openapi::api::core::v1::Node;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuMode {
    Exclusive,
    Mig,
    TimeSlice,
    VmPassthrough,
    VmVgpu,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuCapability {
    pub id: String,
    pub cluster_id: Uuid,
    pub node_selector: BTreeMap<String, String>,
    pub mode: GpuMode,
    pub resource_name: String,
    pub device_model: String,
    pub profile: Option<String>,
    #[serde(rename = "memoryMiB")]
    pub memory_mib: Option<u64>,
    pub sharing_replicas: Option<u32>,
    pub available: bool,
    pub reason: Option<String>,
    pub driver_version: Option<String>,
    pub guest_driver_version: Option<String>,
    pub license_secret_ref: Option<String>,
    pub note: Option<String>,
}
#[derive(Debug, thiserror::Error)]
#[error("capability_unavailable: {reason}")]
pub struct CapabilityUnavailable {
    pub reason: String,
}
#[derive(Clone, Debug, Default)]
pub struct GpuAuthorization {
    pub device_models: BTreeMap<String, String>,
    pub vgpu_license_secret_ref: Option<String>,
    pub guest_driver_version: Option<String>,
}
#[must_use]
pub fn catalog(
    cluster_id: Uuid,
    nodes: &[Node],
    kubevirt: &Value,
    authorization: &GpuAuthorization,
) -> Vec<GpuCapability> {
    let permitted = &kubevirt["spec"]["configuration"]["permittedHostDevices"];
    let host_devices = kubevirt["spec"]["configuration"]["developerConfiguration"]["featureGates"]
        .as_array()
        .is_some_and(|gates| gates.iter().any(|gate| gate == "HostDevices"));
    let mut entries = Vec::new();
    for node in nodes {
        let name = node.metadata.name.as_deref().unwrap_or_default();
        let empty_labels = BTreeMap::new();
        let labels = node.metadata.labels.as_ref().unwrap_or(&empty_labels);
        let allocatable = node.status.as_ref().and_then(|s| s.allocatable.as_ref());
        let ready = node
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|conditions| {
                conditions
                    .iter()
                    .any(|c| c.type_ == "Ready" && c.status == "True")
            });
        let model = labels
            .get("nvidia.com/gpu.product")
            .or_else(|| authorization.device_models.get(name))
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let driver = labels
            .get("nvidia.com/cuda.driver-version.full")
            .cloned()
            .or_else(|| {
                Some(format!(
                    "{}.{}.{}",
                    labels.get("nvidia.com/cuda.driver.major")?,
                    labels.get("nvidia.com/cuda.driver.minor")?,
                    labels.get("nvidia.com/cuda.driver.rev")?
                ))
            });
        for (mode, resource, profile) in candidate_resources(node, permitted) {
            let count = allocatable
                .and_then(|a| a.get(&resource))
                .and_then(|q| q.0.parse::<u64>().ok())
                .unwrap_or(0);
            let shared_label = format!("{}.replicas", resource.trim_end_matches(".shared"));
            let replicas = labels.get(&shared_label).and_then(|n| n.parse().ok());
            let shared_without_rename = mode == GpuMode::Exclusive
                && (replicas.is_some_and(|n: u32| n > 1)
                    || labels
                        .get("nvidia.com/gpu.sharing-strategy")
                        .is_some_and(|s| s == "time-slicing"));
            let reason = if !ready {
                Some("node is not Ready".into())
            } else if mode == GpuMode::VmVgpu && authorization.vgpu_license_secret_ref.is_none() {
                Some("no authorized vendor vGPU license configured".into())
            } else if shared_without_rename {
                Some(
                    "time-sliced resource is not renamed .shared; exclusive allocation prohibited"
                        .into(),
                )
            } else if resource.is_empty() {
                Some("KubeVirt permittedHostDevices does not allow this mode".into())
            } else if matches!(mode, GpuMode::VmPassthrough | GpuMode::VmVgpu) && !host_devices {
                Some("KubeVirt HostDevices feature gate is not enabled".into())
            } else if count == 0 {
                Some("no positive Node allocatable for this exact resource".into())
            } else if model == "unknown"
                && matches!(mode, GpuMode::Exclusive | GpuMode::Mig | GpuMode::TimeSlice)
            {
                Some("device model is not observed or reviewed".into())
            } else {
                None
            };
            let memory_mib = labels
                .get(&format!("{}.memory", resource.trim_end_matches(".shared")))
                .and_then(|m| m.parse().ok());
            entries.push(GpuCapability {
                id: format!("{cluster_id}/{name}/{mode:?}/{resource}"),
                cluster_id,
                node_selector: BTreeMap::from([("kubernetes.io/hostname".into(), name.into())]),
                mode,
                resource_name: resource,
                device_model: model.clone(),
                profile,
                memory_mib,
                sharing_replicas: replicas,
                available: reason.is_none(),
                reason,
                driver_version: driver.clone(),
                guest_driver_version: authorization.guest_driver_version.clone(),
                license_secret_ref: authorization.vgpu_license_secret_ref.clone(),
                note: (mode == GpuMode::TimeSlice)
                    .then(|| "Shared GPU: no VRAM or fixed compute isolation".into()),
            });
        }
    }
    entries
}
fn candidate_resources(node: &Node, permitted: &Value) -> Vec<(GpuMode, String, Option<String>)> {
    let allocatable = node.status.as_ref().and_then(|s| s.allocatable.as_ref());
    let mut resources = vec![
        (GpuMode::Exclusive, "nvidia.com/gpu".to_owned(), None),
        (GpuMode::TimeSlice, "nvidia.com/gpu.shared".to_owned(), None),
    ];
    if let Some(allocatable) = allocatable {
        for key in allocatable
            .keys()
            .filter(|k| k.starts_with("nvidia.com/mig-"))
        {
            resources.push((
                if key.ends_with(".shared") {
                    GpuMode::TimeSlice
                } else {
                    GpuMode::Mig
                },
                key.clone(),
                Some(
                    key.trim_start_matches("nvidia.com/mig-")
                        .trim_end_matches(".shared")
                        .to_owned(),
                ),
            ));
        }
    }
    if !resources.iter().any(|(m, _, _)| *m == GpuMode::Mig) {
        resources.push((GpuMode::Mig, "nvidia.com/mig-*".into(), None));
    }
    for (key, mode, selector) in [
        (
            "pciHostDevices",
            GpuMode::VmPassthrough,
            "pciVendorSelector",
        ),
        ("mediatedDevices", GpuMode::VmVgpu, "mdevNameSelector"),
    ] {
        if let Some(devices) = permitted[key].as_array() {
            for device in devices {
                if let Some(resource) = device["resourceName"].as_str() {
                    resources.push((
                        mode,
                        resource.into(),
                        device[selector].as_str().map(str::to_owned),
                    ));
                }
            }
        }
        if !resources.iter().any(|(m, _, _)| *m == mode) {
            resources.push((mode, String::new(), None));
        }
    }
    resources
}
impl GpuCapability {
    pub fn allocation(&self, name: &str, count: u32) -> Result<Value, CapabilityUnavailable> {
        if !self.available || count == 0 {
            return Err(CapabilityUnavailable {
                reason: self
                    .reason
                    .clone()
                    .unwrap_or_else(|| "positive device count required".into()),
            });
        }
        Ok(match self.mode {
            GpuMode::Exclusive | GpuMode::Mig | GpuMode::TimeSlice => {
                json!({"nodeSelector":self.node_selector,"resources":{"requests":{&self.resource_name:count},"limits":{&self.resource_name:count}}})
            }
            GpuMode::VmPassthrough => {
                json!({"nodeSelector":self.node_selector,"domain":{"devices":{"hostDevices":(0..count).map(|i|json!({"name":format!("{name}-{i}"),"deviceName":self.resource_name})).collect::<Vec<_>>()}}})
            }
            GpuMode::VmVgpu => {
                json!({"nodeSelector":self.node_selector,"domain":{"devices":{"gpus":(0..count).map(|i|json!({"name":format!("{name}-{i}"),"deviceName":self.resource_name})).collect::<Vec<_>>()}}})
            }
        })
    }
}
