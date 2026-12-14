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
mod lifecycle;
mod observe;
mod placement;
pub use lifecycle::*;
pub use observe::*;
pub use placement::*;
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
