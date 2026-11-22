//! Concrete Kubernetes container lifecycle, independent of contracts and SQL.
//!
//! Persist `ContainerPlan`, observed `ResourceRef`s and `DeleteProgress` before
//! advancing side effects. Profiles are Resource-validated authorization results;
//! public input is only `ContainerSpec` (unknown fields are rejected). No
//! reconciliation loop reapplies this plan over a user's native manifest edits.

use std::collections::BTreeMap;

use base64::Engine;
use contracts::resource::{DockerMode, GpuRequest, GpuShareMode};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::network::{self, ClusterNetworkFacts, PlatformEndpoint};

pub const METADATA_MANAGER: &str = "labweaver-platform-metadata";
pub const SPEC_MANAGER: &str = "labweaver-resource-spec";
/// Toolbox entrypoint; user images need not ship `lw-runtime` on their PATH.
pub const RUNTIME_BINARY: &str = "/opt/labweaver/bin/lw-runtime";
pub const USER_RUNTIME_CLASS: &str = "labweaver-user";
const NESTED_SECCOMP: &str = "labweaver/user-nested.json";
const NESTED_APPARMOR: &str = "labweaver-user-nested";
const ENV_FILE_KEY: &str = "env.json";
/// Writable container layer (e.g. sudo apt); workspace and Docker data live on the PVC.
const EPHEMERAL_LIMIT: &str = "10Gi";
/// Combined `env` + `secretEnv` value budget.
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

pub use contracts::resource::{OwnerService, ResourceOwner, ResourceRef};

/// Profile after Resource validation: image resolved to its digest, `RuntimeClass`
/// scheduling read from the cluster, placement facts captured at acceptance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuthorizedProfile {
    pub name: String,
    pub image_id: Uuid,
    /// Digest-pinned catalog reference resolved from `image_id`.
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
    /// The policy permits public egress, so only direct-egress nodes qualify.
    pub egress_direct: bool,
    /// Exact `RuntimeClass` scheduling.nodeSelector, read from the selected cluster.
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
        // Privileged Pods in a user namespace get no cgroup namespace; never rendered.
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
    /// `RuntimeClass` selector merged with user-runtime, node group, egress and GPU placement.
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

/// M3.4 name rule shared by `env` and `secretEnv`: runtime-owned names are reserved.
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

/// All privilege-bearing fields intentionally have no representation here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerSpec {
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

/// A stable volume reference resolved and authorized by Resource before persistence.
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
    /// Bumped whenever `env.json` changes so the Pod restarts and rereads it.
    #[serde(default)]
    pub env_revision: u64,
    /// Requested attached-subnet interfaces, authorized at create.
    #[serde(default)]
    pub interfaces: Vec<crate::attached_network::Attachment>,
    /// Kube-OVN/Multus Pod annotations of `interfaces` plus ready links;
    /// computed by the worker before (re)starting the Pod.
    #[serde(default)]
    pub network_annotations: BTreeMap<String, String>,
}

