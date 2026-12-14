//! The routing exercise has one deployment-approved disk, template and verifier.
//! Nothing in a submission, teacher material or user-supplied VM spec is a target.
mod guest;
mod job;

use crate::{
    Error, api::ApiState, container::CoreError, identity::{Actor, fact_id},
    kubevirt::{ResourceContext, VmClient, VmPlan}, settings::Platform, task::TaskSpec,
    vm::{self, VmRecord}, worker::Worker,
};
use contracts::resource::{
    CreateResource, ImageKind, ImageSource, ImageStatus, OwnerService, Resource, ResourceKind,
    ResourceStatus, VmFirmware, VmResourceSpec,
};
use k8s_openapi::api::core::v1::Pod;
use kube::{Api, ResourceExt, api::ListParams};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, BTreeSet}, net::Ipv4Addr};
use uuid::Uuid;

pub(crate) use guest::{prepare_seed, trust_name};
pub(crate) use job::{abort, cleanup, create, policy, render, result};

const STUDENT: &str = "lw-student";
const PROBE: &str = "lw-probe";
const COMMAND: &str = "lw-route-v1";
pub(crate) const ARGV: [&str; 2] = ["python3", "/opt/lw-probe.py"];
const MAX_AGE: i64 = 300;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Deployment {
    image_sha256: String,
    template_version_id: Uuid,
    grader_digest: String,
}

impl Deployment {
    pub(crate) fn valid(&self, images: &[crate::settings::BuiltinImage]) -> bool {
        !self.template_version_id.is_nil()
            && crate::images::valid_digest(&format!("sha256:{}", self.image_sha256))
            && crate::images::digest_image(&self.grader_digest)
            && images.iter().any(|i| i.kind == ImageKind::Container
                && i.name == "grader-templates" && i.reference == self.grader_digest)
    }
}

fn deployment(platform: &Platform, version: Uuid) -> Result<&Deployment, Error> {
    platform.routing_sample.as_ref().filter(|config| config.template_version_id == version)
        .ok_or_else(|| Error::capability("This deployment has not approved the managed routing template"))
}

pub(crate) fn pinned(platform: &Platform, digest: Option<&str>) -> bool {
    platform.routing_sample.as_ref().is_some_and(|config| {
        digest.and_then(|d| d.strip_prefix("sha256:")) == Some(config.image_sha256.as_str())
    })
}

pub(crate) fn invalid() -> Error {
    Error::unprocessable("invalid_evidence", "No authenticated live routing evidence; manual review required")
}

