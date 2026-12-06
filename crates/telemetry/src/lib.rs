
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::FmtContext;
use tracing_subscriber::fmt::format::{FormatEvent, FormatFields, Writer};
use tracing_subscriber::registry::LookupSpan;
pub const LOG_SCHEMA: &str = "labweaver.log.v1";
#[derive(Debug, Error)]
pub enum TelemetryError {
    #[error("LW_CONFIG_LOG_FILTER_INVALID: {0}")]
    InvalidFilter(String),
    #[error("LW_TELEMETRY_ALREADY_INITIALIZED: {0}")]
    AlreadyInitialized(String),
}
pub fn init(service: &'static str) -> Result<(), TelemetryError> {
    let filter = std::env::var("LABWEAVER_LOG_FILTER").unwrap_or_else(|_| "info".to_owned());
    let filter = EnvFilter::try_new(filter)
        .map_err(|error| TelemetryError::InvalidFilter(error.to_string()))?;
    tracing_subscriber::fmt()
        .event_format(SafeJsonFormatter { service })
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|error| TelemetryError::AlreadyInitialized(format!("{service}: {error}")))
}
#[derive(Clone, Copy)]
struct SafeJsonFormatter {
    service: &'static str,
}
impl<S, N> FormatEvent<S, N> for SafeJsonFormatter
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    N: for<'writer> FormatFields<'writer> + 'static,
{
    fn format_event(
        &self,
        _context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let metadata = event.metadata();
        let mut visitor = SafeEventVisitor::default();
        event.record(&mut visitor);
        let event_name = visitor
            .fields
            .get("event")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("legacy.unclassified")
            .to_owned();
        let default_outcome = match *metadata.level() {
            tracing::Level::ERROR => "failed",
            tracing::Level::WARN => "warning",
            _ => "observed",
        };
        visitor.fields.insert(
            "timestamp_unix_ms".to_owned(),
            serde_json::Value::from(unix_timestamp_millis()),
        );
        visitor.fields.insert(
            "level".to_owned(),
            serde_json::Value::from(metadata.level().as_str()),
        );
        visitor
            .fields
            .insert("schema".to_owned(), serde_json::Value::from(LOG_SCHEMA));
        visitor
            .fields
            .insert("service".to_owned(), serde_json::Value::from(self.service));
        visitor
            .fields
            .entry("event".to_owned())
            .or_insert_with(|| serde_json::Value::from("legacy.unclassified"));
        visitor
            .fields
            .entry("component".to_owned())
            .or_insert_with(|| serde_json::Value::from(metadata.target()));
        visitor
            .fields
            .entry("operation".to_owned())
            .or_insert_with(|| serde_json::Value::from(event_name));
        visitor
            .fields
            .entry("outcome".to_owned())
            .or_insert_with(|| serde_json::Value::from(default_outcome));
        visitor
            .fields
            .entry("duration_ms".to_owned())
            .or_insert_with(|| serde_json::Value::from(0_u64));
        let encoded = serde_json::to_string(&visitor.fields).map_err(|_| fmt::Error)?;
        writeln!(writer, "{encoded}")
    }
}
#[derive(Default)]
struct SafeEventVisitor {
    fields: serde_json::Map<String, serde_json::Value>,
}
impl SafeEventVisitor {
    fn record_value(&mut self, field: &Field, value: serde_json::Value) {
        let name = field.name();
        if name == "build_stage" && !value.as_str().is_some_and(valid_build_stage) {
            return;
        }
        if safe_log_field(name) {
            self.fields.insert(name.to_owned(), value);
        } else if sensitive_log_field(name) {
            self.fields.insert(
                name.to_owned(),
                serde_json::Value::from("redacted_unclassified"),
            );
        }
    }
}
impl Visit for SafeEventVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_value(field, serde_json::Value::from(value));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_value(field, serde_json::Value::from(value));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.record_value(field, serde_json::Value::from(value));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        let value = match field.name() {
            "safe_detail" if !valid_safe_detail(value) => "redacted_unclassified",
            "s3_error_code" if !valid_s3_error_code(value) => "redacted_unclassified",
            "s3_request_id" if !valid_s3_request_id(value) => "redacted_unclassified",
            _ => value,
        };
        self.record_value(field, serde_json::Value::from(value));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if matches!(field.name(), "s3_error_code" | "s3_request_id") {
            self.record_value(field, serde_json::Value::from("redacted_unclassified"));
        } else {
            self.record_value(field, serde_json::Value::from(format!("{value:?}")));
        }
    }
}
#[test]
fn safe_log_field_separates_safe_sensitive_and_unknown_field_names() {
    assert!(safe_log_field("event"));
    assert!(!safe_log_field("authorization"));
    assert!(sensitive_log_field("peer_address"));
    assert!(!sensitive_log_field("event"));
    assert!(!safe_log_field("peer_address"));
}
fn safe_log_field(name: &str) -> bool {
    matches!(
        name,
        "event"
            | "component"
            | "operation"
            | "outcome"
            | "duration_ms"
            | "elapsed_ms"
            | "remaining_ms"
            | "request_id"
            | "trace_id"
            | "actor_id"
            | "course_id"
            | "project_id"
            | "run_id"
            | "step_run_id"
            | "task_run_id"
            | "environment_id"
            | "resource_id"
            | "build_request_id"
            | "frozen_submission_id"
            | "submission_id"
            | "release_id"
            | "candidate_id"
            | "approval_id"
            | "artifact_id"
            | "upload_id"
            | "endpoint_grant_id"
            | "lease_id"
            | "session_id"
            | "connection_id"
            | "operation_id"
            | "event_id"
            | "message_id"
            | "revision"
            | "generation"
            | "attempt"
            | "delivery_attempt"
            | "max_delivery_attempt"
            | "provider_step"
            | "binding"
            | "provider"
            | "stream"
            | "consumer"
            | "subject"
            | "diagnostic_code"
            | "endpoint_id"
            | "step"
            | "class"
            | "upstream_diagnostic_code"
            | "upstream_detail"
            | "error_kind"
            | "failure_stage"
            | "build_stage"
            | "readiness_gate"
            | "safe_detail"
            | "problem_detail"
            | "s3_error_code"
            | "s3_request_id"
            | "stdout_preview"
            | "retryable"
            | "http_method"
            | "http_status"
            | "route"
            | "state"
            | "from_state"
            | "to_state"
            | "status"
            | "kind"
            | "phase"
            | "terminal_status"
            | "terminal"
            | "awarded_points"
            | "max_points"
            | "compile_exit_code"
            | "compile_signal"
            | "compile_timed_out"
            | "compile_output_exceeded"
            | "action"
            | "worker"
            | "executor"
            | "cleanup"
            | "sequence"
            | "count"
            | "items"
            | "timestamp_precision"
            | "started_at"
            | "finished_at"
    )
}
fn sensitive_log_field(name: &str) -> bool {
    matches!(
        name,
        "error"
            | "diagnostic"
            | "reason"
            | "detail"
            | "path"
            | "url"
            | "endpoint"
            | "object_key"
            | "locator"
            | "token"
            | "secret"
            | "payload"
            | "body"
            | "request"
            | "response"
            | "command"
            | "transcript"
            | "peer_address"
            | "address"
    )
}
fn valid_build_stage(value: &str) -> bool {
    matches!(
        value,
        "ensure_private_project" | "build" | "import" | "publish" | "cleanup"
    )
}
fn valid_safe_detail(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
}
fn valid_s3_error_code(value: &str) -> bool {
    valid_bounded_s3_token(value, 64, false)
}
fn valid_s3_request_id(value: &str) -> bool {
    valid_bounded_s3_token(value, 128, true)
}
fn valid_bounded_s3_token(value: &str, max_length: usize, allow_base64_symbols: bool) -> bool {
    !value.is_empty()
        && value.len() <= max_length
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'.' | b':')
                || (allow_base64_symbols && matches!(byte, b'/' | b'+' | b'='))
        })
}
fn unix_timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}
