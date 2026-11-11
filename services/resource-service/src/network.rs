//! Project isolation. CIDRs are deployment facts, never inferred from a request.
//!
//! The default policy has no ingress allowance (including same-namespace peers).
//! Profile exceptions are separate, narrow egress rules; they do not relax the
//! public-internet CIDR exclusions. Live Cilium enforcement needs cluster testing.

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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressEndpoint {
    pub address: IpAddr,
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectLimits {
    pub cpu: String,
    pub memory: String,
    pub storage: String,
    pub pods: u32,
    pub claims: u32,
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
    Ok(vec![
        dynamic(
            "v1",
            "Namespace",
            json!({"metadata":{"name":name,"labels":{
                "labweaver.io/stage":stage.as_str(),"labweaver.io/project-id":project_id,
                "pod-security.kubernetes.io/enforce":"baseline",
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
            "requests.memory":limits.memory,"limits.memory":limits.memory,"requests.storage":limits.storage,
            "pods":limits.pods.to_string(),"persistentvolumeclaims":limits.claims.to_string()}}}),
        )?,
        dynamic(
            "v1",
            "LimitRange",
            json!({"metadata":{"name":"project","namespace":name,"labels":labels},
            "spec":{"limits":[{"type":"Container","default":{"cpu":"1","memory":"2Gi"},
            "defaultRequest":{"cpu":"1","memory":"2Gi"}}]}}),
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

/// Per-resource selector prevents one profile's exceptions leaking to another
/// session in the same project namespace. Endpoints must come from trusted
/// platform/profile configuration, not the resource's user spec.
pub fn sandbox_policy(
    stage: Stage,
    project_id: Uuid,
    resource_id: Uuid,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[EgressEndpoint],
    profile_exceptions: &[EgressEndpoint],
) -> Result<DynamicObject, CoreError> {
    let exclusions = excluded_cidrs(facts)?;
    let mut egress = vec![
        json!({"toServices":[{"k8sService":{"namespace":facts.dns_namespace,"serviceName":facts.dns_service}}],
            "toPorts":[{"ports":[{"port":"53","protocol":"UDP"},{"port":"53","protocol":"TCP"}]}]}),
        json!({"toCIDRSet":[{"cidr":"0.0.0.0/0","except":exclusions}],
            "toPorts":[{"ports":[{"port":"80","protocol":"TCP"},{"port":"443","protocol":"TCP"}]}]}),
    ];
    for endpoint in platform_endpoints.iter().chain(profile_exceptions) {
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
        let policy = sandbox_policy(Stage::Dev, Uuid::nil(), Uuid::nil(), &facts, &[], &[])?;
        assert_eq!(
            policy.data["spec"]["egress"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(policy.data["spec"]["ingress"], json!([]));
        let exception = EgressEndpoint {
            address: "49.52.27.63"
                .parse()
                .map_err(|_| CoreError::Invalid("test address"))?,
            port: 11434,
        };
        let opted_in = sandbox_policy(
            Stage::Dev,
            Uuid::nil(),
            Uuid::nil(),
            &facts,
            &[],
            &[exception],
        )?;
        assert_eq!(
            opted_in.data["spec"]["egress"].as_array().map(Vec::len),
            Some(3)
        );
        assert_eq!(
            opted_in.data["spec"]["egress"][2]["toCIDR"],
            json!(["49.52.27.63/32"])
        );
        assert_eq!(
            policy.data["spec"]["endpointSelector"]["matchLabels"]["labweaver.io/resource-id"],
            Uuid::nil().to_string()
        );
        let bootstrap = project_objects(
            Stage::Test,
            Uuid::nil(),
            &ProjectLimits {
                cpu: "4".into(),
                memory: "8Gi".into(),
                storage: "20Gi".into(),
                pods: 4,
                claims: 4,
            },
            "resource-worker",
        )?;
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
        assert_eq!(bootstrap[3].data["spec"]["podSelector"], json!({}));
        assert_eq!(bootstrap[3].data["spec"]["egress"], json!([]));
        Ok(())
    }
}
