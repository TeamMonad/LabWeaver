//! Stateless Pod admission. The API server matches the installed virt-controller
//! service account; this listener has no business routes, tokens or cluster client.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use resource_service::{container::Stage, network::namespace_name};
use serde_json::{Value, json};
use uuid::Uuid;

const LIMIT: usize = 1024 * 1024;

pub(crate) fn router(stage: Stage) -> Router {
    Router::new()
        .route("/admission/virtiofs", post(admit))
        .layer(DefaultBodyLimit::max(LIMIT))
        .with_state(stage)
}

async fn admit(State(stage): State<Stage>, body: Bytes) -> Result<Json<Value>, StatusCode> {
    let review: Value = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let request = &review["request"];
    let uid = request["uid"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(StatusCode::BAD_REQUEST)?;
    if review["apiVersion"] != "admission.k8s.io/v1" || review["kind"] != "AdmissionReview" {
        return Err(StatusCode::BAD_REQUEST);
    }
    let response = match patch(stage, request) {
        Ok(ops) => {
            let bytes = serde_json::to_vec(&ops).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            json!({"uid":uid,"allowed":true,"patchType":"JSONPatch","patch":STANDARD.encode(bytes)})
        }
        Err(reason) => json!({"uid":uid,"allowed":false,"status":{"code":403,"message":reason}}),
    };
    Ok(Json(
        json!({"apiVersion":"admission.k8s.io/v1","kind":"AdmissionReview","response":response}),
    ))
}

fn label_id(label: &Value) -> Result<Uuid, &'static str> {
    let raw = label.as_str().ok_or("missing launcher identity")?;
    Uuid::parse_str(raw)
        .ok()
        .filter(|id| id.to_string() == raw)
        .ok_or("invalid launcher identity")
}

fn patch(stage: Stage, request: &Value) -> Result<Vec<Value>, &'static str> {
    let empty = |v: &Value| v.is_null() || v == "";
    let kind = &request["kind"];
    let resource = &request["resource"];
    if request["operation"] != "CREATE"
        || !empty(&request["subResource"])
        || !empty(&kind["group"])
        || kind["version"] != "v1"
        || kind["kind"] != "Pod"
        || !empty(&resource["group"])
        || resource["version"] != "v1"
        || resource["resource"] != "pods"
    {
        return Err("expected a core/v1 Pod create");
    }
    let pod = &request["object"];
    let meta = &pod["metadata"];
    let labels = &meta["labels"];
    let project = label_id(&labels["labweaver.io/project-id"])?;
    let vm = label_id(&labels["labweaver.io/resource-id"])?;
    let namespace = namespace_name(stage, project);
    if labels["labweaver.io/stage"] != stage.as_str()
        || labels["kubevirt.io"] != "virt-launcher"
        || request["namespace"] != namespace
        || meta["namespace"] != namespace
        || !meta["ownerReferences"].as_array().is_some_and(|refs| {
            refs.iter().any(|owner| {
                owner["controller"] == true
                    && owner["apiVersion"] == "kubevirt.io/v1"
                    && owner["kind"] == "VirtualMachineInstance"
                    && owner["name"] == format!("r-{}", vm.simple())
            })
        })
    {
        return Err("unexpected launcher identity");
    }
    let mut ops = Vec::new();
    for (index, container) in pod["spec"]["containers"]
        .as_array()
        .ok_or("missing containers")?
        .iter()
        .enumerate()
    {
        let name = container["name"].as_str().ok_or("missing container name")?;
        let Some(share) = name.strip_prefix("virtiofs-share-") else {
            continue;
        };
        if !valid_sidecar(container, share) {
            return Err("unexpected KubeVirt virtiofs sidecar");
        }
        // Only the file server needs the workspace user's UID. QEMU remains
        // unprivileged as 107 and connects through its group-owned socket.
        let base = format!("/spec/containers/{index}");
        for field in ["runAsUser", "runAsGroup"] {
            ops.push(json!({"op":"replace","path":format!("{base}/securityContext/{field}"),"value":1000}));
        }
        ops.push(json!({"op":"add","path":format!("{base}/args/-"),"value":"--socket-group=qemu"}));
    }
    if ops.is_empty() {
        return Err("no workspace share");
    }
    Ok(ops)
}

