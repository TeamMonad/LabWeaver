//! Dedicated `gpu` cluster suite: exclusive GPU container on the node group that
//! offers one, CUDA vector add, and the GPU-task refusal on the deployed stage.
mod common;
use common::Cluster;
use serde_json::json;
use std::time::Duration;
use test_support::TestResult;

#[tokio::test]
async fn exclusive_gpu_container_runs_cuda_and_gpu_tasks_are_refused() -> TestResult {
    common::run("gpu", |c| async move {
        let (status, groups) = c.json("GET", "/api/v1/node-groups", None).await?;
        assert_eq!(status, 200, "{groups}");
        let group = groups["items"]
            .as_array()
            .and_then(|items| {
                items.iter().find(|g| {
                    g["gpu"].as_array().is_some_and(|gpus| {
                        gpus.iter().any(|gpu| {
                            gpu["mode"] == "exclusive" && gpu["allocatable"].as_u64() > Some(0)
                        })
                    })
                })
            })
            .and_then(|g| g["name"].as_str())
            .ok_or_else(|| format!("No node group offers an exclusive-mode GPU: {groups}"))?
            .to_owned();
        c.set_gpu_limit(1).await?;
        let image = c.image("container", Some("cuda-check")).await?;
        let gpu = json!({"mode":"exclusive","count":1});
        let container = c
            .create(
                "container",
                Cluster::container_spec(image, &json!([]), Some(&gpu), Some(&group)),
            )
            .await?;
        c.wait_status(container, "ready", Duration::from_mins(8))
            .await?;
        let (code, stdout) = c.exec(container, &["/usr/local/bin/vector_add"]).await?;
        assert_eq!(code, 0, "vector_add failed: {stdout}");
        assert_eq!(stdout.trim(), "4 6");
        let (status, body) = c
            .try_create(
                "task",
                json!({"imageId":image,"argv":["/usr/local/bin/vector_add"],"cpu":"1","memory":"1Gi","gpu":gpu,"timeoutSeconds":300,"egressPolicy":"offline"}),
            )
            .await?;
        assert_eq!(status, 409, "GPU task: {body}");
        assert_eq!(
            body["diagnosticCode"].as_str(),
            Some("capability_unavailable"),
            "{body}"
        );
        c.delete_and_wait(container).await?;
        Ok(())
    })
    .await
}
