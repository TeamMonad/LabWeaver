//! A template names a subnet, never its deployment-specific Resource UUID.
use crate::{Error, api::ApiState, template::{TemplateViolation, violation}};
use contracts::{
    resource::{NetworkResourceSpec, OwnerService, Resource, ResourceKind, ResourceStatus},
    workspace::{TemplateInput, Workspace},
};
use resource_client::Authorization;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) fn validate(
    template: &TemplateInput,
    index: usize,
    names: &BTreeMap<&str, usize>,
    errors: &mut Vec<TemplateViolation>,
) {
    let member = &template.resources[index];
    let Some(interfaces) = member.spec.get("interfaces") else { return };
    let path = format!("/resources/{index}/spec/interfaces");
    let Some(interfaces) = interfaces.as_array() else {
        errors.push(violation(path, "interfaces must be an array"));
        return;
    };
    let mut used_names = BTreeSet::new();
    let mut used_subnets = BTreeSet::new();
    let mut pod_nic = false;
    for (i, nic) in interfaces.iter().enumerate() {
        let path = format!("{path}/{i}");
        if !matches!(member.kind, ResourceKind::Vm | ResourceKind::Container)
            || !nic.as_object().is_some_and(|fields| fields.keys().all(|key| {
                matches!(key.as_str(), "name" | "networkName" | "networkId")
            }))
        {
            errors.push(violation(path, "expected a VM or container interface"));
            continue;
        }
        let name = nic["name"].as_str().unwrap_or_default();
        let logical = nic.get("networkName");
        if !contracts::names::dns_label(name) || name.len() > 15
            || matches!(name, "access" | "eth0") || (name == "default" && logical.is_some())
            || !used_names.insert(name)
        {
            errors.push(violation(format!("{path}/name"), "invalid, reserved or duplicate interface name"));
        }
        // A VM may explicitly describe its single primary (Pod) interface.
        if nic.get("networkId").is_some_and(|id| !id.is_null() || logical.is_some()) {
            errors.push(violation(format!("{path}/networkId"), "use a template networkName, not a networkId"));
            continue;
        }
        if logical.is_none() && member.kind == ResourceKind::Vm && !pod_nic {
            pod_nic = true;
            continue;
        }
        let network = logical.and_then(Value::as_str).unwrap_or_default();
        if network.trim().is_empty() || network.trim() != network || Uuid::parse_str(network).is_ok()
            || !used_subnets.insert(network)
            || !member.depends_on.iter().any(|dep| dep == network)
            || !names.get(network).is_some_and(|&target| {
                let subnet = &template.resources[target];
                subnet.kind == ResourceKind::Network
                    && matches!(NetworkResourceSpec::deserialize(&subnet.spec), Ok(NetworkResourceSpec::Subnet(_)))
            })
        {
            errors.push(violation(format!("{path}/networkName"),
                "networkName must identify a distinct subnet declared in this template and dependsOn"));
        }
    }
}

pub(super) fn names(spec: &Value) -> impl Iterator<Item = &str> {
    spec["interfaces"].as_array().into_iter().flatten()
        .filter_map(|nic| nic["networkName"].as_str())
}

fn binding(workspace: &Workspace, name: &str) -> Result<Uuid, Error> {
    workspace.resources.iter()
        .find(|binding| !binding.shared && binding.logical_name == name)
        .map(|binding| binding.resource_id)
        .ok_or_else(|| Error::conflict("The named subnet is not bound to this Workspace"))
}

pub(super) fn resolve(spec: &mut Value, workspace: &Workspace) -> Result<(), Error> {
    let Some(interfaces) = spec.get_mut("interfaces").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for nic in interfaces {
        let Some(name) = nic["networkName"].as_str() else { continue };
        let id = binding(workspace, name)?;
        if nic.get("networkId").is_some() {
            return Err(Error::invalid("Ambiguous template network reference"));
        }
        let fields = nic.as_object_mut().ok_or_else(|| Error::invalid("Invalid interface"))?;
        fields.remove("networkName");
        fields.insert("networkId".into(), json!(id));
    }
    Ok(())
}

