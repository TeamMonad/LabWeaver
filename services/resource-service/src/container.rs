//! Concrete Kubernetes container lifecycle, independent of contracts and SQL.
//!
//! Persist `ContainerPlan`, observed `ResourceRef`s and `DeleteProgress` before
//! advancing side effects. Profiles are trusted authorization results; public
//! input is only `ContainerSpec` (unknown fields are rejected). No reconciliation
//! loop reapplies this plan over a user's native manifest edits.

use std::collections::BTreeMap;

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::network::{self, ClusterNetworkFacts, EgressEndpoint};

pub const METADATA_MANAGER: &str = "labweaver-platform-metadata";
pub const SPEC_MANAGER: &str = "labweaver-resource-spec";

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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthorizedProfile {
    pub name: String,
    pub image_digest: String,
    pub cpu: String,
    pub memory: String,
    pub disk_gib: u32,
    pub storage_class: String,
    pub runtime_class: String,
    /// Exact `RuntimeClass` scheduling.nodeSelector, read from the selected cluster.
    pub runtime_node_selector: BTreeMap<String, String>,
    pub egress_extra: Vec<EgressEndpoint>,
    pub max_timeout_seconds: u64,
}

impl AuthorizedProfile {
    #[must_use]
    pub fn python_data(
        image_digest: String,
        runtime_node_selector: BTreeMap<String, String>,
        storage_class: String,
    ) -> Self {
        Self {
            name: "python-data".into(),
            image_digest,
            cpu: "1".into(),
            memory: "2Gi".into(),
            disk_gib: 5,
            storage_class,
            runtime_class: "labweaver-sandbox".into(),
            runtime_node_selector,
            egress_extra: vec![],
            max_timeout_seconds: 3600,
        }
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.runtime_node_selector.is_empty() {
            return Err(CoreError::RuntimeScheduling);
        }
        if self.runtime_class.is_empty()
            || self.disk_gib == 0
            || self.cpu.is_empty()
            || self.memory.is_empty()
            || self.storage_class.is_empty()
            || !self.image_digest.contains("@sha256:")
        {
            return Err(CoreError::Invalid(
                "profile requires runtime, resources, storage and digest-pinned image",
            ));
        }
        Ok(())
    }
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
    for name in spec.env.keys() {
        // Runtime's own configuration cannot be overridden by untrusted input.
        if name.starts_with("LW_")
            || name.starts_with("LABWEAVER_")
            || name.starts_with("LD_")
            || name == "PATH"
            || name.is_empty()
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(CoreError::Invalid("reserved or invalid environment name"));
        }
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
}

