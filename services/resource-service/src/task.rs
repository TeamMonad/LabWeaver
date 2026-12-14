
use crate::container::{CoreError, OwnerService, ResourceRef, priority_class};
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
pub const TASK_RUNTIME_CLASS: &str = "labweaver-task";
pub const RUNSC_LABEL: &str = "labweaver.io/runsc-verified";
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
    pub resources: contracts::experiment::TaskResources,
    pub timeout_seconds: u32,
    #[serde(default)]
    pub input_artifacts: Vec<InputArtifact>,
    #[serde(default)]
    pub output_paths: Vec<String>,
    pub queue: String,
    pub evaluation: Option<Evaluation>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrivateMaterials {
    pub project_id: Uuid,
    pub files: Vec<InputArtifact>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskBindings {
    pub task_io_image: String,
    pub transfer_secret: String,
    pub experiment_authorized: bool,
    #[serde(default)]
    pub materials: Option<PrivateMaterials>,
    pub build_authorized: bool,
    #[serde(default)]
    pub ca_bundle_config_map: Option<String>,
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
            || spec.resources.gpu.is_some()
            || !crate::profile::valid_quantity(&spec.resources.cpu, false)
            || !crate::profile::valid_quantity(&spec.resources.memory, true)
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
            let valid_path = if spec.evaluation.is_some() {
                artifact.path.len() <= 4096
                    && !artifact.path.chars().any(char::is_control)
                    && artifact.path.split('/').all(|part| !matches!(part, "" | "." | ".."))
            } else {
                relative(&artifact.path)
            };
            if !valid_path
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
            let materials = self.bindings.materials.as_ref().map_or(&[][..], |m| m.files.as_slice());
            if !self.bindings.experiment_authorized
                || self.bindings.build_authorized
                || !spec.env.is_empty()
                || !materials.iter().map(|m| m.artifact_id).eq(evaluation.materials.iter().copied())
                || materials.len() > 1
                || materials.iter().any(|m| m.path != "cases.json" || m.size == 0)
                || self.context.owner.owner_service != OwnerService::Experiment
                || self.context.owner.owner_id != evaluation.attempt_id
                || evaluation.student_uid != 1000
                || evaluation.backoff_limit != 0
                || !relative(&evaluation.result_path)
                || evaluation.result_path.starts_with(".lw-")
                || evaluation.result_path.chars().any(char::is_control)
                || evaluation.result_path.split('/').any(|part| matches!(part, "" | "." | ".."))
                || spec.queue != "evaluation"
                || spec.output_paths.as_slice() != std::slice::from_ref(&evaluation.result_path)
            {
                return Err(CoreError::Invalid(
                    "evaluation must belong to authenticated Experiment attempt",
                ));
            }
        } else if spec.queue == "evaluation"
            || self.bindings.experiment_authorized
            || self.bindings.materials.is_some()
            || self.context.owner.owner_service == OwnerService::Experiment
        {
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
            volumes.push(json!({"name":"results","emptyDir":{}}));
            init.push(json!({"name":"protect-grader","image":self.bindings.task_io_image,
                "command":["lw-task-io","prepare-private","/grader/results"],
                "securityContext":{"runAsUser":0,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                "volumeMounts":[{"name":"results","mountPath":"/grader/results"}]}));
            if let Some(materials) = &self.bindings.materials {
                volumes.push(json!({"name":"private","emptyDir":{}}));
                volumes.push(secret("materials", "materials.json"));
                init.push(json!({"name":"materials","image":self.bindings.task_io_image,
                    "command":["lw-task-io","download","/materials/manifest.json","/grader/private"],
                    "securityContext":{"runAsUser":0,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                    "volumeMounts":[{"name":"materials","mountPath":"/materials","readOnly":true},{"name":"private","mountPath":"/grader/private"}]}));
                // lw-runtime must chmod/chown the parent to root:0700. Mount
                // only the verified files read-only; never mask image defaults
                // when a release uses the built-in rubric.
                for file in &materials.files {
                    main_mounts.push(json!({"name":"private","mountPath":format!("/grader/private/{}",file.path),
                        "subPath":file.path,"readOnly":true}));
                }
            }
            main_mounts.push(json!({"name":"results","mountPath":"/grader/results"}));
            collector_mounts
                .push(json!({"name":"results","mountPath":"/grader/results","readOnly":true}));
            env.push(json!({"name":"LW_GRADER_RESULT_PATH","value":evaluation.result_path}));
            env.push(json!({"name":"LW_POD_UID","valueFrom":{"fieldRef":{"fieldPath":"metadata.uid"}}}));
            for container in &mut init {
                container["resources"] = json!({"requests":{"cpu":"100m","memory":"64Mi"},
                    "limits":{"cpu":"250m","memory":"128Mi"}});
            }
            (
                vec![
                    "/lw-task-bin/lw-task-io".to_owned(),
                    "grade".into(),
                    self.spec.timeout_seconds.to_string(),
                    "--".into(),
                ],
                json!({"runAsUser":0,"runAsGroup":0,"allowPrivilegeEscalation":false,
                "capabilities":{"drop":["ALL"],"add":["SETUID","SETGID","KILL","CHOWN","DAC_OVERRIDE","FOWNER"]}}),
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
            "spec":{"priorityClassName":priority_class(self.context.stage, self.context.in_course_window),
                "restartPolicy":"Never","runtimeClassName":TASK_RUNTIME_CLASS,"nodeSelector":self.bindings.node_selector,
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
    if plan.spec.evaluation.is_some()
        && (pod.data["status"]["phase"] != "Succeeded"
            || !statuses.iter().any(|status| {
                status["name"] == "task" && status["state"]["terminated"]["exitCode"] == 0
            }))
    {
        return Err(CoreError::Invalid("Trusted grader did not complete"));
    }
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
pub const BUILDKIT_CONFIG_KEY: &str = "buildkitd.toml";
pub const BUILD_OUTPUT: &str = "image.tar";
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
    main["securityContext"]["allowPrivilegeEscalation"] = json!(true);
    main["securityContext"]["capabilities"] = json!({"drop":["ALL"],"add":["SETUID","SETGID"]});
    Ok(job)
}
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
