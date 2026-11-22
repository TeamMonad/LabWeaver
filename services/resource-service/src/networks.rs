//! `network` kind integration (M5.3): API authorization and worker convergence
//! of attached subnets and point-to-point links (Kube-OVN + Multus). The pure
//! compiler lives in `attached_network`; Resource is the only writer of both
//! the `resource.attached_networks` rows and the native objects.
//!
//! A subnet is created from its spec. A link allocates a /29 from
//! [`attached_network::LINK_POOL`] under the project lock and gives its two
//! existing container/VM endpoints a fixed address on their next (re)start.
//! Deletion is refused while compute still uses the network.
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use contracts::resource::{
    CreateResource, LinkEndpointRef, NetworkResourceSpec, Resource, ResourceKind, ResourceRef,
    ResourceStatus, SubnetSpec,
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
use crate::container::CoreError;
use crate::network::{self, ClusterNetworkFacts};
use crate::worker::Worker;

/// `resource_locations.plan` of a network resource.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkPlan {
    #[serde(default)]
    pub subnet: Option<Network>,
    #[serde(default)]
    pub link: Option<[LinkEndpoint; 2]>,
}

/// Cluster ranges an attached subnet must never shadow.
#[must_use]
pub fn protected(facts: &ClusterNetworkFacts) -> Vec<String> {
    facts
        .pod_cidrs
        .iter()
        .chain(&facts.service_cidrs)
        .chain(&facts.node_cidrs)
        .cloned()
        .collect()
}

/// Lowercase DNS label of at most 15 bytes (Linux interface name), not `eth0`.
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

/// Interface names a link may not reuse on an endpoint: its own spec
/// interfaces (a VM without any has the Pod interface `default`), `eth0`, and
/// interfaces of its links that are not yet deleted.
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
    if kind == "vm" && names.is_empty() {
        names.insert("default".into());
    }
    names.insert("eth0".into());
    let links: Vec<String> = sqlx::query_scalar("SELECT i.name FROM resource.network_interfaces i JOIN resource.resource_locations n ON n.resource_id=i.network_id WHERE i.resource_id=$1 AND n.lifecycle NOT IN ('deleted','failed')")
        .bind(id)
        .fetch_all(executor)
        .await?;
    names.extend(links);
    Ok(names)
}

