use crate::{
    Error,
    api::{ApiState, MutationJson, if_match},
    container::CoreError,
    identity::Actor,
    settings::Platform,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use contracts::names;
use contracts::resource::{
    AdminNode, AdminNodeList, GpuHolder, NodeGpu, NodeGpuMode, NodeGroup, NodeGroupGpu,
    NodeGroupList, QuantityUsage, RawfileUsage, UpdateNode,
};
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::{
    Api,
    api::{ListParams, Patch, PatchParams},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
pub const GROUP_LABEL: &str = "labweaver.io/node-group";
pub const GPU_CONFIG_LABEL: &str = "nvidia.com/device-plugin.config";
const GPU: &str = "nvidia.com/gpu";
const GPU_SHARED: &str = "nvidia.com/gpu.shared";
const GPU_CONFIGS: [&str; 6] = [
    "exclusive",
    "time-slice-2",
    "time-slice-4",
    "time-slice-8",
    "time-slice-10",
    "time-slice-16",
];
#[must_use]
pub fn milli(quantity: &str) -> Option<u128> {
    let split = quantity
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(quantity.len());
    let (number, suffix) = quantity.split_at(split);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() && fraction.is_empty() || fraction.len() > 9 {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let mantissa: u128 = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    let (numerator, denominator): (u128, u128) = match suffix {
        "" => (1, 1),
        "n" => (1, 1_000_000_000),
        "u" => (1, 1_000_000),
        "m" => (1, 1_000),
        "k" => (1_000, 1),
        "M" => (1_000_000, 1),
        "G" => (1_000_000_000, 1),
        "T" => (1_000_000_000_000, 1),
        "P" => (1_000_000_000_000_000, 1),
        "Ki" => (1 << 10, 1),
        "Mi" => (1 << 20, 1),
        "Gi" => (1 << 30, 1),
        "Ti" => (1 << 40, 1),
        "Pi" => (1 << 50, 1),
        exponent if exponent.starts_with(['e', 'E']) => {
            (10_u128.checked_pow(exponent[1..].parse().ok()?)?, 1)
        }
        _ => return None,
    };
    let scale = 10_u128.pow(u32::try_from(fraction.len()).ok()?);
    let nano = mantissa
        .checked_mul(1_000_000_000)?
        .checked_mul(numerator)?
        / denominator
        / scale;
    Some(nano.div_ceil(1_000_000))
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PodFacts {
    pub node: String,
    pub namespace: String,
    pub name: String,
    pub stage: Option<String>,
    pub resource_id: Option<Uuid>,
    pub requests: BTreeMap<String, u128>,
}
fn add(
    target: &mut BTreeMap<String, u128>,
    quantities: Option<&BTreeMap<String, k8s_openapi::apimachinery::pkg::api::resource::Quantity>>,
) {
    for (name, quantity) in quantities.into_iter().flatten() {
        *target.entry(name.clone()).or_default() += milli(&quantity.0).unwrap_or(0);
    }
}
#[must_use]
pub fn pod_facts(pod: &Pod) -> Option<PodFacts> {
    let spec = pod.spec.as_ref()?;
    let node = spec.node_name.clone()?;
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    if matches!(phase, Some("Succeeded" | "Failed")) {
        return None;
    }
    let mut requests = BTreeMap::new();
    for container in &spec.containers {
        add(
            &mut requests,
            container
                .resources
                .as_ref()
                .and_then(|r| r.requests.as_ref()),
        );
    }
    for init in spec.init_containers.iter().flatten() {
        let mut one = BTreeMap::new();
        add(
            &mut one,
            init.resources.as_ref().and_then(|r| r.requests.as_ref()),
        );
        for (name, value) in one {
            let entry = requests.entry(name).or_default();
            *entry = (*entry).max(value);
        }
    }
    add(&mut requests, spec.overhead.as_ref());
    let namespace = pod.metadata.namespace.clone().unwrap_or_default();
    let labels = pod.metadata.labels.clone().unwrap_or_default();
    let stage = labels.get("labweaver.io/stage").cloned().or_else(|| {
        namespace
            .strip_prefix("lw-")
            .and_then(|rest| rest.split('-').next())
            .filter(|s| ["dev", "test", "prod"].contains(s))
            .map(str::to_owned)
    });
    Some(PodFacts {
        node,
        namespace,
        name: pod.metadata.name.clone().unwrap_or_default(),
        stage,
        resource_id: labels
            .get("labweaver.io/resource-id")
            .and_then(|v| v.parse().ok()),
        requests,
    })
}
fn allocatable(node: &Node) -> BTreeMap<String, String> {
    node.status
        .as_ref()
        .and_then(|s| s.allocatable.as_ref())
        .map(|a| a.iter().map(|(k, v)| (k.clone(), v.0.clone())).collect())
        .unwrap_or_default()
}
fn count(value: Option<&String>) -> u64 {
    value
        .and_then(|v| milli(v))
        .map_or(0, |m| u64::try_from(m / 1000).unwrap_or(u64::MAX))
}
#[must_use]
pub fn gpu_rows(node: &Node, pods: Option<&[PodFacts]>) -> Vec<NodeGpu> {
    let name = node.metadata.name.clone().unwrap_or_default();
    let labels = node.metadata.labels.clone().unwrap_or_default();
    let allocatable = allocatable(node);
    let row = |model: String, mode: NodeGpuMode, config: Option<String>, resource: &str| {
        let on_node: Option<Vec<&PodFacts>> = pods.map(|pods| {
            pods.iter()
                .filter(|p| p.node == name && p.requests.get(resource).is_some_and(|q| *q > 0))
                .collect()
        });
        NodeGpu {
            model,
            mode,
            config,
            resource_name: resource.to_owned(),
            allocatable: count(allocatable.get(resource)),
            allocated: on_node.as_ref().map(|pods| {
                pods.iter()
                    .map(|p| u64::try_from(p.requests[resource] / 1000).unwrap_or(u64::MAX))
                    .sum()
            }),
            holders: on_node.map(|pods| {
                pods.into_iter()
                    .map(|p| GpuHolder {
                        stage: p.stage.clone(),
                        namespace: p.namespace.clone(),
                        pod: p.name.clone(),
                        resource_id: p.resource_id,
                    })
                    .collect()
            }),
        }
    };
    let mut rows = Vec::new();
    let config = labels.get(GPU_CONFIG_LABEL).cloned();
    if config.is_some() || allocatable.contains_key(GPU) || allocatable.contains_key(GPU_SHARED) {
        let shared = config
            .as_deref()
            .is_some_and(|c| c.starts_with("time-slice-"));
        let model = labels
            .get("nvidia.com/gpu.product")
            .cloned()
            .unwrap_or_else(|| "nvidia".into());
        rows.push(if shared {
            row(model, NodeGpuMode::TimeSlice, config, GPU_SHARED)
        } else {
            row(model, NodeGpuMode::Exclusive, config, GPU)
        });
    }
    for (resource, value) in &allocatable {
        let Some(model) = resource.strip_prefix("nvidia.com/") else {
            continue;
        };
        if [GPU, GPU_SHARED].contains(&resource.as_str())
            || model.starts_with("mig-")
            || model.starts_with("gpu.")
            || count(Some(value)) == 0
        {
            continue;
        }
        rows.push(row(
            model.replace('_', " "),
            NodeGpuMode::VmPassthrough,
            None,
            resource,
        ));
    }
    rows
}
fn ready(node: &Node) -> bool {
    node.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
}
fn internal_ips(node: &Node) -> Vec<String> {
    node.status
        .as_ref()
        .and_then(|s| s.addresses.as_ref())
        .map(|a| {
            a.iter()
                .filter(|a| a.type_ == "InternalIP")
                .map(|a| a.address.clone())
                .collect()
        })
        .unwrap_or_default()
}
#[must_use]
pub fn admin_node(
    node: &Node,
    pods: Option<&[PodFacts]>,
    rawfile: Option<u64>,
    platform: &Platform,
) -> AdminNode {
    let name = node.metadata.name.clone().unwrap_or_default();
    let labels = node.metadata.labels.clone().unwrap_or_default();
    let allocatable = allocatable(node);
    let requested = |resource: &str| {
        pods.map(|pods| {
            pods.iter()
                .filter(|p| p.node == name)
                .map(|p| p.requests.get(resource).copied().unwrap_or(0))
                .sum::<u128>()
        })
    };
    AdminNode {
        node_group: labels.get(GROUP_LABEL).cloned(),
        ready: ready(node),
        cpu: QuantityUsage {
            allocatable: allocatable.get("cpu").cloned().unwrap_or_default(),
            requested: requested("cpu").map(|m| format!("{m}m")),
        },
        memory: QuantityUsage {
            allocatable: allocatable.get("memory").cloned().unwrap_or_default(),
            requested: requested("memory").map(|m| (m / 1000).to_string()),
        },
        rawfile: RawfileUsage {
            remaining_bytes: rawfile,
        },
        egress_direct: labels.get("labweaver.io/egress-direct").map(String::as_str) == Some("true"),
        gpu: gpu_rows(node, pods),
        admin_stage: platform.node_admin_stage.map(|s| s.as_str().to_owned()),
        resource_version: node.metadata.resource_version.clone().unwrap_or_default(),
        name,
    }
}
#[must_use]
pub fn rawfile_by_node(response: &Value, nodes: &[(String, Vec<String>)]) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for sample in response["data"]["result"].as_array().into_iter().flatten() {
        let labels = &sample["metric"];
        let Some(value) = sample["value"][1]
            .as_str()
            .and_then(|v| v.parse::<f64>().ok())
        else {
            continue;
        };
        let candidates: Vec<String> = ["node", "nodename", "instance"]
            .iter()
            .filter_map(|key| labels[*key].as_str())
            .map(|v| v.rsplit_once(':').map_or(v, |(host, _)| host).to_owned())
            .collect();
        let matched = nodes
            .iter()
            .find(|(name, ips)| candidates.iter().any(|c| c == name || ips.contains(c)));
        if let Some((name, _)) = matched {
            let bytes = value.max(0.0) as u64;
            *out.entry(name.clone()).or_insert(0) += bytes;
        }
    }
    out
}
async fn rawfile(platform: &Platform, nodes: &[Node]) -> BTreeMap<String, u64> {
    let Some(value) = crate::prometheus::query(
        &platform.prometheus_base,
        "rawfile_pool_remaining_capacity_bytes",
    )
    .await
    else {
        return BTreeMap::new();
    };
    let names: Vec<(String, Vec<String>)> = nodes
        .iter()
        .map(|n| (n.metadata.name.clone().unwrap_or_default(), internal_ips(n)))
        .collect();
    rawfile_by_node(&value, &names)
}
async fn list_pods(kube: &kube::Client, node: Option<&str>) -> Result<Vec<PodFacts>, Error> {
    let fields = node.map_or_else(
        || "status.phase!=Succeeded,status.phase!=Failed".to_owned(),
        |node| format!("status.phase!=Succeeded,status.phase!=Failed,spec.nodeName={node}"),
    );
    let pods: Api<Pod> = Api::all(kube.clone());
    Ok(pods
        .list(&ListParams::default().fields(&fields))
        .await
        .map_err(CoreError::from)?
        .items
        .iter()
        .filter_map(pod_facts)
        .collect())
}
fn admin(a: &Actor) -> Result<(), Error> {
    if a.admin {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
pub async fn admin_list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
) -> Result<Json<AdminNodeList>, Error> {
    admin(&a)?;
    let kube = &s.worker.kube;
    let nodes = Api::<Node>::all(kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(CoreError::from)?
        .items;
    let pods = if s.platform.node_admin {
        Some(list_pods(kube, None).await?)
    } else {
        None
    };
    let rawfile = rawfile(&s.platform, &nodes).await;
    let items = nodes
        .iter()
        .map(|node| {
            let name = node.metadata.name.clone().unwrap_or_default();
            admin_node(
                node,
                pods.as_deref(),
                rawfile.get(&name).copied(),
                &s.platform,
            )
        })
        .collect();
    Ok(Json(AdminNodeList {
        items,
        node_admin: s.platform.node_admin,
    }))
}
type Groups = BTreeMap<String, (Vec<String>, BTreeMap<(String, String), (NodeGpuMode, u64)>)>;
#[must_use]
pub fn node_groups(nodes: &[Node]) -> Vec<NodeGroup> {
    let mut groups = Groups::new();
    for node in nodes {
        let labels = node.metadata.labels.clone().unwrap_or_default();
        let Some(group) = labels.get(GROUP_LABEL) else {
            continue;
        };
        let entry = groups.entry(group.clone()).or_default();
        entry.0.push(node.metadata.name.clone().unwrap_or_default());
        for row in gpu_rows(node, None) {
            let mode = serde_json::to_value(row.mode)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            entry.1.entry((row.model, mode)).or_insert((row.mode, 0)).1 += row.allocatable;
        }
    }
    groups
        .into_iter()
        .map(|(name, (mut nodes, gpu))| {
            nodes.sort();
            NodeGroup {
                name,
                nodes,
                gpu: gpu
                    .into_iter()
                    .map(|((model, _), (mode, allocatable))| NodeGroupGpu {
                        model,
                        mode,
                        allocatable,
                    })
                    .collect(),
            }
        })
        .collect()
}
pub async fn groups(
    State(s): State<Arc<ApiState>>,
    Extension(_a): Extension<Actor>,
) -> Result<Json<NodeGroupList>, Error> {
    let nodes = Api::<Node>::all(s.worker.kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(CoreError::from)?
        .items;
    Ok(Json(NodeGroupList {
        items: node_groups(&nodes),
    }))
}
pub fn require_node_admin(platform: &Platform) -> Result<(), Error> {
    if platform.node_admin {
        return Ok(());
    }
    Err(Error::new(
        StatusCode::CONFLICT,
        "node_admin_elsewhere",
        format!(
            "Node administration is held by stage {}",
            platform.node_admin_stage.map_or("(none)", |s| s.as_str())
        ),
    ))
}
pub fn check_update(
    node: &Node,
    pods_on_node: &[PodFacts],
    body: &UpdateNode,
) -> Result<BTreeMap<String, String>, Error> {
    if body.node_group.is_none() && body.gpu_config.is_none() {
        return Err(Error::invalid("nodeGroup or gpuConfig is required"));
    }
    let mut labels = BTreeMap::new();
    if let Some(group) = &body.node_group {
        if !names::node_group(group) {
            return Err(Error::invalid(
                "nodeGroup must be 1-32 lowercase alphanumerics or '-', not starting or ending with '-'",
            ));
        }
        labels.insert(GROUP_LABEL.to_owned(), group.clone());
    }
    if let Some(config) = &body.gpu_config {
        if !GPU_CONFIGS.contains(&config.as_str()) {
            return Err(Error::invalid(
                "gpuConfig must be exclusive or time-slice-{2,4,8,10,16}",
            ));
        }
        let rows = gpu_rows(node, None);
        let plugin = rows.iter().any(|r| r.mode != NodeGpuMode::VmPassthrough);
        if !plugin {
            return Err(if rows.is_empty() {
                Error::unprocessable("invalid_argument", "Node has no device-plugin GPU")
            } else {
                Error::unprocessable("gpu_mode_fixed", "VM passthrough GPUs have a fixed mode")
            });
        }
        let current = node
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(GPU_CONFIG_LABEL))
            .map(String::as_str);
        if current != Some(config.as_str()) {
            let holders: Vec<&PodFacts> = pods_on_node
                .iter()
                .filter(|p| {
                    p.requests
                        .iter()
                        .any(|(name, q)| name.starts_with(GPU) && *q > 0)
                })
                .collect();
            if !holders.is_empty() {
                return Err(Error::new(
                    StatusCode::CONFLICT,
                    "gpu_in_use",
                    "Pods using this node's GPUs must be removed before switching mode",
                )
                .with_references(
                    holders
                        .into_iter()
                        .map(|p| ("pod".to_owned(), format!("{}/{}", p.namespace, p.name))),
                ));
            }
            labels.insert(GPU_CONFIG_LABEL.to_owned(), config.clone());
        }
    }
    Ok(labels)
}
async fn update_node(
    s: &ApiState,
    name: &str,
    expected: &str,
    body: &UpdateNode,
) -> Result<AdminNode, Error> {
    let kube = &s.worker.kube;
    let nodes: Api<Node> = Api::all(kube.clone());
    let node = nodes
        .get_opt(name)
        .await
        .map_err(CoreError::from)?
        .ok_or_else(Error::not_found)?;
    if node.metadata.resource_version.as_deref() != Some(expected) {
        return Err(Error::conflict("If-Match resourceVersion is stale"));
    }
    let pods = list_pods(kube, Some(name)).await?;
    let labels = check_update(&node, &pods, body)?;
    let patch = json!({"metadata":{"resourceVersion":expected,"labels":labels}});
    let patched = match nodes
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        Ok(node) => node,
        Err(kube::Error::Api(e)) if e.code == 409 => {
            return Err(Error::conflict("Node changed; reload and retry"));
        }
        Err(e) => return Err(CoreError::from(e).into()),
    };
    Ok(admin_node(&patched, Some(&pods), None, &s.platform))
}
pub async fn admin_update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<UpdateNode>,
) -> Result<Json<AdminNode>, Error> {
    admin(&a)?;
    require_node_admin(&s.platform)?;
    let expected = if_match(&h)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::invalid("If-Match resourceVersion required"))?;
    let result = update_node(&s, &name, expected, &body).await;
    let (status, failure) = match &result {
        Ok(_) => ("succeeded", Value::Null),
        Err(e) => ("failed", json!({"code":e.code,"detail":e.detail})),
    };
    sqlx::query("INSERT INTO resource.admin_operations(id,kind,target,actor,body,status,failure) VALUES($1,'node.update',$2,$3,$4,$5,$6)")
        .bind(Uuid::now_v7())
        .bind(&name)
        .bind(json!({"issuer":a.issuer,"subject":a.subject,"clientId":a.client_id}))
        .bind(&raw)
        .bind(status)
        .bind(if failure.is_null() { None } else { Some(failure) })
        .execute(&s.store.pool)
        .await?;
    result.map(Json)
}
