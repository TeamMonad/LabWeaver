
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
