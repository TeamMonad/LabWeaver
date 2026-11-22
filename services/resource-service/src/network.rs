//! Project isolation. CIDRs are deployment facts, never inferred from a request.
//!
//! The default policy has no ingress allowance (including same-namespace peers).
//! Egress is compiled from named, administrator-owned policies; no policy relaxes
//! the public-internet CIDR exclusions. Live Cilium enforcement needs cluster testing.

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
    pub dns_namespace: String,
    pub dns_service: String,
}

/// Trusted platform service reachable from every resource regardless of policy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformEndpoint {
    pub address: IpAddr,
    pub port: u16,
}

/// Effective per-project limits (deployment default or administrator override).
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

/// Project `LimitRange` requests for containers that declare none. Kueue and the
/// Pod admission both apply them, so task admission arithmetic must too.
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

/// Includes both kubeadm's intended Pod CIDR and Cilium's actual IPAM pool.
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
        // IPv6 is default-denied: no IPv6 public allowance is rendered.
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

/// Dynamic API descriptor. kube derives plurals by lowercasing the kind, which
/// is wrong for Multus: its CRD plural is `network-attachment-definitions`, and
/// the derived `networkattachmentdefinitions` is forbidden (not 404) under the
/// worker's per-resource RBAC, so every NAD read/write failed as unavailable.
pub(crate) fn api_resource(api_version: &str, kind: &str) -> ApiResource {
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    let gvk = GroupVersionKind::gvk(group, version, kind);
    if group == "k8s.cni.cncf.io" && kind == "NetworkAttachmentDefinition" {
        ApiResource::from_gvk_with_plural(&gvk, "network-attachment-definitions")
    } else {
        ApiResource::from_gvk(&gvk)
    }
}

/// Bootstrap these objects before applying any compute. The caller supplies
/// stage-authorized limits; no user-provided namespace or RBAC is accepted.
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
            "requests.ephemeral-storage":storage,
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
        // Kueue queue for this project's task Jobs (ClusterQueue lw-<stage>-tasks).
        project_local_queue(stage, project_id)?,
    ])
}

/// Provision once alongside project quota/policy, before queued Jobs. All task
/// classes use this one project queue so Kueue maintains project FIFO ordering.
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

