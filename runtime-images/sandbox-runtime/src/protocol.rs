use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Start {
    pub execution_id: uuid::Uuid,
    pub argv: Option<Vec<String>>,
    pub shell: Option<String>,
    #[serde(default = "default_cwd")]
    pub cwd: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}
fn default_cwd() -> String {
    "/workspace".into()
}
fn default_timeout() -> u64 {
    120
}
fn default_view() -> String {
    "content".into()
}
fn default_limit() -> usize {
    50
}
fn output_limit() -> usize {
    10
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Start {
        #[serde(flatten)]
        execution: Start,
    },
    Status {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
    },
    Cancel {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
        #[serde(rename = "cancelReason")]
        cancel_reason: Option<CancelReason>,
    },
    Output {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
        after: Option<String>,
        #[serde(default = "output_limit")]
        limit: usize,
    },
    FileList {
        #[serde(default)]
        path: String,
        cursor: Option<String>,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    FileRead {
        path: String,
        #[serde(default = "default_view")]
        view: String,
    },
    FileWrite {
        path: String,
        #[serde(rename = "contentLength")]
        content_length: u64,
        #[serde(rename = "ifMatch")]
        if_match: Option<String>,
    },
    TerminalOpen {
        #[serde(rename = "terminalId")]
        terminal_id: uuid::Uuid,
    },
    PiCredentials {
        #[serde(flatten)]
        credentials: PiCredentials,
    },
    PiStart {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        mode: PiMode,
        resume: bool,
        #[serde(
            rename = "deliveryId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        delivery_id: Option<uuid::Uuid>,
    },
    PiStatus {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
    },
    PiStop {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        #[serde(
            rename = "deliveryId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        delivery_id: Option<uuid::Uuid>,
    },
    PiWriterAcquire {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        #[serde(rename = "writerId")]
        writer_id: uuid::Uuid,
        #[serde(
            rename = "deliveryId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        delivery_id: Option<uuid::Uuid>,
    },
    PiWriterRelease {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        #[serde(rename = "writerId")]
        writer_id: uuid::Uuid,
        #[serde(
            rename = "deliveryId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        delivery_id: Option<uuid::Uuid>,
    },
    PiWriterRenew {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        #[serde(rename = "writerId")]
        writer_id: uuid::Uuid,
    },
    PiInput {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        #[serde(rename = "writerId")]
        writer_id: uuid::Uuid,
        #[serde(rename = "deliveryId")]
        delivery_id: uuid::Uuid,
        record: Value,
    },
    PiOutput {
        #[serde(rename = "sessionId")]
        session_id: uuid::Uuid,
        after: u64,
        limit: u32,
    },
}
impl Request {
    pub fn is_pi(&self) -> bool {
        matches!(
            self,
            Self::PiCredentials { .. }
                | Self::PiStart { .. }
                | Self::PiStatus { .. }
                | Self::PiStop { .. }
                | Self::PiWriterAcquire { .. }
                | Self::PiWriterRelease { .. }
                | Self::PiWriterRenew { .. }
                | Self::PiInput { .. }
                | Self::PiOutput { .. }
        )
    }
    pub fn is_file(&self) -> bool {
        matches!(
            self,
            Self::FileList { .. } | Self::FileRead { .. } | Self::FileWrite { .. }
        )
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PiMode {
    Interactive,
    Rpc,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PiCredentials {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub base_url: String,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
}
impl std::fmt::Debug for PiCredentials {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("PiCredentials([REDACTED])")
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    SessionDeleted,
    MaxLifetime,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response<T> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RuntimeProblem>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeProblem {
    pub status: u16,
    pub diagnostic_code: String,
    pub detail: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Generation {
    pub pod_uid: String,
    pub container_id: Option<String>,
    pub container_start_ticks: u64,
    pub runtime_id: uuid::Uuid,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessIdentity {
    pub pid: i32,
    pub start_ticks: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionRecord {
    pub request: Start,
    pub generation: Generation,
    pub accepted_at: String,
    pub state: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub process_group: Option<ProcessIdentity>,
    pub supervisor: Option<ProcessIdentity>,
    pub exit_code: Option<i32>,
    pub cancel_requested: bool,
    pub cancel_reason: Option<CancelReason>,
    pub diagnostic_code: Option<String>,
    pub max_expires_at: i64,
}
impl ExecutionRecord {
    pub fn terminal(&self) -> bool {
        !matches!(self.state.as_str(), "queued" | "running")
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub text: String,
    pub next_offset: u64,
    pub truncated: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionStatus {
    pub execution_id: uuid::Uuid,
    #[serde(flatten)]
    pub record: ExecutionRecord,
    pub stdout: Preview,
    pub stderr: Preview,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OutputEvent {
    Stdout {
        id: String,
        offset: u64,
        data: String,
    },
    Stderr {
        id: String,
        offset: u64,
        data: String,
    },
    State {
        id: String,
        state: String,
        #[serde(rename = "exitCode")]
        exit_code: Option<i32>,
        #[serde(rename = "diagnosticCode")]
        diagnostic_code: Option<String>,
        #[serde(rename = "cancelReason")]
        cancel_reason: Option<CancelReason>,
    },
    Result {
        id: String,
        state: String,
        #[serde(rename = "exitCode")]
        exit_code: Option<i32>,
        #[serde(rename = "diagnosticCode")]
        diagnostic_code: Option<String>,
        #[serde(rename = "cancelReason")]
        cancel_reason: Option<CancelReason>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputPage {
    pub events: Vec<OutputEvent>,
    pub next_event_id: String,
    pub state: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub size: u64,
    pub modified_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileListResult {
    pub entries: Vec<FileEntry>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileText {
    pub path: String,
    pub text: String,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileContent {
    pub path: String,
    pub content_length: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileWriteResult {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Terminal {
    pub terminal_id: uuid::Uuid,
    pub session: String,
    pub socket_path: String,
    pub attach_argv: Vec<String>,
    pub activity_path: String,
}
pub fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}
pub fn timestamp(value: &str) -> Result<i64> {
    Ok(
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)?
            .unix_timestamp(),
    )
}
pub fn epoch() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
pub fn reply(out: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}
pub fn failure(error: &(dyn std::error::Error + Send + Sync + 'static)) -> Value {
    let message = error.to_string();
    let (status, code) = if let Some(error) = error.downcast_ref::<std::io::Error>() {
        match error.raw_os_error() {
            Some(libc::ENOENT) => (404, "not_found"),
            Some(libc::ELOOP | libc::EXDEV) => (400, "path_outside_workspace"),
            Some(libc::EISDIR | libc::ENOTDIR | libc::EEXIST) => (409, "conflict"),
            Some(libc::EACCES | libc::EPERM) => (403, "forbidden"),
            Some(libc::ENOSPC) => (507, "quota_exceeded"),
            #[cfg(unix)]
            Some(libc::EDQUOT) => (507, "quota_exceeded"),
            _ => (500, "runtime_error"),
        }
    } else if message.starts_with("forbidden") {
        (403, "forbidden")
    } else if message.starts_with("delivery_interrupted") {
        (409, "delivery_interrupted")
    } else if message.starts_with("conflict") {
        (409, "conflict")
    } else if message.starts_with("not_found") {
        (404, "not_found")
    } else if message.starts_with("path_outside_workspace") {
        (400, "path_outside_workspace")
    } else {
        (400, "invalid_argument")
    };
    serde_json::json!({"ok":false,"error":{"status":status,"diagnosticCode":code,"detail":message}})
}
#[cfg(test)]
mod tests {
    #[test]
    fn full_volume_is_a_reportable_quota_error() {
        for errno in [libc::ENOSPC, libc::EDQUOT] {
            let value = super::failure(&std::io::Error::from_raw_os_error(errno));
            assert_eq!(value["error"]["status"], 507);
            assert_eq!(value["error"]["diagnosticCode"], "quota_exceeded");
        }
    }
}
