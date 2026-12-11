//! The scheduler selects a device after admission. Check coverage for every
//! eligible product, then bill only the product of the observed allocation.
use super::{MeterAllocation, gpu_meter};
use crate::{Error, container::{AuthorizedProfile, CoreError}, profile, worker::Worker};
use k8s_openapi::api::core::v1::Node;
use kube::{Api, api::ListParams};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(crate) enum Placement<'a> {
    New(&'a Value),
    Existing(Uuid),
}

fn model(device: &str, node: &Node) -> Option<String> {
    let product = match device {
        "nvidia.com/gpu" | "nvidia.com/gpu.shared" => {
            node.metadata.labels.as_ref()?.get("nvidia.com/gpu.product")?.clone()
        }
        // VM passthrough devices use the vendor resource name, as in the
        // node inventory; a host may have different host and guest devices.
        _ => device.strip_prefix("nvidia.com/")?.replace('_', " "),
    };
    (!product.is_empty() && !product.contains(':') && !product.eq_ignore_ascii_case("unknown"))
        .then_some(product)
}

pub(super) async fn observed(worker: &Worker, node: &str, device: &str) -> Option<String> {
    let nodes: Api<Node> = Api::all(worker.kube.clone());
    let host = nodes.get(node).await.ok()?;
    model(device, &host)
}

pub(crate) async fn candidates(
    worker: &Worker,
    kind: &str,
    spec: &Value,
    placement: Placement<'_>,
) -> Result<Vec<MeterAllocation>, Error> {
    let stored: Value;
    let plan = match placement {
        Placement::New(plan) => plan,
        Placement::Existing(id) => {
            stored = sqlx::query_scalar(
                "SELECT plan FROM resource.resource_locations WHERE resource_id=$1 AND cluster_id=$2 \
                 AND ($3::uuid IS NULL OR project_id=$3)",
            )
            .bind(id)
            .bind(worker.cluster_id)
            .bind(worker.project_scope)
            .fetch_one(&worker.store.pool)
            .await?;
            &stored
        }
    };
    let (selector, device, cpu, memory): (BTreeMap<String, String>, &str, u64, u64) = if kind == "vm" {
        let bindings = &plan["plan"]["bindings"];
        let device = bindings["device"][1].as_str()
            .ok_or_else(|| Error::capability("Missing VM passthrough device"))?;
        (BTreeMap::deserialize(&bindings["node_selector"])?, device,
         spec["cpu"].as_u64().unwrap_or_default() * 1000,
         spec["memory"].as_str().and_then(profile::memory_bytes).unwrap_or_default())
    } else {
        let profile = AuthorizedProfile::deserialize(&plan["profile"])?;
        let gpu = profile.gpu.ok_or_else(|| Error::capability("Missing authorized GPU profile"))?;
        (profile.node_selector(), profile::gpu_resource(gpu.mode),
         profile::cpu_millis(&profile.cpu).unwrap_or_default(),
         profile::memory_bytes(&profile.memory).unwrap_or_default())
    };
    let gpu = &spec["gpu"];
    let mode = gpu["mode"].as_str().ok_or_else(|| Error::invalid("GPU mode missing"))?;
    let count = gpu["count"].as_u64().ok_or_else(|| Error::invalid("GPU count missing"))?;
    let nodes: Api<Node> = Api::all(worker.kube.clone());
    let mut products = BTreeSet::new();
    for node in nodes.list(&ListParams::default()).await.map_err(CoreError::from)?.items {
        let facts = profile::NodeFacts::from_node(&node);
        if !facts.ready || node.spec.as_ref().is_some_and(|s| s.unschedulable == Some(true))
            || !selector.iter().all(|(k, v)| facts.labels.get(k) == Some(v))
            || facts.allocatable.get(device).copied().unwrap_or(0) < count
            || facts.allocatable.get("cpu").copied().unwrap_or(0) < cpu
            || facts.allocatable.get("memory").copied().unwrap_or(0) < memory
        {
            continue;
        }
        if mode == "exclusive" && (facts.labels.get(crate::nodes::GPU_CONFIG_LABEL)
            .is_some_and(|config| config.starts_with("time-slice-"))
            || facts.labels.get("nvidia.com/gpu.sharing-strategy").is_some_and(|v| v == "time-slicing")
            || facts.labels.get("nvidia.com/gpu.replicas").and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|count| count > 1))
        {
            return Err(Error::capability("A shared GPU cannot be priced as an exclusive device"));
        }
        let product = model(device, &node).ok_or_else(|| Error::new(
            http::StatusCode::CONFLICT, "rate_missing",
            format!("Cannot identify gpu_hour / gpu:{mode} product on an eligible node"),
        ))?;
        products.insert(product);
    }
    if products.is_empty() {
        return Err(Error::capability("No schedulable GPU matches the authorized placement"));
    }
    Ok(products.iter().map(|model| gpu_meter(mode, model, count)).collect())
}
