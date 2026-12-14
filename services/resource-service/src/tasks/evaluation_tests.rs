use super::*;
use crate::settings::BuiltinImage;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn plan() -> Result<TaskPlan, serde_json::Error> {
    let attempt = Uuid::from_u128(1);
    Ok(TaskPlan {
        context: ResourceContext {
            resource_id: Uuid::from_u128(2),
            cluster_id: Uuid::from_u128(3),
            stage: container::Stage::Test,
            owner: container::ResourceOwner {
                project_id: Uuid::from_u128(4),
                owner_service: OwnerService::Experiment,
                owner_id: attempt,
            },
            in_course_window: false,
        },
        spec: serde_json::from_value(json!({
            "image":format!("registry.example/lab/grader-reference@sha256:{}", "a".repeat(64)),
            "argv":["python3","/opt/lw-grader.py","main.cpp"],"env":{},
            "resources":{"cpu":"500m","memory":"512Mi","gpu":null},"timeoutSeconds":60,
            "inputArtifacts":[{"artifactId":Uuid::from_u128(5),"path":"main.cpp","size":42,"sha256":"b".repeat(64)}],
            "outputPaths":["result.json"],"queue":"evaluation",
            "evaluation":{"attemptId":attempt,"materials":[],"resultPath":"result.json","studentUid":1000,"backoffLimit":0}
        }))?,
        bindings: TaskBindings {
            task_io_image: format!("registry.example/lab/task-io@sha256:{}", "c".repeat(64)),
            transfer_secret: "private-transfer".into(),
            experiment_authorized: true,
            materials: None,
            build_authorized: false,
            ca_bundle_config_map: Some("trust".into()),
            node_selector: BTreeMap::from([(RUNSC_LABEL.into(), "true".into())]),
        },
    })
}

#[test]
fn approved_image_does_not_authorize_another_repository_or_root_command() -> TestResult {
    let mut spec = plan()?.spec;
    let approved = |images: &[BuiltinImage], spec: &TaskSpec| {
        graders::approved_task(images, contracts::experiment::GraderTemplate::IoCases, spec)
    };
    let images = [BuiltinImage {
        name: "grader-reference".into(),
        kind: ImageKind::Container,
        reference: spec.image.clone(),
    }];
    assert!(approved(&images, &spec).is_ok());
    spec.image = spec.image.replace("registry.example/lab", "other.example/lab");
    assert!(approved(&images, &spec).is_err());
    spec.image = images[0].reference.replace(&"a".repeat(64), &"d".repeat(64));
    assert!(approved(&images, &spec).is_err());
    spec.image.clone_from(&images[0].reference);
    spec.env.insert("PYTHONPATH".into(), "/workspace".into());
    assert!(approved(&images, &spec).is_err());
    spec.env.clear();
    spec.argv = vec!["python3".into(), "/workspace/student.py".into()];
    assert!(approved(&images, &spec).is_err());
    Ok(())
}

#[test]
fn xv6_only_accepts_the_fixed_deployment_and_single_student_source() -> TestResult {
    use contracts::experiment::GraderTemplate;
    let mut spec = plan()?.spec;
    spec.image = format!("registry.example/lab/grader-xv6@sha256:{}", "f".repeat(64));
    spec.argv = vec!["python3".into(), "/opt/lw-xv6-grader.py".into()];
    spec.input_artifacts[0].path = "student.c".into();
    let images = [BuiltinImage {
        name: "grader-xv6".into(),
        kind: ImageKind::Container,
        reference: spec.image.clone(),
    }];
    let approved = |spec: &TaskSpec| graders::approved_task(&images, GraderTemplate::ScriptTests, spec);
    assert_eq!(approved(&spec)?, "grader-xv6");
    assert!(graders::approved_task(&images, GraderTemplate::Custom, &spec).is_err());
    spec.argv.push("/workspace/student.c".to_owned());
    assert!(approved(&spec).is_err());
    spec.argv.pop();
    spec.input_artifacts[0].path = "runner.sh".into();
    assert!(approved(&spec).is_err());
    spec.input_artifacts[0].path = "student.c".into();
    spec.evaluation.as_mut().ok_or("evaluation")?.materials.push(Uuid::from_u128(99));
    assert!(approved(&spec).is_err());
    Ok(())
}

