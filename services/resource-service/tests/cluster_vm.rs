//! Dedicated `vm` cluster suite: `KubeVirt` VM from a ready catalog `vm_disk`
//! image, VNC console handoff, stop and delete on the deployed stage.
mod common;
use common::TestResult;
use serde_json::json;
use std::time::Duration;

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
