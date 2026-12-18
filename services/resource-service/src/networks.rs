use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use contracts::resource::{
    CreateResource, LinkEndpointRef, NetworkResourceSpec, OwnerService, Resource, ResourceKind,
    ResourceRef, ResourceStatus, SubnetSpec,
};
use kube::api::{DeleteParams, Preconditions};
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use crate::Error;
use crate::api::ApiState;
use crate::attached_network::{
    self as an, Attachment, EndpointLocation, Link, LinkEndpoint, Network, NetworkStoreError, Route,
};
use crate::container::{self, ContainerClient, ContainerPlan, CoreError};
use crate::network::{self, ClusterNetworkFacts};
use crate::worker::Worker;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkPlan {
    #[serde(default)]
    pub subnet: Option<Network>,
    #[serde(default)]
    pub link: Option<[LinkEndpoint; 2]>,
}
#[must_use]
pub fn protected(facts: &ClusterNetworkFacts) -> Vec<String> {
    facts
        .pod_cidrs
        .iter()
        .chain(&facts.service_cidrs)
        .chain(&facts.node_cidrs)
        .chain(&facts.reserved_cidrs)
        .cloned()
        .collect()
}
#[must_use]
pub fn valid_interface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name != "eth0"
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}
fn subnet_network(
    id: Uuid,
    project_id: Uuid,
    cluster_id: Uuid,
    spec: &SubnetSpec,
) -> Result<Network, Error> {
    let parse = |text: &str| {
        text.parse::<IpAddr>()
            .map_err(|_| Error::invalid("Invalid IP address"))
    };
    let gateway = match &spec.gateway {
        Some(gateway) => parse(gateway)?,
        None => an::first_usable(&spec.cidr)?,
    };
    Ok(Network {
        id,
        project_id,
        cluster_id,
        cidr: spec.cidr.clone(),
        gateway,
        dns: spec
            .dns
            .iter()
            .map(|d| parse(d))
            .collect::<Result<_, _>>()?,
        egress: false,
        routes: spec
            .routes
            .iter()
            .map(|r| {
                Ok(Route {
                    destination: r.destination.clone(),
                    gateway: parse(&r.gateway)?,
                })
            })
            .collect::<Result<_, Error>>()?,
    })
}
async fn project_networks<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    project_id: Uuid,
    cluster_id: Uuid,
) -> Result<Vec<Network>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar("SELECT configuration FROM resource.attached_networks WHERE project_id=$1 AND cluster_id=$2 ORDER BY created_at,id")
        .bind(project_id)
        .bind(cluster_id)
        .fetch_all(executor)
        .await?;
    rows.into_iter()
        .map(|v| serde_json::from_value(v).map_err(Error::from))
        .collect()
}
async fn names_in_use<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    id: Uuid,
    kind: &str,
    spec: &Value,
) -> Result<BTreeSet<String>, Error> {
    let mut names: BTreeSet<String> = spec["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["name"].as_str().map(str::to_owned))
        .collect();
    if kind == "vm" {
        names.insert("access".into());
        if !spec["interfaces"].as_array().is_some_and(|interfaces| {
            interfaces.iter().any(|interface| interface["networkId"].is_null())
        }) {
            names.insert("default".into());
        }
    }
    names.insert("eth0".into());
    let links: Vec<String> = sqlx::query_scalar("SELECT i.name FROM resource.network_interfaces i JOIN resource.resource_locations n ON n.resource_id=i.network_id WHERE i.resource_id=$1 AND n.lifecycle NOT IN ('deleted','failed')")
        .bind(id)
        .fetch_all(executor)
        .await?;
    names.extend(links);
    Ok(names)
}
/// Only machines join the project access network. A sandbox also uses a
/// StatefulSet, but is an execution session, not a project machine.
pub(crate) const fn access_machine(kind: ResourceKind, owner: OwnerService) -> bool {
    matches!(kind, ResourceKind::Container | ResourceKind::Vm)
        && matches!(
            owner,
            OwnerService::Project | OwnerService::Workspace | OwnerService::Experiment
        )
}
async fn check_endpoint(
    s: &ApiState,
    body: &CreateResource,
    endpoint: &LinkEndpointRef,
) -> Result<(), Error> {
    let resource = s.store.resource(endpoint.resource_id).await?;
    if resource.project_id != body.project_id
        || resource.cluster_id != body.cluster_id
        || !access_machine(resource.kind, resource.owner.owner_service)
        || crate::pi::is_agent(&resource)
        || matches!(
            resource.status,
            ResourceStatus::Deleting | ResourceStatus::Deleted | ResourceStatus::Failed
        )
    {
        return Err(Error::not_found());
    }
    if !valid_interface_name(&endpoint.interface_name) {
        return Err(Error::invalid(
            "Interface names are lowercase labels of at most 15 characters",
        ));
    }
    let kind = if resource.kind == ResourceKind::Vm {
        "vm"
    } else {
        "container"
    };
    if names_in_use(&s.store.pool, resource.resource_id, kind, &resource.spec)
        .await?
        .contains(&endpoint.interface_name)
    {
        return Err(Error::conflict(format!(
            "Interface {} already exists on resource {}",
            endpoint.interface_name, resource.resource_id
        )));
    }
    Ok(())
}
pub async fn authorize_create(
    s: &ApiState,
    id: Uuid,
    body: &CreateResource,
) -> Result<(Value, Value), Error> {
    let spec: NetworkResourceSpec = serde_json::from_value(body.spec.clone())?;
    let plan = match spec {
        NetworkResourceSpec::Subnet(subnet) => {
            let network = subnet_network(id, body.project_id, body.cluster_id, &subnet)?;
            let protected = protected(&s.worker.facts);
            an::compile(s.worker.stage, &network, &[], &BTreeMap::new(), &protected)?;
            let mut all = project_networks(&s.store.pool, body.project_id, body.cluster_id).await?;
            all.push(network.clone());
            if an::compile_project(s.worker.stage, &all, &[], &BTreeMap::new(), &protected).is_err()
            {
                return Err(Error::conflict(
                    "Subnet overlaps another network of the project",
                ));
            }
            NetworkPlan {
                subnet: Some(network),
                link: None,
            }
        }
        NetworkResourceSpec::Link(link) => {
            if link.endpoints[0].resource_id == link.endpoints[1].resource_id {
                return Err(Error::invalid("A link connects two different resources"));
            }
            for endpoint in &link.endpoints {
                check_endpoint(s, body, endpoint).await?;
            }
            NetworkPlan {
                subnet: None,
                link: Some(link.endpoints.map(|e| LinkEndpoint {
                    resource_id: e.resource_id,
                    interface_name: e.interface_name,
                })),
            }
        }
    };
    Ok((serde_json::to_value(plan)?, json!({})))
}
fn store_error(error: NetworkStoreError) -> Error {
    match error {
        NetworkStoreError::Invalid(error) => error.into(),
        NetworkStoreError::Scope => Error::not_found(),
        NetworkStoreError::Conflict => {
            Error::conflict("Network address range overlaps another project network")
        }
        NetworkStoreError::Database(error) => error.into(),
        NetworkStoreError::Json(error) => error.into(),
    }
}
async fn persist(
    worker: &Worker,
    resource: &Resource,
    plan: &NetworkPlan,
    protected: &[String],
) -> Result<(), Error> {
    let id = resource.resource_id;
    let mut tx = worker.store.pool.begin().await?;
    an::lock_project(&mut tx, resource.project_id).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.attached_networks WHERE id=$1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if exists {
        return Ok(());
    }
    match (&plan.subnet, &plan.link) {
        (Some(network), None) => {
            an::persist(&mut tx, network, &[], None, None)
                .await
                .map_err(store_error)?;
        }
        (None, Some(endpoints)) => {
            let taken: Vec<String> =
                project_networks(&mut *tx, resource.project_id, resource.cluster_id)
                    .await?
                    .into_iter()
                    .map(|n| n.cidr)
                    .collect();
            let cidr = an::allocate_link(&taken)?.ok_or_else(|| {
                Error::conflict("No free link address range left in this project")
            })?;
            let network = Network {
                id,
                project_id: resource.project_id,
                cluster_id: resource.cluster_id,
                gateway: an::first_usable(&cidr)?,
                cidr,
                dns: vec![],
                egress: false,
                routes: vec![],
            };
            for endpoint in endpoints {
                let row = sqlx::query("SELECT kind,lifecycle,spec FROM resource.resource_locations WHERE resource_id=$1 AND project_id=$2 AND cluster_id=$3 AND owner_service IN ('project','workspace','experiment') FOR SHARE")
                    .bind(endpoint.resource_id)
                    .bind(resource.project_id)
                    .bind(resource.cluster_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(Error::not_found)?;
                let kind: String = row.try_get("kind")?;
                let lifecycle: String = row.try_get("lifecycle")?;
                if !["container", "vm"].contains(&kind.as_str())
                    || ["deleting", "deleted", "failed"].contains(&lifecycle.as_str())
                {
                    return Err(Error::not_found());
                }
                let spec: Value = row.try_get("spec")?;
                if names_in_use(&mut *tx, endpoint.resource_id, &kind, &spec)
                    .await?
                    .contains(&endpoint.interface_name)
                {
                    return Err(Error::conflict(format!(
                        "Interface {} already exists on resource {}",
                        endpoint.interface_name, endpoint.resource_id
                    )));
                }
            }
            let link = Link {
                id,
                endpoints: endpoints.clone(),
            };
            let locations = endpoints
                .iter()
                .map(|e| {
                    (
                        e.resource_id,
                        EndpointLocation {
                            project_id: resource.project_id,
                            cluster_id: resource.cluster_id,
                        },
                    )
                })
                .collect();
            let (_, interfaces) =
                an::compile_link(worker.stage, &link, &network, &locations, protected)?;
            an::persist(&mut tx, &network, &interfaces, Some(&link), None)
                .await
                .map_err(store_error)?;
        }
        _ => return Err(Error::invalid("Invalid network plan")),
    }
    tx.commit().await?;
    Ok(())
}
fn reference(resource: &Resource, object: &DynamicObject) -> Result<ResourceRef, Error> {
    let types = object
        .types
        .as_ref()
        .ok_or(CoreError::Invalid("missing type"))?;
    Ok(ResourceRef {
        resource_id: resource.resource_id,
        cluster_id: resource.cluster_id,
        api_version: types.api_version.clone(),
        kind: types.kind.clone(),
        namespace: object.namespace().unwrap_or_default(),
        name: object.name_any(),
        uid: object.uid().ok_or(CoreError::IdentityChanged)?,
    })
}
#[must_use]
pub fn subnet_ready(subnet: &DynamicObject) -> bool {
    subnet.data["status"]["conditions"]
        .as_array()
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|c| c["type"] == "Ready" && c["status"] == "True")
        })
}
fn subnets() -> kube::core::ApiResource {
    network::api_resource("kubeovn.io/v1", "Subnet")
}

