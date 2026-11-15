//! Attached-network facts and concrete Kube-OVN/Multus compilation.
//! No user-selected bridge, host NIC, CNI plugin or default route is accepted.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use kube::api::{Patch, PatchParams};
use kube::core::DynamicObject;
use kube::{Api, Client};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::container::{CoreError, Stage};
use crate::network::{api_resource, dynamic, namespace_name, project_labels};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Network {
    pub id: Uuid,
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    pub cidr: String,
    pub gateway: IpAddr,
    pub dns: Vec<IpAddr>,
    pub egress: bool,
    pub routes: Vec<Route>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    pub destination: String,
    pub gateway: IpAddr,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Interface {
    pub resource_id: Uuid,
    pub name: String,
    pub network_id: Uuid,
    pub address: Option<IpAddr>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Link {
    pub id: Uuid,
    pub endpoints: [LinkEndpoint; 2],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkEndpoint {
    pub resource_id: Uuid,
    pub interface_name: String,
}
/// Resolved from Resource locations, never accepted as public caller assertions.
#[derive(Clone, Debug)]
pub struct EndpointLocation {
    pub project_id: Uuid,
    pub cluster_id: Uuid,
}
#[derive(Clone, Debug)]
pub struct CompiledNetwork {
    pub objects: Vec<DynamicObject>,
}
/// One attached interface of a container or VM endpoint. `address` is fixed for
/// link endpoints; subnet interfaces receive a Kube-OVN IPAM address.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attachment {
    pub network_id: Uuid,
    pub interface: String,
    #[serde(default)]
    pub address: Option<IpAddr>,
}
/// Pod annotations selecting the attachments. `KubeVirt` generates the Multus
/// `networks` annotation of virt-launcher itself, so VMs only carry the
/// Kube-OVN provider keys (`include_networks = false`).
#[must_use]
pub fn endpoint_annotations(
    stage: Stage,
    project_id: Uuid,
    attachments: &[Attachment],
    include_networks: bool,
) -> BTreeMap<String, String> {
    let namespace = namespace_name(stage, project_id);
    let mut annotations = BTreeMap::new();
    let mut selections = Vec::new();
    for attachment in attachments {
        let subnet = attachment_name(stage, attachment.network_id);
        let provider = format!("{subnet}.{namespace}.ovn");
        annotations.insert(
            format!("{provider}.kubernetes.io/logical_switch"),
            subnet.clone(),
        );
        let mut selection =
            json!({"name":subnet,"namespace":namespace,"interface":attachment.interface});
        if let Some(ip) = attachment.address {
            annotations.insert(
                format!("{provider}.kubernetes.io/ip_address"),
                ip.to_string(),
            );
            selection["ips"] = json!([ip]);
        }
        selections.push(selection);
    }
    if include_networks && !selections.is_empty() {
        annotations.insert(
            "k8s.v1.cni.cncf.io/networks".into(),
            Value::Array(selections).to_string(),
        );
    }
    annotations
}
/// Project VPC name; one per project and stage, shared by all its networks.
#[must_use]
pub fn vpc_name(stage: Stage, project_id: Uuid) -> String {
    stable(stage, "vpc", project_id)
}
/// First usable address of `cidr`, the default subnet gateway.
pub fn first_usable(cidr: &str) -> Result<IpAddr, CoreError> {
    let parsed = Cidr::parse(cidr)?;
    if parsed.last - parsed.first < 3 {
        return Err(CoreError::Invalid("subnet too small"));
    }
    address(parsed.v4, parsed.first + 1)
}
/// Per-project pool of point-to-point link subnets. Links of different projects
/// live in different VPCs, so only same-project ranges must be avoided.
pub const LINK_POOL: &str = "192.168.252.0/22";
/// First free /29 of [`LINK_POOL`] not overlapping `taken`; `None` when exhausted.
pub fn allocate_link(taken: &[String]) -> Result<Option<String>, CoreError> {
    let pool = Cidr::parse(LINK_POOL)?;
    let taken = taken
        .iter()
        .map(|cidr| Cidr::parse(cidr))
        .collect::<Result<Vec<_>, _>>()?;
    let mut first = pool.first;
    while first + 7 <= pool.last {
        let candidate = Cidr {
            first,
            last: first + 7,
            v4: true,
        };
        if !taken.iter().any(|t| t.overlaps(candidate)) {
            return Ok(Some(format!("{}/29", address(true, first)?)));
        }
        first += 8;
    }
    Ok(None)
}

#[derive(Clone, Copy)]
struct Cidr {
    first: u128,
    last: u128,
    v4: bool,
}
impl Cidr {
    fn parse(text: &str) -> Result<Self, CoreError> {
        let (ip, prefix) = text
            .split_once('/')
            .ok_or(CoreError::Invalid("CIDR required"))?;
        let ip: IpAddr = ip.parse().map_err(|_| CoreError::Invalid("invalid IP"))?;
        let prefix: u32 = prefix
            .parse()
            .map_err(|_| CoreError::Invalid("invalid prefix"))?;
        let bits = if ip.is_ipv4() { 32 } else { 128 };
        if prefix > bits {
            return Err(CoreError::Invalid("invalid prefix"));
        }
        let mask = if prefix == 0 {
            0
        } else {
            u128::MAX << (bits - prefix)
        };
        let first = number(ip) & mask;
        if first != number(ip) {
            return Err(CoreError::Invalid("CIDR must use the network address"));
        }
        let hostmask = if bits - prefix == 128 {
            u128::MAX
        } else {
            (1_u128 << (bits - prefix)) - 1
        };
        Ok(Self {
            first,
            last: first | hostmask,
            v4: ip.is_ipv4(),
        })
    }
    fn contains(self, ip: IpAddr) -> bool {
        self.v4 == ip.is_ipv4() && (self.first..=self.last).contains(&number(ip))
    }
    fn overlaps(self, other: Self) -> bool {
        self.v4 == other.v4 && self.first <= other.last && other.first <= self.last
    }
}
fn number(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(ip) => u128::from(u32::from(ip)),
        IpAddr::V6(ip) => u128::from(ip),
    }
}
fn address(v4: bool, number: u128) -> Result<IpAddr, CoreError> {
    if v4 {
        Ok(
            Ipv4Addr::from(u32::try_from(number).map_err(|_| CoreError::Invalid("IPv4 overflow"))?)
                .into(),
        )
    } else {
        Ok(Ipv6Addr::from(number).into())
    }
}
fn stable(stage: Stage, kind: &str, id: Uuid) -> String {
    format!("lw-{}-{kind}-{}", stage.as_str(), id.simple())
}
/// `NetworkAttachmentDefinition` (and Kube-OVN Subnet) name of a network resource.
#[must_use]
pub fn attachment_name(stage: Stage, network: Uuid) -> String {
    stable(stage, "net", network)
}
/// A same-project, same-cluster, live subnet network a new container/VM may
/// attach to. Links are attached by creating the link, never by reference.
pub async fn subnet_attachment(
    s: &crate::api::ApiState,
    body: &contracts::resource::CreateResource,
    network: Uuid,
) -> Result<String, crate::Error> {
    use contracts::resource::{NetworkResourceSpec, ResourceKind, ResourceStatus};
    let resource = s.store.resource(network).await?;
    if resource.project_id != body.project_id
        || resource.cluster_id != body.cluster_id
        || resource.kind != ResourceKind::Network
        || matches!(
            resource.status,
            ResourceStatus::Deleting | ResourceStatus::Deleted | ResourceStatus::Failed
        )
    {
        return Err(crate::Error::not_found());
    }
    match serde_json::from_value(resource.spec)? {
        NetworkResourceSpec::Subnet(_) => Ok(attachment_name(s.worker.stage, network)),
        NetworkResourceSpec::Link(_) => Err(crate::Error::unprocessable(
            "invalid_argument",
            "Interfaces reference subnets; a link attaches its endpoints itself",
        )),
    }
}

/// Protected CIDRs include actual Pod/Service pools, node networks, metadata and
/// control-plane networks. The caller supplies these deployment facts.
pub fn compile(
    stage: Stage,
    network: &Network,
    interfaces: &[Interface],
    locations: &BTreeMap<Uuid, EndpointLocation>,
    protected_cidrs: &[String],
) -> Result<CompiledNetwork, CoreError> {
    let cidr = Cidr::parse(&network.cidr)?;
    if !cidr.contains(network.gateway)
        || number(network.gateway) == cidr.first
        || number(network.gateway) == cidr.last
    {
        return Err(CoreError::Invalid(
            "gateway must be a usable subnet address",
        ));
    }
    let mut protected = vec![
        Cidr::parse("127.0.0.0/8")?,
        Cidr::parse("169.254.0.0/16")?,
        Cidr::parse("::1/128")?,
        Cidr::parse("fe80::/10")?,
    ];
    for text in protected_cidrs {
        protected.push(Cidr::parse(text)?);
    }
    if protected.iter().any(|p| p.overlaps(cidr)) {
        return Err(CoreError::Invalid("subnet overlaps protected network"));
    }
    for route in &network.routes {
        let destination = Cidr::parse(&route.destination)?;
        // Default routes are always forbidden on an attachment; primary routing stays Cilium-owned.
        if destination.first == 0
            && destination.last
                == if destination.v4 {
                    u128::from(u32::MAX)
                } else {
                    u128::MAX
                }
            || protected.iter().any(|p| p.overlaps(destination))
            || !cidr.contains(route.gateway)
            || route.gateway == network.gateway
            || number(route.gateway) == cidr.first
            || number(route.gateway) == cidr.last
        {
            return Err(CoreError::Invalid("route escapes attached network policy"));
        }
    }
    let mut addresses = BTreeSet::from([network.gateway]);
    let mut names = BTreeSet::new();
    for interface in interfaces {
        let location = locations
            .get(&interface.resource_id)
            .ok_or(CoreError::Invalid("endpoint does not exist"))?;
        if location.project_id != network.project_id
            || location.cluster_id != network.cluster_id
            || interface.network_id != network.id
        {
            return Err(CoreError::Invalid(
                "endpoints must share project and cluster",
            ));
        }
        if interface.name.is_empty()
            || interface.name.len() > 15
            || interface.name == "eth0"
            || !interface
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !names.insert((interface.resource_id, &interface.name))
        {
            return Err(CoreError::Invalid("invalid or duplicate interface name"));
        }
        if let Some(ip) = interface.address
            && (!cidr.contains(ip)
                || number(ip) == cidr.first
                || number(ip) == cidr.last
                || !addresses.insert(ip))
        {
            return Err(CoreError::Invalid(
                "address is reserved, duplicated or outside subnet",
            ));
        }
    }
    render(stage, network, &protected)
}

fn render(
    stage: Stage,
    network: &Network,
    protected: &[Cidr],
) -> Result<CompiledNetwork, CoreError> {
    let namespace = namespace_name(stage, network.project_id);
    let vpc = stable(stage, "vpc", network.project_id);
    let subnet = stable(stage, "net", network.id);
    let provider = format!("{subnet}.{namespace}.ovn");
    let labels = project_labels(stage, network.project_id);
    let routes: Vec<_> = network
        .routes
        .iter()
        .map(|r| json!({"policy":"policyDst", "cidr":r.destination,"nextHopIP":r.gateway}))
        .collect();
    // VPC routes are compiled by compile_project, not overwritten by a single subnet.
    let vpc_object = dynamic(
        "kubeovn.io/v1",
        "Vpc",
        json!({"metadata":{"name":vpc,"labels":labels},"spec":{"namespaces":[namespace],"staticRoutes":routes}}),
    )?;
    let family = if network.gateway.is_ipv4() {
        "ip4"
    } else {
        "ip6"
    };
    let mut acls = vec![
        json!({"direction":"to-lport","priority":1600,"match":format!("{family}.src == {}",network.cidr),"action":"allow-related"}),
        json!({"direction":"from-lport","priority":1600,"match":format!("{family}.dst == {}",network.cidr),"action":"allow-related"}),
    ];
    for route in &network.routes {
        acls.push(json!({"direction":"from-lport","priority":1600,"match":format!("{family}.dst == {}",route.destination),"action":"allow-related"}));
    }
    for private in if network.gateway.is_ipv4() {
        &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"][..]
    } else {
        &["fc00::/7"][..]
    } {
        acls.push(json!({"direction":"from-lport","priority":1500,"match":format!("{family}.dst == {private}"),"action":"drop"}));
    }
    // Deny host/control/other tenant access before optional external egress.
    for p in protected
        .iter()
        .filter(|p| p.v4 == network.gateway.is_ipv4())
    {
        let first = address(p.v4, p.first)?;
        let last = address(p.v4, p.last)?;
        acls.push(json!({"direction":"from-lport","priority":2000,"match":format!("{family}.dst >= {first} && {family}.dst <= {last}"),"action":"drop"}));
    }
    if network.egress {
        acls.push(json!({"direction":"from-lport","priority":900,"match":family,"action":"allow-related"}));
    }
    acls.push(json!({"direction":"to-lport","priority":0,"match":"ip","action":"drop"}));
    acls.push(json!({"direction":"from-lport","priority":0,"match":"ip","action":"drop"}));
    let mut dhcp = if network.gateway.is_ipv4() {
        // No `router`: the default route stays on the Cilium Pod interface.
        format!(
            "lease_time=3600,server_id={},server_mac=00:00:00:00:00:01",
            network.gateway
        )
    } else {
        "server_id=00:00:00:00:00:01".to_owned()
    };
    if !network.dns.is_empty() {
        let dns = network
            .dns
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        dhcp.push_str(",dns_server={");
        dhcp.push_str(&dns);
        dhcp.push('}');
    }
    let mut subnet_spec = json!({"vpc":vpc,"cidrBlock":network.cidr,"gateway":network.gateway,"provider":provider,"protocol":if network.gateway.is_ipv4(){"IPv4"}else{"IPv6"},"default":false,"natOutgoing":network.egress,"private":true,"allowSubnets":[network.cidr],"acls":acls,"excludeIps":[network.gateway],"enableDHCP":true});
    subnet_spec[if network.gateway.is_ipv4() {
        "dhcpV4Options"
    } else {
        "dhcpV6Options"
    }] = json!(dhcp);
    // Subnet and NAD belong to exactly this network resource (projection label);
    // the shared project VPC carries project labels only.
    let mut owned = labels.clone();
    owned.insert("labweaver.io/resource-id".into(), network.id.to_string());
    let subnet_object = dynamic(
        "kubeovn.io/v1",
        "Subnet",
        json!({"metadata":{"name":subnet,"labels":owned},"spec":subnet_spec}),
    )?;
    let nad = dynamic(
        "k8s.cni.cncf.io/v1",
        "NetworkAttachmentDefinition",
        json!({"metadata":{"name":subnet,"namespace":namespace,"labels":owned},"spec":{"config":json!({"cniVersion":"0.3.1","type":"kube-ovn","server_socket":"/run/openvswitch/kube-ovn-daemon.sock","provider":provider}).to_string()}}),
    )?;
    Ok(CompiledNetwork {
        objects: vec![vpc_object, subnet_object, nad],
    })
}

/// A link uses its own stable ID as the network ID. CIDR allocation is persisted
/// by the caller, never recomputed from a truncated UUID/hash.
pub fn compile_link(
    stage: Stage,
    link: &Link,
    network: &Network,
    locations: &BTreeMap<Uuid, EndpointLocation>,
    protected: &[String],
) -> Result<(CompiledNetwork, [Interface; 2]), CoreError> {
    if link.id != network.id || link.endpoints[0] == link.endpoints[1] {
        return Err(CoreError::Invalid("invalid link identity"));
    }
    let cidr = Cidr::parse(&network.cidr)?;
    if cidr.last - cidr.first != 7 {
        return Err(CoreError::Invalid(
            "point-to-point subnet requires /29 or /125 including OVN gateway",
        ));
    }
    let mut usable = (cidr.first + 1..cidr.last).filter(|value| *value != number(network.gateway));
    let first = usable
        .next()
        .ok_or(CoreError::Invalid("no link endpoint address"))?;
    let second = usable
        .next()
        .ok_or(CoreError::Invalid("no link endpoint address"))?;
    let addresses = [address(cidr.v4, first)?, address(cidr.v4, second)?];
    let interfaces = std::array::from_fn(|index| Interface {
        resource_id: link.endpoints[index].resource_id,
        name: link.endpoints[index].interface_name.clone(),
        network_id: link.id,
        address: Some(addresses[index]),
    });
    let plan = compile(stage, network, &interfaces, locations, protected)?;
    Ok((plan, interfaces))
}

/// Annotation/address/interface changes require a container Pod or VM restart.
/// ACL/DNS/route-only changes are applied to OVN without restarting compute.
#[must_use]
pub fn restart_required(before: &[Interface], after: &[Interface]) -> BTreeSet<Uuid> {
    before
        .iter()
        .chain(after)
        .filter(|i| before.contains(i) != after.contains(i))
        .map(|i| i.resource_id)
        .collect()
}

/// CIDR or gateway changes also restart attached compute even when automatic
/// interface addresses were not explicitly present in the request.
#[must_use]
pub fn configuration_restart_required(
    before: &Network,
    after: &Network,
    interfaces: &[Interface],
) -> BTreeSet<Uuid> {
    if before.cidr == after.cidr && before.gateway == after.gateway {
        BTreeSet::new()
    } else {
        interfaces
            .iter()
            .filter(|interface| interface.network_id == after.id)
            .map(|interface| interface.resource_id)
            .collect()
    }
}

/// Merge all networks before writing a shared project VPC (one field owner).
pub fn compile_project(
    stage: Stage,
    networks: &[Network],
    interfaces: &[Interface],
    locations: &BTreeMap<Uuid, EndpointLocation>,
    protected: &[String],
) -> Result<CompiledNetwork, CoreError> {
    let mut result = CompiledNetwork { objects: vec![] };
    let Some(first) = networks.first() else {
        return Ok(result);
    };
    let mut routes = Vec::new();
    let mut ids = BTreeSet::new();
    let mut interface_names = BTreeSet::new();
    if interfaces
        .iter()
        .any(|interface| !interface_names.insert((interface.resource_id, &interface.name)))
    {
        return Err(CoreError::Invalid("duplicate resource interface name"));
    }
    for (index, n) in networks.iter().enumerate() {
        if n.project_id != first.project_id || n.cluster_id != first.cluster_id || !ids.insert(n.id)
        {
            return Err(CoreError::Invalid(
                "networks must share scope and have unique IDs",
            ));
        }
        let cidr = Cidr::parse(&n.cidr)?;
        for previous in &networks[..index] {
            if cidr.overlaps(Cidr::parse(&previous.cidr)?) {
                return Err(CoreError::Invalid("network address ranges overlap"));
            }
        }
        let selected: Vec<_> = interfaces
            .iter()
            .filter(|i| i.network_id == n.id)
            .cloned()
            .collect();
        let mut compiled = compile(stage, n, &selected, locations, protected)?;
        // Permit return traffic only from explicitly routed project subnets;
        // arbitrary peer-project VPCs never enter this allowlist.
        for source in networks {
            if source.id != n.id
                && source.routes.iter().any(|route| {
                    Cidr::parse(&route.destination)
                        .is_ok_and(|destination| destination.overlaps(cidr))
                })
            {
                let family = if n.gateway.is_ipv4() { "ip4" } else { "ip6" };
                compiled.objects[1].data["spec"]["acls"].as_array_mut().ok_or(CoreError::Invalid("missing ACLs"))?.push(json!({"direction":"to-lport","priority":1600,"match":format!("{family}.src == {}",source.cidr),"action":"allow-related"}));
                compiled.objects[1].data["spec"]["allowSubnets"]
                    .as_array_mut()
                    .ok_or(CoreError::Invalid("missing subnet allowlist"))?
                    .push(json!(source.cidr));
            }
        }
        routes.extend(
            n.routes
                .iter()
                .map(|r| json!({"policy":"policyDst","cidr":r.destination,"nextHopIP":r.gateway})),
        );
        if result.objects.is_empty() {
            result.objects.push(compiled.objects.remove(0));
        } else {
            compiled.objects.remove(0);
        }
        result.objects.extend(compiled.objects);
    }
    if interfaces.iter().any(|i| !ids.contains(&i.network_id)) {
        return Err(CoreError::Invalid("interface references missing network"));
    }
    result.objects[0].data["spec"]["staticRoutes"] = json!(routes);
    Ok(result)
}

/// Apply one step, then persist its returned UID before advancing. Existing
/// objects require exact platform scope and an optimistic identity precondition.
pub async fn apply_step(
    client: Client,
    mut object: DynamicObject,
    expected_uid: Option<&str>,
) -> Result<DynamicObject, CoreError> {
    let types = object
        .types
        .as_ref()
        .ok_or(CoreError::Invalid("missing type"))?;
    let resource = api_resource(&types.api_version, &types.kind);
    let api: Api<DynamicObject> = if let Some(namespace) = &object.metadata.namespace {
        Api::namespaced_with(client, namespace, &resource)
    } else {
        Api::all_with(client, &resource)
    };
    let name = object
        .metadata
        .name
        .as_deref()
        .ok_or(CoreError::Invalid("missing name"))?;
    if let Some(existing) = api.get_opt(name).await? {
        let labels = object
            .metadata
            .labels
            .as_ref()
            .ok_or(CoreError::IdentityChanged)?;
        if labels.iter().any(|(key, value)| {
            existing
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(key))
                != Some(value)
        }) || expected_uid.is_some_and(|uid| existing.metadata.uid.as_deref() != Some(uid))
        {
            return Err(CoreError::IdentityChanged);
        }
        object.metadata.uid = existing.metadata.uid;
        object.metadata.resource_version = existing.metadata.resource_version;
    } else if expected_uid.is_some() {
        return Err(CoreError::IdentityChanged);
    }
    api.patch(
        name,
        &PatchParams::apply("labweaver-attached-network"),
        &Patch::Apply(&object),
    )
    .await
    .map_err(Into::into)
}

