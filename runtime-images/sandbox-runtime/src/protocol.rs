use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
pub const STATE: &str = "/var/lib/lw-runtime";
pub const ROOT: &str = "/workspace";
pub const SOCKET: &str = "/run/labweaver/control.sock";
pub const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
pub const WRITE_LIMIT: u64 = 1024 * 1024 * 1024;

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
    ROOT.into()
}
fn default_timeout() -> u64 {
    120
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Start {
        #[serde(flatten)]
        request: Start,
    },
    Status {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
    },
    Cancel {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
        #[serde(rename = "cancelReason")]
        cancel_reason: Option<String>,
    },
    Output {
        #[serde(rename = "executionId")]
        execution_id: uuid::Uuid,
        after: Option<String>,
    },
    FileList {
        path: String,
        cursor: Option<String>,
        limit: Option<usize>,
    },
    FileRead {
        path: String,
        view: String,
    },
    FileWrite {
        path: String,
        size: u64,
        #[serde(rename = "ifMatch")]
        if_match: Option<String>,
    },
    TerminalOpen {
        #[serde(rename = "terminalId")]
        terminal_id: uuid::Uuid,
    },
    TerminalInput {
        #[serde(rename = "terminalId")]
        terminal_id: uuid::Uuid,
        #[serde(rename = "dataBase64")]
        data_base64: String,
    },
    Activity {},
}

pub fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}
pub fn epoch() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
pub fn fail(code: &str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(code.to_owned()).into()
}
pub fn reply(mut output: impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut output, value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}
pub fn error(error: &dyn std::fmt::Display) -> Value {
    let detail = error.to_string();
    let code = if detail.contains("path_outside_workspace") {
        "path_outside_workspace"
    } else if detail.contains("conflict") {
        "conflict"
    } else if detail.contains("not_found") {
        "not_found"
    } else if detail.contains("invalid_argument") {
        "invalid_argument"
    } else if detail.contains("limit_exceeded") {
        "output_limit_exceeded"
    } else {
        "runtime_error"
    };
    json!({"ok":false,"error":{"diagnosticCode":code,"detail":detail}})
}
pub fn client() -> Result<()> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    input.by_ref().take(65537).read_line(&mut line)?;
    if line.len() > 65536 {
        return Err(fail("invalid_argument: request header too large"));
    }
    let _: Request = serde_json::from_str(&line)?;
    let mut socket = UnixStream::connect(SOCKET)?;
    socket.write_all(line.trim_end().as_bytes())?;
    socket.write_all(b"\n")?;
    // Upload/download bodies never pass through JSON or an unbounded buffer.
    io::copy(&mut input, &mut socket)?;
    socket.shutdown(std::net::Shutdown::Write)?;
    io::copy(&mut socket, &mut io::stdout().lock())?;
    Ok(())
}