fn valid_sidecar(container: &Value, share: &str) -> bool {
    let security = &container["securityContext"];
    let caps = &security["capabilities"];
    let Some(args) = container["args"].as_array() else {
        return false;
    };
    let single = |key: &str, expected: &str| {
        args.iter()
            .filter_map(Value::as_str)
            .filter(|s| s.starts_with(key))
            .eq([expected])
    };
    !share.is_empty()
        && share.bytes().all(|b| b.is_ascii_digit())
        && container["command"] == json!(["/usr/libexec/virtiofsd"])
        && security["runAsUser"] == 107
        && security["runAsGroup"] == 107
        && security["runAsNonRoot"] == true
        && security["allowPrivilegeEscalation"] == false
        && security.get("privileged").is_none_or(|v| v == false)
        && caps["drop"] == json!(["ALL"])
        && caps
            .get("add")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        && args
            .iter()
            .all(|v| v.as_str().is_some_and(|s| !s.starts_with("--socket-group")))
        && single("--shared-dir", &format!("--shared-dir=/share-{share}"))
        && single(
            "--socket-path",
            &format!("--socket-path=/var/run/kubevirt/virtiofs-containers/share-{share}.sock"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sidecar(n: usize) -> Value {
        json!({"name":format!("virtiofs-share-{n}"),"command":["/usr/libexec/virtiofsd"],
            "args":[format!("--shared-dir=/share-{n}"),"--cache=auto",
                format!("--socket-path=/var/run/kubevirt/virtiofs-containers/share-{n}.sock")],
            "securityContext":{"runAsUser":107,"runAsGroup":107,"runAsNonRoot":true,
                "allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}})
    }

    fn review() -> Value {
        let project = Uuid::from_u128(1);
        let vm = Uuid::from_u128(2);
        let namespace = namespace_name(Stage::Dev, project);
        json!({"apiVersion":"admission.k8s.io/v1","kind":"AdmissionReview","request":{
            "uid":"request-id","operation":"CREATE","namespace":namespace,
            "kind":{"group":"","version":"v1","kind":"Pod"},"resource":{"group":"","version":"v1","resource":"pods"},
            "object":{"metadata":{"namespace":namespace,"labels":{"labweaver.io/stage":"dev",
                "labweaver.io/project-id":project,"labweaver.io/resource-id":vm,"kubevirt.io":"virt-launcher"},
                "ownerReferences":[{"controller":true,"apiVersion":"kubevirt.io/v1","kind":"VirtualMachineInstance",
                    "name":format!("r-{}",vm.simple())}]},
                "spec":{"containers":[{"name":"compute"},sidecar(0),sidecar(1)]}}}})
    }

    #[tokio::test]
    async fn multi_share_patches_sidecars_only() {
        let Json(reply) = admit(State(Stage::Dev), review().to_string().into())
            .await
            .unwrap();
        let response = &reply["response"];
        assert_eq!(response["uid"], "request-id");
        assert_eq!(response["patchType"], "JSONPatch");
        let bytes = STANDARD
            .decode(response["patch"].as_str().unwrap())
            .unwrap();
        let ops: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(ops.len(), 6);
        for (i, group) in ops.chunks_exact(3).enumerate() {
            let base = format!("/spec/containers/{}", i + 1);
            assert_eq!(
                group,
                [
                    json!({"op":"replace","path":format!("{base}/securityContext/runAsUser"),"value":1000}),
                    json!({"op":"replace","path":format!("{base}/securityContext/runAsGroup"),"value":1000}),
                    json!({"op":"add","path":format!("{base}/args/-"),"value":"--socket-group=qemu"}),
                ]
            );
        }
    }

    #[test]
    fn rejects_wrong_stage_or_mismatched_launcher() {
        assert!(patch(Stage::Test, &review()["request"]).is_err());
        for (path, value) in [
            ("/operation", json!("UPDATE")),
            ("/namespace", json!("lw-dev")),
            (
                "/object/metadata/labels/labweaver.io~1project-id",
                json!("invalid"),
            ),
            (
                "/object/metadata/ownerReferences/0/controller",
                json!(false),
            ),
            (
                "/object/metadata/ownerReferences/0/name",
                json!("r-unrelated"),
            ),
        ] {
            let mut input = review();
            *input["request"].pointer_mut(path).unwrap() = value;
            assert!(patch(Stage::Dev, &input["request"]).is_err(), "{path}");
        }
    }

    #[test]
    fn rejects_unexpected_daemon_or_permissions() {
        for (field, bad) in [
            ("runAsUser", json!(0)),
            ("runAsGroup", json!(1000)),
            ("runAsNonRoot", json!(false)),
            ("allowPrivilegeEscalation", json!(true)),
            ("privileged", json!(true)),
            ("capabilities", json!({"drop":["ALL"],"add":["NET_ADMIN"]})),
            ("capabilities", json!({"drop":["NET_RAW"]})),
        ] {
            let mut c = sidecar(0);
            c["securityContext"][field] = bad;
            assert!(!valid_sidecar(&c, "0"), "{field}");
        }
        let mut c = sidecar(0);
        assert!(!valid_sidecar(&c, "1"));
        c["command"] = json!(["/bin/sh"]);
        assert!(!valid_sidecar(&c, "0"));
        for arg in [
            "--socket-group=root",
            "--shared-dir=/other",
            "--socket-path=/tmp/other",
        ] {
            let mut c = sidecar(0);
            c["args"].as_array_mut().unwrap().push(json!(arg));
            assert!(!valid_sidecar(&c, "0"));
        }
    }

    #[tokio::test]
    async fn malformed_and_oversized_bodies_rejected_without_echo() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        for (body, code) in [
            (
                b"{\"secret\":\"not-a-review\"}".to_vec(),
                StatusCode::BAD_REQUEST,
            ),
            (vec![b' '; LIMIT + 1], StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let request = Request::post("/admission/virtiofs")
                .body(Body::from(body))
                .unwrap();
            let response = router(Stage::Dev).oneshot(request).await.unwrap();
            assert_eq!(response.status(), code);
            let text = axum::body::to_bytes(response.into_body(), 256)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&text).contains("secret"));
        }
    }
}
