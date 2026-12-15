
use std::collections::BTreeMap;
use base64::Engine;
use contracts::resource::{DockerMode, GpuRequest, GpuShareMode, ResourceKind};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;
use super::network::{self, ClusterNetworkFacts, ModelEndpoint, PlatformEndpoint};
pub const METADATA_MANAGER: &str = "labweaver-platform-metadata";
pub const SPEC_MANAGER: &str = "labweaver-resource-spec";
/// The runtime binary: shipped inside the toolbox image (init container source)
/// and visible at the same path in the workload container because the toolbox
/// emptyDir is mounted at /opt/labweaver.
pub const RUNTIME_BINARY: &str = "/opt/labweaver/bin/lw-runtime";
pub const USER_RUNTIME_CLASS: &str = "labweaver-user";
const NESTED_SECCOMP: &str = "labweaver/user-nested.json";
const NESTED_APPARMOR: &str = "labweaver-user-nested";
const ENV_FILE_KEY: &str = "env.json";
pub const EPHEMERAL_LIMIT: &str = "10Gi";
pub const ENV_VALUE_BUDGET: usize = 64 * 1024;
const SUDO_CAPABILITIES: [&str; 12] = [
    "AUDIT_WRITE",
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
    "SETPCAP",
    "SETFCAP",
    "SYS_CHROOT",
    "NET_BIND_SERVICE",
];
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid_argument: {0}")]
    Invalid(&'static str),
    #[error("resource identity changed")]
    IdentityChanged,
    #[error("conflict: resourceVersion does not match")]
    Conflict,
    #[error("capability_unavailable: RuntimeClass must restrict scheduling to verified workers")]
    RuntimeScheduling,
    #[error(transparent)]
    Kubernetes(#[from] kube::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Dev,
    Test,
    Prod,
}
impl Stage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Test => "test",
            Self::Prod => "prod",
        }
    }
}

