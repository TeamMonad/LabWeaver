mod common;
use common::{Cluster, IPV4_OF, PING3};
use serde_json::{Value, json};
use std::time::Duration;
use test_support::TestResult;
use uuid::Uuid;
const READY: Duration = Duration::from_mins(6);
#[tokio::test]
async fn artifact_backup_denies_students_admins_and_forwarded_service_callers() -> TestResult {
    let http = test_support::http()?;
    let base = test_support::https("LABWEAVER_TEST_RESOURCE_BASE_URL")?;
    let admin = test_support::secret("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
    let user = test_support::secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
    let sandbox = test_support::secret("LABWEAVER_TEST_SANDBOX_SERVICE_TOKEN_FILE")?;
    let item = format!(
        "/internal/v1/artifact-backup/projects/{}/artifacts/{}",
        Uuid::now_v7(),
        Uuid::now_v7()
    );
    for path in ["/internal/v1/artifact-backup/artifacts", &item] {
        let url = base.join(path)?;
        for request in [
            http.get(url.clone()),
            http.get(url.clone()).bearer_auth(&user),
            http.get(url.clone()).bearer_auth(&admin),
            http.get(url.clone()).bearer_auth(&sandbox),
            http.get(url).bearer_auth(&sandbox).header(auth::caller::CALLER_TOKEN, &admin),
        ] {
            let response = request.send().await?;
            assert_eq!(response.status(), 401);
            let problem: Value = response.json().await?;
            assert_eq!(problem["diagnosticCode"], "unauthenticated");
        }
    }
    Ok(())
}

#[tokio::test]
async fn tailnet_sinks_refuse_users_and_flow_history_requires_an_admin() -> TestResult {
    let http = test_support::http()?;
    let base = test_support::https("LABWEAVER_TEST_RESOURCE_BASE_URL")?;
    let admin = test_support::secret("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
    let user = test_support::secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
    let history = base.join("/api/v1/admin/devices/flows")?;
    for request in [
        http.get(base.join("/internal/v1/tailnet/dns-records")?),
        http.post(base.join("/internal/v1/tailnet/flows")?).json(&json!({"flows":[]})),
    ] {
        assert_eq!(request.bearer_auth(&admin).send().await?.status(), 401);
    }
    assert_eq!(http.get(history.clone()).bearer_auth(user).send().await?.status(), 403);
    for query in ["limit=0", "limit=201", "cursor=invalid"] {
        let mut url = history.clone();
        url.set_query(Some(query));
        assert_eq!(http.get(url).bearer_auth(&admin).send().await?.status(), 400);
    }
    let mut url = history;
    url.set_query(Some("limit=1"));
    let page = http.get(url).bearer_auth(admin).send().await?.error_for_status()?
        .json::<contracts::platform::Page<contracts::resource::TailnetFlowRecord>>().await?;
    assert!(page.items.len() <= 1);
    Ok(())
}
#[tokio::test]
async fn mcp_protects_and_replays_project_resource_operations() -> TestResult {
    let http = test_support::http()?;
    let base = test_support::https("LABWEAVER_TEST_RESOURCE_BASE_URL")?;
    let endpoint = base.join("/mcp/resources")?;
    let metadata: Value = http
        .get(base.join("/.well-known/oauth-protected-resource/mcp/resources")?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let public = url::Url::parse(metadata["resource"].as_str().ok_or("MCP resource URL")?)?;
    assert_eq!(public.path(), "/mcp/resources");
    assert_eq!(metadata["authorization_servers"], json!([test_support::issuer()?]));
    let challenge = http.post(endpoint.clone()).send().await?;
    assert_eq!(challenge.status(), 401);
    assert_eq!(
        challenge.headers()["www-authenticate"],
        format!(
            "Bearer resource_metadata=\"{}\"",
            public.join("/.well-known/oauth-protected-resource/mcp/resources")?
        )
    );
    common::run("mcp", |c| async move {
        let (_, discovery) = c
            .request(
                common::Principal::UserA,
                "POST",
                "/mcp/resources",
                &[
                    ("Accept", "application/json, text/event-stream".into()),
                    ("MCP-Protocol-Version", "2025-06-18".into()),
                ],
                Some(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
            )
            .await?;
        let creation = discovery["result"]["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|tool| tool["name"] == "resource_create"))
            .ok_or("MCP creation tool unavailable")?;
        assert_eq!(
            creation["inputSchema"]["properties"]["kind"]["enum"],
            json!(["container", "task"])
        );
        let images = c
            .mcp("image_list", &json!({"projectId":c.project,"kind":"container"}), false)
            .await?;
        let image = images["items"]
            .as_array()
            .and_then(|items| items.iter().find(|image| image["name"] == "ubuntu-24.04"))
            .and_then(|image| image["imageId"].as_str())
            .ok_or("MCP discovery did not return ubuntu-24.04")?
            .parse()?;
        let mut create = json!({
            "projectId":c.project, "clusterId":c.primary, "kind":"container",
            "spec":Cluster::container_spec(image, &json!([]), None, None),
            "idempotencyKey":Uuid::now_v7()
        });
        let accepted = c.mcp("resource_create", &create, false).await?;
        let id = c.track_creation("container", &accepted).await?;
        let replay = c.mcp("resource_create", &create, false).await?;
        assert_eq!(replay["operationId"], accepted["operationId"]);
        create["spec"]["profile"]["name"] = json!("changed");
        let conflict = c.mcp("resource_create", &create, true).await?;
        assert_eq!(conflict["diagnosticCode"], "idempotency_conflict");
        let operation = c.mcp("resource_operation_get", &json!({
            "operationId":accepted["operationId"]
        }), false).await?;
        assert_eq!(operation["resourceId"], json!(id));
        let forbidden: Value = http.post(endpoint)
            .bearer_auth(test_support::secret("LABWEAVER_TEST_USER_B_TOKEN_FILE")?)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-06-18")
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                "name":"resource_stop","arguments":{"resourceId":id,"idempotencyKey":Uuid::now_v7()}
            }}))
            .send().await?.error_for_status()?.json().await?;
        assert_eq!(forbidden["result"]["isError"], true);
        let denial: Value = serde_json::from_str(
            forbidden["result"]["content"][0]["text"].as_str().ok_or("missing denial")?
        )?;
        assert!(matches!(denial["status"].as_u64(), Some(403 | 404)));
        c.wait_status(id, "ready", READY).await?;
        for (tool, status) in [("resource_stop", "stopped"), ("resource_start", "ready")] {
            let receipt = c.mcp(tool, &json!({
                "resourceId":id,"idempotencyKey":Uuid::now_v7()
            }), false).await?;
            c.wait_operation(
                receipt["operationId"].as_str().ok_or("missing operation receipt")?.parse()?,
                READY,
            ).await?;
            c.wait_status(id, status, READY).await?;
        }
        let written = c.mcp("resource_file_write", &json!({
            "resourceId":id,"path":"mcp.txt","text":"output","idempotencyKey":Uuid::now_v7()
        }), false).await?;
        assert_eq!(written["size"], 6);
        let published = c.mcp("resource_artifact_publish", &json!({
            "resourceId":id,"paths":["mcp.txt"],"retentionSeconds":600,"idempotencyKey":Uuid::now_v7()
        }), false).await?;
        let artifact = &published["items"][0];
        assert_eq!(artifact["sha256"], written["sha256"]);
        let submitted = c.mcp("resource_create", &json!({
            "projectId":c.project,"clusterId":c.primary,"kind":"task",
            "idempotencyKey":Uuid::now_v7(),
            "spec":{
                "imageId":image,"argv":["/bin/cat","mcp.txt"],"cpu":"1","memory":"1Gi",
                "timeoutSeconds":120,"egressPolicy":"offline",
                "inputArtifacts":[{"artifactId":artifact["artifactId"],"path":"mcp.txt"}]
            }
        }), false).await?;
        let task = c.track_creation("task", &submitted).await?;
        c.wait_status(task, "stopped", READY).await?;
        let state = c.mcp("resource_get", &json!({"resourceId":task}), false).await?;
        assert_eq!(state["observation"]["phase"], "succeeded");
        let logs = c.mcp("resource_logs", &json!({"resourceId":task}), false).await?;
        assert!(logs["text"].as_str().is_some_and(|text| text.contains("output")));
        let restart = c.mcp("resource_start", &json!({
            "resourceId":task,"idempotencyKey":Uuid::now_v7()
        }), true).await?;
        assert_eq!(restart["diagnosticCode"], "capability_unavailable");
        let delete = json!({"artifactId":artifact["artifactId"],"idempotencyKey":Uuid::now_v7()});
        for _ in 0..2 {
            let receipt = c.mcp("resource_artifact_delete", &delete, false).await?;
            assert_eq!(receipt["status"], 204);
        }
        for resource in [task, id] {
            let deletion = c.mcp("resource_delete", &json!({
                "resourceId":resource,"idempotencyKey":Uuid::now_v7()
            }), false).await?;
            c.wait_operation(
                deletion["operationId"].as_str().ok_or("missing deletion receipt")?.parse()?,
                READY,
            ).await?;
        }
        Ok(())
    }).await
}
async fn address(c: &Cluster, id: Uuid, interface: &str, prefix: &str) -> TestResult<String> {
    let (code, stdout) = c
        .exec(id, &["/usr/bin/python3", "-c", IPV4_OF, interface])
        .await?;
    let address = stdout.trim().to_owned();
    assert_eq!(code, 0, "{interface} address lookup failed: {stdout}");
    assert!(
        address.starts_with(prefix),
        "{interface} address {address} is not in {prefix}"
    );
    Ok(address)
}
async fn ping(c: &Cluster, from: Uuid, to: &str) -> TestResult {
    let (code, stdout) = c.exec(from, &["/usr/bin/python3", "-c", PING3, to]).await?;
    assert_eq!(code, 0, "ping {to} failed: {stdout}");
    Ok(())
}
fn code(body: &Value) -> &str {
    body["diagnosticCode"].as_str().unwrap_or_default()
}
#[tokio::test]
async fn project_callers_cannot_claim_scenario_or_foreign_owners() -> TestResult {
    common::run("network", |c| async move {
        let image = c.image("container", Some("ubuntu-24.04")).await?;
        let spec = Cluster::container_spec(image, &json!([]), None, None);
        for (service, expected) in [("sandbox", 403), ("workspace", 403), ("experiment", 403), ("project", 400)] {
            let body = json!({
                "projectId": c.project, "clusterId": c.primary,
                "owner": {"projectId": c.project, "ownerService": service, "ownerId": Uuid::now_v7()},
                "kind": "container", "spec": spec,
            });
            let (status, _) = c.json("POST", "/api/v1/resources", Some(body)).await?;
            assert_eq!(status, expected, "caller chose an unauthorized {service} owner");
        }
        Ok(())
    })
    .await
}
#[tokio::test]
async fn subnets_interfaces_links_and_delete_fences() -> TestResult {
    common::run("network", |c| async move {
        let subnet = c
            .create("network", json!({"subnet":{"cidr":"192.168.100.0/24"}}))
            .await?;
        c.wait_status(subnet, "ready", READY).await?;
        let (status, body) = c
            .try_create("network", json!({"subnet":{"cidr":"192.168.100.128/25"}}))
            .await?;
        assert_eq!(status, 409, "overlapping subnet: {body}");
        let (status, body) = c
            .try_create("network", json!({"subnet":{"cidr":"10.200.0.0/24"}}))
            .await?;
        assert_eq!(status, 400, "cluster-overlapping subnet: {body}");
        let image = c.image("container", Some("ubuntu-24.04")).await?;
        let interfaces = json!([{"name":"net1","networkId":subnet}]);
        let a = c
            .create("container", Cluster::container_spec(image, &interfaces, None, None))
            .await?;
        let b = c
            .create("container", Cluster::container_spec(image, &interfaces, None, None))
            .await?;
        c.wait_status(a, "ready", READY).await?;
        c.wait_status(b, "ready", READY).await?;
        address(&c, a, "net1", "192.168.100.").await?;
        let b_net1 = address(&c, b, "net1", "192.168.100.").await?;
        ping(&c, a, &b_net1).await?;
        let (status, body) = c.try_delete(subnet).await?;
        assert_eq!(status, 409, "subnet delete while attached: {body}");
        assert_eq!(code(&body), "network_in_use", "{body}");
        let link = c
            .create(
                "network",
                json!({"link":{"endpoints":[{"resourceId":a,"interfaceName":"p2p0"},{"resourceId":b,"interfaceName":"p2p0"}]}}),
            )
            .await?;
        c.wait_status(link, "ready", READY).await?;
        let mut stops = Vec::new();
        for id in [a, b] {
            stops.push(c.action(id, "stop").await?);
        }
        for (id, op) in [a, b].into_iter().zip(stops) {
            c.wait_operation(op, READY).await?;
            c.wait_status(id, "stopped", READY).await?;
        }
        let mut starts = Vec::new();
        for id in [a, b] {
            starts.push(c.action(id, "start").await?);
        }
        for (id, op) in [a, b].into_iter().zip(starts) {
            c.wait_operation(op, READY).await?;
            c.wait_status(id, "ready", READY).await?;
        }
        address(&c, a, "p2p0", "192.168.252.").await?;
        let b_p2p = address(&c, b, "p2p0", "192.168.252.").await?;
        ping(&c, a, &b_p2p).await?;
        let (status, body) = c.try_delete(link).await?;
        assert_eq!(status, 409, "link delete while endpoints run: {body}");
        let mut stops = Vec::new();
        for id in [a, b] {
            stops.push(c.action(id, "stop").await?);
        }
        for (id, op) in [a, b].into_iter().zip(stops) {
            c.wait_operation(op, READY).await?;
            c.wait_status(id, "stopped", READY).await?;
        }
        c.delete_and_wait(link).await?;
        c.delete_and_wait(a).await?;
        c.delete_and_wait(b).await?;
        c.delete_and_wait(subnet).await?;
        Ok(())
    })
    .await
}
#[tokio::test]
async fn chunked_file_write_and_publish_cross_the_api_worker_boundary() -> TestResult {
    common::run("network", |c| async move {
        let image = c.image("container", Some("ubuntu-24.04")).await?;
        let id = c
            .create(
                "container",
                Cluster::container_spec(image, &json!([]), None, None),
            )
            .await?;
        c.wait_status(id, "ready", READY).await?;
        let body: Vec<u8> = (0..=255_u8).cycle().take(64 * 1024 + 3).collect();
        let put = format!("/api/v1/resources/{id}/files?path=input.csv");
        let (status, written) = c.raw("PUT", &put, body.clone(), true).await?;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&written));
        let (status, read) = c
            .raw("GET", &format!("{put}&view=content"), vec![], false)
            .await?;
        assert_eq!(status, 200);
        assert_eq!(read, body, "chunked upload round-trips byte for byte");
        let empty = format!("/api/v1/resources/{id}/files?path=empty.txt");
        let (status, written) = c.raw("PUT", &empty, vec![], true).await?;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&written));
        let (status, published) = c
            .json(
                "POST",
                &format!("/api/v1/resources/{id}/artifacts"),
                Some(json!({"paths":["input.csv"],"retentionSeconds":600})),
            )
            .await?;
        assert_eq!(status, 201, "{published}");
        assert_eq!(published["items"][0]["size"], body.len());
        let artifact = format!(
            "/api/v1/artifacts/{}",
            published["items"][0]["artifactId"]
                .as_str()
                .ok_or_else(|| format!("artifactId missing: {published}"))?
        );
        let (status, got) = c.json("GET", &artifact, None).await?;
        assert_eq!(status, 200, "{got}");
        let (status, deleted) = c.json("DELETE", &artifact, None).await?;
        assert_eq!(status, 204, "{deleted}");
        let (status, gone) = c.json("GET", &artifact, None).await?;
        assert_eq!(status, 404, "{gone}");
        let (status, again) = c.json("DELETE", &artifact, None).await?;
        assert_eq!(status, 404, "{again}");
        let (status, listed) = c
            .json("GET", &format!("/api/v1/resources/{id}/artifacts"), None)
            .await?;
        assert_eq!(status, 200, "{listed}");
        assert_eq!(listed["items"], json!([]), "deleted artifact is not listed");
        c.delete_and_wait(id).await?;
        Ok(())
    })
    .await
}