/// Deletion is complete only after a later GET returns `NotFound`. Never delete
/// a shared project VPC until all project networks are detached and removed.
pub async fn delete_observed(client: Client, observed: &DynamicObject) -> Result<bool, CoreError> {
    let types = observed
        .types
        .as_ref()
        .ok_or(CoreError::Invalid("missing type"))?;
    let resource = api_resource(&types.api_version, &types.kind);
    let api: Api<DynamicObject> = if let Some(namespace) = &observed.metadata.namespace {
        Api::namespaced_with(client, namespace, &resource)
    } else {
        Api::all_with(client, &resource)
    };
    let name = observed
        .metadata
        .name
        .as_deref()
        .ok_or(CoreError::Invalid("missing name"))?;
    let uid = observed
        .metadata
        .uid
        .as_ref()
        .ok_or(CoreError::IdentityChanged)?;
    let Some(current) = api.get_opt(name).await? else {
        return Ok(true);
    };
    if current.metadata.uid.as_ref() != Some(uid) {
        return Err(CoreError::IdentityChanged);
    }
    api.delete(
        name,
        &kube::api::DeleteParams {
            preconditions: Some(kube::api::Preconditions {
                uid: Some(uid.clone()),
                resource_version: None,
            }),
            ..Default::default()
        },
    )
    .await?;
    Ok(false)
}