/// The PriorityClass a user workload runs under. Holds and course windows never
/// preempt (`preemptionPolicy: Never` everywhere), so a class only orders scheduling.
#[must_use]
pub fn priority_class(stage: Stage, in_course_window: bool) -> &'static str {
    if in_course_window {
        "lw-course-window"
    } else if stage == Stage::Prod {
        "lw-user"
    } else {
        "lw-user-nonprod"
    }
}
pub use contracts::resource::{OwnerService, ResourceOwner, ResourceRef};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuthorizedProfile {
    pub name: String,
    pub image_id: Uuid,
    pub image: String,
    pub cpu: String,
    pub memory: String,
    pub disk_gib: u32,
    pub storage_class: String,
    pub sudo: bool,
    pub docker_mode: DockerMode,
    pub gpu: Option<GpuRequest>,
    pub node_group: Option<String>,
    pub egress_policy: String,
    pub egress_direct: bool,
    pub runtime_node_selector: BTreeMap<String, String>,
    pub max_timeout_seconds: u64,
    pub toolbox_image: String,
    pub docker_mirror: String,
}
impl AuthorizedProfile {
    #[must_use]
    pub const fn runtime_class(&self) -> &'static str {
        USER_RUNTIME_CLASS
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.runtime_node_selector.is_empty() {
            return Err(CoreError::RuntimeScheduling);
        }
        if self.name.is_empty()
            || self.disk_gib == 0
            || self.cpu.is_empty()
            || self.memory.is_empty()
            || self.storage_class.is_empty()
            || self.egress_policy.is_empty()
            || self.docker_mirror.is_empty()
            || self.max_timeout_seconds == 0
            || !super::images::digest_image(&self.image)
            || !super::images::digest_image(&self.toolbox_image)
        {
            return Err(CoreError::Invalid(
                "profile requires resources, storage, policy and digest-pinned images",
            ));
        }
        if self.docker_mode == DockerMode::Privileged {
            return Err(CoreError::Invalid("privileged Docker is unavailable"));
        }
        if let Some(gpu) = self.gpu
            && (gpu.count == 0 || (gpu.mode == GpuShareMode::TimeSlice && gpu.count != 1))
        {
            return Err(CoreError::Invalid("invalid GPU count for its sharing mode"));
        }
        Ok(())
    }
    #[must_use]
    pub fn node_selector(&self) -> BTreeMap<String, String> {
        let mut selector = self.runtime_node_selector.clone();
        selector.insert("labweaver.io/user-runtime".into(), "true".into());
        if let Some(group) = &self.node_group {
            selector.insert("labweaver.io/node-group".into(), group.clone());
        }
        if self.egress_direct {
            selector.insert("labweaver.io/egress-direct".into(), "true".into());
        }
        if self.gpu.is_some() {
            selector.insert("labweaver.io/gpu-node".into(), "true".into());
        }
        selector
    }
}
#[must_use]
pub fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.len() <= 64
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.starts_with("LW_")
        && !name.starts_with("LABWEAVER_")
        && !name.starts_with("LD_")
        && !["PATH", "HOME", "USER"].contains(&name)
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerSpec {
    #[serde(default)]
    pub desktop: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub ports: Vec<u16>,
}
pub fn validate_user_spec(spec: &ContainerSpec) -> Result<(), CoreError> {
    if spec.ports.contains(&0) {
        return Err(CoreError::Invalid("port must be nonzero"));
    }
    if !spec.env.keys().all(|name| valid_env_name(name)) {
        return Err(CoreError::Invalid("reserved or invalid environment name"));
    }
    if spec.env.values().map(String::len).sum::<usize>() > ENV_VALUE_BUDGET {
        return Err(CoreError::Invalid("environment values exceed 64 KiB"));
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthorizedMount {
    pub resource_id: Uuid,
    pub claim_name: String,
    pub mount_path: String,
    pub sub_path: Option<String>,
    pub read_only: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerPlan {
    pub resource_id: Uuid,
    pub cluster_id: Uuid,
    pub stage: Stage,
    pub owner: ResourceOwner,
    pub profile: AuthorizedProfile,
    pub spec: ContainerSpec,
    pub max_expires_at: OffsetDateTime,
    #[serde(default)]
    pub mounts: Vec<AuthorizedMount>,
    #[serde(default)]
    pub env_revision: u64,
    #[serde(default)]
    pub interfaces: Vec<crate::attached_network::Attachment>,
    #[serde(default)]
    pub network_annotations: BTreeMap<String, String>,
    /// Whether the resource was created inside an approved classroom reservation.
    /// Older plan rows predate the field, so the default is the ordinary class.
    #[serde(default)]
    pub in_course_window: bool,
}
impl ContainerPlan {
    fn pi_agent(&self) -> bool {
        self.owner.owner_service == OwnerService::Workspace
            && self.mounts.iter().any(|mount| mount.mount_path == crate::pi::PRIVATE)
    }
    pub(crate) fn access_machine(&self) -> bool {
        !self.pi_agent()
            && crate::networks::access_machine(ResourceKind::Container, self.owner.owner_service)
    }
    #[must_use]
    pub fn name(&self) -> String {
        format!("r-{}", self.resource_id.simple())
    }
    #[must_use]
    pub fn env_secret_name(&self) -> String {
        format!("r-{}-env", self.resource_id.simple())
    }
    #[must_use]
    pub fn namespace(&self) -> String {
        network::namespace_name(self.stage, self.owner.project_id)
    }
    #[must_use]
    pub fn labels(&self) -> BTreeMap<String, String> {
        let mut labels = network::project_labels(self.stage, self.owner.project_id);
        labels.extend([
            (
                "labweaver.io/resource-id".into(),
                self.resource_id.to_string(),
            ),
            (
                "labweaver.io/owner-service".into(),
                self.owner.owner_service.as_str().into(),
            ),
            (
                "labweaver.io/owner-id".into(),
                self.owner.owner_id.to_string(),
            ),
        ]);
        labels
    }
    #[must_use]
    pub fn pod_labels(&self) -> BTreeMap<String, String> {
        let mut labels = self.labels();
        if self.profile.docker_mode != DockerMode::None {
            labels.insert(
                "labweaver.io/docker-mode".into(),
                self.profile.docker_mode.as_str().into(),
            );
        }
        labels
    }
}
pub fn plan_create(
    plan: &ContainerPlan,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
    model_endpoints: &[ModelEndpoint],
    egress: &network::EgressDefinition,
    env: &BTreeMap<String, String>,
) -> Result<Vec<DynamicObject>, CoreError> {
    plan.profile.validate()?;
    validate_user_spec(&plan.spec)?;
    let mut objects = vec![
        network::sandbox_policy(
            plan.stage,
            plan.owner.project_id,
            plan.resource_id,
            facts,
            platform_endpoints,
            model_endpoints,
            egress,
            plan.profile.docker_mode != DockerMode::None,
        )?,
        super::storage::workspace_claim(plan)?,
        render_env_secret(plan, env)?,
    ];
    if !plan.spec.ports.is_empty() {
        objects.push(render_service(plan)?);
    }
    objects.push(render_container(plan)?);
    for object in &mut objects {
        object.metadata.labels = Some(plan.labels());
    }
    Ok(objects)
}
pub fn render_env_secret(
    plan: &ContainerPlan,
    env: &BTreeMap<String, String>,
) -> Result<DynamicObject, CoreError> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(env)?);
    network::dynamic(
        "v1",
        "Secret",
        json!({"metadata":{"name":plan.env_secret_name(),"namespace":plan.namespace(),"labels":plan.labels()},
            "type":"Opaque","data":{ENV_FILE_KEY:encoded}}),
    )
}
pub(crate) fn init_security(add: &[&str]) -> Value {
    json!({"runAsUser":0,"runAsGroup":0,"runAsNonRoot":false,"privileged":false,
        "allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"],"add":add},
        "seccompProfile":{"type":"RuntimeDefault"}})
}
pub(crate) fn init_resources() -> Value {
    let quantities = json!({"cpu":"100m","memory":"64Mi","ephemeral-storage":"1Gi"});
    json!({"requests":quantities.clone(),"limits":quantities})
}
fn runtime_security(profile: &AuthorizedProfile) -> Value {
    let mut security = json!({"runAsUser":0,"runAsGroup":0,"runAsNonRoot":false});
    match profile.docker_mode {
        DockerMode::None | DockerMode::Privileged => {
            let (escalate, add): (bool, &[&str]) = if profile.sudo {
                (true, &SUDO_CAPABILITIES)
            } else {
                (false, &["CHOWN", "DAC_OVERRIDE", "FOWNER", "KILL", "SETGID", "SETUID"])
            };
            security["privileged"] = json!(false);
            security["allowPrivilegeEscalation"] = json!(escalate);
            security["capabilities"] = json!({"drop":["ALL"],"add":add});
            security["seccompProfile"] = json!({"type":"RuntimeDefault"});
            security["appArmorProfile"] = json!({"type":"RuntimeDefault"});
        }
        DockerMode::Rootless => {
            security["privileged"] = json!(false);
            security["allowPrivilegeEscalation"] = json!(true);
            security["capabilities"] = json!({"drop":["ALL"],"add":SUDO_CAPABILITIES});
            security["procMount"] = json!("Unmasked");
            security["seccompProfile"] =
                json!({"type":"Localhost","localhostProfile":NESTED_SECCOMP});
            security["appArmorProfile"] =
                json!({"type":"Localhost","localhostProfile":NESTED_APPARMOR});
        }
    }
    security
}
fn runtime_resources(profile: &AuthorizedProfile) -> Value {
    let mut quantities =
        json!({"cpu":profile.cpu,"memory":profile.memory,"ephemeral-storage":EPHEMERAL_LIMIT});
    if let Some(gpu) = profile.gpu {
        match gpu.mode {
            GpuShareMode::Exclusive => quantities["nvidia.com/gpu"] = json!(gpu.count.to_string()),
            GpuShareMode::TimeSlice => quantities["nvidia.com/gpu.shared"] = json!("1"),
        }
    }
    if profile.docker_mode == DockerMode::Rootless {
        quantities["devices.kubevirt.io/tun"] = json!("1");
    }
    json!({"requests":quantities.clone(),"limits":quantities})
}
pub(crate) fn has_project_access(template: &Value) -> bool {
    template["metadata"]["annotations"].get("k8s.v1.cni.cncf.io/networks").is_some()
        || template["spec"]["volumes"].as_array().is_some_and(|volumes| {
            volumes.iter().any(|volume| volume["secret"]["secretName"] == crate::keys::SECRET_NAME)
        })
}
fn template_annotations(plan: &ContainerPlan) -> BTreeMap<String, String> {
    // A plan persisted by an older worker can still contain Multus annotations.
    let mut annotations = if plan.access_machine() {
        plan.network_annotations.clone()
    } else {
        BTreeMap::new()
    };
    annotations.insert(
        "labweaver.io/env-revision".into(),
        plan.env_revision.to_string(),
    );
    annotations
}
pub fn render_container(plan: &ContainerPlan) -> Result<DynamicObject, CoreError> {
    plan.profile.validate()?;
    validate_user_spec(&plan.spec)?;
    let profile = &plan.profile;
    let selector = json!({"labweaver.io/resource-id":plan.resource_id.to_string()});
    let mut env = vec![
        json!({"name":"LW_POD_UID","valueFrom":{"fieldRef":{"apiVersion":"v1","fieldPath":"metadata.uid"}}}),
        json!({"name":"LW_MAX_EXPIRES_AT","value":plan.max_expires_at.format(&Rfc3339).map_err(|_|CoreError::Invalid("invalid max lifetime"))?}),
        json!({"name":"LW_MAX_TIMEOUT_SECONDS","value":profile.max_timeout_seconds.to_string()}),
        json!({"name":"LW_SUDO","value":profile.sudo.to_string()}),
        json!({"name":"LW_DOCKER_MODE","value":profile.docker_mode.as_str()}),
        json!({"name":"LW_DOCKER_MIRROR","value":profile.docker_mirror}),
    ];
    let mut security = runtime_security(profile);
    if plan.pi_agent() {
        if profile.sudo || profile.docker_mode != DockerMode::None || !plan.interfaces.is_empty()
            || !plan.spec.ports.is_empty() || !plan.spec.env.is_empty()
        {
            return Err(CoreError::Invalid("Agent containers cannot expose machine access"));
        }
        security["capabilities"]["add"] = json!(["CHOWN","KILL","SETGID","SETUID"]);
        env.push(json!({"name":"LW_PI_AGENT","value":"true"}));
    }
    let mut mounts = vec![
        json!({"name":"toolbox","mountPath":"/opt/labweaver","readOnly":true}),
        json!({"name":"data","mountPath":"/workspace","subPath":"workspace"}),
        json!({"name":"data","mountPath":"/var/lib/lw-runtime","subPath":".lw-runtime"}),
        json!({"name":"env","mountPath":"/run/labweaver/env","readOnly":true}),
    ];
    let mut volumes = vec![
        json!({"name":"data","persistentVolumeClaim":{"claimName":plan.name()}}),
        json!({"name":"toolbox","emptyDir":{}}),
    ];
    if plan.access_machine() {
        // Public keys of project owners and editors. No fsGroup: recursively
        // changing ownership of the workspace PVC would corrupt user files.
        mounts.push(json!({"name":"ssh-keys","mountPath":"/var/lib/lw-runtime/ssh-keys","readOnly":true}));
        volumes.push(json!({"name":"ssh-keys","secret":{"secretName":crate::keys::SECRET_NAME,
            "optional":true,"defaultMode":292}}));
    }
    volumes.push(json!({"name":"env","secret":{"secretName":plan.env_secret_name(),"defaultMode":256}}));
    if profile.docker_mode != DockerMode::None {
        mounts.push(json!({"name":"data","mountPath":"/var/lib/lw-docker","subPath":".docker"}));
    }
    let mut command = vec![RUNTIME_BINARY, "serve"];
    if plan.spec.desktop {
        if !plan.access_machine() {
            return Err(CoreError::Invalid("Desktop requires a user machine"));
        }
        command.push("--desktop");
    }
    let mut runtime = json!({"name":"runtime","image":profile.image,"command":command,
        "securityContext":security,"env":env,
        "resources":runtime_resources(profile),"volumeMounts":mounts});
    if !plan.spec.ports.is_empty() {
        runtime["ports"] = plan
            .spec
            .ports
            .iter()
            .map(|port| json!({"containerPort":port,"protocol":"TCP"}))
            .collect();
    }
    let mut object = network::dynamic(
        "apps/v1",
        "StatefulSet",
        json!({
            "metadata":{"name":plan.name(),"namespace":plan.namespace(),"labels":plan.labels()},
            "spec":{"replicas":1,"serviceName":plan.name(),"selector":{"matchLabels":selector},
                "template":{"metadata":{"labels":plan.pod_labels(),
                    "annotations":template_annotations(plan)},
                "spec":{
                    "runtimeClassName":profile.runtime_class(),"nodeSelector":profile.node_selector(),
                    "hostUsers":false,"automountServiceAccountToken":false,"enableServiceLinks":false,
                    "priorityClassName":priority_class(plan.stage, plan.in_course_window),
                    "securityContext":{"seccompProfile":{"type":"RuntimeDefault"},
                        "sysctls":[{"name":"net.ipv4.ping_group_range","value":"0 65535"},
                            {"name":"net.ipv4.ip_unprivileged_port_start","value":"0"}]},
                    "initContainers":[{"name":"toolbox","image":profile.toolbox_image,
                        "command":[RUNTIME_BINARY,"install-toolbox","/toolbox"],
                        "securityContext":init_security(&["CHOWN","DAC_OVERRIDE","FOWNER"]),
                        "resources":init_resources(),
                        "volumeMounts":[{"name":"toolbox","mountPath":"/toolbox"}]}],
                    "containers":[runtime],
                    "volumes":volumes
                }}}
        }),
    )?;
    let pod = &mut object.data["spec"]["template"]["spec"];
    for (index, mount) in plan.mounts.iter().enumerate() {
        let name = format!("bound-{index}");
        pod["volumes"]
            .as_array_mut()
            .ok_or(CoreError::Invalid("volume array missing"))?
            .push(json!({"name":name,"persistentVolumeClaim":{"claimName":mount.claim_name}}));
        let mut entry =
            json!({"name":name,"mountPath":mount.mount_path,"readOnly":mount.read_only});
        if let Some(sub_path) = &mount.sub_path {
            entry["subPath"] = json!(sub_path);
        }
        let mounts = pod["containers"][0]["volumeMounts"]
            .as_array_mut()
            .ok_or(CoreError::Invalid("mount array missing"))?;
        mounts.retain(|existing| existing["mountPath"] != mount.mount_path);
        mounts.push(entry);
        // PID1 owns the private root and creates user-owned config/session directories.
        if !mount.read_only && mount.mount_path != crate::pi::PRIVATE {
            pod["initContainers"]
                .as_array_mut()
                .ok_or(CoreError::Invalid("init container array missing"))?
                .push(json!({
                    "name":format!("bound-init-{index}"),"image":profile.image,
                    "command":["chown","1000:1000","/volume"],
                    "securityContext":init_security(&["CHOWN"]),
                    "resources":init_resources(),
                    "volumeMounts":[{"name":name,"mountPath":"/volume"}]
                }));
        }
    }
    Ok(object)
}
fn render_service(plan: &ContainerPlan) -> Result<DynamicObject, CoreError> {
    let ports: Vec<_> = plan.spec.ports.iter().map(|port| json!({"name":format!("tcp-{port}"),"port":port,"targetPort":port,"protocol":"TCP"})).collect();
    network::dynamic(
        "v1",
        "Service",
        json!({"metadata":{"name":plan.name(),"namespace":plan.namespace(),"labels":plan.labels()},
        "spec":{"type":"ClusterIP","selector":{"labweaver.io/resource-id":plan.resource_id.to_string()},"ports":ports}}),
    )
}
pub fn validate_manifest(
    plan: &ContainerPlan,
    manifest: &DynamicObject,
) -> Result<ContainerPlan, CoreError> {
    if manifest.name_any() != plan.name()
        || manifest.namespace().as_deref() != Some(plan.namespace().as_str())
    {
        return Err(CoreError::IdentityChanged);
    }
    let mut updated = plan.clone();
    let container = &manifest.data["spec"]["template"]["spec"]["containers"][0];
    let ports: Vec<PortEntry> = match container.get("ports") {
        None | Some(Value::Null) => Vec::new(),
        Some(ports) => serde_json::from_value(ports.clone())?,
    };
    if ports.iter().any(|port| port.protocol != "TCP") {
        return Err(CoreError::Invalid("only TCP ports are supported"));
    }
    updated.spec.ports = ports
        .into_iter()
        .map(|entry| entry.container_port)
        .collect();
    validate_user_spec(&updated.spec)?;
    let canonical = render_container(&updated)?;
    let mut actual_spec = manifest.data["spec"].clone();
    strip_server_defaults(&mut actual_spec)?;
    let mut expected_spec = canonical.data["spec"].clone();
    strip_server_defaults(&mut expected_spec)?;
    if !matches!(actual_spec["replicas"].as_i64(), Some(0 | 1)) {
        return Err(CoreError::Invalid("single-replica compute required"));
    }
    expected_spec["replicas"] = actual_spec["replicas"].clone();
    if actual_spec != expected_spec {
        tracing::warn!(event = "resource.manifest.diff");
        return Err(CoreError::Invalid(
            "manifest contains fields outside authorized profile",
        ));
    }
    Ok(updated)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortEntry {
    container_port: u16,
    protocol: String,
}
fn strip_server_defaults(spec: &mut Value) -> Result<(), CoreError> {
    fn remove_default(value: &mut Value, key: &str, expected: &Value) -> Result<(), CoreError> {
        if let Some(map) = value.as_object_mut()
            && let Some(actual) = map.get(key)
        {
            if actual != expected {
                return Err(CoreError::Invalid("non-default infrastructure field"));
            }
            map.remove(key);
        }
        Ok(())
    }
    for (key, value) in [
        ("revisionHistoryLimit", json!(10)),
        ("podManagementPolicy", json!("OrderedReady")),
        (
            "updateStrategy",
            json!({"type":"RollingUpdate","rollingUpdate":{"partition":0}}),
        ),
        (
            "persistentVolumeClaimRetentionPolicy",
            json!({"whenDeleted":"Retain","whenScaled":"Retain"}),
        ),
    ] {
        remove_default(spec, key, &value)?;
    }
    remove_default(
        &mut spec["template"]["metadata"],
        "creationTimestamp",
        &Value::Null,
    )?;
    let pod = &mut spec["template"]["spec"];
    for (key, value) in [
        ("dnsPolicy", json!("ClusterFirst")),
        ("restartPolicy", json!("Always")),
        ("schedulerName", json!("default-scheduler")),
        ("terminationGracePeriodSeconds", json!(30)),
        ("serviceAccountName", json!("default")),
        ("serviceAccount", json!("default")),
    ] {
        remove_default(pod, key, &value)?;
    }
    // The API server materializes readOnly=false on every volume mount.
    if let Some(containers) = pod.get_mut("containers").and_then(Value::as_array_mut) {
        for container in containers {
            if let Some(mounts) = container
                .get_mut("volumeMounts")
                .and_then(Value::as_array_mut)
            {
                for mount in mounts {
                    if let Some(map) = mount.as_object_mut()
                        && map.get("readOnly") == Some(&json!(false))
                    {
                        map.remove("readOnly");
                    }
                }
            }
        }
    }
    for key in ["containers", "initContainers"] {
        if let Some(containers) = pod.get_mut(key).and_then(Value::as_array_mut) {
            for container in containers {
                for (field, value) in [
                    ("imagePullPolicy", json!("IfNotPresent")),
                    ("terminationMessagePath", json!("/dev/termination-log")),
                    ("terminationMessagePolicy", json!("File")),
                ] {
                    remove_default(container, field, &value)?;
                }
                if let Some(security) = container
                    .get_mut("securityContext")
                    .and_then(Value::as_object_mut)
                    && security.get("procMount") == Some(&json!("Default"))
                {
                    security.remove("procMount");
                }
            }
        }
    }
    Ok(())
}
#[derive(Clone)]
pub struct ContainerClient {
    client: Client,
}
impl ContainerClient {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    fn api(&self, object: &DynamicObject) -> Result<Api<DynamicObject>, CoreError> {
        let types = object
            .types
            .as_ref()
            .ok_or(CoreError::Invalid("missing GVK"))?;
        let resource = network::api_resource(&types.api_version, &types.kind);
        Ok(if let Some(namespace) = object.namespace() {
            Api::namespaced_with(self.client.clone(), &namespace, &resource)
        } else {
            Api::all_with(self.client.clone(), &resource)
        })
    }
    fn target_api(&self, target: &ResourceRef) -> Api<DynamicObject> {
        Api::namespaced_with(
            self.client.clone(),
            &target.namespace,
            &network::api_resource(&target.api_version, &target.kind),
        )
    }
    pub async fn provision_project(&self, objects: &[DynamicObject]) -> Result<(), CoreError> {
        for object in objects {
            self.api(object)?
                .patch(
                    &object.name_any(),
                    &PatchParams::apply(METADATA_MANAGER),
                    &Patch::Apply(object),
                )
                .await?;
        }
        Ok(())
    }
    pub async fn apply_create_step(
        &self,
        plan: &ContainerPlan,
        object: &DynamicObject,
        recorded_uid: Option<&str>,
    ) -> Result<ResourceRef, CoreError> {
        let api = self.api(object)?;
        let actual = if let Some(existing) = api.get_opt(&object.name_any()).await? {
            verify_labels(plan, &existing)?;
            if recorded_uid.is_some_and(|uid| existing.uid().as_deref() != Some(uid)) {
                return Err(CoreError::IdentityChanged);
            }
            existing
        } else {
            if recorded_uid.is_some() {
                return Err(CoreError::IdentityChanged);
            }
            if object
                .types
                .as_ref()
                .is_some_and(|types| types.kind == "StatefulSet")
            {
                self.verify_runtime_class(&plan.profile).await?;
            }
            let created = api
                .create(
                    &PostParams {
                        field_manager: Some(SPEC_MANAGER.into()),
                        ..PostParams::default()
                    },
                    object,
                )
                .await?;
            let metadata = json!({"apiVersion":object.types.as_ref().map(|v|&v.api_version),"kind":object.types.as_ref().map(|v|&v.kind),
                "metadata":{"name":object.name_any(),"namespace":object.namespace(),"uid":created.uid(),"labels":plan.labels()}});
            api.patch(
                &object.name_any(),
                &PatchParams::apply(METADATA_MANAGER),
                &Patch::Apply(metadata),
            )
            .await?;
            let mut spec = object.clone();
            spec.metadata.labels = None;
            spec.metadata.uid = created.uid();
            api.patch(
                &object.name_any(),
                &PatchParams::apply(SPEC_MANAGER),
                &Patch::Apply(&spec),
            )
            .await?
        };
        let types = object
            .types
            .as_ref()
            .ok_or(CoreError::Invalid("missing GVK"))?;
        Ok(ResourceRef {
            resource_id: plan.resource_id,
            cluster_id: plan.cluster_id,
            api_version: types.api_version.clone(),
            kind: types.kind.clone(),
            namespace: plan.namespace(),
            name: actual.name_any(),
            uid: actual.uid().ok_or(CoreError::IdentityChanged)?,
        })
    }
    pub async fn apply_env_secret(
        &self,
        plan: &ContainerPlan,
        env: &BTreeMap<String, String>,
    ) -> Result<(), CoreError> {
        self.reapply_owned(plan, render_env_secret(plan, env)?)
            .await
    }
    pub async fn reapply_owned(
        &self,
        plan: &ContainerPlan,
        mut object: DynamicObject,
    ) -> Result<(), CoreError> {
        object.metadata.labels = Some(plan.labels());
        let api = self.api(&object)?;
        let existing = api
            .get_opt(&object.name_any())
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        verify_labels(plan, &existing)?;
        object.metadata.uid = existing.uid();
        api.patch(
            &object.name_any(),
            &PatchParams::apply(SPEC_MANAGER).force(),
            &Patch::Apply(&object),
        )
        .await?;
        Ok(())
    }
    async fn verify_runtime_class(&self, profile: &AuthorizedProfile) -> Result<(), CoreError> {
        let api: Api<k8s_openapi::api::node::v1::RuntimeClass> = Api::all(self.client.clone());
        let class = api.get(profile.runtime_class()).await?;
        if class.scheduling.and_then(|s| s.node_selector).as_ref()
            != Some(&profile.runtime_node_selector)
        {
            return Err(CoreError::RuntimeScheduling);
        }
        Ok(())
    }
    pub async fn observe(&self, target: &ResourceRef) -> Result<Option<DynamicObject>, CoreError> {
        let object = self.target_api(target).get_opt(&target.name).await?;
        if object
            .as_ref()
            .is_some_and(|object| object.uid().as_deref() != Some(&target.uid))
        {
            return Err(CoreError::IdentityChanged);
        }
        Ok(object)
    }
    pub async fn manifest_get(
        &self,
        target: &ResourceRef,
    ) -> Result<Option<DynamicObject>, CoreError> {
        self.observe(target).await
    }
    pub async fn manifest_put(
        &self,
        target: &ResourceRef,
        plan: &ContainerPlan,
        manifest: &DynamicObject,
        expected_rv: &str,
    ) -> Result<DynamicObject, CoreError> {
        validate_manifest(plan, manifest)?;
        let actual = self
            .observe(target)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        if actual.resource_version().as_deref() != Some(expected_rv) {
            return Err(CoreError::Conflict);
        }
        let patch = json!({"apiVersion":"apps/v1","kind":"StatefulSet","metadata":{"name":target.name,"namespace":target.namespace,
            "uid":target.uid,"resourceVersion":expected_rv},"spec":manifest.data["spec"]});
        Ok(self
            .target_api(target)
            .patch(
                &target.name,
                &PatchParams::apply(SPEC_MANAGER).force(),
                &Patch::Apply(patch),
            )
            .await?)
    }
    pub async fn set_running(
        &self,
        target: &ResourceRef,
        running: bool,
    ) -> Result<DynamicObject, CoreError> {
        if target.api_version != "apps/v1" || target.kind != "StatefulSet" {
            return Err(CoreError::Invalid("container StatefulSet required"));
        }
        let actual = self
            .observe(target)
            .await?
            .ok_or(CoreError::IdentityChanged)?;
        let patch = json!({"metadata":{"uid":target.uid,"resourceVersion":actual.resource_version()},"spec":{"replicas":i32::from(running)}});
        Ok(self
            .target_api(target)
            .patch(&target.name, &PatchParams::default(), &Patch::Merge(patch))
            .await?)
    }
    pub async fn advance_delete(
        &self,
        progress: &DeleteProgress,
    ) -> Result<DeleteProgress, CoreError> {
        let mut next = progress.clone();
        if progress.phase == DeletePhase::Pods {
            let pods: Api<k8s_openapi::api::core::v1::Pod> =
                Api::namespaced(self.client.clone(), &progress.compute.namespace);
            let listed = pods
                .list(&ListParams::default().labels(&format!(
                    "labweaver.io/resource-id={}",
                    progress.compute.resource_id
                )))
                .await?;
            if listed.items.is_empty() {
                next.phase = DeletePhase::Volumes;
            }
            return Ok(next);
        }
        let target = match progress.phase {
            DeletePhase::Entry => progress.entry.as_ref(),
            DeletePhase::Compute => Some(&progress.compute),
            DeletePhase::Volumes => Some(&progress.volume),
            DeletePhase::Policy => Some(&progress.policy),
            DeletePhase::Pods | DeletePhase::Complete => return Ok(next),
        };
        if let Some(target) = target
            && let Some(actual) = self.observe(target).await?
        {
            let params = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: Some(target.uid.clone()),
                    resource_version: actual.resource_version(),
                }),
                propagation_policy: Some(kube::api::PropagationPolicy::Foreground),
                ..DeleteParams::default()
            };
            match self.target_api(target).delete(&target.name, &params).await {
                Ok(_) => {}
                Err(kube::Error::Api(error)) if error.code == 404 => {}
                Err(error) => return Err(error.into()),
            }
            return Ok(next);
        }
        next.phase = progress.phase.after_not_found();
        Ok(next)
    }
}
fn verify_labels(plan: &ContainerPlan, object: &DynamicObject) -> Result<(), CoreError> {
    if !plan
        .labels()
        .iter()
        .all(|(key, value)| object.labels().get(key) == Some(value))
    {
        return Err(CoreError::IdentityChanged);
    }
    Ok(())
}
#[cfg(test)]
mod access_tests {
    use super::*;

