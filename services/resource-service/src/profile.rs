//! Owner-independent container profile validation. Every profile, whether
//! submitted by a scenario service, a project member or the internal validate
//! endpoint, passes the same checks before an `AuthorizedProfile` exists.
use crate::{
    Error,
    container::{AuthorizedProfile, USER_RUNTIME_CLASS},
    network::ProjectLimits,
    settings::Platform,
};
use contracts::resource::{
    CapabilityState, ContainerProfile, DockerMode, EgressMode, GpuShareMode, ImageCapabilities,
    ImageKind, ImageStatus, VolumeBacking,
};
use http::StatusCode;
use k8s_openapi::api::core::v1::Node;
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Catalog facts needed to authorize a profile's image.
#[derive(Clone, Debug)]
pub struct ImageFacts {
    pub kind: ImageKind,
    pub status: ImageStatus,
    pub project_id: Option<Uuid>,
    pub digest: Option<String>,
    pub capabilities: Option<ImageCapabilities>,
}
/// Scheduling facts of one Node.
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
pub fn valid_label_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}
#[must_use]
pub fn valid_dns_label(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}
/// Profile names follow image names such as `ubuntu-24.04`: lowercase
/// alphanumerics, `-` and `.`, starting and ending alphanumeric.
#[must_use]
pub fn valid_profile_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
}
/// Kubernetes quantity subset accepted for profiles: integer or milli CPU,
/// integer memory with a binary suffix.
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
/// Minimum profile size: anything smaller cannot start a runtime container.
const MIN_CPU_MILLIS: u64 = 100;
const MIN_MEMORY_BYTES: u64 = 256 << 20;
/// Millicores of a Kubernetes CPU quantity (`2`, `500m`).
#[must_use]
pub fn cpu_millis(value: &str) -> Option<u64> {
    if let Some(millis) = value.strip_suffix('m') {
        millis.parse().ok()
    } else {
        value.parse::<u64>().ok()?.checked_mul(1000)
    }
}
/// Bytes of a Kubernetes memory quantity with an optional binary suffix.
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

/// Pure checks independent of the cluster. `project` is absent for global
/// (sandbox) profiles.
pub fn check_profile(
    profile: &ContainerProfile,
    project: Option<(Uuid, &ProjectLimits)>,
    image: Option<&ImageFacts>,
) -> Result<(), Error> {
    if !valid_profile_name(&profile.name)
        || !valid_quantity(&profile.cpu, false)
        || !valid_quantity(&profile.memory, true)
        || !(1..=1024).contains(&profile.disk_gib)
        || !(1..=86_400).contains(&profile.max_timeout_seconds)
        || !valid_dns_label(&profile.egress_policy)
        || profile
            .node_group
            .as_deref()
            .is_some_and(|g| !valid_label_value(g))
    {
        return Err(Error::invalid(
            "profile name, quantities, disk, timeout, policy or node group is invalid",
        ));
    }
    if cpu_millis(&profile.cpu).is_none_or(|cpu| cpu < MIN_CPU_MILLIS)
        || memory_bytes(&profile.memory).is_none_or(|memory| memory < MIN_MEMORY_BYTES)
    {
        return Err(Error::unprocessable(
            "invalid_argument",
            "cpu must be at least 100m and memory at least 256Mi",
        ));
    }
    // A privileged Pod in a user namespace gets no cgroup namespace (containerd 2.4),
    // so nested `docker run` cannot create cgroups; no project authorization changes that.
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

/// Returns whether only direct-egress nodes qualify. No fallback: an
/// unsatisfiable placement is a 409, never a degraded runtime or mode.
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
        ));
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

/// Containers mount only node-local volumes; `network` volumes are VM-only.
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

/// Full authorization: catalog, project limits, policy, `RuntimeClass` and nodes.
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

