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
        "49.52.27.0/24",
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

pub(crate) fn api_resource(api_version: &str, kind: &str) -> ApiResource {
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    ApiResource::from_gvk(&GroupVersionKind::gvk(group, version, kind))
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
            "defaultRequest":{"cpu":"1","memory":"2Gi","ephemeral-storage":"1Gi"}}]}}),
        )?,
        dynamic(
            "networking.k8s.io/v1",
            "NetworkPolicy",
            json!({"metadata":{"name":"default-deny","namespace":name,"labels":labels},
            "spec":{"podSelector":{},"policyTypes":["Ingress","Egress"],"ingress":[],"egress":[]}}),
        )?,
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

/// Per-resource selector prevents one resource's egress leaking to another
/// session in the same project namespace. Platform endpoints come from trusted
/// deployment configuration, never from a resource's user spec.
pub fn sandbox_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
) -> Result<DynamicObject, CoreError> {
    let exclusions = excluded_cidrs(facts)?;
    let mut egress = vec![
        json!({"toServices":[{"k8sService":{"namespace":facts.dns_namespace,"serviceName":facts.dns_service}}],
            "toPorts":[{"ports":[{"port":"53","protocol":"UDP"},{"port":"53","protocol":"TCP"}]}]}),
        json!({"toCIDRSet":[{"cidr":"0.0.0.0/0","except":exclusions}],
            "toPorts":[{"ports":[{"port":"80","protocol":"TCP"},{"port":"443","protocol":"TCP"}]}]}),
    ];
    for endpoint in platform_endpoints {
        if endpoint.port == 0 || endpoint.address.is_loopback() || endpoint.address.is_unspecified()
        {
            return Err(CoreError::Invalid("invalid egress endpoint"));
        }
        let prefix = if endpoint.address.is_ipv4() { 32 } else { 128 };
        egress.push(json!({"toCIDR":[format!("{}/{prefix}",endpoint.address)],
            "toPorts":[{"ports":[{"port":endpoint.port.to_string(),"protocol":"TCP"}]}]}));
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_egress_excludes_all_cluster_facts() -> Result<(), CoreError> {
        let facts = ClusterNetworkFacts {
            pod_cidrs: vec!["10.244.0.0/16".into(), "10.0.0.0/8".into()],
            service_cidrs: vec!["10.96.0.0/12".into()],
            node_cidrs: vec!["49.52.27.0/24".into()],
            dns_namespace: "kube-system".into(),
            dns_service: "kube-dns".into(),
        };
        let excluded = excluded_cidrs(&facts)?;
        for cidr in [
            "10.244.0.0/16",
            "10.96.0.0/12",
            "10.0.0.0/8",
            "49.52.27.0/24",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.168.0.0/16",
        ] {
            assert!(excluded.iter().any(|value| value == cidr));
        }
        let policy = sandbox_policy(Stage::Dev, Uuid::nil(), Uuid::nil(), &facts, &[])?;
        assert_eq!(
            policy.data["spec"]["egress"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(policy.data["spec"]["ingress"], json!([]));
        let endpoint = PlatformEndpoint {
            address: "49.52.27.63"
                .parse()
                .map_err(|_| CoreError::Invalid("test address"))?,
            port: 9000,
        };
        let with_platform =
            sandbox_policy(Stage::Dev, Uuid::nil(), Uuid::nil(), &facts, &[endpoint])?;
        assert_eq!(
            with_platform.data["spec"]["egress"]
                .as_array()
                .map(Vec::len),
            Some(3)
        );
        assert_eq!(
            with_platform.data["spec"]["egress"][2]["toCIDR"],
            json!(["49.52.27.63/32"])
        );
        assert_eq!(
            policy.data["spec"]["endpointSelector"]["matchLabels"]["labweaver.io/resource-id"],
            Uuid::nil().to_string()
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