async fn check_endpoint(
    s: &ApiState,
    body: &CreateResource,
    endpoint: &LinkEndpointRef,
) -> Result<(), Error> {
    let resource = s.store.resource(endpoint.resource_id).await?;
    if resource.project_id != body.project_id
        || resource.cluster_id != body.cluster_id
        || !matches!(resource.kind, ResourceKind::Container | ResourceKind::Vm)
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

/// Validates a `network` create and returns `(plan, storage)` for acceptance.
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

/// Persists the network row (and link interfaces) once, under the project lock.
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
                let row = sqlx::query("SELECT kind,lifecycle,spec FROM resource.resource_locations WHERE resource_id=$1 AND project_id=$2 AND cluster_id=$3 FOR SHARE")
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

/// Kube-OVN reports `Ready=True` once the logical switch exists.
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

/// Persist → shared VPC + own Subnet/NAD (each recorded before the next) →
/// `ready` once the Subnet is Ready. Own objects are created once and never
/// reapplied over controller defaults.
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

/// Live containers/VMs whose spec attaches the subnet `$1`.
macro_rules! spec_users {
    () => {
        "SELECT resource_id FROM resource.resource_locations WHERE kind IN ('container','vm') AND lifecycle NOT IN ('deleted','failed') AND EXISTS (SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(spec->'interfaces')='array' THEN spec->'interfaces' ELSE '[]'::jsonb END) e WHERE e->>'networkId'=$1::text)"
    };
}

/// Containers/VMs that keep `network` in use: live compute whose spec
/// attaches the subnet, and link endpoints that may be running.
pub async fn in_use(pool: &sqlx::PgPool, network: Uuid) -> Result<Vec<Uuid>, Error> {
    Ok(sqlx::query_scalar(concat!(spec_users!(), " UNION SELECT l.resource_id FROM resource.network_interfaces i JOIN resource.resource_locations l ON l.resource_id=i.resource_id WHERE i.network_id=$1 AND l.lifecycle IN ('creating','ready')"))
        .bind(network)
        .fetch_all(pool)
        .await?)
}

/// A network delete that cannot finish in this time fails with `network_in_use`
/// and the blocking cause instead of waiting forever; DELETE may be retried.
const DELETE_DEADLINE: time::Duration = time::Duration::minutes(15);

/// `Error::unavailable(reason)` (retried, shown as the operation detail) until the
/// operation is older than [`DELETE_DEADLINE`], then a terminal 409.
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

/// Kube-OVN `IP` objects counted against a Subnet. A Subnet finalizer waits until
/// none remain, and with `--keep-vm-ip` Kube-OVN keeps the addresses of a stopped
/// VM for as long as the `VirtualMachine` exists, so deleting a link between two
/// stopped VMs would otherwise never finish.
#[derive(Debug, PartialEq, Eq)]
enum AddressHolder {
    /// A stopped VM of this project: the platform releases the address.
    StoppedVm,
    /// A running VM or a Pod: Kube-OVN releases the address when it stops.
    Running(String),
}

/// `vm`/`vmi_exists` describe the `VirtualMachine` named by the IP's `podName`
/// in `namespace`. Only a VM without a VMI and with `runStrategy: Halted` (or
/// already gone) counts as stopped; anything else, including an address of
/// another namespace or subnet, keeps waiting.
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

/// Deletes the Kube-OVN addresses that stopped VMs keep in subnet `name`
/// (UID precondition) and returns the holders that are still running.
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

/// Deletes one platform object of `project` (and of `resource` when given)
/// with a UID precondition. `true` once it is absent.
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

/// NAD → addresses stopped VMs keep → Subnet → rows → shared VPC (deleted with
/// the last network, otherwise its static routes are recompiled). `true` once
/// complete; a cause that outlives [`DELETE_DEADLINE`] fails the operation.
pub async fn delete(worker: &Worker, operation: Uuid, resource: &Resource) -> Result<bool, Error> {
    let id = resource.resource_id;
    // Link endpoints that (re)start after the delete was accepted no longer get
    // the link (`link_attachments` only takes ready networks); the Kube-OVN
    // addresses below are the authority on who still holds it.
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

/// `false` while an attached subnet is still being created; a subnet that is
/// gone or failed cannot be attached.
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

/// Fixed-address interfaces of the ready links of `resource_id`.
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

/// Pod annotations of a container: its subnet interfaces plus ready links.
/// `None` while an attached subnet is still being created.
pub async fn container_annotations(
    worker: &Worker,
    plan: &crate::container::ContainerPlan,
) -> Result<Option<BTreeMap<String, String>>, Error> {
    if !subnets_ready(worker, &plan.interfaces).await? {
        return Ok(None);
    }
    let mut all = plan.interfaces.clone();
    all.extend(link_attachments(worker, plan.resource_id).await?);
    Ok(Some(an::endpoint_annotations(
        plan.stage,
        plan.owner.project_id,
        &all,
        true,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = "lw-test-p-0123456789abcdef0123456789abcdef";
    const SUBNET: &str = "lw-test-net-0123456789abcdef0123456789abcdef";

    fn ip(pod_type: &str, namespace: &str, subnet: &str) -> Value {
        json!({"spec":{"podName":"r-1","podType":pod_type,"namespace":namespace,"subnet":subnet}})
    }

    #[test]
    fn only_stopped_project_vms_release_their_kept_address() {
        let halted = json!({"spec":{"runStrategy":"Halted"}});
        let running = json!({"spec":{"runStrategy":"RerunOnFailure"}});
        let vm = ip("VirtualMachine", NS, SUBNET);
        // Stopped VM (V0-10): no VMI and Halted, or the VM is already gone.
        assert_eq!(
            address_holder(&vm, NS, SUBNET, Some(&halted), false),
            AddressHolder::StoppedVm
        );
        assert_eq!(
            address_holder(&vm, NS, SUBNET, None, false),
            AddressHolder::StoppedVm
        );
        let busy = AddressHolder::Running(format!("{NS}/r-1"));
        // A VMI still exists (stopping or running), or the VM is set to run.
        assert_eq!(address_holder(&vm, NS, SUBNET, Some(&halted), true), busy);
        assert_eq!(address_holder(&vm, NS, SUBNET, Some(&running), false), busy);
        // Pods release their own addresses; other namespaces/subnets are never touched.
        assert_eq!(
            address_holder(&ip("", NS, SUBNET), NS, SUBNET, None, false),
            busy
        );
        assert_eq!(
            address_holder(&ip("StatefulSet", NS, SUBNET), NS, SUBNET, None, false),
            busy
        );
        assert!(matches!(
            address_holder(
                &ip("VirtualMachine", "lw-test-p-other", SUBNET),
                NS,
                SUBNET,
                None,
                false
            ),
            AddressHolder::Running(_)
        ));
        assert!(matches!(
            address_holder(
                &ip("VirtualMachine", NS, "lw-test-net-other"),
                NS,
                SUBNET,
                None,
                false
            ),
            AddressHolder::Running(_)
        ));
    }
}
