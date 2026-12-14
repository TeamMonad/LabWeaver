use super::*;
use crate::{container::ResourceRef, kubevirt, network, task::{self, TaskPhase}, tasks::TaskRecord};
use kube::core::DynamicObject;

pub(crate) fn policy(context: &ResourceContext, target: &Target) -> Result<DynamicObject, Error> {
    let mut probe = context.labels();
    probe.insert("labweaver.io/routing-probe".into(), context.resource_id.to_string());
    let guest = json!({
        "labweaver.io/stage":context.stage.as_str(), "labweaver.io/project-id":context.owner.project_id,
        "labweaver.io/resource-id":target.resource,"labweaver.io/owner-service":"workspace",
        "labweaver.io/owner-id":target.workspace,"kubevirt.io":"virt-launcher",
        "kubevirt.io/created-by":target.live.vmi_uid
    });
    let port = json!([{"ports":[{"port":"22","protocol":"TCP"}]}]);
    // One namespaced object owns both directions. Never change the VM's base
    // policy. Removing this object revokes exactly this attempt's exception.
    Ok(network::dynamic("cilium.io/v2", "CiliumNetworkPolicy", json!({
        "metadata":context.metadata(&context.name()),"specs":[
            {"endpointSelector":{"matchLabels":probe},"ingress":[],"egress":[{
                "toEndpoints":[{"matchLabels":guest}],"toPorts":port
            }]},
            {"endpointSelector":{"matchLabels":guest},"ingress":[{
                "fromEndpoints":[{"matchLabels":probe}],"toPorts":port
            }]}
        ]
    }))?)
}

