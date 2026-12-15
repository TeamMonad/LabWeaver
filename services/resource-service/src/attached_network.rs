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
#[derive(Clone, Debug)]
pub struct EndpointLocation {
    pub project_id: Uuid,
    pub cluster_id: Uuid,
}
#[derive(Clone, Debug)]
pub struct CompiledNetwork {
    pub objects: Vec<DynamicObject>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attachment {
    pub network_id: Uuid,
    pub interface: String,
    #[serde(default)]
    pub address: Option<IpAddr>,
}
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
#[must_use]
pub fn vpc_name(stage: Stage, project_id: Uuid) -> String {
    stable(stage, "vpc", project_id)
}
pub fn first_usable(cidr: &str) -> Result<IpAddr, CoreError> {
    let parsed = Cidr::parse(cidr)?;
    if parsed.last - parsed.first < 3 {
        return Err(CoreError::Invalid("subnet too small"));
    }
    address(parsed.v4, parsed.first + 1)
}
pub fn contains(cidr: &str, ip: IpAddr) -> bool {
    Cidr::parse(cidr).is_ok_and(|cidr| cidr.contains(ip))
}
pub const LINK_POOL: &str = "192.168.252.0/22";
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
#[must_use]
pub fn attachment_name(stage: Stage, network: Uuid) -> String {
    stable(stage, "net", network)
}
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
#[must_use]
pub fn restart_required(before: &[Interface], after: &[Interface]) -> BTreeSet<Uuid> {
    before
        .iter()
        .chain(after)
        .filter(|i| before.contains(i) != after.contains(i))
        .map(|i| i.resource_id)
        .collect()
}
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
pub async fn persist(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    network: &Network,
    interfaces: &[Interface],
    link: Option<&Link>,
    expected_revision: Option<i64>,
) -> Result<(), NetworkStoreError> {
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

/// The first /27 is reserved for routers; projects get the remaining /27s.
pub struct AccessLayout {
    pub candidates: Vec<String>,
}
fn access_block(block: &str) -> Result<Cidr, CoreError> {
    let block = Cidr::parse(block)?;
    if !block.v4 || block.last - block.first < 63 {
        return Err(CoreError::Invalid(
            "access network must be an IPv4 block larger than one /27",
        ));
    }
    Ok(block)
}
pub(crate) fn validate_access_block(block: &str) -> Result<(), CoreError> {
    access_block(block).map(drop)
}
pub(crate) fn access_route_subnet(block: &str) -> Result<String, CoreError> {
    Ok(format!("{}/27", address(true, access_block(block)?.first)?))
}
pub fn access_layout(block: &str) -> Result<AccessLayout, CoreError> {
    let block = access_block(block)?;
    let mut candidates = Vec::new();
    let mut first = block.first + 32;
    while first + 31 <= block.last {
        candidates.push(format!("{}/27", address(true, first)?));
        first += 32;
    }
    Ok(AccessLayout { candidates })
}
#[must_use]
pub fn access_subnet_name(stage: Stage, project_id: Uuid) -> String {
    format!("lw-{}-access-{}", stage.as_str(), project_id.simple())
}
/// Allocate the project's /27 and this resource's address in the same
/// transaction as the resource rows. The subnet row lock serializes concurrent
/// creators, and `ON CONFLICT DO NOTHING` plus a re-read keeps concurrent
/// allocation of the same project's first subnet single.
pub async fn allocate_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    resource_id: Uuid,
    project_id: Uuid,
    block: &str,
) -> Result<(), crate::Error> {
    use sqlx::Row;
    let layout = access_layout(block)?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT cidr::text FROM resource.access_subnets WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project_id)
    .fetch_optional(&mut **tx)
    .await?;
    let cidr = match existing {
        Some(cidr) => cidr,
        None => {
            let taken: Vec<String> =
                sqlx::query_scalar("SELECT cidr::text FROM resource.access_subnets")
                    .fetch_all(&mut **tx)
                    .await?;
            let mut chosen = None;
            for candidate in &layout.candidates {
                if taken.contains(candidate) {
                    continue;
                }
                let inserted: Option<String> = sqlx::query_scalar(
                    "INSERT INTO resource.access_subnets(project_id,cidr) VALUES($1,$2::text::cidr) ON CONFLICT DO NOTHING RETURNING cidr::text",
                )
                .bind(project_id)
                .bind(candidate)
                .fetch_optional(&mut **tx)
                .await?;
                if inserted.is_some() {
                    chosen = inserted;
                    break;
                }
                if let Some(cidr) = sqlx::query_scalar(
                    "SELECT cidr::text FROM resource.access_subnets WHERE project_id=$1 FOR UPDATE",
                )
                .bind(project_id)
                .fetch_optional(&mut **tx)
                .await?
                {
                    chosen = Some(cidr);
                    break;
                }
            }
            chosen.ok_or_else(|| {
                crate::Error::new(
                    http::StatusCode::CONFLICT,
                    "access_subnet_full",
                    "The stage access address block has no free /27 subnet",
                )
            })?
        }
    };
    let allocated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resource.access_addresses WHERE resource_id=$1)",
    )
    .bind(resource_id)
    .fetch_one(&mut **tx)
    .await?;
    if allocated {
        return Ok(());
    }
    let subnet = Cidr::parse(&cidr)?;
    let gateway = first_usable(&cidr)?;
    let taken: Vec<IpAddr> =
        sqlx::query_scalar::<_, String>("SELECT host(ip) FROM resource.access_addresses WHERE project_id=$1")
            .bind(project_id)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .filter_map(|ip| ip.parse().ok())
            .collect();
    let mut chosen = None;
    for number in (subnet.first + 1)..subnet.last {
        let ip = address(true, number)?;
        if ip == gateway || taken.contains(&ip) {
            continue;
        }
        chosen = Some(ip);
        break;
    }
    let ip = chosen.ok_or_else(|| {
        crate::Error::new(
            http::StatusCode::CONFLICT,
            "access_subnet_full",
            format!("The project access subnet {cidr} has no free address"),
        )
    })?;
    let row = sqlx::query("SELECT dns_label FROM resource.access_projects WHERE project_id=$1")
        .bind(project_id)
        .fetch_optional(&mut **tx)
        .await?;
    let project_label = row
        .and_then(|row| row.try_get::<Option<String>, _>("dns_label").ok().flatten())
        .unwrap_or_else(|| format!("p-{}", project_id.simple()));
    let dns_name = format!("r-{}.{project_label}", resource_id.simple());
    sqlx::query(
        "INSERT INTO resource.access_addresses(resource_id,project_id,ip,dns_name) VALUES($1,$2,$3::text::inet,$4)",
    )
    .bind(resource_id)
    .bind(project_id)
    .bind(ip.to_string())
    .bind(dns_name)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