/// Internal: scenario services validate a global profile (no project) with the
/// same catalog, policy, `RuntimeClass` and placement checks as resource creation.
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

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::resource::{GpuRequest, ShellSource};
    fn profile() -> ContainerProfile {
        ContainerProfile {
            name: "ubuntu-24.04".into(),
            image_id: Uuid::nil(),
            cpu: "1".into(),
            memory: "2Gi".into(),
            disk_gib: 5,
            sudo: false,
            docker_mode: DockerMode::None,
            gpu: None,
            node_group: None,
            egress_policy: "public-web".into(),
            max_timeout_seconds: 3600,
        }
    }
    fn image(sudo: CapabilityState, docker: CapabilityState) -> ImageFacts {
        ImageFacts {
            kind: ImageKind::Container,
            status: ImageStatus::Ready,
            project_id: None,
            digest: Some(format!("h/r@sha256:{}", "a".repeat(64))),
            capabilities: Some(ImageCapabilities {
                user: "ubuntu".into(),
                uid: 1000,
                home: "/home/ubuntu".into(),
                shell: ShellSource::Image,
                sudo,
                docker,
                tmux: CapabilityState::Ok,
            }),
        }
    }
    fn limits(privileged: bool) -> ProjectLimits {
        ProjectLimits {
            cpu: "4".into(),
            memory: "8Gi".into(),
            storage_gib: 50,
            gpu: 0,
            vm_count: 1,
            privileged_containers: privileged,
        }
    }
    fn code(result: Result<impl Sized, Error>) -> (u16, String) {
        result.map_or_else(|e| (e.status.as_u16(), e.code), |_| (0, String::new()))
    }
    #[test]
    fn profile_validation_codes() {
        let ok = image(CapabilityState::Ok, CapabilityState::Ok);
        let project = Uuid::now_v7();
        let denied = limits(false);
        let allowed = limits(true);
        assert!(check_profile(&profile(), Some((project, &denied)), Some(&ok)).is_ok());
        for project_limits in [&denied, &allowed] {
            let mut privileged = profile();
            privileged.docker_mode = DockerMode::Privileged;
            assert_eq!(
                code(check_profile(
                    &privileged,
                    Some((project, project_limits)),
                    Some(&ok)
                )),
                (409, "capability_unavailable".into())
            );
            privileged.gpu = Some(GpuRequest {
                mode: GpuShareMode::Exclusive,
                count: 1,
            });
            assert_eq!(
                code(check_profile(
                    &privileged,
                    Some((project, project_limits)),
                    Some(&ok)
                )),
                (409, "capability_unavailable".into())
            );
        }
        let mut global_privileged = profile();
        global_privileged.docker_mode = DockerMode::Privileged;
        assert_eq!(
            code(check_profile(&global_privileged, None, Some(&ok))),
            (409, "capability_unavailable".into())
        );
        let no_sudo = image(CapabilityState::Unavailable, CapabilityState::Ok);
        let mut sudo = profile();
        sudo.sudo = true;
        assert_eq!(
            code(check_profile(&sudo, None, Some(&no_sudo))),
            (422, "image_capability_missing".into())
        );
        let no_docker = image(CapabilityState::Ok, CapabilityState::Unavailable);
        let mut rootless = profile();
        rootless.docker_mode = DockerMode::Rootless;
        assert_eq!(
            code(check_profile(&rootless, None, Some(&no_docker))),
            (422, "image_capability_missing".into())
        );
        let mut slice = profile();
        slice.gpu = Some(GpuRequest {
            mode: GpuShareMode::TimeSlice,
            count: 2,
        });
        assert_eq!(code(check_profile(&slice, None, Some(&ok))).0, 400);
        let mut foreign = ok.clone();
        foreign.project_id = Some(Uuid::now_v7());
        assert_eq!(
            code(check_profile(
                &profile(),
                Some((project, &denied)),
                Some(&foreign)
            ))
            .0,
            422
        );
        let mut pending = ok;
        pending.status = ImageStatus::Verifying;
        assert_eq!(code(check_profile(&profile(), None, Some(&pending))).0, 422);
        assert_eq!(
            code(check_mount_backing(VolumeBacking::Network)),
            (422, "volume_requires_vm".into())
        );
        assert!(check_mount_backing(VolumeBacking::Local).is_ok());
    }
    #[test]
    fn quantities_and_labels() {
        for (value, memory, ok) in [
            ("1", false, true),
            ("500m", false, true),
            ("0", false, false),
            ("1.5", false, false),
            ("2Gi", true, true),
            ("2G", true, false),
            ("", true, false),
        ] {
            assert_eq!(valid_quantity(value, memory), ok, "{value}");
        }
        assert!(valid_label_value("gpu-p40"));
        assert!(!valid_label_value("GPU"));
        assert!(!valid_label_value("-a"));
        assert!(!valid_label_value(&"a".repeat(33)));
    }
    #[test]
    fn placement_never_degrades() {
        let selector =
            BTreeMap::from([("labweaver.io/user-runtime".to_owned(), "true".to_owned())]);
        let node = |labels: &[(&str, &str)], gpu: &[(&str, u64)]| NodeFacts {
            ready: true,
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            allocatable: gpu
                .iter()
                .map(|(k, v)| ((*k).into(), *v))
                .chain([("cpu".into(), 8000), ("memory".into(), 16 << 30)])
                .collect(),
        };
        let cpu = node(
            &[
                ("labweaver.io/user-runtime", "true"),
                ("labweaver.io/node-group", "cpu-a"),
                ("labweaver.io/egress-direct", "true"),
            ],
            &[],
        );
        let p40 = node(
            &[
                ("labweaver.io/user-runtime", "true"),
                ("labweaver.io/node-group", "gpu-p40"),
                ("labweaver.io/gpu-node", "true"),
            ],
            &[("nvidia.com/gpu", 1)],
        );
        let nodes = [cpu, p40];
        assert_eq!(
            check_placement(&profile(), EgressMode::Public, &selector, &nodes).ok(),
            Some(true)
        );
        assert_eq!(
            check_placement(&profile(), EgressMode::None, &selector, &nodes).ok(),
            Some(false)
        );
        let mut gpu = profile();
        gpu.node_group = Some("gpu-p40".into());
        gpu.gpu = Some(GpuRequest {
            mode: GpuShareMode::Exclusive,
            count: 1,
        });
        assert_eq!(
            code(check_placement(&gpu, EgressMode::Public, &selector, &nodes)),
            (409, "egress_unavailable".into())
        );
        assert_eq!(
            check_placement(&gpu, EgressMode::None, &selector, &nodes).ok(),
            Some(false)
        );
        gpu.gpu = Some(GpuRequest {
            mode: GpuShareMode::TimeSlice,
            count: 1,
        });
        assert_eq!(
            code(check_placement(&gpu, EgressMode::None, &selector, &nodes)),
            (409, "capability_unavailable".into())
        );
        let mut missing = profile();
        missing.node_group = Some("nowhere".into());
        assert_eq!(
            code(check_placement(
                &missing,
                EgressMode::None,
                &selector,
                &nodes
            )),
            (409, "capability_unavailable".into())
        );
        let mut fits = profile();
        fits.cpu = "8".into();
        fits.memory = "16Gi".into();
        assert!(check_placement(&fits, EgressMode::None, &selector, &nodes).is_ok());
        for (cpu, memory) in [("200", "2Gi"), ("8001m", "2Gi"), ("1", "17Gi")] {
            let mut huge = profile();
            huge.cpu = cpu.into();
            huge.memory = memory.into();
            assert_eq!(
                code(check_placement(&huge, EgressMode::None, &selector, &nodes)),
                (422, "invalid_argument".into()),
                "{cpu} {memory}"
            );
        }
    }
    #[test]
    fn profile_minimum_size() {
        let ok = image(CapabilityState::Ok, CapabilityState::Ok);
        for (cpu, memory, expected) in [
            ("100m", "256Mi", (0, String::new())),
            ("50m", "2Gi", (422, "invalid_argument".into())),
            ("99m", "2Gi", (422, "invalid_argument".into())),
            ("1", "255Mi", (422, "invalid_argument".into())),
            ("1", "1024Ki", (422, "invalid_argument".into())),
        ] {
            let mut small = profile();
            small.cpu = cpu.into();
            small.memory = memory.into();
            assert_eq!(
                code(check_profile(&small, None, Some(&ok))),
                expected,
                "{cpu} {memory}"
            );
        }
    }
    #[test]
    fn node_facts_parse_cpu_and_memory() -> Result<(), serde_json::Error> {
        let node: Node = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "n"},
            "status": {
                "conditions": [{"type": "Ready", "status": "True"}],
                "allocatable": {"cpu": "7800m", "memory": "16303596Ki", "nvidia.com/gpu": "2", "pods": "110"}
            }
        }))?;
        let facts = NodeFacts::from_node(&node);
        assert!(facts.ready);
        assert_eq!(facts.allocatable.get("cpu"), Some(&7800));
        assert_eq!(facts.allocatable.get("memory"), Some(&(16_303_596 << 10)));
        assert_eq!(facts.allocatable.get("nvidia.com/gpu"), Some(&2));
        assert_eq!(cpu_millis("500m"), Some(500));
        assert_eq!(cpu_millis("2"), Some(2000));
        assert_eq!(memory_bytes("2Gi"), Some(2 << 30));
        Ok(())
    }
}
