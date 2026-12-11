mod common;
use common::{Cluster, IPV4_OF, PING3};
use serde_json::{Value, json};
use std::time::Duration;
use test_support::TestResult;
use uuid::Uuid;
const READY: Duration = Duration::from_mins(6);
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
