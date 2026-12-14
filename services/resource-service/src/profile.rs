use crate::{
    Error,
    container::{AuthorizedProfile, USER_RUNTIME_CLASS},
    network::ProjectLimits,
    settings::Platform,
};
use contracts::names;
use contracts::resource::{
    CapabilityState, ContainerProfile, DockerMode, EgressMode, GpuShareMode, ImageCapabilities,
    ImageKind, ImageStatus, VolumeBacking,
};
use http::StatusCode;
use k8s_openapi::api::core::v1::Node;
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;
#[derive(Clone, Debug)]
pub struct ImageFacts {
    pub kind: ImageKind,
    pub status: ImageStatus,
    pub project_id: Option<Uuid>,
    pub digest: Option<String>,
    pub capabilities: Option<ImageCapabilities>,
}
#[derive(Clone, Debug, Default)]
pub struct NodeFacts {
    pub ready: bool,
    pub labels: BTreeMap<String, String>,
    pub allocatable: BTreeMap<String, u64>,
}
impl NodeFacts {
    #[must_use]
    pub fn from_node(node: &Node) -> Self {
        let ready = node
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
        let allocatable = node
            .status
            .as_ref()
            .and_then(|s| s.allocatable.as_ref())
            .map(|a| {
                a.iter()
                    .filter_map(|(k, v)| {
                        let n = match k.as_str() {
                            "cpu" => cpu_millis(&v.0),
                            "memory" => memory_bytes(&v.0),
                            _ => v.0.parse::<u64>().ok(),
                        };
                        n.map(|n| (k.clone(), n))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            ready,
            labels: node.metadata.labels.clone().unwrap_or_default(),
            allocatable,
        }
    }
}
#[must_use]
pub fn valid_quantity(value: &str, memory: bool) -> bool {
    let (digits, suffix) = value.split_at(
        value
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(value.len()),
    );
    let allowed: &[&str] = if memory {
        &["", "Ki", "Mi", "Gi", "Ti"]
    } else {
        &["", "m"]
    };
    !digits.is_empty() && !digits.starts_with('0') && allowed.contains(&suffix)
}
#[test]
fn desktop_budget_includes_overhead_in_billed_memory() -> Result<(), Error> {
    let total = desktop_memory("1536Mi")?;
    assert_eq!(memory_bytes(&total), Some(2560 << 20));
    let spec = serde_json::json!({"desktop":true, "desktopBaseMemory":"1536Mi",
        "profile":{"memory":total,"cpu":"1"}});
    assert!(crate::billing::meters_for("container", &spec).iter().any(|meter|
        meter.meter == "gib_memory_hour" && meter.allocated == "2.500000"));
    assert!(desktop_memory("255Mi").is_err());
    assert!(desktop_memory("18446744073709551615").is_err());
    Ok(())
}
const MIN_CPU_MILLIS: u64 = 100;
const MIN_MEMORY_BYTES: u64 = 256 << 20;

pub(crate) fn desktop_memory(base: &str) -> Result<String, Error> {
    let bytes = memory_bytes(base)
        .filter(|v| valid_quantity(base, true) && *v >= MIN_MEMORY_BYTES)
        .and_then(|v| v.checked_add(1 << 30))
        .filter(|v| i64::try_from(*v).is_ok())
        .ok_or_else(|| Error::invalid("Desktop needs a valid base memory of at least 256Mi"))?;
    Ok(if bytes.is_multiple_of(1 << 20) {
        format!("{}Mi", bytes >> 20)
    } else {
        bytes.to_string()
    })
}
#[must_use]
pub fn cpu_millis(value: &str) -> Option<u64> {
    if let Some(millis) = value.strip_suffix('m') {
        millis.parse().ok()
    } else {
        value.parse::<u64>().ok()?.checked_mul(1000)
    }
}
#[must_use]
pub fn memory_bytes(value: &str) -> Option<u64> {
    let (digits, shift) = [("Ti", 40_u32), ("Gi", 30), ("Mi", 20), ("Ki", 10)]
        .iter()
        .find_map(|(suffix, shift)| value.strip_suffix(suffix).map(|d| (d, *shift)))
        .unwrap_or((value, 0));
    digits.parse::<u64>().ok()?.checked_mul(1_u64 << shift)
}
#[must_use]
pub const fn gpu_resource(mode: GpuShareMode) -> &'static str {
    match mode {
        GpuShareMode::Exclusive => "nvidia.com/gpu",
        GpuShareMode::TimeSlice => "nvidia.com/gpu.shared",
    }
}
pub fn check_profile(
    profile: &ContainerProfile,
    project: Option<(Uuid, &ProjectLimits)>,
    image: Option<&ImageFacts>,
) -> Result<(), Error> {
    if !names::profile_name(&profile.name)
        || !valid_quantity(&profile.cpu, false)
        || !valid_quantity(&profile.memory, true)
        || !(1..=1024).contains(&profile.disk_gib)
        || !(1..=86_400).contains(&profile.max_timeout_seconds)
        || !names::dns_label(&profile.egress_policy)
        || profile
            .node_group
            .as_deref()
            .is_some_and(|g| !names::node_group(g))
    {
        return Err(Error::invalid(
            "profile name, quantities, disk, timeout, policy or node group is invalid",
        ));
    }
    if cpu_millis(&profile.cpu).is_none_or(|cpu| cpu < MIN_CPU_MILLIS)
        || memory_bytes(&profile.memory).is_none_or(|memory| memory < MIN_MEMORY_BYTES)
    {
        let mut error = Error::unprocessable(
            "invalid_argument",
            "cpu must be at least 100m and memory at least 256Mi",
        );
        if cpu_millis(&profile.cpu).is_none_or(|cpu| cpu < MIN_CPU_MILLIS) {
            error = error.with_field("cpu", "at least 100m");
        }
        if memory_bytes(&profile.memory).is_none_or(|memory| memory < MIN_MEMORY_BYTES) {
            error = error.with_field("memory", "at least 256Mi");
        }
        return Err(error);
    }
    if profile.docker_mode == DockerMode::Privileged {
        return Err(Error::capability(
            "Privileged Docker is unavailable on this platform: privileged Pods in a user namespace cannot create container cgroups. Use a VM for workloads that need privileges.",
        ));
    }
    if let Some(gpu) = profile.gpu {
        let valid = match gpu.mode {
            GpuShareMode::Exclusive => (1..=8).contains(&gpu.count),
            GpuShareMode::TimeSlice => gpu.count == 1,
        };
        if !valid {
            return Err(Error::invalid(
                "GPU count must be 1..8 (exclusive) or exactly 1 (time slice)",
            ));
        }
    }
    let image = image
        .filter(|i| {
            i.kind == ImageKind::Container
                && i.status == ImageStatus::Ready
                && i.digest.is_some()
                && i.project_id
                    .is_none_or(|owner| project.is_some_and(|(id, _)| id == owner))
        })
        .ok_or_else(|| {
            Error::unprocessable(
                "invalid_argument",
                "Image is not a ready container image visible to this project",
            )
        })?;
    let capable = |state: Option<CapabilityState>| state == Some(CapabilityState::Ok);
    let caps = image.capabilities.as_ref();
    if profile.sudo && !capable(caps.map(|c| c.sudo)) {
        return Err(Error::unprocessable(
            "image_capability_missing",
            "Image selftest did not report sudo=ok",
        ));
    }
    if profile.docker_mode != DockerMode::None && !capable(caps.map(|c| c.docker)) {
        return Err(Error::unprocessable(
            "image_capability_missing",
            "Image selftest did not report docker=ok",
        ));
    }
    Ok(())
}
pub fn check_placement(
    profile: &ContainerProfile,
    egress: EgressMode,
    runtime_selector: &BTreeMap<String, String>,
    nodes: &[NodeFacts],
) -> Result<bool, Error> {
    let label = |node: &NodeFacts, key: &str, value: &str| {
        node.labels.get(key).map(String::as_str) == Some(value)
    };
    let mut candidates: Vec<&NodeFacts> = nodes
        .iter()
        .filter(|node| {
            node.ready
                && label(node, "labweaver.io/user-runtime", "true")
                && runtime_selector.iter().all(|(k, v)| label(node, k, v))
                && profile
                    .node_group
                    .as_deref()
                    .is_none_or(|g| label(node, "labweaver.io/node-group", g))
        })
        .collect();
    if candidates.is_empty() {
        return Err(Error::capability(
            "No ready user-runtime node in the requested node group",
        ));
    }
    let cpu = cpu_millis(&profile.cpu).unwrap_or(u64::MAX);
    let memory = memory_bytes(&profile.memory).unwrap_or(u64::MAX);
    candidates.retain(|node| {
        node.allocatable.get("cpu").copied().unwrap_or(0) >= cpu
            && node.allocatable.get("memory").copied().unwrap_or(0) >= memory
    });
    if candidates.is_empty() {
        return Err(Error::unprocessable(
            "invalid_argument",
            "No ready node in the node group can fit the requested cpu and memory",
        )
        .with_field("cpu", "no ready node in the node group fits this cpu")
        .with_field("memory", "no ready node in the node group fits this memory"));
    }
    let egress_direct = egress != EgressMode::None;
    if egress_direct {
        candidates.retain(|node| label(node, "labweaver.io/egress-direct", "true"));
        if candidates.is_empty() {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "egress_unavailable",
                "No direct-egress node in the node group for this egress policy",
            ));
        }
    }
    if let Some(gpu) = profile.gpu {
        let resource = gpu_resource(gpu.mode);
        candidates.retain(|node| {
            label(node, "labweaver.io/gpu-node", "true")
                && node.allocatable.get(resource).copied().unwrap_or(0) >= u64::from(gpu.count)
        });
        if candidates.is_empty() {
            return Err(Error::capability(
                "No node in the group provides the requested GPU mode",
            ));
        }
    }
    Ok(egress_direct)
}
pub fn check_mount_backing(backing: VolumeBacking) -> Result<(), Error> {
    if backing == VolumeBacking::Network {
        return Err(Error::unprocessable(
            "volume_requires_vm",
            "Network-backed volumes can only be mounted by VMs",
        ));
    }
    Ok(())
}
pub async fn image_facts(pool: &sqlx::PgPool, id: Uuid) -> Result<Option<ImageFacts>, Error> {
    let Some(row) = sqlx::query(
        "SELECT kind,status,project_id,digest,capabilities FROM resource.images WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(ImageFacts {
        kind: serde_json::from_value(serde_json::Value::String(row.try_get("kind")?))?,
        status: serde_json::from_value(serde_json::Value::String(row.try_get("status")?))?,
        project_id: row.try_get("project_id")?,
        digest: row.try_get("digest")?,
        capabilities: row
            .try_get::<Option<serde_json::Value>, _>("capabilities")?
            .map(serde_json::from_value)
            .transpose()?,
    }))
}
pub async fn egress_mode(
    pool: &sqlx::PgPool,
    name: &str,
) -> Result<Option<(EgressMode, u64)>, Error> {
    let row = sqlx::query("SELECT mode,revision FROM resource.egress_policies WHERE name=$1")
        .bind(name)
        .fetch_optional(pool)
        .await?;
    row.map(|row| {
        Ok((
            serde_json::from_value(serde_json::Value::String(row.try_get("mode")?))?,
            u64::try_from(row.try_get::<i64, _>("revision")?)
                .map_err(|_| Error::invalid("Invalid policy revision"))?,
        ))
    })
    .transpose()
}
/// Resolve a deployment-seeded profile that names a builtin image instead of
/// embedding its catalog id. The catalog ids are random per stage, so the
/// profile file cannot carry one; the name is stable.
pub async fn resolve_builtin_image(
    pool: &sqlx::PgPool,
    profile: &mut ContainerProfile,
) -> Result<(), Error> {
    let Some(name) = profile.image_name.clone() else {
        return Ok(());
    };
    if !profile.image_id.is_nil() {
        return Err(Error::invalid(
            "profile names both an image id and a builtin image name",
        ));
    }
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM resource.images WHERE source->'builtin'->>'name'=$1 LIMIT 1",
    )
    .bind(&name)
    .fetch_optional(pool)
    .await?;
    let id = id.ok_or_else(|| {
        Error::unprocessable(
            "invalid_argument",
            "Builtin image is not seeded in this stage",
        )
        .with_field("imageName", &name)
    })?;
    profile.image_id = id;
    profile.image_name = None;
    Ok(())
}
pub async fn authorize(
    pool: &sqlx::PgPool,
    kube: &kube::Client,
    platform: &Platform,
    profile: &ContainerProfile,
    project: Option<Uuid>,
) -> Result<(AuthorizedProfile, u64), Error> {
    let limits = match project {
        Some(id) => Some((
            id,
            crate::limits::effective(pool, &platform.project_defaults, id)
                .await?
                .0,
        )),
        None => None,
    };
    let image = image_facts(pool, profile.image_id).await?;
    check_profile(
        profile,
        limits.as_ref().map(|(id, l)| (*id, l)),
        image.as_ref(),
    )?;
    let (egress, egress_revision) = egress_mode(pool, &profile.egress_policy)
        .await?
        .ok_or_else(|| Error::unprocessable("invalid_argument", "Egress policy does not exist"))?;
    let classes: kube::Api<k8s_openapi::api::node::v1::RuntimeClass> = kube::Api::all(kube.clone());
    let selector = classes
        .get_opt(USER_RUNTIME_CLASS)
        .await
        .map_err(crate::container::CoreError::from)?
        .ok_or_else(|| {
            Error::capability("Required RuntimeClass unavailable; no fallback permitted")
        })?
        .scheduling
        .and_then(|s| s.node_selector)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::capability("RuntimeClass has no verified worker selector"))?;
    let nodes: kube::Api<Node> = kube::Api::all(kube.clone());
    let nodes: Vec<NodeFacts> = nodes
        .list(&kube::api::ListParams::default())
        .await
        .map_err(crate::container::CoreError::from)?
        .items
        .iter()
        .map(NodeFacts::from_node)
        .collect();
    let egress_direct = check_placement(profile, egress, &selector, &nodes)?;
    let image = image
        .and_then(|i| i.digest)
        .ok_or_else(|| Error::unprocessable("invalid_argument", "Image digest missing"))?;
    Ok((
        AuthorizedProfile {
            name: profile.name.clone(),
            image_id: profile.image_id,
            image,
            cpu: profile.cpu.clone(),
            memory: profile.memory.clone(),
            disk_gib: profile.disk_gib,
            storage_class: platform.workspace_storage_class.clone(),
            sudo: profile.sudo,
            docker_mode: profile.docker_mode,
            gpu: profile.gpu,
            node_group: profile.node_group.clone(),
            egress_policy: profile.egress_policy.clone(),
            egress_direct,
            runtime_node_selector: selector,
            max_timeout_seconds: profile.max_timeout_seconds,
            toolbox_image: platform.toolbox_image.clone(),
            docker_mirror: platform.docker_mirror.clone(),
        },
        egress_revision,
    ))
}
pub async fn validate_internal(
    axum::extract::State(s): axum::extract::State<std::sync::Arc<crate::api::ApiState>>,
    axum::Extension(a): axum::Extension<crate::identity::Actor>,
    crate::api::MutationJson { typed: profile, .. }: crate::api::MutationJson<ContainerProfile>,
) -> Result<StatusCode, Error> {
    let scenario = a
        .service
        .as_ref()
        .is_some_and(|client| s.identity.scenarios.contains_key(client));
    if !scenario {
        return Err(Error::forbidden());
    }
    authorize(&s.store.pool, &s.worker.kube, &s.platform, &profile, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