#[test]
fn caller_cannot_turn_a_public_task_or_another_attempt_into_an_evaluation() -> TestResult {
    let mut plan = plan()?;
    assert!(TaskResourceSpec::deserialize(serde_json::to_value(&plan.spec)?).is_err());
    plan.bindings.experiment_authorized = false;
    assert!(plan.render().is_err());
    plan.bindings.experiment_authorized = true;
    plan.context.owner.owner_service = OwnerService::Project;
    assert!(plan.render().is_err());
    plan.context.owner.owner_service = OwnerService::Experiment;
    plan.context.owner.owner_id = Uuid::from_u128(8);
    assert!(plan.render().is_err());
    Ok(())
}

#[test]
fn private_cases_never_share_the_workspace_or_result_transfer_secret() -> TestResult {
    let mut plan = plan()?;
    let builtin = plan.render()?;
    let pod = &builtin.data["spec"]["template"]["spec"];
    assert!(!pod["volumes"].as_array().ok_or("volumes")?.iter().any(|v| v["name"] == "materials"));
    let material = Uuid::from_u128(9);
    plan.spec.evaluation.as_mut().ok_or("evaluation")?.materials.push(material);
    assert!(plan.render().is_err());
    plan.bindings.materials = Some(PrivateMaterials {
        project_id: Uuid::from_u128(7),
        files: vec![InputArtifact {
            artifact_id: material,
            path: "cases.json".into(),
            size: 91,
            sha256: "d".repeat(64),
        }],
    });
    let mut untrusted = plan.clone();
    untrusted.bindings.materials.as_mut().ok_or("materials")?.files[0].path = "probe.json".into();
    assert!(untrusted.render().is_err());
    let job = plan.render()?;
    let pod = &job.data["spec"]["template"]["spec"];
    assert_eq!(job.data["spec"]["backoffLimit"], 0);
    assert_eq!(job.data["spec"]["activeDeadlineSeconds"], 60);
    assert_eq!(pod["runtimeClassName"], "labweaver-task");
    let grader = &pod["containers"][0];
    assert_eq!(grader["resources"]["limits"], json!({"cpu":"500m","memory":"512Mi"}));
    let mounts = grader["volumeMounts"].as_array().ok_or("mounts")?;
    assert!(mounts.iter().any(|m| m["mountPath"] == "/grader/private/cases.json" && m["readOnly"] == true));
    assert!(!mounts.iter().any(|m| matches!(m["name"].as_str(), Some("inputs" | "materials" | "outputs"))));
    let collector = &pod["containers"][1];
    let mounts = collector["volumeMounts"].as_array().ok_or("collector mounts")?;
    assert!(mounts.iter().any(|m| m["mountPath"] == "/grader/results" && m["readOnly"] == true));
    assert!(!mounts.iter().any(|m| matches!(m["name"].as_str(), Some("private" | "work"))));
    Ok(())
}

#[test]
fn only_a_successful_grader_and_its_own_collector_can_publish() -> TestResult {
    let plan = plan()?;
    let mut job = plan.render()?;
    job.metadata.uid = Some("grade-job".into());
    job.data["status"] = json!({"conditions":[{"type":"Complete","status":"True"}]});
    let receipt = json!([{"path":"result.json","size":99,"sha256":"e".repeat(64)}]);
    let mut pod: DynamicObject = serde_json::from_value(json!({
        "apiVersion":"v1","kind":"Pod","metadata":{"ownerReferences":[{"apiVersion":"batch/v1","kind":"Job","name":"grade","uid":"grade-job"}]},
        "status":{"phase":"Succeeded","containerStatuses":[
            {"name":"task","state":{"terminated":{"exitCode":0}}},
            {"name":"results","state":{"terminated":{"exitCode":0,"message":receipt.to_string()}}}
        ]}
    }))?;
    assert_eq!(task::output_receipts(&plan, &job, &pod)?[0].size, 99);
    pod.data["status"]["containerStatuses"][0]["state"]["terminated"]["exitCode"] = json!(1);
    assert!(task::output_receipts(&plan, &job, &pod).is_err());
    assert_eq!(evaluation_failure(&job, std::slice::from_ref(&pod)), "NonZeroExit");
    job.data["status"]["conditions"] = json!([{"type":"Failed","status":"True","reason":"DeadlineExceeded"}]);
    assert_eq!(evaluation_failure(&job, std::slice::from_ref(&pod)), "DeadlineExceeded");
    pod.data["status"]["containerStatuses"][0]["state"]["terminated"]["reason"] = json!("OOMKilled");
    assert_eq!(evaluation_failure(&job, &[pod]), "OOMKilled");
    Ok(())
}
