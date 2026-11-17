//! Readable, bounded failure text from Kubernetes container states, shared by
//! image-import Jobs and task Jobs. Never carries request URLs' queries (presigned
//! capabilities), userinfo, or user-controlled container output.
use serde_json::Value;

use crate::catalog::truncate;

/// Largest failure text persisted for one container.
pub const MAX_DETAIL: usize = 300;
/// Diagnostic codes task-io writes for transfer, integrity and protocol failures.
pub const TASK_IO_FAILURES: [&str; 3] = [
    "task_io_transfer_failed",
    "task_io_integrity_failed",
    "task_io_failed",
];

/// Keeps every URL-like token's scheme, host and path, drops its userinfo, query and
/// fragment (Go/CDI and transport errors quote presigned URLs verbatim).
#[must_use]
pub fn redact_urls(text: &str) -> String {
    let delimiter = |c: char| c.is_whitespace() || c == '"' || c == '\'';
    text.split_inclusive(delimiter)
        .map(|token| {
            let Some(at) = token.find("://") else {
                return token.to_owned();
            };
            let end = token.chars().last().filter(|c| delimiter(*c));
            let body = end.map_or(token, |c| &token[..token.len() - c.len_utf8()]);
            let (scheme, rest) = body.split_at(at + 3);
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
            let host = authority.rsplit('@').next().unwrap_or_default();
            let mut redacted = format!("{scheme}{host}{path}");
            if let Some(end) = end {
                redacted.push(end);
            }
            redacted
        })
        .collect()
}

/// task-io's failure report: the JSON termination file (`diagnosticCode`, `detail`)
/// or, under `FallbackToLogsOnError`, its last stderr line `<code>: <detail>`. Only
/// the listed codes are accepted; `None` for anything else.
#[must_use]
pub fn task_io_message<'c>(terminated: &Value, codes: &[&'c str]) -> Option<(&'c str, String)> {
    let message = terminated["message"].as_str()?.trim();
    let (code, detail) = if let Ok(value) = serde_json::from_str::<Value>(message) {
        (
            value["diagnosticCode"].as_str()?.to_owned(),
            value["detail"].as_str()?.to_owned(),
        )
    } else {
        let (code, detail) = message.lines().last()?.split_once(": ")?;
        (code.to_owned(), detail.to_owned())
    };
    let code = codes.iter().find(|c| **c == code).copied()?;
    Some((code, truncate(&redact_urls(&detail), MAX_DETAIL)))
}

/// Exit code and Kubernetes reason (e.g. `OOMKilled`) of a terminated container.
#[must_use]
pub fn exit_reason(terminated: &Value) -> String {
    format!(
        "exit {} ({})",
        terminated["exitCode"],
        terminated["reason"].as_str().unwrap_or("Error")
    )
}

/// The first failed container of a Pod (init containers first, in spec order):
/// `(name, Kubernetes reason, readable detail)`. Containers named in `untrusted`
/// run user code; only their exit code and reason are reported, never their
/// termination message (it is user-controlled and may echo env values).
#[must_use]
pub fn failed_container(pod: &Value, untrusted: &[&str]) -> Option<(String, String, String)> {
    ["initContainerStatuses", "containerStatuses"]
        .iter()
        .filter_map(|list| pod["status"][*list].as_array())
        .flatten()
        .find_map(|status| {
            let terminated = status["state"]["terminated"]
                .as_object()
                .filter(|t| t.get("exitCode").and_then(Value::as_i64).unwrap_or(0) != 0)
                .map(|_| &status["state"]["terminated"])?;
            let name = status["name"].as_str().unwrap_or("?").to_owned();
            let reason = terminated["reason"].as_str().unwrap_or("Error").to_owned();
            let mut detail = format!("{name} {}", exit_reason(terminated));
            if !untrusted.contains(&name.as_str())
                && let Some((code, message)) = task_io_message(terminated, &TASK_IO_FAILURES)
            {
                detail = format!("{detail}: {code}: {message}");
            }
            Some((name, reason, truncate(&detail, MAX_DETAIL)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_keep_host_and_path_but_lose_query_userinfo_and_fragment() {
        assert_eq!(
            redact_urls(
                "Get \"https://u:p@minio.lw-dev.svc:9000/artifacts/k?X-Amz-Signature=secret#f\": refused"
            ),
            "Get \"https://minio.lw-dev.svc:9000/artifacts/k\": refused"
        );
        assert_eq!(
            redact_urls("dial https://minio.svc?sig=1 now"),
            "dial https://minio.svc now"
        );
        assert_eq!(redact_urls("no urls here: 404"), "no urls here: 404");
    }

    #[test]
    fn failed_task_pod_reports_the_transfer_container_and_never_user_output() {
        let pod = json!({"status":{
            "initContainerStatuses":[{"name":"inputs","state":{"terminated":{"exitCode":0,"reason":"Completed"}}}],
            "containerStatuses":[
                {"name":"task","state":{"terminated":{"exitCode":0,"reason":"Completed","message":"TOKEN=s3cr3t"}}},
                {"name":"results","state":{"terminated":{"exitCode":1,"reason":"Error","message":
                    "{\"diagnosticCode\":\"task_io_transfer_failed\",\"detail\":\"PUT https://minio.lw-dev.svc:9000/a/b?X-Amz-Signature=secret: HTTP 403\"}"}}}]}});
        let (name, reason, detail) =
            failed_container(&pod, &["task"]).unwrap_or_else(|| unreachable!());
        assert_eq!((name.as_str(), reason.as_str()), ("results", "Error"));
        assert_eq!(
            detail,
            "results exit 1 (Error): task_io_transfer_failed: PUT https://minio.lw-dev.svc:9000/a/b HTTP 403"
        );
        let user = json!({"status":{"containerStatuses":[
            {"name":"task","state":{"terminated":{"exitCode":137,"reason":"OOMKilled",
                "message":"{\"diagnosticCode\":\"task_io_failed\",\"detail\":\"TOKEN=s3cr3t\"}"}}}]}});
        let (_, reason, detail) =
            failed_container(&user, &["task"]).unwrap_or_else(|| unreachable!());
        assert_eq!(reason, "OOMKilled");
        assert_eq!(detail, "task exit 137 (OOMKilled)");
        assert!(!detail.contains("s3cr3t"));
        assert!(failed_container(&json!({"status":{}}), &["task"]).is_none());
    }
}
