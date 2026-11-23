//! Structured, JSON-only logging for service processes.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::FmtContext;
use tracing_subscriber::fmt::format::{FormatEvent, FormatFields, Writer};
use tracing_subscriber::registry::LookupSpan;

/// Stable schema identifier carried by every boundary event emitted here.
pub const LOG_SCHEMA: &str = "labweaver.log.v1";

/// Telemetry initialization failure.
#[derive(Debug, Error)]
pub enum TelemetryError {
    /// The log filter is invalid.
    #[error("LW_CONFIG_LOG_FILTER_INVALID: {0}")]
    InvalidFilter(String),
    /// A global subscriber was already installed.
    #[error("LW_TELEMETRY_ALREADY_INITIALIZED: {0}")]
    AlreadyInitialized(String),
}

/// Installs a JSON subscriber without logging request bodies or secrets.
///
/// # Errors
///
/// Returns a stable configuration or initialization error when the filter is invalid or another
/// global subscriber has already been installed.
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
    // The formatter emits safe names verbatim, marks sensitive ones redacted, and drops everything
    // else. A log site that invents a new field name silently loses its value, so the file-write and
    // read-back paths must keep using the names these predicates know.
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

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::SafeJsonFormatter;

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    struct BufferWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for BufferWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'writer> MakeWriter<'writer> for SharedWriter {
        type Writer = BufferWriter;

        fn make_writer(&'writer self) -> Self::Writer {
            BufferWriter(Arc::clone(&self.0))
        }
    }

    #[test]
    fn formatter_enforces_schema_and_redacts_protected_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .event_format(SafeJsonFormatter {
                service: "telemetry-test",
            })
            .with_max_level(tracing::Level::INFO)
            .with_writer(SharedWriter(Arc::clone(&bytes)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                event = "telemetry.privacy.probe",
                component = "formatter-test",
                operation = "telemetry.format",
                outcome = "succeeded",
                duration_ms = 7_u64,
                timestamp_precision = "seconds",
                started_at = "2026-09-14T06:26:32Z",
                finished_at = "2026-09-14T06:26:32Z",
                max_delivery_attempt = 10_i64,
                trace_id = "01900000000070008000000000000001",
                run_id = "01900000000070008000000000000001",
                step_run_id = "01900000000070008000000000000002",
                task_run_id = "01900000000070008000000000000003",
                phase = "Test",
                terminal_status = "WrongAnswer",
                diagnostic_code = "LW_OJ_WRONG_ANSWER",
                awarded_points = 0_u32,
                max_points = 100_u32,
                compile_exit_code = ?Some(65_i32),
                compile_signal = ?Option::<i32>::None,
                compile_timed_out = false,
                compile_output_exceeded = false,
                s3_error_code = "NoSuchBucket",
                s3_request_id =
                    "tx000000000000000000000-0000000000000000-0000000000000000-0000000000000000",
                token = "TOKEN_SENTINEL",
                path = "/PRIVATE/PATH_SENTINEL",
                url = "https://URL_SENTINEL.invalid",
                object_key = "OBJECT_KEY_SENTINEL",
                locator = "LOCATOR_SENTINEL",
                payload = "PAYLOAD_SENTINEL",
                command = "COMMAND_SENTINEL",
                input = "OJ_INPUT_SENTINEL",
                expected = "OJ_EXPECTED_SENTINEL",
                stdout = "OJ_STDOUT_SENTINEL",
                error = "ERROR_SENTINEL",
            );
            tracing::debug!(event = "telemetry.debug.must_not_appear");
        });
        let output = String::from_utf8(bytes.lock().map_err(|_| "poisoned")?.clone())?;
        for sentinel in [
            "TOKEN_SENTINEL",
            "PATH_SENTINEL",
            "URL_SENTINEL",
            "OBJECT_KEY_SENTINEL",
            "LOCATOR_SENTINEL",
            "PAYLOAD_SENTINEL",
            "COMMAND_SENTINEL",
            "OJ_INPUT_SENTINEL",
            "OJ_EXPECTED_SENTINEL",
            "OJ_STDOUT_SENTINEL",
            "ERROR_SENTINEL",
        ] {
            assert!(
                !output.contains(sentinel),
                "protected value leaked: {sentinel}"
            );
        }
        assert!(!output.contains("telemetry.debug.must_not_appear"));
        let event: serde_json::Value = serde_json::from_str(output.trim())?;
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../schemas/contracts/v1/internal/labweaver-log-v1.schema.json"
        ))?;
        let validator = jsonschema::validator_for(&schema)?;
        if let Err(error) = validator.validate(&event) {
            return Err(error.to_string().into());
        }
        assert_eq!(event["service"], "telemetry-test");
        assert_eq!(event["timestamp_precision"], "seconds");
        assert_eq!(event["started_at"], "2026-09-14T06:26:32Z");
        assert_eq!(event["finished_at"], "2026-09-14T06:26:32Z");
        assert_eq!(event["token"], "redacted_unclassified");
        assert_eq!(event["max_delivery_attempt"], 10);
        assert_oj_receipt_fields(&event);
        assert_eq!(event["s3_error_code"], "NoSuchBucket");
        assert_eq!(
            event["s3_request_id"],
            "tx000000000000000000000-0000000000000000-0000000000000000-0000000000000000"
        );
        Ok(())
    }

    #[test]
    fn formatter_preserves_kubevirt_readiness_context_and_redacts_protected_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .event_format(SafeJsonFormatter {
                service: "environment-service",
            })
            .with_max_level(tracing::Level::WARN)
            .with_writer(SharedWriter(Arc::clone(&bytes)))
            .finish();
        let environment_id = "01900000-0000-7000-8000-000000000001";
        let operation_id = "01900000-0000-7000-8000-000000000002";
        let request_id = "01900000-0000-7000-8000-000000000003";
        let gate: &'static str = "vmi_not_running";
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                event = "environment.kubevirt_executor.readiness_wait",
                environment_id = %environment_id,
                operation_id = %operation_id,
                provider_step = 2_u32,
                attempt = 3_u32,
                request_id = %request_id,
                generation = 4_u64,
                diagnostic_code = "LW_ENVIRONMENT_PROVIDER_UNAVAILABLE",
                readiness_gate = gate,
                retryable = true,
                terminal = false,
                elapsed_ms = u64::MAX,
                remaining_ms = 1_000_u64,
                guest_ip = "GUEST_IP_SENTINEL",
                model_input = "MODEL_INPUT_SENTINEL",
                token = "Bearer TOKEN_SENTINEL",
                safe_detail = "Bearer SECRET_VALUE_SENTINEL",
            );
        });
        let output = String::from_utf8(bytes.lock().map_err(|_| "poisoned")?.clone())?;
        let event: serde_json::Value = serde_json::from_str(output.trim())?;
        assert_eq!(
            event["event"],
            "environment.kubevirt_executor.readiness_wait"
        );
        assert_eq!(event["level"], "WARN");
        assert_eq!(event["environment_id"].as_str(), Some(environment_id));
        assert_eq!(event["operation_id"].as_str(), Some(operation_id));
        assert_eq!(event["request_id"].as_str(), Some(request_id));
        assert_eq!(event["provider_step"].as_u64(), Some(2));
        assert_eq!(event["attempt"].as_u64(), Some(3));
        assert_eq!(event["generation"].as_u64(), Some(4));
        assert_eq!(event["readiness_gate"].as_str(), Some(gate));
        assert_eq!(event["terminal"].as_bool(), Some(false));
        assert_eq!(event["elapsed_ms"].as_u64(), Some(u64::MAX));
        assert_eq!(event["remaining_ms"].as_u64(), Some(1_000));
        assert_eq!(event["retryable"].as_bool(), Some(true));
        assert!(event.get("guest_ip").is_none());
        assert!(event.get("model_input").is_none());
        assert_eq!(event["token"], "redacted_unclassified");
        assert_eq!(event["safe_detail"], "redacted_unclassified");
        assert!(!output.contains("SENTINEL"));
        Ok(())
    }

    #[test]
    fn formatter_preserves_only_closed_build_stages_without_error_payloads()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .event_format(SafeJsonFormatter {
                service: "agent-service",
            })
            .with_writer(SharedWriter(Arc::clone(&bytes)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            for build_stage in [
                "ensure_private_project",
                "build",
                "import",
                "publish",
                "cleanup",
            ] {
                tracing::warn!(
                    event = "agent.build_executor.stage_failed",
                    build_stage,
                    diagnostic_code = "LW_AGENT_BUILD_PROVIDER_UNAVAILABLE",
                    retryable = true,
                    http_status = 403_u16,
                    code = "SOURCE_SECRET_SENTINEL",
                    stage = "STAGE_SECRET_SENTINEL",
                    error = "ERROR_SECRET_SENTINEL",
                    safe_detail = "Bearer SECRET_SENTINEL",
                );
            }
            tracing::warn!(event = "invalid.string", build_stage = "SECRET_SENTINEL");
            tracing::warn!(event = "invalid.debug", build_stage = ?"SECRET_SENTINEL");
            tracing::warn!(event = "invalid.numeric", build_stage = 7_u64);
            tracing::warn!(event = "invalid.bool", build_stage = true);
        });
        let output = String::from_utf8(bytes.lock().map_err(|_| "poisoned")?.clone())?;
        let events: Vec<serde_json::Value> = output
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(events.len(), 9);
        for event in &events[..5] {
            assert_eq!(
                event["diagnostic_code"],
                "LW_AGENT_BUILD_PROVIDER_UNAVAILABLE"
            );
            assert_eq!(event["retryable"], true);
            assert_eq!(event["http_status"], 403);
            assert!(
                event["build_stage"]
                    .as_str()
                    .is_some_and(super::valid_build_stage)
            );
            assert!(event.get("code").is_none());
            assert!(event.get("stage").is_none());
        }
        for event in &events[5..] {
            assert!(event.get("build_stage").is_none());
        }
        assert!(!output.contains("SENTINEL"));
        Ok(())
    }

    #[test]
    fn formatter_records_optional_http_status_once_without_fabricating_zero()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .event_format(SafeJsonFormatter {
                service: "agent-service",
            })
            .with_writer(SharedWriter(Arc::clone(&bytes)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            for http_status in [Some(403_u16), None] {
                tracing::warn!(
                    event = "agent.build_executor.cleanup_boundary_failed",
                    build_stage = "cleanup",
                    diagnostic_code = "LW_AGENT_BUILD_PROVIDER_UNAVAILABLE",
                    http_status,
                );
            }
        });
        let output = String::from_utf8(bytes.lock().map_err(|_| "poisoned")?.clone())?;
        let events: Vec<serde_json::Value> = output
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["http_status"], 403);
        assert!(events[1].get("http_status").is_none());
        Ok(())
    }

    fn assert_oj_receipt_fields(event: &serde_json::Value) {
        assert_eq!(event["run_id"], "01900000000070008000000000000001");
        assert_eq!(event["step_run_id"], "01900000000070008000000000000002");
        assert_eq!(event["task_run_id"], "01900000000070008000000000000003");
        assert_eq!(event["phase"], "Test");
        assert_eq!(event["terminal_status"], "WrongAnswer");
        assert_eq!(event["diagnostic_code"], "LW_OJ_WRONG_ANSWER");
        assert_eq!(event["awarded_points"], 0);
        assert_eq!(event["max_points"], 100);
        assert_eq!(event["compile_exit_code"], "Some(65)");
        assert_eq!(event["compile_signal"], "None");
        assert_eq!(event["compile_timed_out"].as_bool(), Some(false));
        assert_eq!(event["compile_output_exceeded"].as_bool(), Some(false));
        assert!(event.get("input").is_none());
        assert!(event.get("expected").is_none());
        assert!(event.get("stdout").is_none());
    }

    #[test]
    fn formatter_redacts_invalid_s3_diagnostic_metadata() -> Result<(), Box<dyn std::error::Error>>
    {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .event_format(SafeJsonFormatter {
                service: "telemetry-test",
            })
            .with_max_level(tracing::Level::INFO)
            .with_writer(SharedWriter(Arc::clone(&bytes)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::error!(
                event = "telemetry.privacy.s3_probe",
                s3_error_code = "NoSuchBucket secret",
                s3_request_id = "request-id\nRAW_SENTINEL",
            );
        });
        let output = String::from_utf8(bytes.lock().map_err(|_| "poisoned")?.clone())?;
        assert!(!output.contains("RAW_SENTINEL"));
        let event: serde_json::Value = serde_json::from_str(output.trim())?;
        assert_eq!(event["s3_error_code"], "redacted_unclassified");
        assert_eq!(event["s3_request_id"], "redacted_unclassified");
        Ok(())
    }
}