async fn workspace<T: DeserializeOwned>(worker: &Worker, path: &str) -> Result<T, Error> {
    let base = worker.platform.routing_workspace.as_ref().ok_or_else(invalid)?;
    let target = base.join(path).map_err(|_| Error::forbidden())?;
    if target.scheme() != "https" || target.origin() != base.origin() {
        return Err(Error::forbidden());
    }
    let mut headers = http::HeaderMap::new();
    worker.outbound_tokens.bearer_auth_for(&mut headers, "labweaver-workspace", &BTreeSet::from(["invoke".into()]))
        .await.map_err(|_| Error::unavailable("Workspace authorization unavailable"))?;
    let response = worker.outbound_http.get(target).headers(headers)
        .timeout(std::time::Duration::from_secs(10)).send().await?;
    if !response.status().is_success() {
        return Err(Error::capability("Workspace did not certify the routing exercise"));
    }
    response.json().await.map_err(|_| Error::capability("Invalid routing exercise identity"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Template {
    template_version_id: Uuid,
    image_id: Uuid,
    report_image_id: Uuid,
}

async fn approved_images(state: &ApiState, setup: &Deployment, disk: Uuid, report: Uuid) -> Result<(), Error> {
    let disk = crate::catalog::load(&state.store.pool, disk).await?;
    let report = crate::catalog::load(&state.store.pool, report).await?;
    if disk.kind != ImageKind::VmDisk || disk.status != ImageStatus::Ready || disk.project_id.is_some()
        || !matches!(&disk.source, ImageSource::Upload(u) if u.sha256 == setup.image_sha256)
        || !pinned(&state.platform, disk.digest.as_deref())
        || !disk.vm_capabilities.is_some_and(|c| c.default_user == STUDENT && !c.guest_agent)
        || report.kind != ImageKind::Container || report.status != ImageStatus::Ready || report.project_id.is_some()
        || !matches!(report.source, ImageSource::Builtin(b) if b.name == "ubuntu-24.04")
        || !state.platform.builtin_images.iter().any(|i| i.name == "ubuntu-24.04"
            && report.digest.as_ref() == Some(&i.reference))
    {
        return Err(Error::capability("Managed routing images are not approved and ready"));
    }
    Ok(())
}

pub async fn validate_release(state: &ApiState, version: Uuid, grader: &str) -> Result<(), Error> {
    let setup = deployment(&state.platform, version)?;
    if setup.grader_digest != grader {
        return Err(Error::capability("Unapproved routing grader"));
    }
    let proof: Template = workspace(&state.worker, &format!("/internal/v1/templates/{version}/routing-sample")).await?;
    if proof.template_version_id != version { return Err(Error::forbidden()); }
    approved_images(state, setup, proof.image_id, proof.report_image_id).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role { Client, Router, Server }

impl Role {
    fn links(self) -> &'static [&'static str] {
        match self {
            Self::Client => &["lan-a"],
            Self::Router => &["lan-a", "lan-b"],
            Self::Server => &["lan-b"],
        }
    }
    pub(crate) fn address(self, interface: &str) -> Option<Ipv4Addr> {
        if !self.links().contains(&interface) { return None; }
        Some(Ipv4Addr::new(192,168,if interface == "lan-a" { 40 } else { 50 },
            if self == Self::Router { 2 } else { 3 }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Enrollment {
    assignment_id: Uuid,
    template_version_id: Uuid,
    image_id: Uuid,
    pub(crate) role: Role,
}

fn owned(resource: &Resource, project: Uuid, cluster: Uuid, workspace: Uuid, kind: ResourceKind) -> bool {
    resource.kind == kind && resource.project_id == project && resource.cluster_id == cluster
        && resource.owner.owner_service == OwnerService::Workspace && resource.owner.owner_id == workspace
        && resource.status == ResourceStatus::Ready
}

pub(crate) async fn enroll(
    state: &ApiState, actor: &Actor, body: &CreateResource, spec: &VmResourceSpec,
    digest: Option<&str>, declared_user: Option<&str>,
) -> Result<Option<Enrollment>, Error> {
    let raw = actor.continuation.as_ref().and_then(|f| f["intent"].get("routingSample"));
    if raw.is_none() && !pinned(&state.platform, digest) && declared_user != Some(STUDENT) {
        return Ok(None);
    }
    let proof = actor.continuation.as_ref().ok_or_else(Error::forbidden)?;
    state.identity.owner_allowed(actor, OwnerService::Workspace)?;
    let scope = Enrollment::deserialize(raw.ok_or_else(Error::forbidden)?).map_err(|_| Error::forbidden())?;
    let setup = deployment(&state.platform, scope.template_version_id)?;
    if actor.caller.is_some() || body.owner.owner_service != OwnerService::Workspace
        || proof["action"] != "create" || proof["status"] != "running"
        || scope.assignment_id.is_nil() || scope.image_id != spec.image_id
        || !pinned(&state.platform, digest) || declared_user != Some(STUDENT)
        || spec.egress_policy != "offline" || !matches!(spec.firmware, VmFirmware::Bios)
        || !spec.start || spec.cpu != 1 || spec.memory != "2Gi" || spec.system_disk_gib != 20
        || spec.node_group.is_some()
        || !spec.shared_directories.is_empty() || !spec.data_volumes.is_empty()
        || !spec.ssh_authorized_keys.is_empty() || spec.gpu.is_some()
    { return Err(Error::forbidden()); }
    let template: Template = workspace(&state.worker, &format!("/internal/v1/templates/{}/routing-sample", scope.template_version_id)).await?;
    if template.template_version_id != scope.template_version_id || template.image_id != scope.image_id {
        return Err(Error::forbidden());
    }
    approved_images(state, setup, scope.image_id, template.report_image_id).await?;
    let mut expected = BTreeSet::from_iter(scope.role.links().iter().copied());
    for nic in &spec.interfaces {
        if !expected.remove(nic.name.as_str()) { return Err(Error::forbidden()); }
        let subnet = state.store.resource(nic.network_id.ok_or_else(Error::forbidden)?).await?;
        let range = if nic.name == "lan-a" { "192.168.40.0/24" } else { "192.168.50.0/24" };
        if !owned(&subnet, body.project_id, body.cluster_id, body.owner.owner_id, ResourceKind::Network)
            || subnet.spec["subnet"]["cidr"] != range
            || subnet.spec["subnet"]["gateway"] != crate::attached_network::first_usable(range)?.to_string()
        { return Err(Error::forbidden()); }
    }
    if !expected.is_empty() { return Err(Error::forbidden()); }
    Ok(Some(scope))
}

pub(crate) fn protected(resource: &Resource) -> bool {
    resource.kind == ResourceKind::Vm && resource.references.iter().any(|r| {
        r.kind == "Secret" && r.name == trust_name(resource.resource_id)
    })
}

pub(crate) fn check_start(platform: &Platform, plan: &VmPlan) -> Result<(), Error> {
    if let Some(scope) = &plan.bindings.routing_sample {
        let setup = deployment(platform, scope.template_version_id)?;
        if plan.bindings.routing_digest.as_deref() != Some(&setup.image_sha256) {
            return Err(Error::capability("Managed routing disk approval was withdrawn"));
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Topology {
    workspace_id: Uuid,
    assignment_id: Uuid,
    project_id: Uuid,
    cluster_id: Uuid,
    template_version_id: Uuid,
    image_id: Uuid,
    report_image_id: Uuid,
    resources: BTreeMap<String, Uuid>,
}

impl Topology {
    fn fingerprint(&self) -> Result<String, Error> {
        Ok(persistence::Sha256Digest::of_canonical(self).map_err(|_| invalid())?.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Live {
    vm_uid: String,
    vmi_uid: String,
    generation: i64,
    launcher_uid: String,
    host: Ipv4Addr,
    trust_uid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Target {
    assignment: Uuid,
    workspace: Uuid,
    version: Uuid,
    resource: Uuid,
    topology_fingerprint: String,
    digest: String,
    live: Live,
    authorized_at: i64,
}

async fn live(worker: &Worker, project: Uuid, workspace: Uuid, resource: Uuid) -> Result<Live, Error> {
    let vm = worker.store.resource(resource).await?;
    if !owned(&vm, project, worker.cluster_id, workspace, ResourceKind::Vm) { return Err(invalid()); }
    let context = vm::context(worker.stage, &vm);
    let target = vm::find(&vm.references, "VirtualMachine")?;
    let trust = vm.references.iter().find(|r| r.kind == "Secret" && r.name == trust_name(resource)).ok_or_else(invalid)?;
    let client = VmClient::new(worker.kube.clone());
    if target.namespace != context.namespace() || target.name != context.name() || target.resource_id != resource
        || target.cluster_id != worker.cluster_id || trust.namespace != target.namespace
    { return Err(invalid()); }
    let native = client.observe(target).await?.ok_or_else(invalid)?;
    let vmi = client.vmi(target).await?.ok_or_else(invalid)?;
    let uid = vmi.uid().ok_or_else(invalid)?;
    if native.metadata.deletion_timestamp.is_some() || vmi.metadata.deletion_timestamp.is_some()
        || vmi.data["status"]["phase"] != "Running" || native.data["spec"]["runStrategy"] == "Halted"
        || !context.labels().iter().all(|(k,v)| native.labels().get(k) == Some(v) && vmi.labels().get(k) == Some(v))
        || !vmi.owner_references().iter().any(|r| r.controller == Some(true) && r.kind == "VirtualMachine" && r.uid == target.uid)
    { return Err(invalid()); }
    let pods = Api::<Pod>::namespaced(worker.kube.clone(), &target.namespace)
        .list(&ListParams::default().labels(&format!("kubevirt.io=virt-launcher,kubevirt.io/created-by={uid},labweaver.io/resource-id={resource}")))
        .await.map_err(CoreError::from)?;
    let [pod] = pods.items.as_slice() else { return Err(invalid()) };
    let launcher_uid = pod.uid().ok_or_else(invalid)?;
    let status = pod.status.as_ref().ok_or_else(invalid)?;
    if pod.metadata.deletion_timestamp.is_some() || status.phase.as_deref() != Some("Running")
        || !pod.owner_references().iter().any(|owner| owner.controller == Some(true) && owner.kind == "VirtualMachineInstance" && owner.uid == uid)
        || !context.labels().iter().all(|(k,v)| pod.labels().get(k) == Some(v))
        || !vmi.data["status"]["activePods"].get(&launcher_uid).is_some_and(Value::is_string)
    { return Err(invalid()); }
    let host: Ipv4Addr = status.pod_ip.as_deref().and_then(|ip| ip.parse().ok()).ok_or_else(invalid)?;
    if host.is_loopback() || !worker.facts.pod_cidrs.iter().any(|cidr| crate::attached_network::contains(cidr, host.into()))
        || !vmi.data["status"]["interfaces"].as_array().is_some_and(|list| list.iter().any(|i| {
            i["name"] == "default" && i["ipAddress"] == host.to_string()
        }))
    { return Err(invalid()); }
    Ok(Live { vm_uid: target.uid.clone(), vmi_uid: uid, generation: vmi.metadata.generation.ok_or_else(invalid)?,
        launcher_uid, host, trust_uid: trust.uid.clone() })
}

pub(crate) async fn authorize(state: &ApiState, actor: &Actor, body: &CreateResource, task: &TaskSpec) -> Result<Target, Error> {
    let facts = state.identity.experiment_operation(actor).ok_or_else(Error::forbidden)?;
    let intent = &facts["intent"];
    if intent["graderTemplate"] != "vm_probe" || intent["routingSample"] != true
        || task.argv != ARGV || !task.env.is_empty()
        || !matches!(task.input_artifacts.as_slice(), [file] if file.path == "report.txt")
        || !task.evaluation.as_ref().is_some_and(|e| e.materials.is_empty()) || task.output_paths != ["result.json"]
    { return Err(invalid()); }
    let workspace_id = fact_id(&intent["workspaceId"])?;
    let version = fact_id(&intent["templateVersionId"])?;
    let setup = deployment(&state.platform, version)?;
    let topology: Topology = workspace(&state.worker, &format!("/internal/v1/workspaces/{workspace_id}/routing-sample")).await?;
    let ids = &topology.resources;
    if topology.workspace_id != workspace_id || topology.assignment_id != fact_id(&intent["assignmentId"])?
        || topology.project_id != body.project_id || topology.cluster_id != body.cluster_id
        || topology.template_version_id != version || setup.grader_digest != task.image
        || ids.len() != 6 || ids.values().collect::<BTreeSet<_>>().len() != 6
        || !["client", "router", "server", "lan-a", "lan-b", "report"].iter().all(|name| ids.contains_key(*name))
        || ids["report"] != fact_id(&intent["resourceId"])?
    { return Err(invalid()); }
    approved_images(state, setup, topology.image_id, topology.report_image_id).await?;
    let report = state.store.resource(ids["report"]).await?;
    if !owned(&report, body.project_id, body.cluster_id, workspace_id, ResourceKind::Container)
        || report.spec["profile"]["imageId"] != json!(topology.report_image_id)
        || report.spec["profile"]["egressPolicy"] != "offline"
    { return Err(invalid()); }
    for (name, role) in [("client", Role::Client), ("router", Role::Router), ("server", Role::Server)] {
        let vm: VmRecord = serde_json::from_value(vm::load(&state.worker, ids[name]).await?.0)?;
        let plan = &vm.plan;
        check_start(&state.platform, plan)?;
        let enrollment = Enrollment { assignment_id: topology.assignment_id, template_version_id: version, image_id: topology.image_id, role };
        if plan.bindings.routing_sample.as_ref() != Some(&enrollment) || plan.context.resource_id != ids[name]
            || plan.context.owner.owner_id != workspace_id || plan.context.owner.project_id != body.project_id
            || plan.context.cluster_id != body.cluster_id || plan.context.owner.owner_service != OwnerService::Workspace
            || plan.spec.image_id != topology.image_id || vm.egress_policy != "offline" || !vm.links.is_empty()
            || !role.links().iter().all(|&name| plan.spec.interfaces.iter().any(|nic| nic.name == name && nic.network_id == Some(ids[name])))
        { return Err(invalid()); }
    }
    let resource = ids["client"];
    let observed = live(&state.worker, body.project_id, workspace_id, resource).await?;
    tracing::info!(event="resource.routing_probe.authorized", target_id=%resource,
        assignment_id=%topology.assignment_id, attempt_id=%body.owner.owner_id,
        workspace_id=%workspace_id, vmi_uid=%observed.vmi_uid, generation=observed.generation);
    Ok(Target { assignment: topology.assignment_id, workspace: workspace_id, version, resource, topology_fingerprint: topology.fingerprint()?,
        digest: setup.image_sha256.clone(), live: observed, authorized_at: time::OffsetDateTime::now_utc().unix_timestamp() })
}

impl Target {
    pub(crate) fn expired(&self) -> bool {
        !(0..=MAX_AGE).contains(&(time::OffsetDateTime::now_utc().unix_timestamp() - self.authorized_at))
    }
    async fn verify(&self, worker: &Worker, context: &ResourceContext, grader: &str) -> Result<(), Error> {
        let config = deployment(&worker.platform, self.version)?;
        if self.expired() || config.image_sha256 != self.digest || config.grader_digest != grader
            || context.owner.owner_service != OwnerService::Experiment || context.cluster_id != worker.cluster_id
        { return Err(invalid()); }
        let current: Topology = workspace(worker,
            &format!("/internal/v1/workspaces/{}/routing-sample", self.workspace)).await?;
        if current.fingerprint()? != self.topology_fingerprint
            || live(worker, context.owner.project_id, self.workspace, self.resource).await? != self.live
        { return Err(invalid()); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_authorization_requires_the_complete_deployed_grader_reference() {
        let digest = "d".repeat(64);
        let mut config = Deployment {
            image_sha256: "e".repeat(64),
            template_version_id: Uuid::from_u128(1),
            grader_digest: format!("registry.example/lab/grader-templates@sha256:{digest}"),
        };
        let images = [crate::settings::BuiltinImage {
            name:"grader-templates".into(),
            reference:config.grader_digest.clone(),
            kind:ImageKind::Container,
        }];
        assert!(config.valid(&images));
        assert!(!config.valid(&[]));
        config.grader_digest = format!("other.example/grader-templates@sha256:{digest}");
        assert!(!config.valid(&images));
        config.grader_digest.clone_from(&images[0].reference);
        config.template_version_id = Uuid::nil();
        assert!(!config.valid(&images));
    }

    #[test]
    fn replacing_an_original_binding_invalidates_existing_authorization() -> Result<(), Error> {
        let mut topology = Topology {
            workspace_id:Uuid::from_u128(1), assignment_id:Uuid::from_u128(2),
            project_id:Uuid::from_u128(3), cluster_id:Uuid::from_u128(4),
            template_version_id:Uuid::from_u128(5), image_id:Uuid::from_u128(6),
            report_image_id:Uuid::from_u128(7),
            resources:BTreeMap::from([("client".into(),Uuid::from_u128(8)),("report".into(),Uuid::from_u128(9))]),
        };
        let approval = topology.fingerprint()?;
        topology.resources.insert("client".into(), Uuid::from_u128(10));
        assert_ne!(topology.fingerprint()?, approval);
        topology.resources.insert("client".into(), Uuid::from_u128(8));
        topology.assignment_id = Uuid::from_u128(11);
        assert_ne!(topology.fingerprint()?, approval);
        Ok(())
    }
}
