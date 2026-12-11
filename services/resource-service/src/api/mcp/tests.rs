use super::{TEXT_LIMIT, mutable_kind, tool_response, tools};
use axum::{Json, body::to_bytes, extract::Request, response::IntoResponse};
use contracts::resource::{CreateResource, OwnerService, ResourceKind, TaskResourceSpec};
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

fn prepare(name: &str, args: Value) -> Result<(Request, Option<Uuid>), crate::Error> {
    let Value::Object(args) = args else { panic!("expected argument object") };
    tools::lookup(name)?.prepare(args, &HeaderMap::new())
}

#[test]
fn vm_cannot_be_created_or_mutated_as_another_kind() {
    let create = prepare("resource_create", json!({"kind":"vm"})).unwrap_err();
    assert_eq!(create.code, "vm_not_available_via_mcp");
    assert_eq!(mutable_kind(ResourceKind::Vm).unwrap_err().code, create.code);
    for tool in ["resource_start", "resource_stop", "resource_delete"] {
        let id = Uuid::now_v7();
        let mut args = json!({"resourceId":id,"idempotencyKey":"retry"});
        assert_eq!(prepare(tool, args.clone()).unwrap().1, Some(id));
        args["kind"] = json!("container");
        assert!(prepare(tool, args).is_err());
    }
}

#[tokio::test]
async fn task_submission_pins_owner_and_preserves_the_raw_spec_for_replay() {
    let project = Uuid::now_v7();
    let args = json!({
        "projectId":project, "clusterId":Uuid::now_v7(), "kind":"task", "idempotencyKey":"submit-1",
        "spec":{"imageId":Uuid::now_v7(), "argv":["/bin/true"], "cpu":"1", "memory":"1Gi",
                "timeoutSeconds":60,"egressPolicy":"offline"}
    });
    for field in ["principal", "owner", "subject", "headers"] {
        let mut forged = args.clone();
        forged[field] = json!({"ownerService":"workspace","ownerId":Uuid::now_v7()});
        assert!(prepare("resource_create", forged).is_err());
    }
    let (request, _) = prepare("resource_create", args.clone()).unwrap();
    assert_eq!(request.headers()["idempotency-key"], "submit-1");
    let bytes = to_bytes(request.into_body(), TEXT_LIMIT).await.unwrap();
    let body: CreateResource = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body.project_id, project);
    assert_eq!(body.owner.owner_id, project);
    assert_eq!(body.owner.project_id, project);
    assert_eq!(body.owner.owner_service, OwnerService::Project);
    assert_eq!(body.spec, args["spec"]);
    let spec: TaskResourceSpec = serde_json::from_value(body.spec).unwrap();
    crate::tasks::check_spec(&spec).unwrap();
}

#[test]
fn mutations_require_valid_caller_keys_and_reject_path_injection() {
    let id = Uuid::now_v7();
    for key in [Value::Null, json!(""), json!("a\nb"), json!("a".repeat(129))] {
        let args = json!({"resourceId":id,"idempotencyKey":key});
        assert!(prepare("resource_delete", args).is_err());
    }
    assert!(prepare("resource_stop", json!({"resourceId":id})).is_err());
    let args = json!({"resourceId":format!("{id}/../operations"),"idempotencyKey":"stop"});
    assert!(prepare("resource_stop", args).is_err());
    let (read, _) = prepare("resource_file_read", json!({"resourceId":id,"path":"a&view=content"})).unwrap();
    assert_eq!(read.uri().query(), Some("path=a%26view%3Dcontent&view=text"));
    let oversized = json!({"resourceId":id,"path":"x","text":"é".repeat(TEXT_LIMIT/2+1),"idempotencyKey":"write"});
    assert!(prepare("resource_file_write", oversized).is_err());
}

#[tokio::test]
async fn status_does_not_send_native_objects_or_environment_to_the_model() {
    let response = Json(json!({"items":[{
        "kind":"task", "observation":{"phase":"succeeded"}, "spec":{"env":{"A":"private"}},
        "nativeConfig":{"data":"private"}
    }],"nextCursor":"next"})).into_response();
    let result = tool_response("resource_list", response).await.unwrap();
    let reply = serde_json::to_value(result).unwrap();
    let summary: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(summary, json!({"items":[{"kind":"task","observation":{"phase":"succeeded"}}],"nextCursor":"next"}));
    let response = (StatusCode::CONFLICT, Json(json!({
        "diagnosticCode":"idempotency_conflict", "violations":[{"field":"key"}]
    }))).into_response();
    let result = tool_response("resource_create", response).await.unwrap();
    assert_eq!(result.is_error, Some(true));
    let reply = serde_json::to_value(result).unwrap();
    let failure: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(failure["diagnosticCode"], "idempotency_conflict");
    assert_eq!(failure["violations"][0]["field"], "key");
}
