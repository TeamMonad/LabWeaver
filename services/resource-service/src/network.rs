
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use kube::core::{ApiResource, DynamicObject, GroupVersionKind};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use super::container::{CoreError, Stage};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClusterNetworkFacts {
    pub pod_cidrs: Vec<String>,
    pub service_cidrs: Vec<String>,
    pub node_cidrs: Vec<String>,
    /// Site-reserved ranges (for example host Docker pools) that custom
    /// attached networks must never overlap. Attached-network scope only:
    /// egress exclusions deliberately do not consume this list.
    #[serde(default)]
    pub reserved_cidrs: Vec<String>,
    pub dns_namespace: String,
    pub dns_service: String,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformEndpoint {
    pub address: IpAddr,
    pub port: u16,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEndpoint {
    pub name: String,
    pub address: IpAddr,
    pub port: u16,
}
#[must_use]
pub(crate) fn model_endpoint<'a>(
    name: &str,
    ports: &[u16],
    endpoints: &'a [ModelEndpoint],
) -> Option<&'a ModelEndpoint> {
    endpoints.iter().find(|e| e.name == name && ports == [e.port])
}

fn model_destination(
    name: &str,
    ports: &[u16],
    endpoints: &[ModelEndpoint],
) -> Result<serde_json::Value, CoreError> {
    let endpoint = model_endpoint(name, ports, endpoints)
        .ok_or(CoreError::Invalid("undeclared platform model endpoint or port"))?;
    let prefix = if endpoint.address.is_ipv4() { 32 } else { 128 };
    Ok(json!({"toCIDR": [format!("{}/{prefix}", endpoint.address)]}))
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLimits {
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "storageGiB")]
    pub storage_gib: u32,
    pub gpu: u32,
    pub vm_count: u32,
    pub privileged_containers: bool,
}
pub const CONTAINER_DEFAULT_REQUEST: [(&str, &str); 3] = [
    ("cpu", "1"),
    ("memory", "2Gi"),
    ("ephemeral-storage", "1Gi"),
];
#[must_use]
pub fn namespace_name(stage: Stage, project_id: Uuid) -> String {
    format!("lw-{}-p-{}", stage.as_str(), project_id.simple())
}
#[must_use]
pub fn project_labels(stage: Stage, project_id: Uuid) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("labweaver.io/stage".into(), stage.as_str().into()),
        ("labweaver.io/project-id".into(), project_id.to_string()),
    ])
}
pub fn excluded_cidrs(facts: &ClusterNetworkFacts) -> Result<Vec<String>, CoreError> {
    if facts.pod_cidrs.is_empty() || facts.service_cidrs.is_empty() || facts.node_cidrs.is_empty() {
        return Err(CoreError::Invalid("cluster CIDR facts are required"));
    }
    let mut cidrs: BTreeSet<String> = [
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "224.0.0.0/4",
        "240.0.0.0/4",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for cidr in facts
        .pod_cidrs
        .iter()
        .chain(&facts.service_cidrs)
        .chain(&facts.node_cidrs)
    {
        let (ip, prefix) = cidr
            .split_once('/')
            .ok_or(CoreError::Invalid("invalid CIDR"))?;
        let ip: IpAddr = ip
            .parse()
            .map_err(|_| CoreError::Invalid("invalid CIDR address"))?;
        let prefix: u8 = prefix
            .parse()
            .map_err(|_| CoreError::Invalid("invalid CIDR prefix"))?;
        if prefix == 0 || prefix > if ip.is_ipv4() { 32 } else { 128 } {
            return Err(CoreError::Invalid("invalid cluster CIDR prefix"));
        }
        if ip.is_ipv4() {
            cidrs.insert(cidr.clone());
        }
    }
    Ok(cidrs.into_iter().collect())
}
pub(crate) fn dynamic(
    api_version: &str,
    kind: &str,
    value: serde_json::Value,
) -> Result<DynamicObject, CoreError> {
    let mut object: DynamicObject = serde_json::from_value(value)?;
    object.types = Some(kube::core::TypeMeta {
        api_version: api_version.into(),
        kind: kind.into(),
    });
    Ok(object)
}
pub(crate) fn api_resource(api_version: &str, kind: &str) -> ApiResource {
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    let gvk = GroupVersionKind::gvk(group, version, kind);
    if group == "k8s.cni.cncf.io" && kind == "NetworkAttachmentDefinition" {
        ApiResource::from_gvk_with_plural(&gvk, "network-attachment-definitions")
    } else {
        ApiResource::from_gvk(&gvk)
    }
}
pub fn project_objects(
    stage: Stage,
    project_id: Uuid,
    limits: &ProjectLimits,
    worker_service_account: &str,
) -> Result<Vec<DynamicObject>, CoreError> {
    let name = namespace_name(stage, project_id);
    let labels = project_labels(stage, project_id);
    let enforce = if limits.privileged_containers {
        "privileged"
    } else {
        "baseline"
    };
    let storage = format!("{}Gi", limits.storage_gib);
    // Every workload container asks for EPHEMERAL_LIMIT of scratch, so a quota
    // equal to the volume storage would refuse the pod as soon as the project
    // runs storage_gib / 10 concurrent environments. The CPU ceiling bounds
    // that concurrency, so the scratch allowance is one EPHEMERAL_LIMIT per CPU.
    let quantities = crate::pools::Quantities::parse(
        &limits.cpu,
        &limits.memory,
        i64::from(limits.storage_gib),
        &limits.gpu.to_string(),
        i64::from(limits.vm_count),
    )
    .map_err(|_| CoreError::Invalid("invalid project limits"))?;
    let ephemeral_gib = i64::from(limits.storage_gib) + (quantities.cpu_milli * 10 + 999) / 1000;
    let ephemeral = format!("{ephemeral_gib}Gi");
    Ok(vec![
        dynamic(
            "v1",
            "Namespace",
            json!({"metadata":{"name":name,"labels":{
                "labweaver.io/stage":stage.as_str(),"labweaver.io/project-id":project_id,
                "labweaver.io/privileged-containers":limits.privileged_containers.to_string(),
                "pod-security.kubernetes.io/enforce":enforce,
                "pod-security.kubernetes.io/audit":"baseline",
                "pod-security.kubernetes.io/warn":"baseline"
            }}}),
        )?,
        dynamic(
            "rbac.authorization.k8s.io/v1",
            "RoleBinding",
            json!({"metadata":{"name":format!("lw-{}-worker",stage.as_str()),"namespace":name,"labels":labels},
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"lw-resource-project"},
            "subjects":[{"kind":"ServiceAccount","name":worker_service_account,"namespace":format!("lw-{}",stage.as_str())}]}),
        )?,
        dynamic(
            "v1",
            "ResourceQuota",
            json!({"metadata":{"name":"project","namespace":name,"labels":labels},
            "spec":{"hard":{"requests.cpu":limits.cpu,"limits.cpu":limits.cpu,
            "requests.memory":limits.memory,"limits.memory":limits.memory,"requests.storage":storage,
            "requests.ephemeral-storage":ephemeral,
            "requests.nvidia.com/gpu":limits.gpu.to_string(),"requests.nvidia.com/gpu.shared":limits.gpu.to_string(),
            "count/virtualmachines.kubevirt.io":limits.vm_count.to_string()}}}),
        )?,
        dynamic(
            "v1",
            "LimitRange",
            json!({"metadata":{"name":"project","namespace":name,"labels":labels},
            "spec":{"limits":[{"type":"Container","default":{"cpu":"1","memory":"2Gi","ephemeral-storage":"10Gi"},
            "defaultRequest":CONTAINER_DEFAULT_REQUEST.into_iter().collect::<BTreeMap<_, _>>()}]}}),
        )?,
        dynamic(
            "networking.k8s.io/v1",
            "NetworkPolicy",
            json!({"metadata":{"name":"default-deny","namespace":name,"labels":labels},
            "spec":{"podSelector":{},"policyTypes":["Ingress","Egress"],"ingress":[],"egress":[]}}),
        )?,
        project_local_queue(stage, project_id)?,
    ])
}
pub fn project_local_queue(stage: Stage, project_id: Uuid) -> Result<DynamicObject, CoreError> {
    dynamic(
        "kueue.x-k8s.io/v1beta2",
        "LocalQueue",
        serde_json::json!({
            "metadata":{"name":"tasks","namespace":namespace_name(stage, project_id),"labels":project_labels(stage, project_id)},
            "spec":{"clusterQueue":format!("lw-{}-tasks",stage.as_str())}
        }),
    )
}
#[cfg(test)]
mod queue_tests {
    use super::*;
    #[test]
    fn local_queue_is_stage_scoped() -> Result<(), CoreError> {
        let project = Uuid::now_v7();
        let queue = project_local_queue(Stage::Test, project)?;
        assert_eq!(
            queue.metadata.namespace.as_deref(),
            Some(namespace_name(Stage::Test, project).as_str())
        );
        assert_eq!(queue.data["spec"]["clusterQueue"], "lw-test-tasks");
        assert_eq!(queue.metadata.name.as_deref(), Some("tasks"));
        Ok(())
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EgressDefinition {
    pub mode: contracts::resource::EgressMode,
    pub tcp_ports: Vec<u16>,
    pub rules: Vec<contracts::resource::EgressRule>,
}
impl EgressDefinition {
    #[must_use]
    pub fn none() -> Self {
        Self {
            mode: contracts::resource::EgressMode::None,
            tcp_ports: Vec::new(),
            rules: Vec::new(),
        }
    }
}
fn tcp(ports: &[u16]) -> serde_json::Value {
    json!([{"ports":ports.iter().map(|p| json!({"port":p.to_string(),"protocol":"TCP"})).collect::<Vec<_>>()}])
}
pub fn transfer_egress(endpoint: &url::Url) -> Result<serde_json::Value, CoreError> {
    let host = endpoint
        .host_str()
        .ok_or(CoreError::Invalid("transfer endpoint has no host"))?;
    let labels: Vec<&str> = host.split('.').collect();
    let (service, namespace) = match labels.as_slice() {
        [service, namespace, "svc"] | [service, namespace, "svc", "cluster", "local"] => {
            (*service, *namespace)
        }
        _ => {
            return Err(CoreError::Invalid(
                "transfer endpoint must be an in-cluster Service DNS name",
            ));
        }
    };
    let port = endpoint
        .port_or_known_default()
        .ok_or(CoreError::Invalid("transfer endpoint has no port"))?;
    Ok(
        json!({"toServices":[{"k8sService":{"namespace":namespace,"serviceName":service}}],
        "toPorts":tcp(&[port])}),
    )
}
pub fn sandbox_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
    model_endpoints: &[ModelEndpoint],
    egress_policy: &EgressDefinition,
    docker_mirror: bool,
) -> Result<DynamicObject, CoreError> {
    use contracts::resource::EgressMode;
    let exclusions = excluded_cidrs(facts)?;
    let fqdn = egress_policy.mode == EgressMode::Allowlist
        && egress_policy.rules.iter().any(|rule| rule.fqdn.is_some());
    let mut dns = json!({"toServices":[{"k8sService":{"namespace":facts.dns_namespace,"serviceName":facts.dns_service}}],
        "toPorts":[{"ports":[{"port":"53","protocol":"UDP"},{"port":"53","protocol":"TCP"}]}]});
    if fqdn {
        dns["toPorts"][0]["rules"] = json!({"dns":[{"matchPattern":"*"}]});
    }
    let mut egress = vec![dns];
    match egress_policy.mode {
        EgressMode::Public => {
            if !egress_policy.tcp_ports.is_empty() {
                egress.push(
                    json!({"toCIDRSet":[{"cidr":"0.0.0.0/0","except":exclusions}],
                    "toPorts":tcp(&egress_policy.tcp_ports)}),
                );
            }
            // Platform-declared model endpoints are exempt from the public-internet
            // exclusions; the name must already resolve in deployment settings.
            for rule in &egress_policy.rules {
                if let Some(name) = &rule.platform_model_endpoint {
                    let mut destination = model_destination(name, &rule.ports, model_endpoints)?;
                    destination["toPorts"] = tcp(&rule.ports);
                    egress.push(destination);
                }
            }
        }
        EgressMode::Allowlist => {
            for rule in &egress_policy.rules {
                let destination = match (&rule.fqdn, &rule.cidr, &rule.platform_model_endpoint) {
                    (Some(name), None, None) if name.starts_with("*.") => {
                        json!({"toFQDNs":[{"matchPattern":name}]})
                    }
                    (Some(name), None, None) => json!({"toFQDNs":[{"matchName":name}]}),
                    (None, Some(cidr), None) => {
                        json!({"toCIDRSet":[{"cidr":cidr,"except":exclusions}]})
                    }
                    (None, None, Some(name)) => {
                        model_destination(name, &rule.ports, model_endpoints)?
                    }
                    _ => return Err(CoreError::Invalid("egress rule needs one destination")),
                };
                let mut rule_json = destination;
                rule_json["toPorts"] = tcp(&rule.ports);
                egress.push(rule_json);
            }
        }
        EgressMode::None => {}
    }
    if docker_mirror {
        egress.push(json!({"toServices":[{"k8sService":{"namespace":"lw-registry","serviceName":"docker-mirror"}}],
            "toPorts":tcp(&[5000])}));
    }
    for endpoint in platform_endpoints {
        if endpoint.port == 0 || endpoint.address.is_loopback() || endpoint.address.is_unspecified()
        {
            return Err(CoreError::Invalid("invalid egress endpoint"));
        }
        let prefix = if endpoint.address.is_ipv4() { 32 } else { 128 };
        egress.push(json!({"toCIDR":[format!("{}/{prefix}",endpoint.address)],
            "toPorts":tcp(&[endpoint.port])}));
    }
    dynamic(
        "cilium.io/v2",
        "CiliumNetworkPolicy",
        json!({
            "metadata":{"name":format!("r-{}",resource_id.simple()),"namespace":namespace_name(stage,project_id),
                "labels":project_labels(stage,project_id)},
            "spec":{"endpointSelector":{"matchLabels":{"labweaver.io/resource-id":resource_id.to_string()}},
                "ingress":[],"egress":egress}
        }),
    )
}
const KUBEVIRT_NAMESPACE: &str = "kubevirt";
const VIRT_API_LABEL: &str = "virt-api";
pub fn vm_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
    model_endpoints: &[ModelEndpoint],
    egress_policy: &EgressDefinition,
) -> Result<DynamicObject, CoreError> {
    let mut policy = sandbox_policy(
        stage,
        project_id,
        resource_id,
        facts,
        platform_endpoints,
        model_endpoints,
        egress_policy,
        false,
    )?;
    policy.data["spec"]["ingress"] = json!([{"fromEndpoints":[{"matchLabels":{
            "k8s:io.kubernetes.pod.namespace":KUBEVIRT_NAMESPACE,
            "kubevirt.io":VIRT_API_LABEL}}],
        "toPorts":tcp(&[crate::console::TUNNEL_PORT])}]);
    Ok(policy)
}
