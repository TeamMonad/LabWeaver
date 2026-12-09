//! Vulnerability results for catalog images (M10.4). Container images read the
//! Harbor (Trivy) report for their artifact; VM disks run a separate Trivy Job
//! against the imported DataVolume. A missing scanner, an unreachable Harbor or a
//! failed scan only records `unscanned`; it never blocks or fails an import.
use crate::{
    Error,
    catalog::{images_namespace, truncate},
    container::CoreError,
    images, network,
    worker::Worker,
};
use contracts::resource::{ImageScan, ImageScanStatus, ImageSource};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Api,
    api::{DeleteParams, ListParams, LogParams, PostParams},
    core::DynamicObject,
};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;
/// Attempts before an unavailable Harbor report is recorded as `unscanned`.
const HARBOR_ATTEMPTS: i64 = 40;
const DISK_SCAN_DEADLINE: Duration = Duration::from_mins(15);
const LOG_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
#[must_use]
pub fn scan_name(id: Uuid) -> String {
    format!("scan-{}", id.simple())
}
pub(crate) async fn tick(worker: &Worker, harbor: &reqwest::Client) -> Result<(), Error> {
    for row in sqlx::query("SELECT id,digest,source,import_state FROM resource.images WHERE status IN ('ready','disabled') AND kind='container' AND scan IS NULL AND updated_at > now() - interval '1 day' ORDER BY updated_at DESC,id LIMIT 4")
        .fetch_all(&worker.store.pool)
        .await?
    {
        if let Err(error) = scan_container(worker, harbor, &row).await {
            tracing::warn!(
                event = "resource.catalog.scan.container_failed",
                diagnostic_code = error.code
            );
        }
    }
    for row in sqlx::query("SELECT id,project_id,import_state FROM resource.images WHERE status IN ('ready','disabled') AND kind='vm_disk' AND scan IS NULL AND updated_at > now() - interval '1 day' ORDER BY updated_at DESC,id LIMIT 4")
        .fetch_all(&worker.store.pool)
        .await?
    {
        if let Err(error) = scan_disk(worker, &row).await {
            tracing::warn!(
                event = "resource.catalog.scan.disk_failed",
                diagnostic_code = error.code
            );
        }
    }
    Ok(())
}
async fn scan_container(
    worker: &Worker,
    harbor: &reqwest::Client,
    row: &PgRow,
) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let reference: Option<String> = row.try_get("digest")?;
    let Some(reference) = reference else {
        return unscanned(worker, id, "scan_unavailable: image has no registry digest").await;
    };
    let source: ImageSource = serde_json::from_value(row.try_get("source")?)?;
    let reference = match source {
        ImageSource::Harbor(source) => source.reference,
        _ => reference,
    };
    let Ok((location, digest)) = crate::catalog::harbor_reference(&worker.platform, &reference)
    else {
        return unscanned(
            worker,
            id,
            "scan_unavailable: image is not hosted in the platform Harbor",
        )
        .await;
    };
    let attempts = attempts(row)?;
    if attempts == 0 {
        // Auto-scan is not enabled on the Harbor project; asking once is enough.
        trigger_harbor_scan(harbor, &location, &digest).await;
    }
    match harbor_report(harbor, &location, &digest).await {
        Ok(Some((findings, summary))) => {
            write(worker, id, scanned(findings, summary)).await?;
        }
        Ok(None) => {
            if attempts + 1 >= HARBOR_ATTEMPTS {
                unscanned(
                    worker,
                    id,
                    "scan_unavailable: Harbor has no vulnerability report for this image (Trivy may be disabled)",
                )
                .await?;
            } else {
                bump(worker, id, attempts + 1).await?;
            }
        }
        Err(Report::Refused(detail)) => {
            unscanned(worker, id, &detail).await?;
        }
        Err(Report::Unavailable) => {
            if attempts + 1 >= HARBOR_ATTEMPTS {
                unscanned(
                    worker,
                    id,
                    "scan_unavailable: Harbor did not answer with a vulnerability report",
                )
                .await?;
            } else {
                bump(worker, id, attempts + 1).await?;
            }
        }
    }
    Ok(())
}
async fn scan_disk(worker: &Worker, row: &PgRow) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let state: Value = row.try_get("import_state")?;
    if worker.platform.vm_scan_image.is_empty() {
        return unscanned(
            worker,
            id,
            "scan_unavailable: VM vulnerability scanning is not configured for this deployment",
        )
        .await;
    }
    let jobs = jobs(worker);
    let name = scan_name(id);
    let Some(job) = jobs.get_opt(&name).await.map_err(CoreError::from)? else {
        let job = render_scan_job(worker, id)?;
        return match jobs.create(&PostParams::default(), &job).await {
            Ok(_) => {
                mark_started(worker, id).await?;
                Ok(())
            }
            Err(kube::Error::Api(error)) if error.code == 409 => Ok(()),
            Err(kube::Error::Api(error)) if (400..500).contains(&error.code) => {
                unscanned(
                    worker,
                    id,
                    &format!(
                        "scan_unavailable: VM scan Job was rejected: {}",
                        truncate(&error.message, 300)
                    ),
                )
                .await
            }
            Err(error) => Err(CoreError::from(error).into()),
        };
    };
    let job = serde_json::to_value(&job)?;
    let condition = |kind: &str| {
        job["status"]["conditions"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["type"] == kind && c["status"] == "True"))
    };
    if condition("Complete") {
        match trivy_report(worker, id).await {
            Ok((findings, summary)) => write(worker, id, scanned(findings, summary)).await?,
            Err(detail) => unscanned(worker, id, &detail).await?,
        }
        let _ = jobs.delete(&name, &DeleteParams::default()).await;
        return Ok(());
    }
    if condition("Failed") || started_too_long_ago(&state) {
        let reason = job["status"]["conditions"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["type"] == "Failed"))
            .and_then(|c| c["message"].as_str())
            .unwrap_or("the scan Job did not finish");
        unscanned(
            worker,
            id,
            &format!(
                "scan_unavailable: VM vulnerability scan failed: {}",
                truncate(reason, 300)
            ),
        )
        .await?;
        let _ = jobs.delete(&name, &DeleteParams::default()).await;
    }
    Ok(())
}
fn started_too_long_ago(state: &Value) -> bool {
    state["scanStartedAt"].as_i64().is_some_and(|started| {
        time::OffsetDateTime::now_utc()
            .unix_timestamp()
            .saturating_sub(started)
            > i64::try_from(DISK_SCAN_DEADLINE.as_secs()).unwrap_or(i64::MAX)
    })
}
fn jobs(worker: &Worker) -> Api<DynamicObject> {
    Api::namespaced_with(
        worker.kube.clone(),
        &images_namespace(worker.stage),
        &network::api_resource("batch/v1", "Job"),
    )
}
/// The Trivy Job scans the DataVolume clone of the imported disk. It runs in the
/// task runtime and mounts the catalog PVC read-only.
fn render_scan_job(worker: &Worker, id: Uuid) -> Result<DynamicObject, Error> {
    let namespace = images_namespace(worker.stage);
    let labels = json!({"labweaver.io/stage":worker.stage.as_str(),
        "labweaver.io/image-id":id.to_string(),"labweaver.io/component":"image-scan"});
    let mount = json!({"name":"disk","mountPath":"/scan","readOnly":true});
    Ok(network::dynamic(
        "batch/v1",
        "Job",
        json!({"metadata":{"name":scan_name(id),"namespace":namespace,"labels":labels},
            "spec":{"backoffLimit":0,"activeDeadlineSeconds":600,"ttlSecondsAfterFinished":600,
                "template":{"metadata":{"labels":labels},
                    "spec":{"restartPolicy":"Never","automountServiceAccountToken":false,
                        "enableServiceLinks":false,"runtimeClassName":"labweaver-task",
                        "containers":[{"name":"trivy","image":worker.platform.vm_scan_image,
                            "command":["trivy","vm","--format","json","--quiet","--scanners","vuln","/scan/disk.img"],
                            "env":[{"name":"TRIVY_CACHE_DIR","value":"/tmp/trivy"},
                                {"name":"TRIVY_NO_PROGRESS","value":"true"}],
                            "resources":{"requests":{"cpu":"100m","memory":"256Mi"},
                                "limits":{"cpu":"1","memory":"1Gi"}},
                            "volumeMounts":[mount]}],
                        "volumes":[{"name":"disk",
                            "persistentVolumeClaim":{"claimName":format!("img-{}",id.simple()),
                                "readOnly":true}}]}}}}),
    )?)
}
async fn trivy_report(worker: &Worker, id: Uuid) -> Result<(u32, String), String> {
    let pods: Api<Pod> = Api::namespaced(worker.kube.clone(), &images_namespace(worker.stage));
    let pod = pods
        .list(
            &ListParams::default()
                .labels(&format!("batch.kubernetes.io/job-name={}", scan_name(id))),
        )
        .await
        .map_err(|error| format!("scan_unavailable: VM scan Pod listing failed: {error}"))?
        .items
        .into_iter()
        .next()
        .ok_or_else(|| {
            "scan_unavailable: VM scan Pod disappeared before its report was read".to_owned()
        })?;
    let name = pod
        .metadata
        .name
        .ok_or_else(|| "scan_unavailable: VM scan Pod has no name".to_owned())?;
    let logs = pods
        .logs(
            &name,
            &LogParams {
                container: Some("trivy".into()),
                limit_bytes: Some(LOG_LIMIT_BYTES),
                ..LogParams::default()
            },
        )
        .await
        .map_err(|error| format!("scan_unavailable: VM scan report could not be read: {error}"))?;
    let report: Value = serde_json::from_str(&logs)
        .map_err(|_| "scan_unavailable: Trivy report was not valid JSON".to_owned())?;
    trivy_scan(&report)
        .map_err(|()| "scan_unavailable: Trivy report had no Results array".to_owned())
}
fn attempts(row: &PgRow) -> Result<i64, Error> {
    let state: Value = row.try_get("import_state")?;
    Ok(state["scanAttempts"].as_i64().unwrap_or(0))
}
async fn bump(worker: &Worker, id: Uuid, attempts: i64) -> Result<(), Error> {
    sqlx::query("UPDATE resource.images SET import_state=jsonb_set(COALESCE(import_state,'{}'::jsonb),'{scanAttempts}',to_jsonb($2::bigint),true) WHERE id=$1 AND scan IS NULL")
        .bind(id)
        .bind(attempts)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
async fn mark_started(worker: &Worker, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE resource.images SET import_state=COALESCE(import_state,'{}'::jsonb)||jsonb_build_object('scanStartedAt',$2::bigint) WHERE id=$1 AND scan IS NULL")
        .bind(id)
        .bind(time::OffsetDateTime::now_utc().unix_timestamp())
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
fn scanned(findings: u32, summary: String) -> ImageScan {
    ImageScan {
        status: ImageScanStatus::Scanned,
        summary: Some(summary),
        completed_at: crate::now().ok(),
        findings: Some(findings),
    }
}
fn unscanned_scan(summary: &str) -> ImageScan {
    ImageScan {
        status: ImageScanStatus::Unscanned,
        summary: Some(summary.into()),
        completed_at: crate::now().ok(),
        findings: None,
    }
}
async fn unscanned(worker: &Worker, id: Uuid, summary: &str) -> Result<(), Error> {
    write(worker, id, unscanned_scan(summary)).await
}
async fn write(worker: &Worker, id: Uuid, scan: ImageScan) -> Result<(), Error> {
    sqlx::query("UPDATE resource.images SET scan=$2, import_state=COALESCE(import_state,'{}'::jsonb)-'scanAttempts'-'scanStartedAt', updated_at=now() WHERE id=$1 AND scan IS NULL")
        .bind(id)
        .bind(serde_json::to_value(scan)?)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
enum Report {
    Refused(String),
    Unavailable,
}
#[must_use]
fn artifact_url(
    base: &url::Url,
    repository: &str,
    digest: &str,
    addition: &str,
) -> Option<url::Url> {
    let (project, repository) = repository.split_once('/')?;
    let repository = repository.replace('/', "%252F");
    base.join(&format!(
        "api/v2.0/projects/{project}/repositories/{repository}/artifacts/{digest}{addition}"
    ))
    .ok()
}
async fn trigger_harbor_scan(
    harbor: &reqwest::Client,
    location: &images::RegistryLocation,
    digest: &str,
) {
    let Some(url) = artifact_url(&location.base, &location.repository, digest, "/scan") else {
        return;
    };
    // A refused trigger (already scanned, no scan permission) is not an error:
    // the report read decides the outcome.
    let _ = harbor
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await;
}
async fn harbor_report(
    harbor: &reqwest::Client,
    location: &images::RegistryLocation,
    digest: &str,
) -> Result<Option<(u32, String)>, Report> {
    let Some(url) = artifact_url(
        &location.base,
        &location.repository,
        digest,
        "/additions/vulnerabilities",
    ) else {
        return Err(Report::Refused(
            "Image reference cannot be mapped to a Harbor artifact".into(),
        ));
    };
    let response = harbor
        .get(url)
        .send()
        .await
        .map_err(|_| Report::Unavailable)?;
    match response.status().as_u16() {
        200 => {
            let report: Value = response.json().await.map_err(|_| Report::Unavailable)?;
            Ok(harbor_scan(&report))
        }
        401 | 403 => Err(Report::Refused(
            "Harbor credentials cannot read this image's vulnerability report".into(),
        )),
        404 => Ok(None),
        _ => Err(Report::Unavailable),
    }
}
/// Parse a Harbor vulnerability addition. Harbor wraps the report in a
/// MIME-keyed object on some versions and returns it at the top level on others.
#[must_use]
pub fn harbor_scan(report: &Value) -> Option<(u32, String)> {
    let report = if report.get("vulnerabilities").is_some() {
        report
    } else {
        report
            .as_object()?
            .values()
            .find(|value| value.get("vulnerabilities").is_some())?
    };
    let vulnerabilities = report.get("vulnerabilities")?.as_array()?;
    Some(summarize(vulnerabilities.iter().map(|vulnerability| {
        vulnerability["severity"]
            .as_str()
            .unwrap_or("Unknown")
            .to_owned()
    })))
}
/// Count `Results[].Vulnerabilities` in a Trivy VM report. A missing or null
/// `Results` value means Trivy found nothing scanable, not a protocol failure.
pub fn trivy_scan(report: &Value) -> Result<(u32, String), ()> {
    let results = match report.get("Results") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(results)) => results.as_slice(),
        Some(_) => return Err(()),
    };
    let vulnerabilities = results
        .iter()
        .filter_map(|result| result.get("Vulnerabilities").and_then(Value::as_array))
        .flatten();
    Ok(summarize(vulnerabilities.map(|vulnerability| {
        vulnerability["Severity"]
            .as_str()
            .unwrap_or("Unknown")
            .to_owned()
    })))
}
fn summarize(severities: impl Iterator<Item = String>) -> (u32, String) {
    let mut counts = BTreeMap::<String, u32>::new();
    let mut total = 0_u32;
    for severity in severities {
        total = total.saturating_add(1);
        *counts.entry(severity).or_insert(0) += 1;
    }
    if total == 0 {
        return (0, "No known vulnerabilities".into());
    }
    let mut parts = Vec::new();
    for severity in ["Critical", "High", "Medium", "Low", "Unknown"] {
        if let Some(count) = counts.remove(severity) {
            parts.push(format!("{count} {severity}"));
        }
    }
    for (severity, count) in counts {
        parts.push(format!("{count} {severity}"));
    }
    (total, format!("{} ({total} findings)", parts.join(", ")))
}
#[cfg(test)]
mod tests {
    use super::{harbor_scan, summarize, trivy_scan};
    use serde_json::json;
    #[test]
    fn harbor_report_maps_to_scanned_findings() {
        let report = json!({"application/vnd.security.vulnerability.report; version=1.1": {
        "generated_at": "2026-12-10T00:00:00Z",
        "vulnerabilities": [
            {"id": "CVE-1", "severity": "Critical"},
            {"id": "CVE-2", "severity": "High"},
            {"id": "CVE-3", "severity": "High"}
        ]}});
        let (findings, summary) = harbor_scan(&report).expect("report");
        assert_eq!(findings, 3);
        assert_eq!(summary, "1 Critical, 2 High (3 findings)");
        assert_eq!(
            harbor_scan(&json!({"vulnerabilities": []})),
            Some((0, "No known vulnerabilities".into()))
        );
        assert_eq!(harbor_scan(&json!({})), None);
    }
    #[test]
    fn trivy_report_counts_results_vulnerabilities() {
        let report = json!({"Results": [
            {"Target": "ubuntu", "Vulnerabilities": [
                {"VulnerabilityID": "CVE-1", "Severity": "CRITICAL"},
                {"VulnerabilityID": "CVE-2", "Severity": "HIGH"}]},
            {"Target": "app", "Vulnerabilities": null}
        ]});
        let (findings, summary) = trivy_scan(&report).expect("report");
        assert_eq!(findings, 2);
        assert_eq!(summary, "1 CRITICAL, 1 HIGH (2 findings)");
        assert_eq!(
            trivy_scan(&json!({"Results": null})),
            Ok((0, "No known vulnerabilities".into()))
        );
        assert!(trivy_scan(&json!({"Results": "bad"})).is_err());
    }
    #[test]
    fn summary_keeps_unknown_severities_visible() {
        let (findings, summary) = summarize(["High", "Weird"].into_iter().map(str::to_owned));
        assert_eq!(findings, 2);
        assert_eq!(summary, "1 High, 1 Weird (2 findings)");
        assert_eq!(
            summarize(std::iter::empty()),
            (0, "No known vulnerabilities".into())
        );
    }
}