/// Delete the resource's address and release the project's /27 once it holds no
/// address at all. Returns the released subnet so the caller can remove the
/// Kube-OVN objects outside the transaction.
pub async fn release_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    resource_id: Uuid,
) -> Result<Option<(Uuid, String)>, crate::Error> {
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM resource.access_addresses WHERE resource_id=$1")
            .bind(resource_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(project) = project else {
        return Ok(None);
    };
    let cidr: Option<String> = sqlx::query_scalar(
        "SELECT cidr::text FROM resource.access_subnets WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM resource.access_addresses WHERE resource_id=$1")
        .bind(resource_id)
        .execute(&mut **tx)
        .await?;
    let Some(cidr) = cidr else {
        return Ok(None);
    };
    let empty: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM resource.access_addresses WHERE project_id=$1)",
    )
    .bind(project)
    .fetch_one(&mut **tx)
    .await?;
    if empty {
        sqlx::query("DELETE FROM resource.access_subnets WHERE project_id=$1")
            .bind(project)
            .execute(&mut **tx)
            .await?;
        return Ok(Some((project, cidr)));
    }
    Ok(None)
}
/// Remove the Kube-OVN objects of a released project access network. A project
/// that reuses the /27 before these objects disappear would collide with the
/// stale Subnet, so the release path calls this right after its commit.
pub async fn delete_access_objects(
    client: Client,
    stage: Stage,
    project_id: Uuid,
) -> Result<(), CoreError> {
    let namespace = namespace_name(stage, project_id);
    let name = access_subnet_name(stage, project_id);
    let subnet: Api<DynamicObject> = Api::all_with(
        client.clone(),
        &api_resource("kubeovn.io/v1", "Subnet"),
    );
    delete_ignoring_missing(&subnet, &name).await?;
    let nad: Api<DynamicObject> = Api::namespaced_with(
        client,
        &namespace,
        &api_resource("k8s.cni.cncf.io/v1", "NetworkAttachmentDefinition"),
    );
    delete_ignoring_missing(&nad, &name).await
}
async fn delete_ignoring_missing(
    api: &Api<DynamicObject>,
    name: &str,
) -> Result<(), CoreError> {
    match api.delete(name, &kube::api::DeleteParams::default()).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(()),
        Err(error) => Err(error.into()),
    }
}
pub(crate) fn access_dhcp(route_subnet: &str, gateway: IpAddr) -> String {
    // The router subnet is remote. Its gateway is not on the client's link.
    format!(
        "lease_time=3600,server_id={gateway},server_mac=00:00:00:00:00:01,classless_static_route={{{route_subnet},{gateway}}}"
    )
}
/// The Kube-OVN Subnet and the project namespace's `access` NAD.
pub fn compile_access(
    stage: Stage,
    project_id: Uuid,
    block: &str,
    cidr: &str,
) -> Result<Vec<DynamicObject>, CoreError> {
    let block = access_block(block)?;
    let route_subnet = format!("{}/27", address(true, block.first)?);
    let subnet = Cidr::parse(cidr)?;
    if !subnet.v4
        || subnet.last - subnet.first != 31
        || subnet.first < block.first + 32
        || subnet.last > block.last
    {
        return Err(CoreError::Invalid(
            "access subnet must be a non-routing /27 inside the stage block",
        ));
    }
    let namespace = namespace_name(stage, project_id);
    let name = access_subnet_name(stage, project_id);
    let gateway = first_usable(cidr)?;
    let provider = format!("{name}.{namespace}.ovn");
    let mut labels = project_labels(stage, project_id);
    labels.insert("labweaver.io/access-network".into(), "true".into());
    let dhcp = access_dhcp(&route_subnet, gateway);
    let subnet_object = dynamic(
        "kubeovn.io/v1",
        "Subnet",
        json!({"metadata":{"name":name,"labels":labels},"spec":{
            "vpc":format!("lw-{}-access", stage.as_str()),
            "cidrBlock":cidr,
            "gateway":gateway,
            "provider":provider,
            "protocol":"IPv4",
            "default":false,
            "private":true,
            "allowSubnets":[route_subnet],
            "enableDHCP":true,
            "dhcpV4Options":dhcp,
            "natOutgoing":false,
            "excludeIps":[gateway]
        }}),
    )?;
    let nad = dynamic(
        "k8s.cni.cncf.io/v1",
        "NetworkAttachmentDefinition",
        json!({"metadata":{"name":name,"namespace":namespace,"labels":labels},"spec":{
            "config":json!({"cniVersion":"0.3.1","type":"kube-ovn","server_socket":"/run/openvswitch/kube-ovn-daemon.sock","provider":provider}).to_string()
        }}),
    )?;
    Ok(vec![subnet_object, nad])
}
/// Only endpoints with an allocated address get a route back to the stage routers.
pub(crate) async fn ensure_access(
    worker: &crate::worker::Worker,
    project_id: Uuid,
    resource_id: Uuid,
) -> Result<Option<(String, IpAddr)>, crate::Error> {
    let Some(access) = &worker.platform.access else {
        return Ok(None);
    };
    let Some(cidr) = sqlx::query_scalar::<_, String>(
        "SELECT s.cidr::text FROM resource.access_addresses a \
         JOIN resource.access_subnets s USING (project_id) \
         WHERE a.resource_id=$1 AND a.project_id=$2",
    )
    .bind(resource_id)
    .bind(project_id)
    .fetch_optional(&worker.store.pool)
    .await?
    else {
        return Ok(None);
    };
    for object in compile_access(worker.stage, project_id, &access.network, &cidr)? {
        apply_step(worker.kube.clone(), object, None).await?;
    }
    bind_access_vpc(worker.kube.clone(), worker.stage, project_id).await?;
    Ok(Some((access_route_subnet(&access.network)?, first_usable(&cidr)?)))
}
/// Kube-OVN allocates a private subnet's addresses only for pods whose namespace
/// the VPC lists, so bind the project namespace to the shared access VPC.
/// Drop deleted project namespaces from the shared access VPC; stale entries
/// make Kube-OVN reconcile non-existent namespaces on every update.
pub async fn unbind_access_vpc(
    client: Client,
    stage: Stage,
    namespaces: &[String],
) -> Result<(), CoreError> {
    if namespaces.is_empty() {
        return Ok(());
    }
    let vpc = format!("lw-{}-access", stage.as_str());
    let resource = api_resource("kubeovn.io/v1", "Vpc");
    let api: Api<DynamicObject> = Api::all_with(client, &resource);
    let Some(existing) = api.get_opt(&vpc).await? else {
        return Ok(());
    };
    let mut current: Vec<String> = existing
        .data
        .get("spec")
        .and_then(|spec| spec.get("namespaces"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    let before = current.len();
    current.retain(|name| !namespaces.contains(name));
    if current.len() == before {
        return Ok(());
    }
    let patch = json!({"spec": {"namespaces": current}});
    api.patch(
        &vpc,
        &PatchParams::default(),
        &Patch::Merge(&patch),
    )
    .await?;
    Ok(())
}
async fn bind_access_vpc(
    client: Client,
    stage: Stage,
    project_id: Uuid,
) -> Result<(), CoreError> {
    let vpc = format!("lw-{}-access", stage.as_str());
    let resource = api_resource("kubeovn.io/v1", "Vpc");
    let api: Api<DynamicObject> = Api::all_with(client, &resource);
    if let Some(existing) = api.get_opt(&vpc).await? {
        let namespace = namespace_name(stage, project_id);
        let mut namespaces = existing
            .data
            .get("spec")
            .and_then(|spec| spec.get("namespaces"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !namespaces
            .iter()
            .any(|value| value.as_str() == Some(namespace.as_str()))
        {
            namespaces.push(json!(namespace));
            let patch = json!({"spec":{"namespaces":namespaces}});
            api.patch(&vpc, &PatchParams::default(), &Patch::Merge(&patch))
                .await?;
        }
    }
    Ok(())
}
/// Merge the access interface into an existing Multus networks annotation. The
/// address stays dynamic: this kube-ovn daemon panics when a static address is
/// pinned through the attachment, and the observed address is projected back
/// into `resource.access_addresses` by the reconciler.
pub(crate) fn add_access_network(
    annotations: &mut BTreeMap<String, String>,
    stage: Stage,
    project_id: Uuid,
    route_subnet: &str,
    gateway: IpAddr,
) {
    let namespace = namespace_name(stage, project_id);
    let subnet = access_subnet_name(stage, project_id);
    // CNI configures a container's interface directly, without the VM's DHCP lease.
    annotations.insert(
        format!("{subnet}.{namespace}.ovn.kubernetes.io/routes"),
        json!([{"dst":route_subnet,"gw":gateway}]).to_string(),
    );
    let entry = json!({"name":subnet,"namespace":namespace});
    let mut networks = annotations
        .get("k8s.v1.cni.cncf.io/networks")
        .and_then(|value| serde_json::from_str::<Vec<Value>>(value).ok())
        .unwrap_or_default();
    if networks
        .iter()
        .any(|network| network["name"] == subnet.as_str() && network["namespace"] == namespace.as_str())
    {
        return;
    }
    networks.push(entry);
    annotations.insert(
        "k8s.v1.cni.cncf.io/networks".into(),
        Value::Array(networks).to_string(),
    );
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