/// Administrator-owned egress policy content as compiled into a resource's CNP.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EgressDefinition {
    pub mode: contracts::resource::EgressMode,
    pub tcp_ports: Vec<u16>,
    pub rules: Vec<contracts::resource::EgressRule>,
}
impl EgressDefinition {
    /// Used only to enumerate object names for cleanup; never applied.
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

/// Egress to the stage's internal S3 transfer endpoint (`<svc>.<ns>.svc[...]`), the
/// only platform service a task's own input/output transfer containers reach.
/// Those containers share the Pod's identity with user code, which holds no S3
/// credential: only the attempt's presigned capabilities are usable there.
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

/// Per-resource selector prevents one resource's egress leaking to another
/// session in the same project namespace. DNS and platform endpoints come from
/// trusted deployment configuration; everything else from the named policy, which
/// the API validated (public CIDRs only, outside every cluster exclusion).
pub fn sandbox_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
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
        // toFQDNs only matches names resolved through Cilium's DNS proxy.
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
        }
        EgressMode::Allowlist => {
            for rule in &egress_policy.rules {
                let destination = match (&rule.fqdn, &rule.cidr) {
                    (Some(name), None) if name.starts_with("*.") => {
                        json!({"toFQDNs":[{"matchPattern":name}]})
                    }
                    (Some(name), None) => json!({"toFQDNs":[{"matchName":name}]}),
                    (None, Some(cidr)) => {
                        json!({"toCIDRSet":[{"cidr":cidr,"except":exclusions}]})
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

/// `KubeVirt` namespace and virt-api Pod label (virt-operator managed).
const KUBEVIRT_NAMESPACE: &str = "kubevirt";
const VIRT_API_LABEL: &str = "virt-api";

/// A VM's CNP: the egress of `sandbox_policy` and exactly one ingress rule.
/// virt-api serves the VMI `portforward/22/tcp` subresource (SSH tunnels) by
/// dialing the virt-launcher Pod IP itself, so only virt-api may reach TCP 22.
/// Same-namespace and world ingress stay denied; containers and tasks keep none.
pub fn vm_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
    egress_policy: &EgressDefinition,
) -> Result<DynamicObject, CoreError> {
    let mut policy = sandbox_policy(
        stage,
        project_id,
        resource_id,
        facts,
        platform_endpoints,
        egress_policy,
        false,
    )?;
    policy.data["spec"]["ingress"] = json!([{"fromEndpoints":[{"matchLabels":{
            "k8s:io.kubernetes.pod.namespace":KUBEVIRT_NAMESPACE,
            "kubevirt.io":VIRT_API_LABEL}}],
        "toPorts":tcp(&[crate::console::TUNNEL_PORT])}]);
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::resource::{EgressMode, EgressRule};
    #[test]
    fn only_vm_policies_admit_virt_api_tunnel_ingress() -> Result<(), CoreError> {
        let egress = EgressDefinition::none();
        let container = sandbox_policy(
            Stage::Dev,
            Uuid::nil(),
            Uuid::nil(),
            &facts(),
            &[],
            &egress,
            false,
        )?;
        assert_eq!(container.data["spec"]["ingress"], json!([]));
        let vm = vm_policy(Stage::Dev, Uuid::nil(), Uuid::nil(), &facts(), &[], &egress)?;
        assert_eq!(
            vm.data["spec"]["ingress"],
            json!([{"fromEndpoints":[{"matchLabels":{
                    "k8s:io.kubernetes.pod.namespace":"kubevirt","kubevirt.io":"virt-api"}}],
                "toPorts":[{"ports":[{"port":"22","protocol":"TCP"}]}]}])
        );
        assert_eq!(vm.data["spec"]["egress"], container.data["spec"]["egress"]);
        Ok(())
    }
    fn facts() -> ClusterNetworkFacts {
        ClusterNetworkFacts {
            pod_cidrs: vec!["10.244.0.0/16".into(), "10.0.0.0/8".into()],
            service_cidrs: vec!["10.96.0.0/12".into()],
            node_cidrs: vec!["203.0.113.0/24".into()],
            dns_namespace: "kube-system".into(),
            dns_service: "kube-dns".into(),
        }
    }
    #[test]
    fn transfer_egress_targets_only_the_in_cluster_s3_service() -> Result<(), CoreError> {
        let url = |s: &str| s.parse::<url::Url>().map_err(|_| CoreError::Invalid("url"));
        assert_eq!(
            transfer_egress(&url("https://minio.lw-dev.svc:9000")?)?,
            json!({"toServices":[{"k8sService":{"namespace":"lw-dev","serviceName":"minio"}}],
                "toPorts":[{"ports":[{"port":"9000","protocol":"TCP"}]}]})
        );
        let full = transfer_egress(&url("https://minio.lw-dev.svc.cluster.local/")?)?;
        assert_eq!(full["toPorts"][0]["ports"][0]["port"], "443");
        for outside in ["https://s3.example.com:9000", "https://10.0.0.1:9000"] {
            assert!(transfer_egress(&url(outside)?).is_err());
        }
        Ok(())
    }
    #[test]
    fn api_resource_uses_crd_plurals() {
        assert_eq!(
            api_resource("k8s.cni.cncf.io/v1", "NetworkAttachmentDefinition").plural,
            "network-attachment-definitions"
        );
        assert_eq!(api_resource("kubeovn.io/v1", "Subnet").plural, "subnets");
        assert_eq!(api_resource("kubeovn.io/v1", "Vpc").plural, "vpcs");
    }
    #[test]
    fn public_egress_excludes_all_cluster_facts() -> Result<(), CoreError> {
        let facts = facts();
        let excluded = excluded_cidrs(&facts)?;
        for cidr in [
            "10.244.0.0/16",
            "10.96.0.0/12",
            "10.0.0.0/8",
            "203.0.113.0/24",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.168.0.0/16",
        ] {
            assert!(excluded.iter().any(|value| value == cidr));
        }
        let public = EgressDefinition {
            mode: EgressMode::Public,
            tcp_ports: vec![80, 443],
            rules: Vec::new(),
        };
        let policy = sandbox_policy(
            Stage::Dev,
            Uuid::nil(),
            Uuid::nil(),
            &facts,
            &[],
            &public,
            false,
        )?;
        let egress = &policy.data["spec"]["egress"];
        assert_eq!(egress.as_array().map(Vec::len), Some(2));
        assert_eq!(egress[1]["toCIDRSet"][0]["except"], json!(excluded));
        assert_eq!(policy.data["spec"]["ingress"], json!([]));
        assert!(
            egress[0]["toPorts"][0].get("rules").is_none(),
            "no DNS proxy without FQDN rules"
        );
        let endpoint = PlatformEndpoint {
            address: "203.0.113.10"
                .parse()
                .map_err(|_| CoreError::Invalid("test address"))?,
            port: 9000,
        };
        let offline = sandbox_policy(
            Stage::Dev,
            Uuid::nil(),
            Uuid::nil(),
            &facts,
            &[endpoint],
            &EgressDefinition::none(),
            true,
        )?;
        let egress = &offline.data["spec"]["egress"];
        assert_eq!(
            egress.as_array().map(Vec::len),
            Some(3),
            "DNS + mirror + platform"
        );
        assert_eq!(
            egress[1]["toServices"][0]["k8sService"]["serviceName"],
            "docker-mirror"
        );
        assert_eq!(egress[2]["toCIDR"], json!(["203.0.113.10/32"]));
        assert_eq!(
            policy.data["spec"]["endpointSelector"]["matchLabels"]["labweaver.io/resource-id"],
            Uuid::nil().to_string()
        );
        Ok(())
    }
    #[test]
    fn allowlist_compiles_fqdn_and_cidr_rules_only() -> Result<(), CoreError> {
        let facts = facts();
        let allowlist = EgressDefinition {
            mode: EgressMode::Allowlist,
            tcp_ports: Vec::new(),
            rules: vec![
                EgressRule {
                    fqdn: Some("pypi.org".into()),
                    cidr: None,
                    ports: vec![443],
                },
                EgressRule {
                    fqdn: Some("*.example.org".into()),
                    cidr: None,
                    ports: vec![443],
                },
                EgressRule {
                    fqdn: None,
                    cidr: Some("8.8.8.0/24".into()),
                    ports: vec![53, 853],
                },
            ],
        };
        let compiled = sandbox_policy(
            Stage::Dev,
            Uuid::nil(),
            Uuid::nil(),
            &facts,
            &[],
            &allowlist,
            false,
        )?;
        let egress = &compiled.data["spec"]["egress"];
        assert_eq!(
            egress[0]["toPorts"][0]["rules"]["dns"],
            json!([{"matchPattern":"*"}])
        );
        assert_eq!(egress[1]["toFQDNs"], json!([{"matchName":"pypi.org"}]));
        assert_eq!(
            egress[2]["toFQDNs"],
            json!([{"matchPattern":"*.example.org"}])
        );
        assert_eq!(egress[3]["toCIDRSet"][0]["cidr"], "8.8.8.0/24");
        assert_eq!(
            egress[3]["toPorts"][0]["ports"].as_array().map(Vec::len),
            Some(2)
        );
        assert!(
            !compiled.data.to_string().contains("0.0.0.0/0"),
            "allowlist never opens the public internet"
        );
        Ok(())
    }
    #[test]
    fn project_objects_carry_limits_and_psa_level() -> Result<(), CoreError> {
        let mut limits = ProjectLimits {
            cpu: "4".into(),
            memory: "8Gi".into(),
            storage_gib: 50,
            gpu: 0,
            vm_count: 1,
            privileged_containers: false,
        };
        let bootstrap = project_objects(Stage::Test, Uuid::nil(), &limits, "resource-worker")?;
        assert_eq!(
            bootstrap[0].metadata.name.as_deref(),
            Some("lw-test-p-00000000000000000000000000000000")
        );
        assert_eq!(
            bootstrap[0]
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get("pod-security.kubernetes.io/enforce"))
                .map(String::as_str),
            Some("baseline")
        );
        let quota = &bootstrap[2].data["spec"]["hard"];
        assert_eq!(quota["requests.nvidia.com/gpu"], "0");
        assert_eq!(quota["requests.nvidia.com/gpu.shared"], "0");
        assert_eq!(quota["requests.ephemeral-storage"], "50Gi");
        assert_eq!(quota["count/virtualmachines.kubevirt.io"], "1");
        assert_eq!(bootstrap[4].data["spec"]["podSelector"], json!({}));
        assert_eq!(bootstrap[4].data["spec"]["egress"], json!([]));
        let label = |objects: &[DynamicObject], key: &str| {
            objects[0]
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(key).cloned())
        };
        assert_eq!(
            label(&bootstrap, "labweaver.io/privileged-containers").as_deref(),
            Some("false")
        );
        limits.privileged_containers = true;
        let privileged = project_objects(Stage::Test, Uuid::nil(), &limits, "resource-worker")?;
        assert_eq!(
            label(&privileged, "pod-security.kubernetes.io/enforce").as_deref(),
            Some("privileged")
        );
        assert_eq!(
            label(&privileged, "pod-security.kubernetes.io/warn").as_deref(),
            Some("baseline")
        );
        assert_eq!(
            label(&privileged, "labweaver.io/privileged-containers").as_deref(),
            Some("true")
        );
        Ok(())
    }
}