impl ContainerPlan {
    #[must_use]
    pub fn name(&self) -> String {
        format!("r-{}", self.resource_id.simple())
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
}

/// Ordered create targets. Persist each returned UID before applying the next
/// object. Repeated recovery verifies labels and UID, not just a name collision.
pub fn plan_create(
    plan: &ContainerPlan,
    facts: &ClusterNetworkFacts,
    platform_endpoints: &[EgressEndpoint],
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
            &plan.profile.egress_extra,
        )?,
        super::storage::workspace_claim(plan)?,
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

pub fn render_container(plan: &ContainerPlan) -> Result<DynamicObject, CoreError> {
    plan.profile.validate()?;
    validate_user_spec(&plan.spec)?;
    let security = json!({"runAsUser":0,"runAsGroup":0,"runAsNonRoot":false,"privileged":false,
        "allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"],"add":["SETUID","SETGID","KILL","CHOWN"]},
        "seccompProfile":{"type":"RuntimeDefault"}});
    let selector = json!({"labweaver.io/resource-id":plan.resource_id.to_string()});
    let mut env: Vec<_> = plan
        .spec
        .env
        .iter()
        .map(|(name, value)| json!({"name":name,"value":value}))
        .collect();
    env.extend([
        json!({"name":"LW_POD_UID","valueFrom":{"fieldRef":{"fieldPath":"metadata.uid"}}}),
        json!({"name":"LW_MAX_EXPIRES_AT","value":plan.max_expires_at.format(&Rfc3339).map_err(|_|CoreError::Invalid("invalid max lifetime"))?}),
        json!({"name":"LW_MAX_TIMEOUT_SECONDS","value":plan.profile.max_timeout_seconds.to_string()}),
    ]);
    let ports: Vec<_> = plan
        .spec
        .ports
        .iter()
        .map(|port| json!({"containerPort":port,"protocol":"TCP"}))
        .collect();
    let mut object = network::dynamic(
        "apps/v1",
        "StatefulSet",
        json!({
            "metadata":{"name":plan.name(),"namespace":plan.namespace(),"labels":plan.labels()},
            "spec":{"replicas":1,"serviceName":plan.name(),"selector":{"matchLabels":selector},
                "template":{"metadata":{"labels":plan.labels()},"spec":{
                    "runtimeClassName":plan.profile.runtime_class,"nodeSelector":plan.profile.runtime_node_selector,
                    "hostNetwork":false,"hostPID":false,"hostIPC":false,"automountServiceAccountToken":false,
                    "securityContext":{"seccompProfile":{"type":"RuntimeDefault"}},
                    "initContainers":[{"name":"workspace-init","image":plan.profile.image_digest,
                        "command":["/bin/sh","-ec","mkdir -p /volume/workspace /volume/.lw-runtime; chmod 0700 /volume/.lw-runtime; chown 0:0 /volume/.lw-runtime; chown 1000:1000 /volume/workspace"],
                        "securityContext":security,"resources":{"requests":{"cpu":"10m","memory":"32Mi"},"limits":{"cpu":"100m","memory":"64Mi"}},
                        "volumeMounts":[{"name":"data","mountPath":"/volume"}]}],
                    "containers":[{"name":"runtime","image":plan.profile.image_digest,"command":["lw-runtime","serve"],
                        "securityContext":security,"env":env,"ports":ports,
                        "resources":{"requests":{"cpu":plan.profile.cpu,"memory":plan.profile.memory},
                            "limits":{"cpu":plan.profile.cpu,"memory":plan.profile.memory}},
                        "volumeMounts":[{"name":"data","mountPath":"/workspace","subPath":"workspace"},
                            {"name":"data","mountPath":"/var/lib/lw-runtime","subPath":".lw-runtime"}]}],
                    "volumes":[{"name":"data","persistentVolumeClaim":{"claimName":plan.name()}}]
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
            pod["initContainers"].as_array_mut().ok_or(CoreError::Invalid("init container array missing"))?.push(json!({
                "name":format!("bound-init-{index}"),"image":plan.profile.image_digest,
                "command":["chown","1000:1000","/volume"],
                "securityContext":security,
                "resources":{"requests":{"cpu":"10m","memory":"32Mi"},"limits":{"cpu":"100m","memory":"64Mi"}},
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

/// Native edits use the same form validation, then a canonical comparison of
/// every privileged field. Status and apiserver metadata are not user inputs.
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
    let entries = container["env"]
        .as_array()
        .ok_or(CoreError::Invalid("env must be an array"))?;
    updated.spec.env = entries
        .iter()
        .filter(|entry| {
            !entry["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("LW_"))
        })
        .map(|entry| {
            serde_json::from_value::<EnvEntry>(entry.clone()).map(|entry| (entry.name, entry.value))
        })
        .collect::<Result<_, _>>()?;
    let ports = serde_json::from_value::<Vec<PortEntry>>(container["ports"].clone())?;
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
#[serde(deny_unknown_fields)]
struct EnvEntry {
    name: String,
    value: String,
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
        ("enableServiceLinks", json!(true)),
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
    async fn verify_runtime_class(&self, profile: &AuthorizedProfile) -> Result<(), CoreError> {
        let api: Api<k8s_openapi::api::node::v1::RuntimeClass> = Api::all(self.client.clone());
        let class = api.get(&profile.runtime_class).await?;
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
                &PatchParams::apply(SPEC_MANAGER),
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
mod tests {
    use super::*;
    fn plan() -> ContainerPlan {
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
            profile: AuthorizedProfile::python_data(
                format!("registry/python@sha256:{}", "a".repeat(64)),
                BTreeMap::from([("labweaver.io/runsc".into(), "verified".into())]),
                "nfs-rwx".into(),
            ),
            spec: ContainerSpec::default(),
            mounts: vec![],
        }
    }
    #[test]
    fn security_and_labels_are_profile_owned() -> Result<(), CoreError> {
        let plan = plan();
        let object = render_container(&plan)?;
        let pod = &object.data["spec"]["template"]["spec"];
        assert_eq!(object.labels(), &plan.labels());
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(pod["runtimeClassName"], "labweaver-sandbox");
        assert_eq!(
            pod["containers"][0]["securityContext"]["capabilities"]["drop"],
            json!(["ALL"])
        );
        assert_eq!(
            pod["containers"][0]["securityContext"]["allowPrivilegeEscalation"],
            false
        );
        assert_eq!(pod["containers"][0]["securityContext"]["runAsUser"], 0);
        assert_eq!(
            pod["containers"][0]["volumeMounts"][1]["subPath"],
            ".lw-runtime"
        );
        assert_eq!(
            pod["containers"][0]["securityContext"]["capabilities"]["add"],
            json!(["SETUID", "SETGID", "KILL", "CHOWN"])
        );
        assert_eq!(pod["hostNetwork"], false);
        assert_eq!(pod["hostPID"], false);
        assert_eq!(pod["hostIPC"], false);
        assert_eq!(
            pod["nodeSelector"],
            serde_json::to_value(&plan.profile.runtime_node_selector)?
        );
        assert_eq!(
            object
                .labels()
                .get("labweaver.io/owner-service")
                .map(String::as_str),
            Some("sandbox")
        );
        let claim = super::super::storage::workspace_claim(&plan)?;
        assert_eq!(
            claim.data["spec"]["resources"]["requests"]["storage"],
            "5Gi"
        );
        assert!(claim.metadata.owner_references.is_none());
        assert!(pod.get("serviceAccountName").is_none());
        assert_eq!(validate_manifest(&plan, &object)?.spec, plan.spec);
        Ok(())
    }
    #[test]
    fn privilege_inputs_are_rejected() -> Result<(), CoreError> {
        for field in [
            "securityContext",
            "runtimeClassName",
            "hostNetwork",
            "hostPath",
            "serviceAccountName",
            "namespace",
        ] {
            assert!(serde_json::from_value::<ContainerSpec>(json!({field:true})).is_err());
        }
        let plan = plan();
        let mut manifest = render_container(&plan)?;
        manifest.data["spec"]["template"]["spec"]["containers"][0]["securityContext"]["privileged"] =
            json!(true);
        assert!(validate_manifest(&plan, &manifest).is_err());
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
        assert!(validate_manifest(&plan, &manifest).is_ok());
        manifest.data["spec"]["template"]["spec"]["dnsPolicy"] = json!("Default");
        assert!(validate_manifest(&plan, &manifest).is_err());
        let mut altered = render_container(&plan)?;
        altered.data["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] =
            json!("forged-pod-uid");
        assert!(validate_manifest(&plan, &altered).is_err());
        let mut no_scheduling = plan;
        no_scheduling.profile.runtime_node_selector.clear();
        assert!(matches!(
            render_container(&no_scheduling),
            Err(CoreError::RuntimeScheduling)
        ));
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