/// Called in the same short transaction as Resource operation/idempotency rows.
/// Scope comes from persisted Resource locations, including both link endpoints.
pub async fn persist(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    network: &Network,
    interfaces: &[Interface],
    link: Option<&Link>,
    expected_revision: Option<i64>,
) -> Result<(), NetworkStoreError> {
    // The same project lock must surround graph reads, admission and writes.
    // Hash collisions only serialize unrelated projects; they cannot grant access.
    lock_project(tx, network.project_id).await?;
    let cidr = Cidr::parse(&network.cidr)?;
    let peers:Vec<Value>=sqlx::query_scalar("SELECT configuration FROM resource.attached_networks WHERE project_id=$1 AND cluster_id=$2 AND id<>$3").bind(network.project_id).bind(network.cluster_id).bind(network.id).fetch_all(&mut **tx).await?;
    for peer in peers {
        let peer: Network = serde_json::from_value(peer)?;
        if cidr.overlaps(Cidr::parse(&peer.cidr)?) {
            return Err(NetworkStoreError::Conflict);
        }
    }
    for id in std::iter::once(network.id).chain(interfaces.iter().map(|i| i.resource_id)) {
        let location: Option<(Uuid,Uuid)> = sqlx::query_as("SELECT project_id,cluster_id FROM resource.resource_locations WHERE resource_id=$1 FOR SHARE").bind(id).fetch_optional(&mut **tx).await?;
        if location != Some((network.project_id, network.cluster_id)) {
            return Err(NetworkStoreError::Scope);
        }
    }
    if interfaces.iter().any(|i| i.network_id != network.id) {
        return Err(NetworkStoreError::Scope);
    }
    if let Some(link) = link
        && (link.id != network.id
            || link.endpoints.iter().any(|e| {
                !interfaces
                    .iter()
                    .any(|i| i.resource_id == e.resource_id && i.name == e.interface_name)
            }))
    {
        return Err(NetworkStoreError::Scope);
    }
    if let Some(revision) = expected_revision {
        let updated=sqlx::query("UPDATE resource.attached_networks SET configuration=$2,revision=revision+1 WHERE id=$1 AND revision=$3").bind(network.id).bind(serde_json::to_value(network)?).bind(revision).execute(&mut **tx).await?;
        if updated.rows_affected() != 1 {
            return Err(NetworkStoreError::Conflict);
        }
        sqlx::query("DELETE FROM resource.network_interfaces WHERE network_id=$1")
            .bind(network.id)
            .execute(&mut **tx)
            .await?;
    } else {
        sqlx::query("INSERT INTO resource.attached_networks(id,project_id,cluster_id,configuration) VALUES($1,$2,$3,$4)").bind(network.id).bind(network.project_id).bind(network.cluster_id).bind(serde_json::to_value(network)?).execute(&mut **tx).await?;
    }
    for interface in interfaces {
        sqlx::query("INSERT INTO resource.network_interfaces(resource_id,name,network_id,address) VALUES($1,$2,$3,$4::text::inet)").bind(interface.resource_id).bind(&interface.name).bind(network.id).bind(interface.address.map(|ip|ip.to_string())).execute(&mut **tx).await?;
    }
    if let Some(link) = link {
        sqlx::query("INSERT INTO resource.network_links(id,endpoints) VALUES($1,$2) ON CONFLICT(id) DO UPDATE SET endpoints=EXCLUDED.endpoints").bind(link.id).bind(serde_json::to_value(&link.endpoints)?).execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn lock_project(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,0))")
        .bind(project_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum NetworkStoreError {
    #[error(transparent)]
    Invalid(#[from] CoreError),
    #[error("not_found: endpoint does not share network scope")]
    Scope,
    #[error("conflict: network revision changed")]
    Conflict,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_scope_addresses_routes_and_restart() -> Result<(), Box<dyn std::error::Error>> {
        let project = Uuid::now_v7();
        let cluster = Uuid::now_v7();
        let resource = Uuid::now_v7();
        let id = Uuid::now_v7();
        let network = Network {
            id,
            project_id: project,
            cluster_id: cluster,
            cidr: "172.20.0.0/29".into(),
            gateway: "172.20.0.1".parse()?,
            dns: vec![],
            egress: false,
            routes: vec![],
        };
        let interface = Interface {
            resource_id: resource,
            name: "net1".into(),
            network_id: id,
            address: Some("172.20.0.2".parse()?),
        };
        let mut locations = BTreeMap::from([(
            resource,
            EndpointLocation {
                project_id: project,
                cluster_id: cluster,
            },
        )]);
        let plan = compile(
            Stage::Dev,
            &network,
            std::slice::from_ref(&interface),
            &locations,
            &[],
        )?;
        assert_eq!(plan.objects.len(), 3);
        assert_eq!(plan.objects[1].data["spec"]["private"], true);
        assert!(
            plan.objects[1]
                .metadata
                .name
                .as_deref()
                .is_some_and(|s| s.starts_with("lw-dev-net-"))
        );
        assert_eq!(
            restart_required(&[], std::slice::from_ref(&interface)),
            BTreeSet::from([resource])
        );
        assert!(
            compile(
                Stage::Dev,
                &network,
                &[interface.clone(), interface.clone()],
                &locations,
                &[]
            )
            .is_err()
        );
        locations.insert(
            resource,
            EndpointLocation {
                project_id: Uuid::now_v7(),
                cluster_id: cluster,
            },
        );
        assert!(
            compile(
                Stage::Dev,
                &network,
                std::slice::from_ref(&interface),
                &locations,
                &[]
            )
            .is_err()
        );
        locations.insert(
            resource,
            EndpointLocation {
                project_id: project,
                cluster_id: Uuid::now_v7(),
            },
        );
        assert!(
            compile(
                Stage::Dev,
                &network,
                std::slice::from_ref(&interface),
                &locations,
                &[]
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn routes_reject_default_and_control_plane() -> Result<(), Box<dyn std::error::Error>> {
        let mut network = Network {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            cluster_id: Uuid::now_v7(),
            cidr: "172.20.0.0/29".into(),
            gateway: "172.20.0.1".parse()?,
            dns: vec![],
            egress: false,
            routes: vec![],
        };
        let locations = BTreeMap::new();
        network.routes.push(Route {
            destination: "0.0.0.0/0".into(),
            gateway: network.gateway,
        });
        assert!(compile(Stage::Dev, &network, &[], &locations, &[]).is_err());
        network.routes.clear();
        // Node networks are protected only because the deployment supplies them.
        network.cidr = "203.0.113.0/24".into();
        network.gateway = "203.0.113.1".parse()?;
        assert!(compile(Stage::Dev, &network, &[], &locations, &[]).is_ok());
        let node_networks = ["203.0.113.0/24".to_owned()];
        assert!(compile(Stage::Dev, &network, &[], &locations, &node_networks).is_err());
        assert!(serde_json::from_value::<Network>(json!({"bridge":"eth0"})).is_err());
        Ok(())
    }
    #[test]
    #[allow(clippy::too_many_lines, reason = "one link graph exercised end to end")]
    fn link_has_dedicated_subnet_and_distinct_addresses() -> Result<(), Box<dyn std::error::Error>>
    {
        let project = Uuid::now_v7();
        let cluster = Uuid::now_v7();
        let client = Uuid::now_v7();
        let server = Uuid::now_v7();
        let id = Uuid::now_v7();
        let network = Network {
            id,
            project_id: project,
            cluster_id: cluster,
            cidr: "172.20.1.0/29".into(),
            gateway: "172.20.1.1".parse()?,
            dns: vec![],
            egress: false,
            routes: vec![],
        };
        let link = Link {
            id,
            endpoints: [
                LinkEndpoint {
                    resource_id: client,
                    interface_name: "net1".into(),
                },
                LinkEndpoint {
                    resource_id: server,
                    interface_name: "net2".into(),
                },
            ],
        };
        let locations = BTreeMap::from([
            (
                client,
                EndpointLocation {
                    project_id: project,
                    cluster_id: cluster,
                },
            ),
            (
                server,
                EndpointLocation {
                    project_id: project,
                    cluster_id: cluster,
                },
            ),
        ]);
        let (result, link_interfaces) =
            compile_link(Stage::Test, &link, &network, &locations, &[])?;
        assert_ne!(link_interfaces[0].address, link_interfaces[1].address);
        let annotations = |index: usize, include| {
            endpoint_annotations(
                Stage::Test,
                project,
                &[Attachment {
                    network_id: id,
                    interface: link_interfaces[index].name.clone(),
                    address: link_interfaces[index].address,
                }],
                include,
            )
        };
        let (client_pod, server_pod) = (annotations(0, true), annotations(1, true));
        assert_ne!(client_pod, server_pod);
        let selection: Value = serde_json::from_str(&client_pod["k8s.v1.cni.cncf.io/networks"])?;
        assert_eq!(selection[0]["ips"][0], json!(link_interfaces[0].address));
        // VMs: KubeVirt owns the Multus selection, only provider keys remain.
        let vm = annotations(0, false);
        assert!(!vm.contains_key("k8s.v1.cni.cncf.io/networks"));
        assert!(
            vm.keys()
                .any(|k| k.ends_with(".ovn.kubernetes.io/ip_address"))
        );
        let labels = |index: usize| {
            result.objects[index]
                .metadata
                .labels
                .clone()
                .unwrap_or_default()
        };
        assert_eq!(
            labels(1).get("labweaver.io/resource-id"),
            Some(&id.to_string())
        );
        assert_eq!(
            labels(2).get("labweaver.io/resource-id"),
            Some(&id.to_string())
        );
        assert!(!labels(0).contains_key("labweaver.io/resource-id"));
        assert!(
            !result.objects[1].data["spec"]["dhcpV4Options"]
                .as_str()
                .is_some_and(|o| o.contains("router"))
        );
        assert_eq!(result.objects[1].data["spec"]["cidrBlock"], "172.20.1.0/29");
        let mut second = network.clone();
        second.id = Uuid::now_v7();
        assert!(
            compile_project(
                Stage::Test,
                &[network.clone(), second.clone()],
                &[],
                &locations,
                &[]
            )
            .is_err()
        );
        second.cidr = "172.20.2.0/29".into();
        second.gateway = "172.20.2.1".parse()?;
        let graph = compile_project(Stage::Test, &[network, second], &[], &locations, &[])?;
        assert_eq!(graph.objects.len(), 5);
        Ok(())
    }
    #[test]
    fn link_allocation_skips_taken_ranges_and_reports_exhaustion()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(allocate_link(&[])?.as_deref(), Some("192.168.252.0/29"));
        let taken = vec!["192.168.252.0/29".into(), "192.168.252.8/30".into()];
        assert_eq!(allocate_link(&taken)?.as_deref(), Some("192.168.252.16/29"));
        // A user subnet covering the whole pool leaves no link range.
        assert_eq!(allocate_link(&["192.168.252.0/22".into()])?, None);
        assert_eq!(
            first_usable("192.168.252.16/29")?.to_string(),
            "192.168.252.17"
        );
        assert!(first_usable("10.1.1.0/31").is_err());
        Ok(())
    }
    #[test]
    fn ipv6_acls_and_host_nic_rejection() -> Result<(), Box<dyn std::error::Error>> {
        let network = Network {
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            cluster_id: Uuid::now_v7(),
            cidr: "fd12::/125".into(),
            gateway: "fd12::1".parse()?,
            dns: vec![],
            egress: false,
            routes: vec![],
        };
        let plan = compile(Stage::Dev, &network, &[], &BTreeMap::new(), &[])?;
        assert_eq!(plan.objects[1].data["spec"]["protocol"], "IPv6");
        assert!(
            plan.objects[1].data["spec"]["acls"][0]["match"]
                .as_str()
                .is_some_and(|s| s.starts_with("ip6"))
        );
        let mut native = serde_json::to_value(&network)?;
        native["hostBridge"] = json!("br0");
        assert!(serde_json::from_value::<Network>(native).is_err());
        Ok(())
    }
}