pub(crate) fn render(record: &TaskRecord, target: &Target) -> Result<DynamicObject, Error> {
    let plan = &record.plan;
    plan.validate()?;
    let context = &plan.context;
    let spec = &plan.spec;
    if spec.argv != ARGV || spec.evaluation.is_none() || plan.bindings.materials.is_some()
        || record.egress_policy != "offline" || !spec.env.is_empty()
    { return Err(invalid()); }
    let mut labels = context.labels();
    labels.insert("labweaver.io/routing-probe".into(), context.resource_id.to_string());
    let mut metadata = context.metadata(&context.name());
    metadata["labels"]["kueue.x-k8s.io/queue-name"] = json!("tasks");
    metadata["annotations"] = json!({"labweaver.io/task-class":"evaluation"});
    let requests = json!({"cpu":spec.resources.cpu,"memory":spec.resources.memory});
    let verifier = json!({
        "name":"task","image":spec.image,
        "command":["/usr/local/bin/python3","-I","-B","/opt/lw-probe.py"],
        "securityContext":{"readOnlyRootFilesystem":true,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
        "resources":{"requests":requests,"limits":requests},
        "volumeMounts":[{"name":"proof","readOnly":true,"mountPath":"/run/lw-proof"}],
        "terminationMessagePath":"/dev/termination-log","terminationMessagePolicy":"File",
        "env":[{"name":"LW_PROBE_VM","value":target.resource},
            {"name":"LW_PROBE_VMI","value":target.live.vmi_uid},
            {"name":"LW_PROBE_GENERATION","value":target.live.generation.to_string()},
            {"name":"LW_PROBE_TASK","value":context.resource_id},
            {"name":"LW_PROBE_EXPIRES","value":(target.authorized_at + MAX_AGE).to_string()},
            {"name":"LW_POD_UID","valueFrom":{"fieldRef":{"fieldPath":"metadata.uid"}}}]
    });
    // No submitted code, artifacts, S3 credentials or transfer sidecars enter
    // the Pod. The controller collects only a bounded termination message.
    Ok(network::dynamic("batch/v1", "Job", json!({
        "metadata":metadata,"spec":{"suspend":true,"backoffLimit":0,"parallelism":1,"completions":1,
        "activeDeadlineSeconds":spec.timeout_seconds.min(60),"template":{"metadata":{"labels":labels},"spec":{
            "priorityClassName":crate::container::priority_class(context.stage,false),
            "restartPolicy":"Never","runtimeClassName":task::TASK_RUNTIME_CLASS,
            "nodeSelector":plan.bindings.node_selector,"automountServiceAccountToken":false,
            "enableServiceLinks":false,"dnsPolicy":"None","dnsConfig":{"nameservers":["127.0.0.1"]},
            "securityContext":{"runAsNonRoot":true,"runAsUser":65534,"runAsGroup":65534,
                "fsGroup":65534,"seccompProfile":{"type":"RuntimeDefault"}},
            "volumes":[{"name":"proof","secret":{"secretName":plan.bindings.transfer_secret,"defaultMode":288}}],
            "containers":[verifier]
        }}}
    }))?)
}

pub(crate) async fn create(worker: &Worker, record: &TaskRecord, target: &Target, refs: &mut Vec<ResourceRef>) -> Result<bool, Error> {
    let context = &record.plan.context;
    target.verify(worker, context, &record.plan.spec.image).await?;
    let policy = policy(context, target)?;
    if !vm::create_next(worker, context, &[policy], refs).await? { return Ok(false); }
    if let Some(reference) = refs.iter().find(|r| r.kind == "Secret") {
        let secret = kubevirt::observe(&worker.kube, reference).await.map_err(|_| invalid())?.ok_or_else(invalid)?;
        if reference.name != record.plan.bindings.transfer_secret || secret.data["immutable"] != true {
            return Err(invalid());
        }
    } else {
        let secret = guest::credentials(worker, context, target, &record.plan.bindings.transfer_secret).await?;
        vm::create_next(worker, context, &[secret], refs).await.map_err(|_| invalid())?;
        return Ok(false);
    }
    let job = render(record, target)?;
    vm::create_next(worker, context, &[job], refs).await
}

pub(crate) async fn abort(worker: &Worker, record: &TaskRecord, refs: &mut Vec<ResourceRef>) -> Result<(), Error> {
    let context = &record.plan.context;
    // Recover a lost CREATE response before failing the durable operation.
    // All recovered objects must carry this exact request's ownership labels.
    let expected = [
        ("batch/v1", "Job", context.name()),
        ("v1", "Secret", record.plan.bindings.transfer_secret.clone()),
        ("cilium.io/v2", "CiliumNetworkPolicy", context.name()),
    ];
    while vm::capture_named(worker, context, refs, &expected).await? {}
    cleanup(worker, refs).await?;
    if let Some(job) = refs.iter().find(|r| r.kind == "Job") {
        kubevirt::delete_observed(&worker.kube, job).await?;
    }
    Ok(())
}

pub(crate) async fn cleanup(worker: &Worker, refs: &[ResourceRef]) -> Result<(), Error> {
    for target in refs.iter().filter(|r| matches!(r.kind.as_str(), "CiliumNetworkPolicy" | "Secret")) {
        kubevirt::delete_observed(&worker.kube, target).await.map_err(|_| Error::unavailable("Routing probe cleanup failed"))?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Observation {
    resource_id: Uuid,
    vmi_uid: String,
    generation: i64,
    task_id: Uuid,
    pod_uid: String,
    observed_at: i64,
    route: bool,
}

fn verify_pod(context: &ResourceContext, target: &Target, job: &DynamicObject, pods: &[DynamicObject], image: &str, now: i64) -> Result<Observation, Error> {
    let [pod] = pods else { return Err(invalid()) };
    let uid = job.uid().ok_or_else(invalid)?;
    let spec = &pod.data["spec"];
    let [container] = spec["containers"].as_array().ok_or_else(invalid)?.as_slice() else { return Err(invalid()) };
    let [status] = pod.data["status"]["containerStatuses"].as_array().ok_or_else(invalid)?.as_slice() else { return Err(invalid()) };
    let exited = &status["state"]["terminated"];
    let expected = &job.data["spec"]["template"]["spec"];
    if task::observe_task(job, None, pods, false).phase != TaskPhase::Succeeded
        || pod.namespace().as_deref() != Some(&context.namespace()) || pod.data["status"]["phase"] != "Succeeded"
        || !pod.owner_references().iter().any(|owner| owner.kind == "Job" && owner.controller == Some(true) && owner.uid == uid)
        || !context.labels().iter().all(|(k,v)| pod.labels().get(k) == Some(v))
        || pod.labels().get("labweaver.io/routing-probe") != Some(&context.resource_id.to_string())
        || spec["runtimeClassName"] != task::TASK_RUNTIME_CLASS || spec["automountServiceAccountToken"] != false
        || container["image"] != image || container["name"] != "task" || status["name"] != "task"
        || container["command"] != json!(["/usr/local/bin/python3","-I","-B","/opt/lw-probe.py"])
        || container["args"].as_array().is_some_and(|a| !a.is_empty())
        || spec["initContainers"].as_array().is_some_and(|a| !a.is_empty())
        || spec["volumes"] != expected["volumes"]
        || spec["hostNetwork"] == true || spec["hostPID"] == true
        || container["securityContext"]["allowPrivilegeEscalation"] != false
        || container["securityContext"]["readOnlyRootFilesystem"] != true
        || status["restartCount"] != 0 || exited["exitCode"] != 0
    { return Err(invalid()); }
    let message = exited["message"].as_str().filter(|s| s.len() <= 1024).ok_or_else(invalid)?;
    let proof: Observation = contracts::parse_strict_json(message.as_bytes()).map_err(|_| invalid())?;
    let instant = |name: &str| -> Result<i64, Error> {
        Ok(crate::parse_time(exited[name].as_str().ok_or_else(invalid)?)?.get().unix_timestamp())
    };
    if proof.resource_id != target.resource || proof.vmi_uid != target.live.vmi_uid
        || proof.generation != target.live.generation || proof.task_id != context.resource_id
        || pod.uid().as_deref() != Some(&proof.pod_uid)
        || proof.observed_at < target.authorized_at || proof.observed_at > now + 5
        || proof.observed_at > target.authorized_at + MAX_AGE
        || !(instant("startedAt")?..=instant("finishedAt")?).contains(&proof.observed_at)
    { return Err(invalid()); }
    Ok(proof)
}

pub(crate) async fn result(worker: &Worker, record: &TaskRecord, target: &Target, job: &DynamicObject, pods: &[DynamicObject]) -> Result<Vec<u8>, Error> {
    let context = &record.plan.context;
    let proof = verify_pod(context, target, job, pods, &record.plan.spec.image, time::OffsetDateTime::now_utc().unix_timestamp())?;
    target.verify(worker, context, &record.plan.spec.image).await?;
    let observed = time::OffsetDateTime::from_unix_timestamp(proof.observed_at)
        .map_err(|_| invalid())?.format(&time::format_description::well_known::Rfc3339).map_err(|_| invalid())?;
    tracing::info!(event="resource.routing_probe.observed", task_id=%context.resource_id,
        target_id=%target.resource, attempt_id=%context.owner.owner_id, assignment_id=%target.assignment,
        generation=target.live.generation, vmi_uid=%target.live.vmi_uid, observed_at=%observed);
    let feedback = format!("resourceId={};vmiUid={};generation={};observedAt={observed}",
        target.resource, target.live.vmi_uid, target.live.generation);
    let value = json!({"version":"1", "verdict":if proof.route {"accepted"} else {"wrong_answer"},
        "score":{"earned":if proof.route {"100"} else {"0"}, "max":"100"},
        "tests":[{"name":"static_route","status":if proof.route {"passed"} else {"failed"}}],
        "artifacts":[],"feedback":feedback});
    Ok(serde_json::to_vec(&value)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{container::Stage, task::{TaskBindings, TaskPlan}};
    use contracts::resource::{ResourceOwner, TaskClass};

    fn fixture() -> (TaskRecord, Target) {
        let task = Uuid::from_u128(2);
        let attempt = Uuid::from_u128(3);
        let context = ResourceContext {
            resource_id: task,
            cluster_id: Uuid::from_u128(4),
            stage: Stage::Test,
            in_course_window: false,
            owner: ResourceOwner {
                project_id: Uuid::from_u128(5),
                owner_id: attempt,
                owner_service: OwnerService::Experiment,
            },
        };
        let target = Target {
            assignment: Uuid::from_u128(6), workspace: Uuid::from_u128(7),
            version: Uuid::from_u128(8), resource: Uuid::from_u128(9),
            topology_fingerprint: "b".repeat(64), digest: "a".repeat(64), authorized_at: 1_700_000_000,
            live: Live {
                vm_uid: "vm".into(), vmi_uid: Uuid::from_u128(11).to_string(),
                generation: 3, launcher_uid: "launcher".into(),
                host: Ipv4Addr::new(10,0,1,8), trust_uid: "trust".into(),
            }
        };
        let spec = serde_json::from_value(json!({
            "image":format!("registry.example/grader-templates@sha256:{}", "a".repeat(64)),
            "argv":ARGV,"resources":{"cpu":"500m","memory":"512Mi"},
            "timeoutSeconds":60,"queue":"evaluation","outputPaths":["result.json"],
            "inputArtifacts":[{"artifactId":Uuid::from_u128(12),"path":"report.txt","size":42,"sha256":"b".repeat(64)}],
            "evaluation":{"attemptId":attempt,"materials":[],"resultPath":"result.json","studentUid":1000,"backoffLimit":0}
        })).unwrap();
        (TaskRecord {
            plan: TaskPlan {
                context, spec,
                bindings: TaskBindings {
                    task_io_image: format!("registry.example/task-io@sha256:{}", "b".repeat(64)),
                    transfer_secret:"task-proof".into(), experiment_authorized:true,
                    materials:None, build_authorized:false, ca_bundle_config_map:None,
                    node_selector:BTreeMap::from([(task::RUNSC_LABEL.into(),"true".into())]),
                }
            },
            class:TaskClass::Batch, egress_policy:"offline".into(), image_name:None,
            cancel_requested:false, settled:false, built_image_id:None,
            publish_failure:None, transfer_signed_at:None, probe:Some(target.clone()),
        },target)
    }

    #[test]
    fn one_probe_has_no_transfer_path_and_no_ingress_exception_for_other_instances() {
        let (record, target) = fixture();
        let job = render(&record, &target).unwrap();
        let pod = &job.data["spec"]["template"]["spec"];
        assert_eq!(pod["runtimeClassName"], task::TASK_RUNTIME_CLASS);
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(pod["containers"].as_array().unwrap().len(), 1);
        assert!(pod.get("initContainers").is_none());
        assert_eq!(pod["volumes"].as_array().unwrap().len(), 1);
        assert_eq!(pod["volumes"][0]["secret"]["secretName"], "task-proof");
        let object = policy(&record.plan.context, &target).unwrap();
        let rules = &object.data["specs"];
        let to = &rules[0]["egress"];
        let from = &rules[1]["ingress"];
        assert_eq!(to.as_array().unwrap().len(), 1);
        assert_eq!(from.as_array().unwrap().len(), 1);
        assert_eq!(to[0]["toPorts"], json!([{"ports":[{"port":"22","protocol":"TCP"}]}]));
        assert_eq!(from[0]["toPorts"], to[0]["toPorts"]);
        assert_eq!(to[0]["toEndpoints"][0], rules[1]["endpointSelector"]);
        assert_eq!(from[0]["fromEndpoints"][0], rules[0]["endpointSelector"]);
        let labels = &rules[1]["endpointSelector"]["matchLabels"];
        assert_eq!(labels["kubevirt.io/created-by"], target.live.vmi_uid);
        assert_eq!(labels["labweaver.io/resource-id"], target.resource.to_string());
        assert_eq!(rules[0]["endpointSelector"]["matchLabels"]["labweaver.io/routing-probe"],
            record.plan.context.resource_id.to_string());
    }

    #[test]
    fn negative_observation_must_be_fresh_and_bound_to_one_exact_job_and_vmi() {
        let (record, target) = fixture();
        let context = &record.plan.context;
        let mut job = render(&record, &target).unwrap();
        job.metadata.uid = Some("job".into());
        job.data["status"] = json!({"conditions":[{"type":"Complete","status":"True"}]});
        let mut pod = network::dynamic("v1","Pod",job.data["spec"]["template"].clone()).unwrap();
        pod.metadata.namespace = Some(context.namespace());
        pod.metadata.uid = Some("pod".into());
        pod.metadata.owner_references = Some(serde_json::from_value(json!([{
            "apiVersion":"batch/v1","kind":"Job","controller":true,"name":"probe","uid":"job"
        }])).unwrap());
        let proof = json!({"resourceId":target.resource, "vmiUid":target.live.vmi_uid, "generation":3,
            "taskId":context.resource_id, "podUid":"pod", "observedAt":1_700_000_002, "route":false});
        pod.data["status"] = json!({"phase":"Succeeded","containerStatuses":[{"name":"task","restartCount":0,
            "state":{"terminated":{"exitCode":0,"startedAt":"2023-11-14T22:13:21Z",
                "finishedAt":"2023-11-14T22:13:23Z","message":proof.to_string()}}}]});
        let verify = |p: &DynamicObject| verify_pod(context, &target, &job, std::slice::from_ref(p),
            &record.plan.spec.image, 1_700_000_004);
        assert!(!verify(&pod).unwrap().route);
        for (field,value) in [
            ("vmiUid", json!("old")), ("generation",json!(2)), ("observedAt",json!(1_700_000_000)),
            ("observedAt",json!(1_700_001_000)), ("resourceId",json!(Uuid::nil())),
            ("taskId",json!(Uuid::nil())), ("podUid",json!("stale")), ("route",Value::Null)
        ] {
            let mut altered = proof.clone();
            altered[field] = value;
            pod.data["status"]["containerStatuses"][0]["state"]["terminated"]["message"] = json!(altered.to_string());
            assert!(verify(&pod).is_err(), "{field}");
        }
        pod.data["status"]["containerStatuses"][0]["state"]["terminated"]["message"] = json!(proof.to_string());
        pod.data["spec"]["containers"][0]["image"] = json!("another-image");
        assert!(verify(&pod).is_err());
    }
}
