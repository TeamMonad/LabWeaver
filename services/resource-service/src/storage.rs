//! Dedicated workspace claims on node-local Rawfile storage. Requested GiB is a
//! hard capacity. PVCs deliberately have no compute ownerReference: stop keeps
//! data and deletion is driven explicitly after compute and its pods have disappeared.

use kube::core::DynamicObject;
use serde_json::json;

use super::container::{ContainerPlan, CoreError};
use super::network::dynamic;

pub fn workspace_claim(plan: &ContainerPlan) -> Result<DynamicObject, CoreError> {
    dynamic(
        "v1",
        "PersistentVolumeClaim",
        json!({
            "metadata":{"name":plan.name(),"namespace":plan.namespace(),"labels":plan.labels()},
            "spec":{"accessModes":["ReadWriteOnce"],"storageClassName":plan.profile.storage_class,
                "resources":{"requests":{"storage":format!("{}Gi",plan.profile.disk_gib)}}}
        }),
    )
}