impl ContainerPlan {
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
    /// Pod-only labels; the docker-mode label admits the Pod to the Docker mirror.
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

/// Ordered create targets. Persist each returned UID before applying the next
/// object. Repeated recovery verifies labels and UID, not just a name collision.
/// `env` is the merged plain + decrypted secret environment written to `env.json`;
/// `egress` is the named policy's current content, compiled into the CNP.
pub fn plan_create(
    plan: &ContainerPlan,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[PlatformEndpoint],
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
    // All dedicated objects, including the policy, carry the complete owner set.
    for object in &mut objects {
        object.metadata.labels = Some(plan.labels());
    }
    Ok(objects)
}

/// `env.json` is read once by `lw-runtime serve`; values never appear in the Pod spec.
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

/// Every mode runs the runtime supervisor as container root inside the Pod's
/// user namespace; `lw-runtime` drops to UID 1000 for user processes.
fn runtime_security(profile: &AuthorizedProfile) -> Value {
    let mut security = json!({"runAsUser":0,"runAsGroup":0,"runAsNonRoot":false});
    match profile.docker_mode {
        // `validate` refuses privileged Docker before any rendering.
        DockerMode::None | DockerMode::Privileged => {
            let (escalate, add): (bool, &[&str]) = if profile.sudo {
                (true, &SUDO_CAPABILITIES)
            } else {
                (false, &["CHOWN", "KILL", "SETGID", "SETUID"])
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

/// Pod template annotations: the env revision (restart on `env.json` change)
/// plus attached-network selections, which cannot override platform keys.
fn template_annotations(plan: &ContainerPlan) -> BTreeMap<String, String> {
    let mut annotations = plan.network_annotations.clone();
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
    let env = json!([
        {"name":"LW_POD_UID","valueFrom":{"fieldRef":{"apiVersion":"v1","fieldPath":"metadata.uid"}}},
        {"name":"LW_MAX_EXPIRES_AT","value":plan.max_expires_at.format(&Rfc3339).map_err(|_|CoreError::Invalid("invalid max lifetime"))?},
        {"name":"LW_MAX_TIMEOUT_SECONDS","value":profile.max_timeout_seconds.to_string()},
        {"name":"LW_SUDO","value":profile.sudo.to_string()},
        {"name":"LW_DOCKER_MODE","value":profile.docker_mode.as_str()},
        {"name":"LW_DOCKER_MIRROR","value":profile.docker_mirror},
    ]);
    let mut mounts = vec![
        json!({"name":"toolbox","mountPath":"/opt/labweaver","readOnly":true}),
        json!({"name":"data","mountPath":"/workspace","subPath":"workspace"}),
        json!({"name":"data","mountPath":"/var/lib/lw-runtime","subPath":".lw-runtime"}),
        json!({"name":"env","mountPath":"/run/labweaver/env","readOnly":true}),
    ];
    if profile.docker_mode != DockerMode::None {
        mounts.push(json!({"name":"data","mountPath":"/var/lib/lw-docker","subPath":".docker"}));
    }
    let mut runtime = json!({"name":"runtime","image":profile.image,"command":[RUNTIME_BINARY,"serve"],
        "securityContext":runtime_security(profile),"env":env,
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
                    // A Pod user namespace maps only 65536 ids; an unmapped upper gid is EINVAL in runc.
                    "securityContext":{"seccompProfile":{"type":"RuntimeDefault"},
                        "sysctls":[{"name":"net.ipv4.ping_group_range","value":"0 65535"}]},
                    "initContainers":[{"name":"toolbox","image":profile.toolbox_image,
                        "command":[RUNTIME_BINARY,"install-toolbox","/toolbox"],
                        "securityContext":init_security(&["CHOWN","DAC_OVERRIDE","FOWNER"]),
                        "resources":init_resources(),
                        "volumeMounts":[{"name":"toolbox","mountPath":"/toolbox"}]}],
                    "containers":[runtime],
                    "volumes":[{"name":"data","persistentVolumeClaim":{"claimName":plan.name()}},
                        {"name":"toolbox","emptyDir":{}},
                        {"name":"env","secret":{"secretName":plan.env_secret_name(),"defaultMode":256}}]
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
        // Initialize only the mounted PVC root, never a user-controlled subPath.
        // Subdirectories are created by UID1000 through the ordinary file API.
        if !mount.read_only {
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

/// Native edits may change only ports and replicas. Environment lives in the
/// Resource-owned env Secret; every security and placement field must equal
/// the canonical rendering of the authorized profile.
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
    // Only these server-defaulted fields are removed, never arbitrary inputs.
    strip_server_defaults(&mut actual_spec)?;
    let mut expected_spec = canonical.data["spec"].clone();
    strip_server_defaults(&mut expected_spec)?;
    if !matches!(actual_spec["replicas"].as_i64(), Some(0 | 1)) {
        return Err(CoreError::Invalid("single-replica compute required"));
    }
    expected_spec["replicas"] = actual_spec["replicas"].clone();
    if actual_spec != expected_spec {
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
                // ProcMountType defaulting adds `Default`; `Unmasked` is never stripped.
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
    /// Provision only trusted bootstrap objects returned by `project_objects`.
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
    /// Recovery observes an existing object and returns its identity without
    /// reapplying a stale DB spec. A different owner or recorded UID fails closed.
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
            // POST, not upsert, closes the name-collision race after get_opt.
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
    /// Replace `env.json` of an existing Resource-owned env Secret; a foreign
    /// object under that name fails closed.
    pub async fn apply_env_secret(
        &self,
        plan: &ContainerPlan,
        env: &BTreeMap<String, String>,
    ) -> Result<(), CoreError> {
        self.reapply_owned(plan, render_env_secret(plan, env)?)
            .await
    }
    /// Server-side apply over an existing object this resource created. Missing or
    /// foreign objects fail closed instead of being recreated.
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
        // Forced: creation POSTs under SPEC_MANAGER as an `Update` entry, which SSA
        // treats as a separate owner of the same fields; an unforced apply that
        // changes the template (e.g. a new link annotation) 409s forever.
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
                // Same creation-owner split as `reapply_owned`; the RV precondition
                // above still makes this an optimistic, validated replacement.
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
    /// Persist returned progress before the next call. A successful DELETE is
    /// never a completion signal; only a later `NotFound` advances the phase.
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    /// Named mutation of a rendered Pod template.
    type Injection = (&'static str, fn(&mut Value));
    fn profile() -> AuthorizedProfile {
        AuthorizedProfile {
            name: "ubuntu-24.04".into(),
            image_id: Uuid::nil(),
            image: format!("registry/ubuntu@sha256:{}", "a".repeat(64)),
            cpu: "1".into(),
            memory: "2Gi".into(),
            disk_gib: 5,
            storage_class: "lw-rawfile".into(),
            sudo: false,
            docker_mode: DockerMode::None,
            gpu: None,
            node_group: None,
            egress_policy: "public-web".into(),
            egress_direct: true,
            runtime_node_selector: BTreeMap::from([(
                "labweaver.io/user-runtime".into(),
                "true".into(),
            )]),
            max_timeout_seconds: 3600,
            toolbox_image: format!("registry/toolbox@sha256:{}", "b".repeat(64)),
            docker_mirror: "docker-mirror.lw-registry.svc:5000".into(),
        }
    }
    pub(crate) fn plan() -> ContainerPlan {
        ContainerPlan {
            resource_id: Uuid::nil(),
            cluster_id: Uuid::nil(),
            stage: Stage::Test,
            max_expires_at: OffsetDateTime::UNIX_EPOCH,
            owner: ResourceOwner {
                project_id: Uuid::nil(),
                owner_service: OwnerService::Sandbox,
                owner_id: Uuid::nil(),
            },
            profile: profile(),
            spec: ContainerSpec::default(),
            mounts: vec![],
            env_revision: 0,
            interfaces: vec![],
            network_annotations: BTreeMap::new(),
        }
    }
    fn with(mutate: impl FnOnce(&mut AuthorizedProfile)) -> ContainerPlan {
        let mut plan = plan();
        mutate(&mut plan.profile);
        plan
    }
    fn security(plan: &ContainerPlan) -> Result<Value, CoreError> {
        Ok(render_container(plan)?.data["spec"]["template"]["spec"]["containers"][0]
            ["securityContext"]
            .clone())
    }
    #[test]
    fn security_and_labels_are_profile_owned() -> Result<(), CoreError> {
        let plan = plan();
        let object = render_container(&plan)?;
        let pod = &object.data["spec"]["template"]["spec"];
        assert_eq!(object.labels(), &plan.labels());
        assert_eq!(pod["hostUsers"], false);
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(pod["enableServiceLinks"], false);
        assert_eq!(pod["runtimeClassName"], USER_RUNTIME_CLASS);
        assert_eq!(
            pod["securityContext"]["sysctls"][0],
            json!({"name":"net.ipv4.ping_group_range","value":"0 65535"})
        );
        assert_eq!(
            pod["nodeSelector"],
            json!({"labweaver.io/user-runtime":"true","labweaver.io/egress-direct":"true"})
        );
        let toolbox = &pod["initContainers"][0];
        assert_eq!(toolbox["name"], "toolbox");
        assert_eq!(toolbox["image"], plan.profile.toolbox_image);
        assert_eq!(
            toolbox["command"],
            json!([RUNTIME_BINARY, "install-toolbox", "/toolbox"])
        );
        assert_eq!(
            toolbox["securityContext"]["capabilities"]["add"],
            json!(["CHOWN", "DAC_OVERRIDE", "FOWNER"])
        );
        let runtime = &pod["containers"][0];
        assert_eq!(runtime["command"], json!([RUNTIME_BINARY, "serve"]));
        assert_eq!(
            runtime["resources"]["requests"],
            runtime["resources"]["limits"]
        );
        assert_eq!(runtime["resources"]["limits"]["ephemeral-storage"], "10Gi");
        let env: Vec<_> = runtime["env"]
            .as_array()
            .ok_or(CoreError::Invalid("env"))?
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert_eq!(
            env,
            [
                "LW_POD_UID",
                "LW_MAX_EXPIRES_AT",
                "LW_MAX_TIMEOUT_SECONDS",
                "LW_SUDO",
                "LW_DOCKER_MODE",
                "LW_DOCKER_MIRROR"
            ]
        );
        let mounts: Vec<_> = runtime["volumeMounts"]
            .as_array()
            .ok_or(CoreError::Invalid("mounts"))?
            .iter()
            .filter_map(|m| m["mountPath"].as_str())
            .collect();
        assert_eq!(
            mounts,
            [
                "/opt/labweaver",
                "/workspace",
                "/var/lib/lw-runtime",
                "/run/labweaver/env"
            ]
        );
        // Receipts and output must survive Pod restarts, so runtime state stays a subPath
        // of the data PVC (lw-runtime keeps its own ENOSPC reserve there): never an
        // emptyDir, and no hostPath anywhere.
        let state = runtime["volumeMounts"]
            .as_array()
            .and_then(|m| m.iter().find(|m| m["mountPath"] == "/var/lib/lw-runtime"))
            .ok_or(CoreError::Invalid("runtime state mount"))?;
        assert_eq!(state["name"], "data");
        assert_eq!(state["subPath"], ".lw-runtime");
        let volumes = pod["volumes"]
            .as_array()
            .ok_or(CoreError::Invalid("volumes"))?;
        assert!(volumes.iter().any(|v| v["name"] == "data"
            && v["persistentVolumeClaim"]["claimName"] == plan.name().as_str()));
        assert!(volumes.iter().all(|v| v.get("hostPath").is_none()));
        assert!(pod.get("serviceAccountName").is_none());
        let claim = super::super::storage::workspace_claim(&plan)?;
        assert_eq!(claim.data["spec"]["storageClassName"], "lw-rawfile");
        assert_eq!(claim.data["spec"]["accessModes"], json!(["ReadWriteOnce"]));
        assert_eq!(
            claim.data["spec"]["resources"]["requests"]["storage"],
            "5Gi"
        );
        assert!(claim.metadata.owner_references.is_none());
        assert_eq!(validate_manifest(&plan, &object)?.spec, plan.spec);
        Ok(())
    }
    #[test]
    fn none_mode_without_sudo_is_minimal() -> Result<(), CoreError> {
        let security = security(&plan())?;
        assert_eq!(security["allowPrivilegeEscalation"], false);
        assert_eq!(security["privileged"], false);
        assert_eq!(security["runAsUser"], 0);
        assert_eq!(
            security["capabilities"],
            json!({"drop":["ALL"],"add":["CHOWN","KILL","SETGID","SETUID"]})
        );
        assert_eq!(security["seccompProfile"]["type"], "RuntimeDefault");
        assert_eq!(security["appArmorProfile"]["type"], "RuntimeDefault");
        assert!(security.get("procMount").is_none());
        Ok(())
    }
    #[test]
    fn none_mode_with_sudo_allows_escalation_with_default_set() -> Result<(), CoreError> {
        let security = security(&with(|p| p.sudo = true))?;
        assert_eq!(security["allowPrivilegeEscalation"], true);
        assert_eq!(security["privileged"], false);
        assert_eq!(security["capabilities"]["add"], json!(SUDO_CAPABILITIES));
        assert_eq!(security["seccompProfile"]["type"], "RuntimeDefault");
        assert!(security.get("procMount").is_none());
        Ok(())
    }
    #[test]
    fn rootless_mode_uses_nested_profiles_and_tun() -> Result<(), CoreError> {
        let plan = with(|p| p.docker_mode = DockerMode::Rootless);
        let object = render_container(&plan)?;
        let pod = &object.data["spec"]["template"]["spec"];
        let runtime = &pod["containers"][0];
        let security = &runtime["securityContext"];
        assert_eq!(pod["runtimeClassName"], USER_RUNTIME_CLASS);
        assert_eq!(security["procMount"], "Unmasked");
        assert_eq!(security["allowPrivilegeEscalation"], true);
        assert_eq!(security["privileged"], false);
        assert_eq!(
            security["seccompProfile"],
            json!({"type":"Localhost","localhostProfile":"labweaver/user-nested.json"})
        );
        assert_eq!(
            security["appArmorProfile"],
            json!({"type":"Localhost","localhostProfile":"labweaver-user-nested"})
        );
        assert_eq!(
            runtime["resources"]["limits"]["devices.kubevirt.io/tun"],
            "1"
        );
        assert_eq!(
            object.data["spec"]["template"]["metadata"]["labels"]["labweaver.io/docker-mode"],
            "rootless"
        );
        assert!(object.labels().get("labweaver.io/docker-mode").is_none());
        assert!(
            runtime["volumeMounts"]
                .as_array()
                .is_some_and(|m| m.iter().any(|m| m["mountPath"] == "/var/lib/lw-docker"))
        );
        assert_eq!(validate_manifest(&plan, &object)?.spec, plan.spec);
        Ok(())
    }
    #[test]
    fn gpu_and_node_group_placement() -> Result<(), CoreError> {
        let exclusive = with(|p| {
            p.gpu = Some(GpuRequest {
                mode: GpuShareMode::Exclusive,
                count: 1,
            });
            p.node_group = Some("gpu-p40".into());
        });
        let pod = &render_container(&exclusive)?.data["spec"]["template"]["spec"];
        assert_eq!(
            pod["containers"][0]["resources"]["limits"]["nvidia.com/gpu"],
            "1"
        );
        assert_eq!(pod["nodeSelector"]["labweaver.io/node-group"], "gpu-p40");
        assert_eq!(pod["nodeSelector"]["labweaver.io/gpu-node"], "true");
        let shared = with(|p| {
            p.gpu = Some(GpuRequest {
                mode: GpuShareMode::TimeSlice,
                count: 1,
            });
        });
        let pod = &render_container(&shared)?.data["spec"]["template"]["spec"];
        assert_eq!(
            pod["containers"][0]["resources"]["requests"]["nvidia.com/gpu.shared"],
            "1"
        );
        assert!(
            pod["containers"][0]["resources"]["limits"]
                .get("nvidia.com/gpu")
                .is_none()
        );
        let offline = with(|p| p.egress_direct = false);
        assert!(
            render_container(&offline)?.data["spec"]["template"]["spec"]["nodeSelector"]
                .get("labweaver.io/egress-direct")
                .is_none()
        );
        let privileged = with(|p| p.docker_mode = DockerMode::Privileged);
        assert!(render_container(&privileged).is_err());
        let multi_slice = with(|p| {
            p.gpu = Some(GpuRequest {
                mode: GpuShareMode::TimeSlice,
                count: 2,
            });
        });
        assert!(render_container(&multi_slice).is_err());
        Ok(())
    }
    #[test]
    fn privilege_inputs_are_rejected() -> Result<(), CoreError> {
        for field in [
            "securityContext",
            "runtimeClassName",
            "hostNetwork",
            "hostPath",
            "hostUsers",
            "serviceAccountName",
            "namespace",
        ] {
            assert!(serde_json::from_value::<ContainerSpec>(json!({field:true})).is_err());
        }
        let plan = plan();
        let injections: [Injection; 5] = [
            ("privileged", |pod| {
                pod["containers"][0]["securityContext"]["privileged"] = json!(true);
            }),
            ("hostUsers", |pod| pod["hostUsers"] = json!(true)),
            ("procMount", |pod| {
                pod["containers"][0]["securityContext"]["procMount"] = json!("Unmasked");
            }),
            ("runtimeClass", |pod| {
                pod["runtimeClassName"] = json!("labweaver-privileged");
            }),
            ("seccomp", |pod| {
                pod["containers"][0]["securityContext"]["seccompProfile"] =
                    json!({"type":"Unconfined"});
            }),
        ];
        for (case, inject) in injections {
            let mut manifest = render_container(&plan)?;
            inject(&mut manifest.data["spec"]["template"]["spec"]);
            assert!(
                validate_manifest(&plan, &manifest).is_err(),
                "{case} accepted"
            );
        }
        // A rootless plan cannot be downgraded to masked /proc by a native edit either.
        let rootless = with(|p| p.docker_mode = DockerMode::Rootless);
        let mut manifest = render_container(&rootless)?;
        manifest.data["spec"]["template"]["spec"]["containers"][0]["securityContext"]["privileged"] =
            json!(true);
        assert!(validate_manifest(&rootless, &manifest).is_err());
        Ok(())
    }
    #[test]
    fn native_manifest_accepts_only_server_defaults_and_authorized_form_fields()
    -> Result<(), CoreError> {
        let plan = plan();
        let mut manifest = render_container(&plan)?;
        manifest.data["spec"]["replicas"] = json!(0);
        manifest.data["spec"]["template"]["spec"]["serviceAccountName"] = json!("default");
        manifest.data["spec"]["template"]["spec"]["dnsPolicy"] = json!("ClusterFirst");
        manifest.data["spec"]["template"]["spec"]["containers"][0]["securityContext"]["procMount"] =
            json!("Default");
        assert!(validate_manifest(&plan, &manifest).is_ok());
        manifest.data["spec"]["template"]["spec"]["dnsPolicy"] = json!("Default");
        assert!(validate_manifest(&plan, &manifest).is_err());
        let mut ported = render_container(&plan)?;
        ported.data["spec"]["template"]["spec"]["containers"][0]["ports"] =
            json!([{"containerPort":8080,"protocol":"TCP"}]);
        assert_eq!(validate_manifest(&plan, &ported)?.spec.ports, vec![8080]);
        let mut altered = render_container(&plan)?;
        altered.data["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] =
            json!("forged-pod-uid");
        assert!(validate_manifest(&plan, &altered).is_err());
        let mut user_env = render_container(&plan)?;
        if let Some(env) =
            user_env.data["spec"]["template"]["spec"]["containers"][0]["env"].as_array_mut()
        {
            env.push(json!({"name":"A","value":"1"}));
        }
        assert!(validate_manifest(&plan, &user_env).is_err());
        let mut no_scheduling = plan;
        no_scheduling.profile.runtime_node_selector.clear();
        assert!(matches!(
            render_container(&no_scheduling),
            Err(CoreError::RuntimeScheduling)
        ));
        Ok(())
    }
    #[test]
    fn env_name_rules_and_secret_rendering() -> Result<(), CoreError> {
        for valid in ["A", "_x", "TOKEN_2", &"a".repeat(64)] {
            assert!(valid_env_name(valid), "{valid}");
        }
        for invalid in [
            "",
            "1A",
            "A-B",
            "LW_X",
            "LABWEAVER_X",
            "LD_PRELOAD",
            "PATH",
            "HOME",
            "USER",
            &"a".repeat(65),
        ] {
            assert!(!valid_env_name(invalid), "{invalid}");
        }
        let mut plan = plan();
        plan.spec
            .env
            .insert("A".into(), "x".repeat(ENV_VALUE_BUDGET + 1));
        assert!(validate_user_spec(&plan.spec).is_err());
        plan.spec.env.clear();
        let env = BTreeMap::from([("A".to_owned(), "1".to_owned())]);
        let secret = render_env_secret(&plan, &env)?;
        assert_eq!(
            secret.metadata.name.as_deref(),
            Some(plan.env_secret_name().as_str())
        );
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(secret.data["data"]["env.json"].as_str().unwrap_or_default())
            .map_err(|_| CoreError::Invalid("base64"))?;
        assert_eq!(
            serde_json::from_slice::<BTreeMap<String, String>>(&decoded)?,
            env
        );
        let objects = plan_create(
            &plan,
            &network::ClusterNetworkFacts {
                pod_cidrs: vec!["10.0.0.0/8".into()],
                service_cidrs: vec!["10.96.0.0/12".into()],
                node_cidrs: vec!["203.0.113.0/24".into()],
                dns_namespace: "kube-system".into(),
                dns_service: "kube-dns".into(),
            },
            &[],
            &network::EgressDefinition::none(),
            &env,
        )?;
        let kinds: Vec<_> = objects
            .iter()
            .filter_map(|o| o.types.as_ref().map(|t| t.kind.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                "CiliumNetworkPolicy",
                "PersistentVolumeClaim",
                "Secret",
                "StatefulSet"
            ]
        );
        Ok(())
    }
    #[test]
    fn deletion_requires_not_found_for_each_phase() {
        assert_eq!(DeletePhase::Entry.after_not_found(), DeletePhase::Compute);
        assert_eq!(DeletePhase::Compute.after_not_found(), DeletePhase::Pods);
        assert_eq!(DeletePhase::Pods.after_not_found(), DeletePhase::Volumes);
        assert_eq!(DeletePhase::Volumes.after_not_found(), DeletePhase::Policy);
        assert_eq!(DeletePhase::Policy.after_not_found(), DeletePhase::Complete);
    }
    #[tokio::test]
    async fn delete_acknowledgement_never_advances_before_not_found()
    -> Result<(), Box<dyn std::error::Error>> {
        use axum::{
            body::{Body, to_bytes},
            http::{Request, Response, StatusCode},
        };
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};

        let target = |kind: &str, version: &str| ResourceRef {
            resource_id: Uuid::nil(),
            cluster_id: Uuid::nil(),
            api_version: version.into(),
            kind: kind.into(),
            namespace: "project".into(),
            name: "r-test".into(),
            uid: format!("{kind}-uid"),
        };
        let mut progress = DeleteProgress {
            phase: DeletePhase::Entry,
            entry: Some(target("Service", "v1")),
            compute: target("StatefulSet", "apps/v1"),
            volume: target("PersistentVolumeClaim", "v1"),
            policy: target("CiliumNetworkPolicy", "cilium.io/v2"),
        };
        let mut script = VecDeque::new();
        for (resource, plural) in [
            (progress.entry.as_ref(), "services"),
            (Some(&progress.compute), "statefulsets"),
            (Some(&progress.volume), "persistentvolumeclaims"),
            (Some(&progress.policy), "ciliumnetworkpolicies"),
        ] {
            if plural == "persistentvolumeclaims" {
                script.push_back(("GET", "pods".to_owned(), StatusCode::OK, json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"9"},"items":[]}), None));
            }
            let resource = resource.ok_or("target missing")?;
            let path = format!("{plural}/r-test");
            script.push_back(("GET",path.clone(),StatusCode::OK,json!({"apiVersion":resource.api_version,"kind":resource.kind,
                "metadata":{"name":resource.name,"namespace":resource.namespace,"uid":resource.uid,"resourceVersion":"7"}}),None));
            script.push_back((
                "DELETE",
                path.clone(),
                StatusCode::OK,
                json!({"apiVersion":"v1","kind":"Status","status":"Success"}),
                Some(resource.uid.clone()),
            ));
            script.push_back(("GET",path,StatusCode::NOT_FOUND,json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"NotFound","code":404,"message":"gone"}),None));
        }
        let script = Arc::new(Mutex::new(script));
        let pending = script.clone();
        let service = tower::service_fn(move |request: Request<kube::client::Body>| {
            let pending = pending.clone();
            async move {
                let (method, path, status, response, uid) = pending
                    .lock()
                    .map_err(|error| std::io::Error::other(error.to_string()))?
                    .pop_front()
                    .ok_or_else(|| std::io::Error::other("unexpected request"))?;
                assert_eq!(request.method().as_str(), method);
                assert!(request.uri().path().ends_with(&path));
                if let Some(uid) = uid {
                    let body = to_bytes(Body::new(request.into_body()), 8192)
                        .await
                        .map_err(std::io::Error::other)?;
                    let body: Value = serde_json::from_slice(&body)?;
                    assert_eq!(body["preconditions"]["uid"], uid);
                    assert_eq!(body["preconditions"]["resourceVersion"], "7");
                }
                Response::builder()
                    .status(status)
                    .body(Body::from(response.to_string()))
                    .map_err(std::io::Error::other)
            }
        });
        let client = ContainerClient::new(Client::new(service, "default"));
        for phase in [
            DeletePhase::Entry,
            DeletePhase::Compute,
            DeletePhase::Volumes,
            DeletePhase::Policy,
        ] {
            if progress.phase == DeletePhase::Pods {
                progress = client.advance_delete(&progress).await?;
            }
            assert_eq!(progress.phase, phase);
            progress = client.advance_delete(&progress).await?;
            assert_eq!(progress.phase, phase, "DELETE accepted is not completion");
            progress = client.advance_delete(&progress).await?;
            assert_eq!(progress.phase, phase.after_not_found());
        }
        assert_eq!(progress.phase, DeletePhase::Complete);
        assert_eq!(
            client.advance_delete(&progress).await?.phase,
            DeletePhase::Complete
        );
        assert!(script.lock().map_err(|error| error.to_string())?.is_empty());
        Ok(())
    }
}
