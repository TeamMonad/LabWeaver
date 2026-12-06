//! Batch Jobs belong to Resource; Kueue alone owns admission and suspend after
//! create. No shell command execution is routed through the sandbox Job queue.

use crate::container::{CoreError, OwnerService, ResourceRef};
use crate::images::digest_image;
use crate::kubevirt::{self, ResourceContext};
use crate::network;
use contracts::names;
use kube::api::ListParams;
use kube::core::DynamicObject;
use kube::{Api, Client};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// gVisor `RuntimeClass` of every Resource task; tasks never run on runc.
pub const TASK_RUNTIME_CLASS: &str = "labweaver-task";
pub const RUNSC_LABEL: &str = "labweaver.io/runsc-verified";
/// CPU and memory only: GPU tasks are refused (gVisor nvproxy fails on the P40),
/// so no extended resource is ever rendered into a task Pod.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskResources {
    pub cpu: String,
    pub memory: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputArtifact {
    pub artifact_id: Uuid,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Evaluation {
    pub attempt_id: Uuid,
    pub materials: Vec<Uuid>,
    pub result_path: String,
    pub student_uid: u32,
    pub backoff_limit: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskSpec {
    pub image: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub resources: TaskResources,
    pub timeout_seconds: u32,
    #[serde(default)]
    pub input_artifacts: Vec<InputArtifact>,
    #[serde(default)]
    pub output_paths: Vec<String>,
    pub queue: String,
    pub evaluation: Option<Evaluation>,
}
/// Only the authenticated Resource application constructs these bindings. The
/// transfer Secret contains only attempt-scoped presigned URLs, never credentials.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskBindings {
    pub task_io_image: String,
    pub transfer_secret: String,
    pub experiment_authorized: bool,
    pub build_authorized: bool,
    #[serde(default)]
    pub ca_bundle_config_map: Option<String>,
    /// Must pin `labweaver.io/runsc-verified=true`; plus node group/egress labels.
    #[serde(default)]
    pub node_selector: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskPlan {
    pub context: ResourceContext,
    pub spec: TaskSpec,
    pub bindings: TaskBindings,
}
fn relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 96
        && std::path::Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}
impl TaskPlan {
    pub fn validate(&self) -> Result<(), CoreError> {
        let spec = &self.spec;
        if !digest_image(&spec.image)
            || !digest_image(&self.bindings.task_io_image)
            || spec.argv.is_empty()
            || spec.argv.iter().any(|arg| arg.contains('\0'))
            || spec.timeout_seconds == 0
            || spec.timeout_seconds > 86400
            || !["batch", "build", "evaluation"].contains(&spec.queue.as_str())
            || spec.resources.cpu.is_empty()
            || spec.resources.memory.is_empty()
            || !names::dns_label(&self.bindings.transfer_secret)
            || self
                .bindings
                .ca_bundle_config_map
                .as_deref()
                .is_some_and(|name| !names::dns_label(name))
            || spec.output_paths.len() > 16
            || self
                .bindings
                .node_selector
                .get(RUNSC_LABEL)
                .map(String::as_str)
                != Some("true")
        {
            return Err(CoreError::Invalid(
                "invalid Task image, command, resources or queue",
            ));
        }
        let mut paths = BTreeSet::new();
        for artifact in &spec.input_artifacts {
            if !relative(&artifact.path)
                || !paths.insert(&artifact.path)
                || !crate::images::valid_digest(&format!("sha256:{}", artifact.sha256))
            {
                return Err(CoreError::Invalid("invalid frozen input manifest"));
            }
        }
        if spec.output_paths.iter().any(|path| !relative(path))
            || spec
                .env
                .keys()
                .any(|key| key.starts_with("LW_") || key.contains(['=', '\0']))
        {
            return Err(CoreError::Invalid(
                "invalid Task path or reserved environment variable",
            ));
        }
        if let Some(evaluation) = &spec.evaluation {
            if !self.bindings.experiment_authorized
                || self.context.owner.owner_service != OwnerService::Experiment
                || self.context.owner.owner_id != evaluation.attempt_id
                || evaluation.student_uid != 1000
                || evaluation.backoff_limit != 0
                || !relative(&evaluation.result_path)
                || spec.queue != "evaluation"
                || spec.output_paths != [evaluation.result_path.clone()]
            {
                return Err(CoreError::Invalid(
                    "evaluation must belong to authenticated Experiment attempt",
                ));
            }
        } else if spec.queue == "evaluation" {
            return Err(CoreError::Invalid(
                "evaluation queue requires evaluation contract",
            ));
        }
        Ok(())
    }
    pub fn render(&self) -> Result<DynamicObject, CoreError> {
        self.validate()?;
        let evaluation = self.spec.evaluation.as_ref();
        let result_root = if evaluation.is_some() {
            "/grader/results"
        } else {
            "/workspace"
        };
        let secret = |name: &str, key: &str| json!({"name":name,"secret":{"secretName":self.bindings.transfer_secret,"defaultMode":256,"items":[{"key":key,"path":"manifest.json"}]}});
        let mut volumes = vec![
            json!({"name":"work","emptyDir":{}}),
            json!({"name":"bin","emptyDir":{}}),
            secret("inputs", "inputs.json"),
            secret("outputs", "outputs.json"),
        ];
        let security = json!({"runAsUser":1000,"runAsGroup":1000,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}});
        let mut init = vec![
            json!({"name":"install-io","image":self.bindings.task_io_image,"command":["lw-task-io","install","/bin-out/lw-task-io"],
            "securityContext":security,"volumeMounts":[{"name":"bin","mountPath":"/bin-out"}]}),
            json!({"name":"inputs","image":self.bindings.task_io_image,"command":["lw-task-io","download","/inputs/manifest.json","/workspace"],
                "securityContext":security,"volumeMounts":[{"name":"inputs","mountPath":"/inputs","readOnly":true},{"name":"work","mountPath":"/workspace"}]}),
        ];
        let mut env: Vec<_> = self
            .spec
            .env
            .iter()
            .map(|(name, value)| json!({"name":name,"value":value}))
            .collect();
        let mut main_mounts = vec![
            json!({"name":"work","mountPath":"/workspace"}),
            json!({"name":"bin","mountPath":"/lw-task-bin","readOnly":true}),
        ];
        let mut collector_mounts =
            vec![json!({"name":"outputs","mountPath":"/outputs","readOnly":true})];
        let (command, main_security) = if let Some(evaluation) = evaluation {
            volumes.extend([
                json!({"name":"private","emptyDir":{}}),
                json!({"name":"results","emptyDir":{}}),
                secret("materials", "materials.json"),
            ]);
            init.push(json!({"name":"protect-grader","image":self.bindings.task_io_image,
                "command":["lw-task-io","prepare-private","/grader/private","/grader/results"],
                "securityContext":{"runAsUser":0,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                "volumeMounts":[{"name":"private","mountPath":"/grader/private"},{"name":"results","mountPath":"/grader/results"}]}));
            init.push(json!({"name":"materials","image":self.bindings.task_io_image,
                "command":["lw-task-io","download","/materials/manifest.json","/grader/private"],
                "securityContext":{"runAsUser":0,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                "volumeMounts":[{"name":"materials","mountPath":"/materials","readOnly":true},{"name":"private","mountPath":"/grader/private"}]}));
            main_mounts.extend([
                json!({"name":"private","mountPath":"/grader/private","readOnly":true}),
                json!({"name":"results","mountPath":"/grader/results"}),
            ]);
            collector_mounts
                .push(json!({"name":"results","mountPath":"/grader/results","readOnly":true}));
            env.push(json!({"name":"LW_GRADER_RESULT_PATH","value":evaluation.result_path}));
            (
                vec!["lw-runtime".to_owned(), "grade".into(), "--".into()],
                json!({"runAsUser":0,"allowPrivilegeEscalation":false,
                "capabilities":{"drop":["ALL"],"add":["SETUID","SETGID","KILL","CHOWN"]}}),
            )
        } else {
            collector_mounts.push(json!({"name":"work","mountPath":"/workspace","readOnly":true}));
            (
                vec![
                    "/lw-task-bin/lw-task-io".to_owned(),
                    "run".into(),
                    "/workspace".into(),
                    "--".into(),
                ],
                security.clone(),
            )
        };
        let requests = json!({"cpu":self.spec.resources.cpu,"memory":self.spec.resources.memory});
        let mut containers = vec![
            json!({"name":"task","image":self.spec.image,"command":command,"args":self.spec.argv,"env":env,"workingDir":"/workspace",
            "securityContext":main_security,"resources":{"requests":requests,"limits":requests},"volumeMounts":main_mounts}),
        ];
        // Always collect a receipt, including for empty output lists; the marker
        // distinguishes a finished process from an API/worker observation gap.
        containers.push(json!({"name":"results","image":self.bindings.task_io_image,
            "command":["lw-task-io","upload","/outputs/manifest.json",result_root,&(self.spec.timeout_seconds+30).to_string()],
            "securityContext":{"runAsUser":if evaluation.is_some(){0}else{1000},"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
            "resources":{"requests":{"cpu":"100m","memory":"64Mi"},"limits":{"cpu":"1","memory":"256Mi"}},"volumeMounts":collector_mounts}));
        self.mount_transfer_ca(&mut volumes, &mut init, &mut containers)?;
        let mut metadata = self.context.metadata(&self.context.name());
        metadata["labels"]["kueue.x-k8s.io/queue-name"] = json!("tasks");
        metadata["annotations"] = json!({"labweaver.io/task-class":self.spec.queue});
        network::dynamic(
            "batch/v1",
            "Job",
            json!({"metadata":metadata,"spec":{"suspend":true,"backoffLimit":0,
            "activeDeadlineSeconds":self.spec.timeout_seconds,"template":{"metadata":{"labels":self.context.labels()},
            "spec":{"restartPolicy":"Never","runtimeClassName":TASK_RUNTIME_CLASS,"nodeSelector":self.bindings.node_selector,
                "automountServiceAccountToken":false,"enableServiceLinks":false,
                "securityContext":{"fsGroup":1000,"seccompProfile":{"type":"RuntimeDefault"}},
                "initContainers":init,"containers":containers,"volumes":volumes}}}}),
        )
    }
    fn mount_transfer_ca(
        &self,
        volumes: &mut Vec<Value>,
        init: &mut [Value],
        containers: &mut [Value],
    ) -> Result<(), CoreError> {
        if let Some(config_map) = &self.bindings.ca_bundle_config_map {
            volumes.push(json!({"name":"task-ca","configMap":{"name":config_map,"items":[{"key":"ca.crt","path":"ca.crt"}]}}));
            for container in init
                .iter_mut()
                .chain(containers.iter_mut())
                .filter(|container| container["image"] == self.bindings.task_io_image)
            {
                container["volumeMounts"]
                    .as_array_mut()
                    .ok_or(CoreError::Invalid("missing IO mounts"))?
                    .push(json!({"name":"task-ca","mountPath":"/task-ca","readOnly":true}));
                container["env"] = json!([{"name":"LW_TASK_CA_FILE","value":"/task-ca/ca.crt"}]);
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Queued,
    Admitted,
    Running,
    Succeeded,
    Failed,
    Cancelling,
    Cancelled,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskObservation {
    pub phase: TaskPhase,
    pub admitted: bool,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub conditions: Vec<Value>,
}
/// Only real Workload admission/conditions count; suspend=false is not admission.
#[must_use]
pub fn observe_task(
    job: &DynamicObject,
    workload: Option<&DynamicObject>,
    pods: &[DynamicObject],
    cancel_requested: bool,
) -> TaskObservation {
    let conditions = workload
        .and_then(|w| w.data.pointer("/status/conditions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let admitted = conditions
        .iter()
        .any(|c| c["type"] == "Admitted" && c["status"] == "True");
    // `QuotaReserved=False` carries Kueue's flavor-assignment message (which
    // resource is short and by how much); `Admitted=False` alone only says
    // `NoReservation` while quota is pending, so it is the fallback.
    let queue_condition = ["QuotaReserved", "Admitted"].iter().find_map(|kind| {
        conditions
            .iter()
            .find(|c| c["type"] == *kind && c["status"] == "False")
    });
    let job_conditions = job
        .data
        .pointer("/status/conditions")
        .and_then(Value::as_array);
    let terminal = job_conditions.and_then(|items| {
        items
            .iter()
            .find(|c| (c["type"] == "Failed" || c["type"] == "Complete") && c["status"] == "True")
    });
    // The first failed container (init containers first): its name, exit code and
    // task-io's URL-free reason. The user's own `task` container contributes only
    // its exit code and reason — its termination message is user-controlled.
    let failure = pods
        .iter()
        .find_map(|pod| crate::diagnostics::failed_container(&pod.data, &["task"]));
    let condition = terminal.or(queue_condition);
    let phase = if cancel_requested {
        TaskPhase::Cancelling
    } else if terminal.is_some_and(|c| c["type"] == "Failed") {
        TaskPhase::Failed
    } else if terminal.is_some_and(|c| c["type"] == "Complete") {
        TaskPhase::Succeeded
    } else if job
        .data
        .pointer("/status/active")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        > 0
    {
        TaskPhase::Running
    } else if admitted {
        TaskPhase::Admitted
    } else {
        TaskPhase::Queued
    };
    let reason = failure
        .as_ref()
        .map(|(_, reason, _)| reason.clone())
        .or_else(|| {
            condition
                .and_then(|v| v["reason"].as_str())
                .map(str::to_owned)
        });
    let message = match (&phase, failure) {
        (TaskPhase::Failed, Some((_, _, detail))) => Some(detail),
        _ => condition
            .and_then(|v| v["message"].as_str())
            .map(crate::diagnostics::redact_urls),
    };
    let mut all = conditions;
    all.extend(job_conditions.cloned().unwrap_or_default());
    TaskObservation {
        phase,
        admitted,
        reason,
        message,
        conditions: all,
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskCancelProgress {
    pub job: ResourceRef,
    pub job_gone: bool,
    pub workloads: Vec<ResourceRef>,
    pub next_workload: usize,
    pub pods_gone: bool,
}
impl TaskCancelProgress {
    #[must_use]
    pub fn phase(&self) -> TaskPhase {
        if self.job_gone && self.next_workload == self.workloads.len() && self.pods_gone {
            TaskPhase::Cancelled
        } else {
            TaskPhase::Cancelling
        }
    }
}
#[derive(Clone)]
pub struct TaskClient {
    client: Client,
}
impl TaskClient {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    pub async fn create(
        &self,
        plan: &TaskPlan,
        uid: Option<&str>,
    ) -> Result<ResourceRef, CoreError> {
        kubevirt::create_owned(&self.client, &plan.context, &plan.render()?, uid).await
    }
    pub async fn observe(&self, job: &ResourceRef) -> Result<Option<DynamicObject>, CoreError> {
        kubevirt::observe(&self.client, job).await
    }
    pub async fn workloads(&self, job: &ResourceRef) -> Result<Vec<DynamicObject>, CoreError> {
        let api: Api<DynamicObject> = Api::namespaced_with(
            self.client.clone(),
            &job.namespace,
            &network::api_resource("kueue.x-k8s.io/v1beta2", "Workload"),
        );
        Ok(api
            .list(&ListParams::default())
            .await?
            .items
            .into_iter()
            .filter(|object| {
                object
                    .metadata
                    .owner_references
                    .as_ref()
                    .is_some_and(|owners| owners.iter().any(|owner| owner.uid == job.uid))
            })
            .collect())
    }
    /// Persist the discovered Workload identities before calling. Foreground Job
    /// deletion prevents admission restarting the queued Job during cancellation.
    pub async fn advance_cancel(
        &self,
        progress: &TaskCancelProgress,
    ) -> Result<TaskCancelProgress, CoreError> {
        let mut next = progress.clone();
        if !next.job_gone {
            next.job_gone = kubevirt::delete_observed(&self.client, &next.job).await?;
        } else if let Some(workload) = next.workloads.get(next.next_workload) {
            if kubevirt::delete_observed(&self.client, workload).await? {
                next.next_workload += 1;
            }
        } else {
            let pods: Api<k8s_openapi::api::core::v1::Pod> =
                Api::namespaced(self.client.clone(), &next.job.namespace);
            next.pods_gone = pods
                .list(&ListParams::default().labels(&format!(
                    "batch.kubernetes.io/controller-uid={}",
                    next.job.uid
                )))
                .await?
                .items
                .is_empty();
        }
        Ok(next)
    }
}

/// Resource verifies these staged objects before publishing artifact metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutputReceipt {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
pub fn output_receipts(
    plan: &TaskPlan,
    job: &DynamicObject,
    pod: &DynamicObject,
) -> Result<Vec<OutputReceipt>, CoreError> {
    if observe_task(job, None, std::slice::from_ref(pod), false).phase != TaskPhase::Succeeded
        || !pod
            .metadata
            .owner_references
            .as_ref()
            .is_some_and(|owners| {
                owners
                    .iter()
                    .any(|owner| Some(&owner.uid) == job.metadata.uid.as_ref())
            })
    {
        return Err(CoreError::Invalid("Task output is not complete"));
    }
    let statuses = pod
        .data
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .ok_or(CoreError::Invalid("missing Task container status"))?;
    let collector = statuses
        .iter()
        .find(|status| status["name"] == "results")
        .ok_or(CoreError::Invalid("missing result collector"))?;
    if collector.pointer("/state/terminated/exitCode") != Some(&json!(0)) {
        return Err(CoreError::Invalid("result upload failed"));
    }
    let message = collector
        .pointer("/state/terminated/message")
        .and_then(Value::as_str)
        .ok_or(CoreError::Invalid("missing output receipt"))?;
    let receipts: Vec<OutputReceipt> = serde_json::from_str(message)?;
    if receipts.len() != plan.spec.output_paths.len()
        || !receipts
            .iter()
            .zip(&plan.spec.output_paths)
            .all(|(receipt, path)| {
                receipt.path == *path
                    && crate::images::valid_digest(&format!("sha256:{}", receipt.sha256))
            })
    {
        return Err(CoreError::Invalid(
            "protocol_failed: output receipt mismatch",
        ));
    }
    Ok(receipts)
}
/// Validate the frozen uploaded JSON, never a student-visible workspace file.
pub fn validate_evaluation_result(result: &Value) -> Result<(), CoreError> {
    let earned = result.pointer("/score/earned").and_then(Value::as_f64);
    let max = result.pointer("/score/max").and_then(Value::as_f64);
    if result["version"] != "1"
        || !["accepted", "wrong_answer", "partial", "runtime_error"]
            .iter()
            .any(|verdict| result["verdict"] == *verdict)
        || !earned.zip(max).is_some_and(|(earned, max)| {
            earned.is_finite() && max.is_finite() && earned >= 0.0 && max >= earned
        })
        || result["feedback"].as_str().is_none()
        || result["tests"].as_array().is_none_or(|tests| {
            tests.iter().any(|test| {
                test["name"].as_str().is_none()
                    || !["passed", "failed", "skipped"]
                        .iter()
                        .any(|status| test["status"] == *status)
            })
        })
        || result["artifacts"].as_array().is_none_or(|artifacts| {
            artifacts.iter().any(|artifact| {
                artifact["path"].as_str().is_none_or(|path| !relative(path))
                    || artifact["mediaType"].as_str().is_none()
            })
        })
    {
        return Err(CoreError::Invalid(
            "protocol_failed: invalid evaluation result",
        ));
    }
    Ok(())
}

/// Transfer Secret key holding the `buildkitd.toml` (registry mirror only).
pub const BUILDKIT_CONFIG_KEY: &str = "buildkitd.toml";
/// The single output of a build task: the OCI image layout tar.
pub const BUILD_OUTPUT: &str = "image.tar";
/// Builds `Containerfile` from the downloaded inputs into an OCI layout tar,
/// uploaded like any task output. Registry credentials never enter the Pod: the
/// worker publishes the verified layout to Harbor itself.
///
/// S7 on dev (2026-11-14, `labweaver-task` = gVisor): rootful `BuildKit` v0.31.1
/// refuses `--oci-worker-no-process-sandbox` (`can't enable NoProcessSandbox
/// without Rootless`); rootful without it fails the snapshot bind mount with
/// EPERM; the `labweaver-user` + rootless + `user-nested` contingency fails
/// `newuidmap` (`uid_map` write EPERM). The pinned rootless image as uid 1000
/// under gVisor with only SETUID/SETGID and `RuntimeDefault` seccomp built a
/// digest. Build steps share the sandbox with buildkitd, which is this task's
/// own gVisor sandbox. No `Unconfined` profile is used.
pub fn render_build(plan: &TaskPlan, buildkit_image: &str) -> Result<DynamicObject, CoreError> {
    if !plan.bindings.build_authorized
        || plan.spec.queue != "build"
        || plan.spec.evaluation.is_some()
        || plan.spec.image != buildkit_image
        || !digest_image(buildkit_image)
        || plan.spec.output_paths != [BUILD_OUTPUT]
        || !plan
            .spec
            .input_artifacts
            .iter()
            .any(|input| input.path == "Containerfile")
    {
        return Err(CoreError::Invalid("invalid BuildKit Task"));
    }
    let mut build_plan = plan.clone();
    build_plan.spec.argv = vec![
        "buildctl-daemonless.sh".into(),
        "build".into(),
        "--frontend".into(),
        "dockerfile.v0".into(),
        "--local".into(),
        "context=/workspace".into(),
        "--local".into(),
        "dockerfile=/workspace".into(),
        "--opt".into(),
        "filename=Containerfile".into(),
        "--output".into(),
        format!("type=oci,dest=/workspace/{BUILD_OUTPUT}"),
    ];
    build_plan.spec.env.insert(
        "BUILDKITD_FLAGS".into(),
        format!("--oci-worker-no-process-sandbox --config /etc/lw-buildkit/{BUILDKIT_CONFIG_KEY}"),
    );
    let mut job = build_plan.render()?;
    let template = &mut job.data["spec"]["template"];
    // The stage registry mirror admits only Pods carrying this label.
    template["metadata"]["labels"]["labweaver.io/docker-mode"] = json!("rootless");
    let spec = &mut template["spec"];
    spec["volumes"]
        .as_array_mut()
        .ok_or(CoreError::Invalid("missing volumes"))?
        .extend([
            json!({"name":"buildkit-state","emptyDir":{}}),
            json!({"name":"buildkit-config","secret":{"secretName":plan.bindings.transfer_secret,"defaultMode":292,
                "items":[{"key":BUILDKIT_CONFIG_KEY,"path":BUILDKIT_CONFIG_KEY}]}}),
        ]);
    let main = &mut spec["containers"][0];
    main["volumeMounts"]
        .as_array_mut()
        .ok_or(CoreError::Invalid("missing mounts"))?
        .extend([
            json!({"name":"buildkit-state","mountPath":"/home/user/.local/share/buildkit"}),
            json!({"name":"buildkit-config","mountPath":"/etc/lw-buildkit","readOnly":true}),
        ]);
    // rootlesskit maps the uid range through setuid newuidmap inside gVisor.
    main["securityContext"]["allowPrivilegeEscalation"] = json!(true);
    main["securityContext"]["capabilities"] = json!({"drop":["ALL"],"add":["SETUID","SETGID"]});
    Ok(job)
}
/// Registry mirror for `FROM docker.io/...`; no credentials.
#[must_use]
pub fn buildkit_config(docker_mirror: &str) -> String {
    format!(
        "[registry.\"docker.io\"]\n  mirrors = [\"{docker_mirror}\"]\n[registry.\"{docker_mirror}\"]\n  http = true\n"
    )
}
pub fn build_digest(metadata: &Value) -> Result<&str, CoreError> {
    metadata
        .get("containerimage.digest")
        .and_then(Value::as_str)
        .filter(|digest| crate::images::valid_digest(digest))
        .ok_or(CoreError::Invalid("BuildKit did not return a digest"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::{ResourceOwner, Stage};
    fn plan() -> TaskPlan {
        let id = Uuid::now_v7();
        TaskPlan {
            context: ResourceContext {
                resource_id: id,
                cluster_id: id,
                stage: Stage::Test,
                owner: ResourceOwner {
                    project_id: id,
                    owner_service: OwnerService::Project,
                    owner_id: id,
                },
            },
            spec: TaskSpec {
                image: format!("worker@sha256:{}", "1".repeat(64)),
                argv: vec!["true".into()],
                env: BTreeMap::new(),
                resources: TaskResources {
                    cpu: "1".into(),
                    memory: "1Gi".into(),
                },
                timeout_seconds: 60,
                input_artifacts: vec![],
                output_paths: vec![],
                queue: "batch".into(),
                evaluation: None,
            },
            bindings: TaskBindings {
                task_io_image: format!("io@sha256:{}", "2".repeat(64)),
                transfer_secret: "task-transfer".into(),
                experiment_authorized: false,
                build_authorized: false,
                ca_bundle_config_map: None,
                node_selector: BTreeMap::from([(RUNSC_LABEL.into(), "true".into())]),
            },
        }
    }
    fn no_unconfined(value: &Value) -> bool {
        !value.to_string().contains("Unconfined")
    }
    #[test]
    fn task_job_is_gvisor_queued_and_credential_free() -> Result<(), CoreError> {
        let job = plan().render()?;
        let pod = &job.data["spec"]["template"]["spec"];
        assert_eq!(pod["runtimeClassName"], TASK_RUNTIME_CLASS);
        assert_eq!(pod["nodeSelector"][RUNSC_LABEL], "true");
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert!(no_unconfined(&job.data));
        let text = job.data.to_string();
        assert!(!text.contains("nvidia.com/"));
        // Only the transfer Secret (presigned URLs) is mounted; no registry or S3 credentials.
        for volume in pod["volumes"].as_array().into_iter().flatten() {
            if let Some(secret) = volume["secret"]["secretName"].as_str() {
                assert_eq!(secret, "task-transfer");
            }
        }
        assert!(
            !text.contains("AWS_")
                && !text.contains("DOCKER_CONFIG")
                && !text.contains("/registry")
        );
        let mut unpinned = plan();
        unpinned.bindings.node_selector.clear();
        assert!(unpinned.render().is_err());
        Ok(())
    }
    #[test]
    fn build_job_runs_rootless_buildkit_in_gvisor() -> Result<(), CoreError> {
        let mut plan = plan();
        let buildkit = format!("buildkit@sha256:{}", "3".repeat(64));
        plan.spec.image.clone_from(&buildkit);
        plan.spec.queue = "build".into();
        plan.spec.output_paths = vec![BUILD_OUTPUT.into()];
        plan.spec.input_artifacts = vec![InputArtifact {
            artifact_id: Uuid::now_v7(),
            path: "Containerfile".into(),
            size: 10,
            sha256: "a".repeat(64),
        }];
        assert!(
            render_build(&plan, &buildkit).is_err(),
            "requires build authorization"
        );
        plan.bindings.build_authorized = true;
        let job = render_build(&plan, &buildkit)?;
        let pod = &job.data["spec"]["template"]["spec"];
        assert_eq!(pod["runtimeClassName"], TASK_RUNTIME_CLASS);
        assert!(no_unconfined(&job.data));
        let main = &pod["containers"][0];
        assert_eq!(main["securityContext"]["runAsUser"], 1000);
        assert_eq!(
            main["securityContext"]["capabilities"],
            json!({"drop":["ALL"],"add":["SETUID","SETGID"]})
        );
        assert!(
            main.get("securityContext")
                .and_then(|s| s.get("privileged"))
                .is_none()
        );
        assert!(
            main["env"]
                .to_string()
                .contains("--oci-worker-no-process-sandbox")
        );
        assert_eq!(
            job.metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get("kueue.x-k8s.io/queue-name"))
                .map(String::as_str),
            Some("tasks")
        );
        Ok(())
    }
    #[test]
    fn kueue_job_suspends_and_observes_admission() -> Result<(), CoreError> {
        let job = plan().render()?;
        assert_eq!(
            job.metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get("kueue.x-k8s.io/queue-name"))
                .map(String::as_str),
            Some("tasks")
        );
        assert_eq!(job.data["spec"]["suspend"], true);
        assert_eq!(job.data["spec"]["backoffLimit"], 0);
        let workload = network::dynamic(
            "kueue.x-k8s.io/v1beta2",
            "Workload",
            json!({"metadata":{},"status":{"conditions":[{"type":"QuotaReserved","status":"False","reason":"Pending","message":"insufficient quota"}]}}),
        )?;
        let observation = observe_task(&job, Some(&workload), &[], false);
        assert_eq!(observation.phase, TaskPhase::Queued);
        assert_eq!(observation.reason.as_deref(), Some("Pending"));
        let admitted = network::dynamic(
            "kueue.x-k8s.io/v1beta2",
            "Workload",
            json!({"metadata":{},"status":{"conditions":[{"type":"Admitted","status":"True"}]}}),
        )?;
        assert_eq!(
            observe_task(&job, Some(&admitted), &[], false).phase,
            TaskPhase::Admitted
        );
        assert_eq!(
            observe_task(&job, Some(&admitted), &[], true).phase,
            TaskPhase::Cancelling
        );
        Ok(())
    }
    #[test]
    fn queued_task_reports_the_quota_reservation_message() -> Result<(), CoreError> {
        let job = plan().render()?;
        // Condition order as observed on dev: Admitted=False follows QuotaReserved=False.
        let pending = network::dynamic(
            "kueue.x-k8s.io/v1beta2",
            "Workload",
            json!({"metadata":{},"status":{"conditions":[
                {"type":"QuotaReserved","status":"False","reason":"ExceedsMaxQuota","message":"couldn't assign flavors to pod set main: insufficient quota for cpu in flavor lw-dev-general, previously considered podsets requests (0) + current podset request (1100m) > maximum capacity (1)"},
                {"type":"Admitted","status":"False","reason":"NoReservation","message":"The workload has no reservation"},
                {"type":"PodsReady","status":"False","reason":"WaitForStart","message":"Not all pods are ready or succeeded"}]}}),
        )?;
        let observation = observe_task(&job, Some(&pending), &[], false);
        assert_eq!(observation.phase, TaskPhase::Queued);
        assert_eq!(observation.reason.as_deref(), Some("ExceedsMaxQuota"));
        assert!(
            observation
                .message
                .as_deref()
                .is_some_and(|m| m.contains("insufficient quota for cpu in flavor lw-dev-general"))
        );
        // Quota reserved but admission checks pending: Admitted=False is the reason.
        let checks = network::dynamic(
            "kueue.x-k8s.io/v1beta2",
            "Workload",
            json!({"metadata":{},"status":{"conditions":[
                {"type":"QuotaReserved","status":"True","reason":"QuotaReserved","message":"Quota reserved"},
                {"type":"Admitted","status":"False","reason":"AdmissionChecksPending","message":"waiting for admission checks"}]}}),
        )?;
        let observation = observe_task(&job, Some(&checks), &[], false);
        assert_eq!(
            observation.reason.as_deref(),
            Some("AdmissionChecksPending")
        );
        assert_eq!(
            observation.message.as_deref(),
            Some("waiting for admission checks")
        );
        Ok(())
    }
    #[test]
    fn rendered_job_kueue_requests_include_sidecar_and_init_defaults() -> Result<(), CoreError> {
        let job = plan().render()?;
        let demand = crate::queues::pod_demand(&job.data["spec"]["template"]["spec"]);
        // task 1 + results 100m; init containers default to the LimitRange 1 cpu.
        assert_eq!(demand["cpu"].total(), 1100);
        // task 1Gi + results 64Mi is below the 2Gi init-container default.
        assert_eq!(demand["memory"].total(), 2 * (1 << 30) * 1000);
        assert_eq!(demand["ephemeral-storage"].total(), 2 * (1 << 30) * 1000);
        let queue = json!({"spec":{"resourceGroups":[{"flavors":[{"name":"lw-test-general","resources":[
            {"name":"cpu","nominalQuota":"1"},{"name":"memory","nominalQuota":"64Gi"},
            {"name":"ephemeral-storage","nominalQuota":"100Gi"},{"name":"nvidia.com/gpu","nominalQuota":0}]}]}]}});
        let limits = crate::queues::nominal_limits(Stage::Test, &queue, Some("general"))
            .ok_or(CoreError::Invalid("no flavor"))?;
        let violations = crate::queues::admission_violations("lw-test-tasks", &demand, &limits);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].0, "cpu");
        assert_eq!(
            violations[0].1,
            "cpu needs 1100m in total (task 1 + results sidecar 100m) but ClusterQueue lw-test-tasks allows at most 1"
        );
        let mut fits = plan();
        fits.spec.resources.cpu = "900m".into();
        let demand = crate::queues::pod_demand(&fits.render()?.data["spec"]["template"]["spec"]);
        assert_eq!(demand["cpu"].total(), 1000);
        assert!(crate::queues::admission_violations("lw-test-tasks", &demand, &limits).is_empty());
        Ok(())
    }
    #[test]
    fn cancel_requires_job_workload_and_pod_disappearance() {
        let plan = plan();
        let job = ResourceRef {
            resource_id: plan.context.resource_id,
            cluster_id: plan.context.cluster_id,
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            namespace: plan.context.namespace(),
            name: plan.context.name(),
            uid: "observed".into(),
        };
        let mut progress = TaskCancelProgress {
            job: job.clone(),
            job_gone: false,
            workloads: vec![job],
            next_workload: 0,
            pods_gone: false,
        };
        assert_eq!(progress.phase(), TaskPhase::Cancelling);
        progress.job_gone = true;
        assert_eq!(progress.phase(), TaskPhase::Cancelling);
        progress.next_workload = 1;
        assert_eq!(progress.phase(), TaskPhase::Cancelling);
        progress.pods_gone = true;
        assert_eq!(progress.phase(), TaskPhase::Cancelled);
    }
    #[test]
    fn evaluation_mounts_and_protocol_fail_closed() -> Result<(), CoreError> {
        let mut plan = plan();
        plan.context.owner.owner_service = OwnerService::Experiment;
        plan.bindings.experiment_authorized = true;
        plan.spec.queue = "evaluation".into();
        plan.spec.output_paths = vec!["result.json".into()];
        plan.spec.evaluation = Some(Evaluation {
            attempt_id: plan.context.owner.owner_id,
            materials: vec![],
            result_path: "result.json".into(),
            student_uid: 1000,
            backoff_limit: 0,
        });
        let job = plan.render()?;
        assert_eq!(
            job.data.pointer("/spec/template/spec/containers/0/command"),
            Some(&json!(["lw-runtime", "grade", "--"]))
        );
        let collector = job
            .data
            .pointer("/spec/template/spec/containers/1/volumeMounts")
            .and_then(Value::as_array)
            .ok_or(CoreError::Invalid("missing collector mounts"))?;
        assert!(!collector.iter().any(|mount| mount["name"] == "private"
            || mount["name"] == "work"
            || mount["name"] == "materials"));
        assert!(
            collector
                .iter()
                .any(|mount| mount["name"] == "results" && mount["readOnly"] == true)
        );
        plan.bindings.experiment_authorized = false;
        assert!(plan.render().is_err());
        let zero = json!({"version":"1","verdict":"wrong_answer","score":{"earned":0,"max":100},"tests":[],"artifacts":[],"feedback":"Incorrect"});
        assert!(validate_evaluation_result(&zero).is_ok());
        assert!(validate_evaluation_result(&json!({"score":{"earned":0,"max":100}})).is_err());
        Ok(())
    }
}