    #[test]
    fn stale_session_plan_cannot_attach_multus_or_project_ssh_keys() -> Result<(), CoreError> {
        let project = Uuid::now_v7();
        let image = format!("registry.example/ubuntu@sha256:{}", "a".repeat(64));
        let mut plan = ContainerPlan {
            resource_id: Uuid::now_v7(),
            cluster_id: Uuid::now_v7(),
            stage: Stage::Test,
            owner: ResourceOwner {
                project_id: project,
                owner_id: Uuid::now_v7(),
                owner_service: OwnerService::Sandbox,
            },
            profile: AuthorizedProfile {
                name: "ubuntu".into(),
                image_id: Uuid::now_v7(),
                image: image.clone(),
                cpu: "1".into(),
                memory: "1Gi".into(),
                disk_gib: 5,
                storage_class: "local".into(),
                sudo: false,
                docker_mode: DockerMode::None,
                gpu: None,
                node_group: None,
                egress_policy: "public-web".into(),
                egress_direct: false,
                runtime_node_selector: BTreeMap::from([("labweaver.io/user-runtime".into(), "true".into())]),
                max_timeout_seconds: 60,
                toolbox_image: image,
                docker_mirror: "registry.example".into(),
            },
            spec: ContainerSpec::default(),
            max_expires_at: OffsetDateTime::UNIX_EPOCH,
            mounts: vec![],
            env_revision: 3,
            interfaces: vec![],
            network_annotations: BTreeMap::new(),
            in_course_window: false,
        };
        crate::attached_network::add_access_network(
            &mut plan.network_annotations, plan.stage, project, "172.16.192.0/27",
            crate::attached_network::first_usable("172.16.192.32/27")?,
        );
        let networks = "k8s.v1.cni.cncf.io/networks";
        for service in [OwnerService::Sandbox, OwnerService::Project, OwnerService::Workspace, OwnerService::Experiment] {
            plan.owner.owner_service = service;
            let machine = service != OwnerService::Sandbox;
            assert!(!crate::networks::access_machine(ResourceKind::Task, service));
            assert_eq!(crate::networks::access_machine(ResourceKind::Vm, service), machine);
            let mut object = render_container(&plan)?;
            let template = &mut object.data["spec"]["template"];
            assert_eq!(template["metadata"]["annotations"].get(networks).is_some(), machine);
            assert_eq!(template["metadata"]["annotations"].as_object().unwrap().keys()
                .any(|key| key.ends_with(".ovn.kubernetes.io/routes")), machine);
            assert_eq!(template["metadata"]["annotations"]["labweaver.io/env-revision"], "3");
            let pod = &template["spec"];
            assert_eq!(pod["containers"][0]["command"], json!([RUNTIME_BINARY, "serve"]));
            plan.spec.desktop = true;
            let desktop = render_container(&plan);
            plan.spec.desktop = false;
            if machine {
                let desktop = desktop?;
                let runtime = &desktop.data["spec"]["template"]["spec"]["containers"][0];
                assert_eq!(runtime["command"], json!([RUNTIME_BINARY, "serve", "--desktop"]));
            } else {
                assert!(desktop.is_err());
            }
            let mounted = pod["containers"][0]["volumeMounts"].as_array().is_some_and(|mounts| {
                mounts.iter().any(|mount| mount["mountPath"] == "/var/lib/lw-runtime/ssh-keys")
            });
            let published = pod["volumes"].as_array().is_some_and(|volumes| {
                volumes.iter().any(|volume| volume["secret"]["secretName"] == crate::keys::SECRET_NAME)
            });
            assert_eq!((mounted, published), (machine, machine));
            assert_eq!(pod["hostUsers"], false);
            assert_eq!(has_project_access(template), machine);
            if !machine {
                template["metadata"]["annotations"][networks] = json!(plan.network_annotations[networks]);
                assert!(has_project_access(template));
                assert!(validate_manifest(&plan, &object).is_err());
            }
        }
        plan.owner.owner_service = OwnerService::Workspace;
        plan.mounts.push(AuthorizedMount {
            resource_id: Uuid::from_u128(1),
            claim_name: "private".into(),
            mount_path: crate::pi::PRIVATE.into(),
            sub_path: None,
            read_only: false,
        });
        let agent = render_container(&plan)?;
        let template = &agent.data["spec"]["template"];
        let runtime = &template["spec"]["containers"][0];
        assert!(!has_project_access(template));
        assert_eq!(template["spec"]["automountServiceAccountToken"], false);
        assert_eq!(runtime["securityContext"]["allowPrivilegeEscalation"], false);
        assert_eq!(runtime["securityContext"]["capabilities"]["add"], json!(["CHOWN","KILL","SETGID","SETUID"]));
        assert!(runtime["env"].as_array().is_some_and(|env| env.iter().any(|e|
            e["name"] == "LW_PI_AGENT" && e["value"] == "true")));
        assert!(!template["spec"]["initContainers"].as_array().is_some_and(|containers|
            containers.iter().any(|c| c["command"][0] == "chown")));
        plan.spec.desktop = true;
        assert!(render_container(&plan).is_err());
        plan.spec.desktop = false;
        plan.profile.sudo = true;
        assert!(render_container(&plan).is_err());
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DeletePhase {
    Entry,
    Compute,
    Pods,
    Volumes,
    Policy,
    Complete,
}
impl DeletePhase {
    #[must_use]
    pub const fn after_not_found(self) -> Self {
        match self {
            Self::Entry => Self::Compute,
            Self::Compute => Self::Pods,
            Self::Pods => Self::Volumes,
            Self::Volumes => Self::Policy,
            Self::Policy | Self::Complete => Self::Complete,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteProgress {
    pub phase: DeletePhase,
    pub entry: Option<ResourceRef>,
    pub compute: ResourceRef,
    pub volume: ResourceRef,
    pub policy: ResourceRef,
}
