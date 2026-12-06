use serde_json::Value;
use crate::catalog::truncate;
pub const MAX_DETAIL: usize = 300;
pub const TASK_IO_FAILURES: [&str; 3] = [
    "task_io_transfer_failed",
    "task_io_integrity_failed",
    "task_io_failed",
];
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
#[must_use]
pub fn exit_reason(terminated: &Value) -> String {
    format!(
        "exit {} ({})",
        terminated["exitCode"],
        terminated["reason"].as_str().unwrap_or("Error")
    )
}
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