/// A Workspace upgrade fingerprints the cluster-scoped Subnet, not a
/// StatefulSet. Check the paired namespaced attachment and both recorded UIDs
/// before exposing the native object. This is never an update capability.
pub(crate) async fn workspace_subnet(worker: &Worker, resource: &Resource) -> Result<DynamicObject, Error> {
    if resource.owner.owner_service != OwnerService::Workspace || resource.cluster_id != worker.cluster_id
        || resource.owner.project_id != resource.project_id
        || !matches!(NetworkResourceSpec::deserialize(&resource.spec), Ok(NetworkResourceSpec::Subnet(_)))
    {
        return Err(Error::not_found());
    }
    let name = an::attachment_name(worker.stage, resource.resource_id);
    let namespace = network::namespace_name(worker.stage, resource.project_id);
    let mut labels = network::project_labels(worker.stage, resource.project_id);
    labels.insert("labweaver.io/resource-id".into(), resource.resource_id.to_string());
    let observe = |kind: &'static str, version: &'static str, ns: &str| {
        resource.references.iter().find(|r| {
            r.resource_id == resource.resource_id && r.cluster_id == worker.cluster_id
                && r.name == name && r.namespace == ns && r.api_version == version && r.kind == kind
        }).ok_or_else(Error::not_found)
    };
    let nad = observe("NetworkAttachmentDefinition", "k8s.cni.cncf.io/v1", &namespace)?;
    let subnet = observe("Subnet", "kubeovn.io/v1", "")?;
    let attachment = ContainerClient::new(worker.kube.clone()).observe(nad).await?
        .ok_or_else(Error::not_found)?;
    let api: Api<DynamicObject> = Api::all_with(worker.kube.clone(), &subnets());
    let object = api.get_opt(&name).await.map_err(CoreError::from)?.ok_or_else(Error::not_found)?;
    let provider = format!("{name}.{namespace}.ovn");
    let config: Value = serde_json::from_str(attachment.data["spec"]["config"].as_str()
        .ok_or_else(|| Error::conflict("Network attachment configuration changed"))?)?;
    if object.uid().as_deref() != Some(subnet.uid.as_str())
        || object.namespace().is_some() || attachment.namespace().as_deref() != Some(namespace.as_str())
        || object.data["spec"]["provider"] != provider || config["provider"] != provider
        || object.data["spec"]["cidrBlock"] != resource.spec["subnet"]["cidr"]
        || labels.iter().any(|(k, v)| object.labels().get(k) != Some(v) || attachment.labels().get(k) != Some(v))
    {
        return Err(Error::conflict("Workspace network identity changed"));
    }
    Ok(object)
}
pub async fn create(worker: &Worker, operation: Uuid, resource: &Resource) -> Result<(), Error> {
    let (plan, mut refs) = crate::vm::load(worker, resource.resource_id).await?;
    let plan: NetworkPlan = serde_json::from_value(plan)?;
    let protected = protected(&worker.facts);
    persist(worker, resource, &plan, &protected).await?;
    let recorded = |kind: &str, refs: &[ResourceRef]| refs.iter().any(|r| r.kind == kind);
    if !(recorded("Subnet", &refs) && recorded("NetworkAttachmentDefinition", &refs)) {
        let networks =
            project_networks(&worker.store.pool, resource.project_id, resource.cluster_id).await?;
        let compiled =
            an::compile_project(worker.stage, &networks, &[], &BTreeMap::new(), &protected)?;
        let own = an::attachment_name(worker.stage, resource.resource_id);
        for object in compiled.objects {
            let kind = object
                .types
                .as_ref()
                .map_or(String::new(), |t| t.kind.clone());
            if kind == "Vpc" {
                an::apply_step(worker.kube.clone(), object, None).await?;
                continue;
            }
            if object.name_any() != own || recorded(&kind, &refs) {
                continue;
            }
            let applied = an::apply_step(worker.kube.clone(), object, None).await?;
            refs.push(reference(resource, &applied)?);
            worker.save_refs(resource.resource_id, &refs).await?;
            return Ok(());
        }
    }
    let target = crate::vm::find(&refs, "Subnet")?.clone();
    let api: Api<DynamicObject> = Api::all_with(worker.kube.clone(), &subnets());
    let subnet = api
        .get_opt(&target.name)
        .await
        .map_err(CoreError::from)?
        .ok_or_else(|| Error::conflict("Subnet disappeared during creation"))?;
    if subnet.uid().as_deref() != Some(target.uid.as_str()) {
        return Err(CoreError::IdentityChanged.into());
    }
    if !subnet_ready(&subnet) {
        return Ok(());
    }
    crate::vm::complete_create(worker, operation, &target, "ready").await
}
macro_rules! spec_users {
    () => {
        "SELECT resource_id FROM resource.resource_locations WHERE kind IN ('container','vm') AND lifecycle NOT IN ('deleted','failed') AND EXISTS (SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(spec->'interfaces')='array' THEN spec->'interfaces' ELSE '[]'::jsonb END) e WHERE e->>'networkId'=$1::text)"
    };
}
pub async fn in_use(pool: &sqlx::PgPool, network: Uuid) -> Result<Vec<Uuid>, Error> {
    Ok(sqlx::query_scalar(concat!(spec_users!(), " UNION SELECT l.resource_id FROM resource.network_interfaces i JOIN resource.resource_locations l ON l.resource_id=i.resource_id WHERE i.network_id=$1 AND l.lifecycle IN ('creating','ready')"))
        .bind(network)
        .fetch_all(pool)
        .await?)
}
const DELETE_DEADLINE: time::Duration = time::Duration::minutes(15);
async fn waiting(worker: &Worker, operation: Uuid, reason: String) -> Error {
    let created: Result<time::OffsetDateTime, sqlx::Error> =
        sqlx::query_scalar("SELECT created_at FROM resource.operations WHERE operation_id=$1")
            .bind(operation)
            .fetch_one(&worker.store.pool)
            .await;
    match created {
        Ok(created) if time::OffsetDateTime::now_utc() - created > DELETE_DEADLINE => Error::new(
            http::StatusCode::CONFLICT,
            "network_in_use",
            format!("Network deletion stopped after 15 minutes. {reason}"),
        ),
        Ok(_) => Error::unavailable(reason),
        Err(error) => error.into(),
    }
}
#[derive(Debug, PartialEq, Eq)]
enum AddressHolder {
    StoppedVm,
    Running(String),
}
fn address_holder(
    ip: &Value,
    namespace: &str,
    subnet: &str,
    vm: Option<&Value>,
    vmi_exists: bool,
) -> AddressHolder {
    let spec = &ip["spec"];
    let holder = spec["podName"].as_str().unwrap_or_default();
    let stopped = spec["podType"] == "VirtualMachine"
        && spec["namespace"] == namespace
        && spec["subnet"] == subnet
        && !vmi_exists
        && vm.is_none_or(|vm| vm["spec"]["runStrategy"] == "Halted");
    if stopped {
        AddressHolder::StoppedVm
    } else {
        AddressHolder::Running(format!(
            "{}/{holder}",
            spec["namespace"].as_str().unwrap_or_default()
        ))
    }
}
async fn release_stopped_addresses(
    worker: &Worker,
    namespace: &str,
    name: &str,
) -> Result<Vec<String>, Error> {
    let ips: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &network::api_resource("kubeovn.io/v1", "IP"),
    );
    let machines: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        namespace,
        &network::api_resource("kubevirt.io/v1", "VirtualMachine"),
    );
    let instances: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        namespace,
        &network::api_resource("kubevirt.io/v1", "VirtualMachineInstance"),
    );
    let listed = ips
        .list(&kube::api::ListParams::default().labels(&format!("ovn.kubernetes.io/subnet={name}")))
        .await
        .map_err(CoreError::from)?;
    let mut running = Vec::new();
    for ip in listed.items {
        let value = serde_json::to_value(&ip)?;
        let holder = value["spec"]["podName"].as_str().unwrap_or_default();
        let same_namespace = value["spec"]["namespace"] == namespace && !holder.is_empty();
        let (vm, vmi_exists) = if same_namespace {
            let vm = machines.get_opt(holder).await.map_err(CoreError::from)?;
            let vmi = instances.get_opt(holder).await.map_err(CoreError::from)?;
            (vm.map(serde_json::to_value).transpose()?, vmi.is_some())
        } else {
            (None, true)
        };
        match address_holder(&value, namespace, name, vm.as_ref(), vmi_exists) {
            AddressHolder::StoppedVm => {
                match ips
                    .delete(
                        &ip.name_any(),
                        &DeleteParams {
                            preconditions: Some(Preconditions {
                                uid: ip.uid(),
                                resource_version: None,
                            }),
                            ..DeleteParams::default()
                        },
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(e) => return Err(CoreError::from(e).into()),
                }
            }
            AddressHolder::Running(holder) => running.push(holder),
        }
    }
    Ok(running)
}
async fn delete_named(
    worker: &Worker,
    (version, kind): (&str, &str),
    namespace: Option<&str>,
    name: &str,
    project: Uuid,
    resource: Option<Uuid>,
) -> Result<bool, Error> {
    let api_resource = network::api_resource(version, kind);
    let api: Api<DynamicObject> = match namespace {
        Some(namespace) => Api::namespaced_with(worker.kube.clone(), namespace, &api_resource),
        None => Api::all_with(worker.kube.clone(), &api_resource),
    };
    let Some(current) = api.get_opt(name).await.map_err(CoreError::from)? else {
        return Ok(true);
    };
    let labels = current.labels();
    if labels.get("labweaver.io/stage").map(String::as_str) != Some(worker.stage.as_str())
        || labels.get("labweaver.io/project-id") != Some(&project.to_string())
        || resource
            .is_some_and(|id| labels.get("labweaver.io/resource-id") != Some(&id.to_string()))
    {
        return Err(Error::conflict("Cleanup owner changed"));
    }
    api.delete(
        name,
        &DeleteParams {
            preconditions: Some(Preconditions {
                uid: current.uid(),
                resource_version: None,
            }),
            ..DeleteParams::default()
        },
    )
    .await
    .map_err(CoreError::from)?;
    Ok(false)
}
pub async fn delete(worker: &Worker, operation: Uuid, resource: &Resource) -> Result<bool, Error> {
    let id = resource.resource_id;
    let users: Vec<Uuid> = sqlx::query_scalar(spec_users!())
        .bind(id)
        .fetch_all(&worker.store.pool)
        .await?;
    if !users.is_empty() {
        let reason = format!(
            "Waiting for attached resources to stop or be deleted: {}",
            users
                .iter()
                .map(Uuid::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        return Err(waiting(worker, operation, reason).await);
    }
    let name = an::attachment_name(worker.stage, id);
    let namespace = network::namespace_name(worker.stage, resource.project_id);
    if !delete_named(
        worker,
        ("k8s.cni.cncf.io/v1", "NetworkAttachmentDefinition"),
        Some(&namespace),
        &name,
        resource.project_id,
        Some(id),
    )
    .await?
    {
        return Ok(false);
    }
    let running = release_stopped_addresses(worker, &namespace, &name).await?;
    if !running.is_empty() {
        let reason = format!(
            "Waiting for running endpoints to release the network: {}",
            running.join(", ")
        );
        return Err(waiting(worker, operation, reason).await);
    }
    if !delete_named(
        worker,
        ("kubeovn.io/v1", "Subnet"),
        None,
        &name,
        resource.project_id,
        Some(id),
    )
    .await?
    {
        let reason = format!("Waiting for Kube-OVN to remove Subnet {name}");
        return Err(waiting(worker, operation, reason).await);
    }
    let mut tx = worker.store.pool.begin().await?;
    an::lock_project(&mut tx, resource.project_id).await?;
    for statement in [
        "DELETE FROM resource.network_interfaces WHERE network_id=$1",
        "DELETE FROM resource.network_links WHERE id=$1",
        "DELETE FROM resource.attached_networks WHERE id=$1",
    ] {
        sqlx::query(statement).bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let networks =
        project_networks(&worker.store.pool, resource.project_id, resource.cluster_id).await?;
    if networks.is_empty() {
        return delete_named(
            worker,
            ("kubeovn.io/v1", "Vpc"),
            None,
            &an::vpc_name(worker.stage, resource.project_id),
            resource.project_id,
            None,
        )
        .await;
    }
    let compiled = an::compile_project(
        worker.stage,
        &networks,
        &[],
        &BTreeMap::new(),
        &protected(&worker.facts),
    )?;
    if let Some(vpc) = compiled.objects.into_iter().next() {
        an::apply_step(worker.kube.clone(), vpc, None).await?;
    }
    Ok(true)
}
pub async fn subnets_ready(worker: &Worker, attachments: &[Attachment]) -> Result<bool, Error> {
    for attachment in attachments {
        let lifecycle: Option<String> = sqlx::query_scalar(
            "SELECT lifecycle FROM resource.resource_locations WHERE resource_id=$1 AND kind='network'",
        )
        .bind(attachment.network_id)
        .fetch_optional(&worker.store.pool)
        .await?;
        match lifecycle.as_deref() {
            Some("ready") => {}
            Some("creating") => return Ok(false),
            _ => {
                return Err(Error::conflict(format!(
                    "Attached network {} is not available",
                    attachment.network_id
                )));
            }
        }
    }
    Ok(true)
}
pub async fn link_attachments(
    worker: &Worker,
    resource_id: Uuid,
) -> Result<Vec<Attachment>, Error> {
    let rows = sqlx::query("SELECT i.name,i.network_id,host(i.address) AS address FROM resource.network_interfaces i JOIN resource.resource_locations n ON n.resource_id=i.network_id WHERE i.resource_id=$1 AND n.lifecycle='ready' ORDER BY i.network_id,i.name")
        .bind(resource_id)
        .fetch_all(&worker.store.pool)
        .await?;
    rows.iter()
        .map(|row| {
            let address: Option<String> = row.try_get("address")?;
            Ok(Attachment {
                network_id: row.try_get("network_id")?,
                interface: row.try_get("name")?,
                address: address
                    .map(|a| a.parse())
                    .transpose()
                    .map_err(|_| Error::invalid("Invalid stored interface address"))?,
            })
        })
        .collect()
}
pub async fn container_annotations(
    worker: &Worker,
    plan: &crate::container::ContainerPlan,
) -> Result<Option<BTreeMap<String, String>>, Error> {
    if !plan.access_machine() {
        return Ok(Some(BTreeMap::new()));
    }
    if !subnets_ready(worker, &plan.interfaces).await? {
        return Ok(None);
    }
    let mut all = plan.interfaces.clone();
    all.extend(link_attachments(worker, plan.resource_id).await?);
    let mut annotations = an::endpoint_annotations(
        plan.stage,
        plan.owner.project_id,
        &all,
        true,
    );
    if let Some((route_subnet, gateway)) =
        an::ensure_access(worker, plan.owner.project_id, plan.resource_id).await?
    {
        an::add_access_network(&mut annotations, plan.stage, plan.owner.project_id, &route_subnet, gateway);
    }
    Ok(Some(annotations))
}
pub async fn apply_vm_access(
    worker: &Worker,
    id: Uuid,
    plan: &mut crate::kubevirt::VmPlan,
) -> Result<(), Error> {
    let project_id = plan.context.owner.project_id;
    let Some((route_subnet, gateway)) = an::ensure_access(worker, project_id, id).await? else {
        return Ok(());
    };
    // KubeVirt generates the Multus selection (including MAC and interface
    // name) from spec.networks. Don't also request a second, anonymous NIC.
    let subnet = an::access_subnet_name(plan.context.stage, project_id);
    let namespace = plan.context.namespace();
    plan.bindings.template_annotations.insert(
        format!("{subnet}.{namespace}.ovn.kubernetes.io/logical_switch"),
        subnet.clone(),
    );
    plan.bindings.access = Some(crate::kubevirt::VmAccess {
        network_name: format!("{namespace}/{subnet}"),
        route_subnet,
        gateway,
    });
    Ok(())
}
/// StatefulSets created before session isolation can recreate an attached Pod
/// even without an API restart. Detach first, then wait for the old Pod to go
/// before returning its address. Failed/deleting sessions use normal cleanup.
async fn detach_legacy_sessions(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query(
        "SELECT l.resource_id,l.project_id,l.owner_id,l.plan,l.refs FROM resource.resource_locations l \
         WHERE l.cluster_id=$1 AND l.kind='container' AND l.owner_service='sandbox' \
         AND l.lifecycle IN ('ready','stopped') AND (l.plan->'network_annotations'<>'{}'::jsonb \
           OR EXISTS (SELECT 1 FROM resource.access_addresses a WHERE a.resource_id=l.resource_id))",
    )
    .bind(worker.cluster_id)
    .fetch_all(&worker.store.pool)
    .await?;
    let client = ContainerClient::new(worker.kube.clone());
    for row in rows {
        let id: Uuid = row.try_get("resource_id")?;
        let result = async {
            let mut plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
            let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
            let target = refs.iter().find(|r| r.kind == "StatefulSet").ok_or_else(Error::not_found)?;
            if plan.resource_id != id || plan.stage != worker.stage || plan.cluster_id != worker.cluster_id
                || plan.owner.owner_service != OwnerService::Sandbox
                || plan.owner.project_id != row.try_get::<Uuid, _>("project_id")?
                || plan.owner.owner_id != row.try_get::<Uuid, _>("owner_id")?
                || target.resource_id != id || target.name != plan.name() || target.namespace != plan.namespace()
            {
                return Err(Error::forbidden());
            }
            let actual = client.observe(target).await?.ok_or_else(Error::not_found)?;
            if container::has_project_access(&actual.data["spec"]["template"]) {
                plan.network_annotations.clear();
                let mut rendered = container::render_container(&plan)?;
                rendered.data["spec"]["replicas"] = actual.data["spec"]["replicas"].clone();
                let version = actual.resource_version().ok_or(CoreError::IdentityChanged)?;
                client.manifest_put(target, &plan, &rendered, &version).await?;
                return Ok(());
            }
            if actual.data["status"]["observedGeneration"].as_i64() != actual.metadata.generation {
                return Ok(());
            }
            let pods: Api<DynamicObject> = Api::namespaced_with(
                worker.kube.clone(), &target.namespace, &network::api_resource("v1", "Pod"),
            );
            let listed = pods.list(&kube::api::ListParams::default()
                .labels(&format!("labweaver.io/resource-id={id}")))
                .await.map_err(CoreError::from)?;
            for pod in listed.items {
                if pod.annotations().contains_key("k8s.v1.cni.cncf.io/networks")
                    || container::has_project_access(&pod.data)
                {
                    return Ok(());
                }
            }
            let mut tx = worker.store.pool.begin().await?;
            let detached = sqlx::query(
                "UPDATE resource.resource_locations SET plan=jsonb_set(plan,'{network_annotations}','{}'::jsonb) \
                 WHERE resource_id=$1 AND lifecycle IN ('ready','stopped') AND uid=$2",
            )
            .bind(id)
            .bind(&target.uid)
            .execute(&mut *tx)
            .await?;
            if detached.rows_affected() != 0 {
                // reconcile_access below also removes newly empty project networks.
                an::release_access(&mut tx, id).await?;
                tx.commit().await?;
            }
            Ok(())
        }.await;
        if let Err(error) = result {
            tracing::warn!(event = "resource.access.session_detach_failed", resource_id = %id, diagnostic_code = %error.code);
        }
    }
    Ok(())
}
static ACCESS_RECONCILE_NEXT: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
/// Create missing access Subnets/NADs and remove the objects of projects that
/// released their /27. New resources apply their own objects before their Pod is
/// created; this runs at most once a minute to converge the rest.
pub async fn reconcile_access(worker: &Worker) -> Result<(), Error> {
    let Some(access) = &worker.platform.access else {
        return Ok(());
    };
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if now
        < ACCESS_RECONCILE_NEXT
            .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(());
    }
    ACCESS_RECONCILE_NEXT.store(now + 60, std::sync::atomic::Ordering::Relaxed);
    detach_legacy_sessions(worker).await?;
    let rows = sqlx::query("SELECT project_id,cidr::text FROM resource.access_subnets ORDER BY project_id")
        .fetch_all(&worker.store.pool)
        .await?;
    let expected: BTreeMap<Uuid, String> = rows
        .iter()
        .map(|row| Ok((row.try_get("project_id")?, row.try_get("cidr")?)))
        .collect::<Result<_, sqlx::Error>>()?;
    let selector = format!(
        "labweaver.io/access-network=true,labweaver.io/stage={}",
        worker.stage.as_str()
    );
    let subnets: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &network::api_resource("kubeovn.io/v1", "Subnet"),
    );
    let nads: Api<DynamicObject> = Api::all_with(
        worker.kube.clone(),
        &network::api_resource("k8s.cni.cncf.io/v1", "NetworkAttachmentDefinition"),
    );
    let existing_subnets = subnets
        .list(&kube::api::ListParams::default().labels(&selector))
        .await
        .map_err(CoreError::from)?;
    let existing_nads = nads
        .list(&kube::api::ListParams::default().labels(&selector))
        .await
        .map_err(CoreError::from)?;
    let route_subnet = an::access_route_subnet(&access.network)?;
    for (project_id, cidr) in &expected {
        let name = an::access_subnet_name(worker.stage, *project_id);
        let namespace = network::namespace_name(worker.stage, *project_id);
        let dhcp = an::access_dhcp(&route_subnet, an::first_usable(cidr)?);
        let subnet_missing = !existing_subnets.items.iter().any(|object| {
            object.name_any() == name
                && object.data["spec"]["cidrBlock"] == cidr.as_str()
                && object.data["spec"]["dhcpV4Options"] == dhcp
        });
        let nad_missing = !existing_nads
            .items
            .iter()
            .any(|object| object.name_any() == name && object.namespace().as_deref() == Some(namespace.as_str()));
        if subnet_missing || nad_missing {
            for object in an::compile_access(worker.stage, *project_id, &access.network, cidr)? {
                if object.types.as_ref().is_some_and(|types| {
                    (types.kind == "Subnet" && subnet_missing)
                        || (types.kind == "NetworkAttachmentDefinition" && nad_missing)
                }) {
                    an::apply_step(worker.kube.clone(), object, None).await?;
                }
            }
        }
    }
    for object in existing_subnets.items.iter().chain(existing_nads.items.iter()) {
        let project = object
            .labels()
            .get("labweaver.io/project-id")
            .and_then(|value| value.parse::<Uuid>().ok());
        if project.is_none_or(|project| !expected.contains_key(&project)) {
            an::delete_observed(worker.kube.clone(), object).await?;
        }
    }
    // Project the addresses kube-ovn assigned to live pods back into the access
    // table so DNS and console endpoints follow what the pod actually holds.
    let pods: Api<DynamicObject> =
        Api::all_with(worker.kube.clone(), &network::api_resource("v1", "Pod"));
    let pods = pods
        .list(&kube::api::ListParams::default().labels("labweaver.io/resource-id"))
        .await
        .map_err(CoreError::from)?;
    for pod in pods.items {
        let Some((project, resource, ip)) = access_address(worker.stage, &pod, &expected) else {
            continue;
        };
        if let Err(error) = sqlx::query(
            "UPDATE resource.access_addresses a SET ip=$2::text::inet \
             FROM resource.resource_locations l JOIN resource.access_subnets s ON s.project_id=l.project_id \
             WHERE a.resource_id=$1 AND a.project_id=$3 AND l.project_id=$3 AND l.resource_id=a.resource_id \
               AND l.kind IN ('container','vm') AND l.owner_service IN ('project','workspace','experiment') \
               AND l.cluster_id=$4 AND $2::text::inet << s.cidr AND a.ip<>$2::text::inet",
        )
        .bind(resource)
        .bind(ip.to_string())
        .bind(project)
        .bind(worker.cluster_id)
        .execute(&worker.store.pool)
        .await
        {
            tracing::debug!(
                event = "resource.access.address_sync_failed",
                resource = %resource,
                error = %error
            );
        }
    }
    Ok(())
}
fn access_address(
    stage: crate::container::Stage,
    pod: &DynamicObject,
    expected: &BTreeMap<Uuid, String>,
) -> Option<(Uuid, Uuid, IpAddr)> {
    let labels = pod.labels();
    let project = labels.get("labweaver.io/project-id")?.parse().ok()?;
    let resource = labels.get("labweaver.io/resource-id")?.parse().ok()?;
    let cidr = expected.get(&project)?;
    let namespace = network::namespace_name(stage, project);
    if labels.get("labweaver.io/stage")? != stage.as_str()
        || pod.metadata.namespace.as_deref() != Some(&namespace)
        || pod.metadata.deletion_timestamp.is_some()
        || pod.data["status"]["phase"] != "Running"
    {
        return None;
    }
    let name = an::access_subnet_name(stage, project);
    let full_name = format!("{namespace}/{name}");
    let status = pod.annotations().get("k8s.v1.cni.cncf.io/network-status")?;
    let entries: Vec<Value> = serde_json::from_str(status).ok()?;
    let ip = entries.iter()
        .filter(|entry| entry["name"] == name || entry["name"] == full_name)
        .filter_map(|entry| entry["ips"].as_array())
        .flatten()
        .filter_map(|ip| ip.as_str()?.split('/').next()?.parse().ok())
        .find(|ip| an::contains(cidr, *ip))?;
    Some((project, resource, ip))
}

#[cfg(test)]
mod guest_access {
    use super::*;
    use crate::container::Stage;

    #[test]
    fn dhcp_returns_to_router_subnet_through_on_link_gateway_only() -> Result<(), CoreError> {
        let objects = an::compile_access(Stage::Dev, Uuid::nil(), "172.16.192.0/18", "172.16.192.64/27")?;
        let spec = &objects[0].data["spec"];
        assert_eq!(spec["gateway"], "172.16.192.65");
        assert_eq!(spec["allowSubnets"], json!(["172.16.192.0/27"]));
        assert_eq!(spec["private"], true);
        let dhcp = spec["dhcpV4Options"].as_str().unwrap();
        assert!(dhcp.contains("classless_static_route={172.16.192.0/27,172.16.192.65}"));
        assert!(!dhcp.contains("router="));
        Ok(())
    }

    #[test]
    fn container_return_route_is_scoped_to_the_access_nic() -> Result<(), CoreError> {
        let project = Uuid::from_u128(5);
        let mut annotations = BTreeMap::from([(
            "k8s.v1.cni.cncf.io/networks".into(),
            r#"[{"name":"lab","interface":"lan1"}]"#.into(),
        )]);
        let route = an::access_route_subnet("172.16.192.0/18")?;
        let gateway = an::first_usable("172.16.192.64/27")?;
        for _ in 0..2 {
            an::add_access_network(&mut annotations, Stage::Dev, project, &route, gateway);
        }
        let name = an::access_subnet_name(Stage::Dev, project);
        let ns = network::namespace_name(Stage::Dev, project);
        let key = format!("{name}.{ns}.ovn.kubernetes.io/routes");
        assert_eq!(serde_json::from_str::<Value>(&annotations[&key])?,
            json!([{"dst":"172.16.192.0/27","gw":"172.16.192.65"}]));
        assert_eq!(serde_json::from_str::<Value>(&annotations["k8s.v1.cni.cncf.io/networks"])?,
            json!([{"name":"lab","interface":"lan1"},{"name":name,"namespace":ns}]));
        assert!(!annotations.contains_key("ovn.kubernetes.io/routes"));
        Ok(())
    }

    #[test]
    fn access_projection_uses_the_owning_projects_nad_and_cidr() -> Result<(), CoreError> {
        let project = Uuid::from_u128(1);
        let resource = Uuid::from_u128(2);
        let expected = BTreeMap::from([(project, "172.16.192.32/27".to_string())]);
        let namespace = network::namespace_name(Stage::Dev, project);
        let name = an::access_subnet_name(Stage::Dev, project);
        let mut labels = network::project_labels(Stage::Dev, project);
        labels.insert("labweaver.io/resource-id".into(), resource.to_string());
        let mut pod = network::dynamic("v1", "Pod", json!({
            "metadata":{"namespace":namespace,"labels":labels},
            "status":{"phase":"Running"}
        }))?;
        for (nad, addr, valid) in [
            (format!("{namespace}/{name}"), "172.16.192.40/27", true),
            (name.clone(), "172.16.192.40", true),
            (format!("other/{name}"), "172.16.192.40", false),
            (an::access_subnet_name(Stage::Dev, resource), "172.16.192.40", false),
            (name, "172.16.192.70", false),
        ] {
            pod.annotations_mut().insert(
                "k8s.v1.cni.cncf.io/network-status".into(),
                json!([{"name":"default","ips":["10.0.2.2"]},{"name":nad,"ips":[addr]}]).to_string(),
            );
            let got = access_address(Stage::Dev, &pod, &expected);
            assert_eq!(got, valid.then_some((project, resource, IpAddr::from([172,16,192,40]))));
            assert_eq!(access_address(Stage::Prod, &pod, &expected), None);
        }
        Ok(())
    }

    fn reserved_facts() -> network::ClusterNetworkFacts {
        network::ClusterNetworkFacts {
            pod_cidrs: vec!["198.51.200.0/24".into()],
            service_cidrs: vec!["198.51.201.0/24".into()],
            node_cidrs: vec!["198.51.202.1/32".into()],
            reserved_cidrs: vec!["198.51.100.0/24".into()],
            dns_namespace: "kube-system".into(),
            dns_service: "kube-dns".into(),
        }
    }

    fn reserved_candidate(cidr: &str, routes: Vec<an::Route>) -> Result<an::Network, CoreError> {
        Ok(an::Network {
            id: Uuid::from_u128(9),
            project_id: Uuid::from_u128(5),
            cluster_id: Uuid::from_u128(6),
            cidr: cidr.into(),
            gateway: an::first_usable(cidr)?,
            dns: vec![],
            egress: false,
            routes,
        })
    }

    #[test]
    fn reserved_cidrs_reject_equal_inside_and_containing_candidates() -> Result<(), CoreError> {
        let protected = protected(&reserved_facts());
        assert!(protected.iter().any(|cidr| cidr == "198.51.100.0/24"));
        for cidr in [
            "198.51.100.0/24",
            "198.51.100.128/25",
            "198.51.100.0/23",
            "198.51.96.0/19",
        ] {
            let candidate = reserved_candidate(cidr, vec![])?;
            assert!(
                an::compile(Stage::Dev, &candidate, &[], &BTreeMap::new(), &protected).is_err(),
                "{cidr} overlaps the reserved range"
            );
        }
        Ok(())
    }

    #[test]
    fn reserved_cidrs_allow_disjoint_candidates_and_reject_reserved_routes() -> Result<(), CoreError>
    {
        let protected = protected(&reserved_facts());
        for cidr in ["198.51.101.0/24", "198.51.99.0/24"] {
            let candidate = reserved_candidate(cidr, vec![])?;
            an::compile(Stage::Dev, &candidate, &[], &BTreeMap::new(), &protected)?;
        }
        let gateway: IpAddr = "198.51.101.2".parse().expect("valid IPv4");
        let routed = reserved_candidate(
            "198.51.101.0/24",
            vec![an::Route {
                destination: "198.51.100.0/24".into(),
                gateway,
            }],
        )?;
        assert!(
            an::compile(Stage::Dev, &routed, &[], &BTreeMap::new(), &protected).is_err(),
            "route into the reserved range"
        );
        let routed = reserved_candidate(
            "198.51.101.0/24",
            vec![an::Route {
                destination: "198.51.102.0/24".into(),
                gateway,
            }],
        )?;
        an::compile(Stage::Dev, &routed, &[], &BTreeMap::new(), &protected)?;
        Ok(())
    }
}