pub(super) fn check_subnet(
    workspace: &Workspace,
    expected: Uuid,
    network: &Resource,
) -> Result<(), Error> {
    if network.resource_id != expected || network.cluster_id != workspace.cluster_id
        || network.project_id != workspace.project_id || network.owner.project_id != workspace.project_id
        || network.owner.owner_service != OwnerService::Workspace || network.owner.owner_id != workspace.id
        || network.kind != ResourceKind::Network || network.status != ResourceStatus::Ready
        || !matches!(NetworkResourceSpec::deserialize(&network.spec), Ok(NetworkResourceSpec::Subnet(_)))
    {
        return Err(Error::conflict("The template subnet is not ready or its ownership has changed"));
    }
    Ok(())
}

// On initial create the subnet must come from this very operation. An upgrade
// may also reuse an exact UUID which was present in its authorized preview.
pub(super) async fn resolve_creation(
    state: &ApiState,
    workspace: &Workspace,
    operation: Uuid,
    request: &Value,
    spec: &mut Value,
) -> Result<(), Error> {
    for name in names(spec) {
        let id = binding(workspace, name)?;
        let pinned = request["networkBindings"].get(name);
        if let Some(expected) = pinned && expected != &json!(id) {
            return Err(Error::conflict("The previewed subnet binding changed"));
        }
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace.creation_progress p
             JOIN workspace.resource_bindings b USING(workspace_id,logical_name)
             WHERE p.workspace_id=$1 AND p.logical_name=$2 AND b.resource_id=$3
             AND NOT b.shared AND p.status='succeeded' AND ($4 OR p.operation_id=$5))",
        ).bind(workspace.id).bind(name).bind(id).bind(pinned.is_some()).bind(operation)
            .fetch_one(&state.store.pool).await?;
        if !ready {
            return Err(Error::conflict("The requested network dependency was not created by this operation"));
        }
        let observed = state.resource.get(id, Authorization::Continuation(operation)).await?;
        check_subnet(workspace, id, &observed)?;
    }
    resolve(spec, workspace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::resource::VmResourceSpec;

    #[test]
    fn only_the_bound_ready_subnet_becomes_a_native_network_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = Uuid::from_u128(1);
        let project = Uuid::from_u128(2);
        let cluster = Uuid::from_u128(3);
        let network = Uuid::from_u128(4);
        let ws: Workspace = serde_json::from_value(json!({
            "id":id,"projectId":project,"clusterId":cluster,"name":"sample","parameters":{},
            "status":"creating","revision":1,"createdAt":"2026-01-01T00:00:00Z","sshEndpoints":[],
            "resources":[{"logicalName":"lan-a","resourceId":network,"shared":false,
                          "dependsOn":[],"deletePolicy":"delete"}]
        }))?;
        let mut spec = json!({
            "imageId":Uuid::from_u128(5),"cpu":1,"memory":"2Gi","systemDiskGiB":20,
            "egressPolicy":"offline","interfaces":[{"name":"left","networkName":"lan-a"}]
        });
        let mut missing = spec.clone();
        missing["interfaces"][0]["networkName"] = json!("lan-b");
        assert!(resolve(&mut missing, &ws).is_err());
        resolve(&mut spec, &ws)?;
        let vm: VmResourceSpec = serde_json::from_value(spec)?;
        assert_eq!(vm.interfaces[0].network_id, Some(network));
        assert_eq!(vm.interfaces[0].name, "left");
        let raw = json!({
            "resourceId":network,"projectId":project,"billingProjectId":project,"clusterId":cluster,
            "owner":{"projectId":project,"ownerId":id,"ownerService":"workspace"},
            "status":"ready","kind":"network","spec":{"subnet":{"cidr":"192.168.40.0/24"}},
            "references":[],"conditions":[],"revision":1,"createdAt":"2026-01-01T00:00:00.000Z"
        });
        check_subnet(&ws, network, &Resource::deserialize(&raw)?)?;
        for (field, value) in [
            ("/projectId", json!(id)), ("/owner/ownerId", json!(project)),
            ("/owner/ownerService", json!("project")), ("/clusterId", json!(id)),
            ("/resourceId", json!(cluster)), ("/kind", json!("volume")),
            ("/status", json!("deleting")), ("/status", json!("failed")),
        ] {
            let mut wrong = raw.clone();
            *wrong.pointer_mut(field).ok_or("missing field")? = value;
            assert!(check_subnet(&ws, network, &Resource::deserialize(&wrong)?).is_err(), "{field}");
        }
        Ok(())
    }
}
