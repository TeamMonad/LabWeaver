//! Dedicated `vm` cluster suite: `KubeVirt` VM from a ready catalog `vm_disk`
//! image, VNC console handoff, stop and delete on the deployed stage.
mod common;
use common::{Cluster, Principal};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use test_support::TestResult;

#[tokio::test]
async fn vm_from_catalog_disk_console_stop_delete() -> TestResult {
    common::run("vm", |c| async move {
        let image = c.image("vm_disk", None).await?;
        let vm = c
            .create(
                "vm",
                json!({"imageId":image,"cpu":2,"memory":"4Gi","systemDiskGiB":20,"egressPolicy":"offline","start":true}),
            )
            .await?;
        c.wait_status(vm, "ready", Duration::from_mins(15)).await?;
        let (status, console) = c
            .json(
                "POST",
                &format!("/api/v1/resources/{vm}/consoles"),
                Some(json!({"kind":"vnc"})),
            )
            .await?;
        assert_eq!(status, 201, "VNC console: {console}");
        assert!(
            console["connectUrl"]
                .as_str()
                .is_some_and(|url| url.starts_with("/connect/consoles/")),
            "{console}"
        );
        let stop = c.action(vm, "stop").await?;
        c.wait_operation(stop, Duration::from_mins(5)).await?;
        c.wait_status(vm, "stopped", Duration::from_mins(5)).await?;
        c.delete_and_wait(vm).await?;
        Ok(())
    })
    .await
}

/// Admin-issued browser upload through the public S3 proxy, then the full import.
async fn upload_through_public_s3(c: &Cluster, image: &mut Option<String>) -> TestResult {
    // 1 MiB raw disk: virtual size equals the file size, a multiple of 512.
    let disk = vec![0_u8; 1024 * 1024];
    let sha256 = format!("{:x}", Sha256::digest(&disk));
    let (status, created) = c
        .request(
            Principal::Admin,
            "POST",
            "/api/v1/admin/images",
            &[],
            Some(&json!({"name":"cluster-public-upload","kind":"vm_disk",
                "source":{"upload":{"format":"raw","sha256":sha256,"sizeBytes":disk.len()}}})),
        )
        .await?;
    assert_eq!(status, 201, "{created}");
    let id = created["image"]["imageId"]
        .as_str()
        .ok_or_else(|| format!("imageId missing: {}", created["image"]))?
        .to_owned();
    *image = Some(id.clone());
    let target = &created["upload"];
    let url = url::Url::parse(target["url"].as_str().ok_or("upload url missing")?)?;
    // The public proxy serves an ACME certificate: built-in roots, no proxy.
    let public = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .build()?;
    let mut put = public.put(url.clone()).body(disk.clone());
    for (name, value) in target["requiredHeaders"]
        .as_object()
        .ok_or("requiredHeaders missing")?
    {
        put = put.header(name, value.as_str().ok_or("header value")?);
    }
    let uploaded = put.send().await?.status();
    assert_eq!(
        uploaded, 200,
        "browser upload PUT through the public S3 proxy"
    );
    // Only the Resource-issued upload keys accept writes; the rest of the bucket does not.
    let mut other = url.clone();
    other.set_path("/artifacts/other/key");
    other.set_query(None);
    let refused = public.put(other).body(vec![0_u8; 8]).send().await?.status();
    assert_eq!(refused, 405, "PUT outside the browser-upload keys");
    let (status, completed) = c
        .request(
            Principal::Admin,
            "POST",
            &format!("/api/v1/admin/images/{id}/complete"),
            &[],
            None,
        )
        .await?;
    assert_eq!(status, 200, "{completed}");
    let deadline = Instant::now() + Duration::from_mins(15);
    loop {
        let (status, image) = c
            .request(
                Principal::Admin,
                "GET",
                &format!("/api/v1/admin/images/{id}"),
                &[],
                None,
            )
            .await?;
        assert_eq!(status, 200, "{image}");
        match image["status"].as_str() {
            Some("ready") => return Ok(()),
            Some("failed") => return Err(format!("Upload import failed: {image}").into()),
            _ if Instant::now() >= deadline => {
                return Err(format!("Upload import not ready in 15 min: {image}").into());
            }
            _ => tokio::time::sleep(Duration::from_secs(5)).await,
        }
    }
}

#[tokio::test]
async fn public_s3_browser_upload_imports_a_raw_vm_disk() -> TestResult {
    common::run("vm", |c| async move {
        let mut image = None;
        let result = upload_through_public_s3(&c, &mut image).await;
        if let Some(id) = image {
            let (status, body): (u16, Value) = c
                .request(
                    Principal::Admin,
                    "DELETE",
                    &format!("/api/v1/admin/images/{id}"),
                    &[],
                    None,
                )
                .await?;
            if result.is_ok() && status != 204 {
                return Err(format!("Image {id} delete returned {status}: {body}").into());
            }
        }
        result
    })
    .await
}
