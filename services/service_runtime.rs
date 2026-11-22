//! Shared process lifecycle compiled (via `#[path]`) into each service binary.

#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    dead_code,
    reason = "each binary uses its own subset of the shared shell"
)]

use std::path::Path;

const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
static SHUTDOWN: std::sync::LazyLock<tokio::sync::watch::Sender<bool>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(false).0);

/// Reads a deployment-owned secret file: a regular file no other user can read,
/// returned without its trailing newline.
pub fn read_secret(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("secret reference must identify a protected regular file".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}

fn shutdown_sender() -> &'static tokio::sync::watch::Sender<bool> {
    &SHUTDOWN
}

/// Subscribes a real worker to the process-wide stop request.
#[must_use]
pub fn subscribe_shutdown() -> tokio::sync::watch::Receiver<bool> {
    shutdown_sender().subscribe()
}

/// Returns true once the process must stop claiming work. This transition is irreversible.
#[must_use]
pub fn is_stopping() -> bool {
    *shutdown_sender().borrow()
}

/// Stops acquisition before draining already-owned work.
pub fn request_shutdown() {
    shutdown_sender().send_replace(true);
}

/// Waits for the shared stop request, including one sent before subscription.
pub async fn wait_for_shutdown() {
    let mut receiver = subscribe_shutdown();
    if !*receiver.borrow_and_update() {
        let _ = receiver.changed().await;
    }
}

/// Waits for a polling tick unless shutdown wins. Call before acquiring another task.
pub async fn worker_tick(interval: &mut tokio::time::Interval) -> bool {
    tokio::select! {
        biased;
        () = wait_for_shutdown() => false,
        _ = interval.tick() => !is_stopping(),
    }
}

/// Owns the single process signal handler and bounds cooperative worker/HTTP drain.
/// Expiry drops unfinished futures without marking them complete or releasing their leases.
pub async fn supervise<E>(
    service: &'static str,
    work: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => {
            request_shutdown();
            return result;
        }
        () = shutdown_signal(service) => request_shutdown(),
    }
    tracing::info!(
        event = "service.draining",
        service,
        drain_seconds = DRAIN_TIMEOUT.as_secs()
    );
    if let Ok(result) = tokio::time::timeout(DRAIN_TIMEOUT, &mut work).await {
        result
    } else {
        tracing::warn!(
            event = "service.drain_expired",
            service,
            recovery = "lease_takeover"
        );
        Ok(())
    }
}

async fn shutdown_signal(service: &'static str) {
    #[cfg(unix)]
    {
        let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
        let Ok(mut terminate) = terminate else {
            tracing::error!(event = "service.shutdown_signal_failed", service);
            return;
        };
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if result.is_err() {
                    log_shutdown_signal_failure(service);
                }
            }
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    if tokio::signal::ctrl_c().await.is_err() {
        log_shutdown_signal_failure(service);
    }
}

fn log_shutdown_signal_failure(service: &'static str) {
    tracing::error!(
        schema = telemetry::LOG_SCHEMA,
        event = "service.shutdown_signal_failed",
        service,
        component = "process",
        operation = "service.shutdown",
        outcome = "failed",
        duration_ms = 0_u64,
        diagnostic_code = "LW_SERVICE_SHUTDOWN_SIGNAL_FAILED",
        error_kind = "signal_registration_failed",
        failure_stage = "service.shutdown.signal",
        retryable = false,
        safe_detail = "redacted_unclassified",
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn read_secret_rejects_group_or_world_readable_files() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "lw-read-secret-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7()
        ));
        std::fs::write(&path, "value\n")?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))?;
        let readable = super::read_secret(&path);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let protected = super::read_secret(&path);
        std::fs::remove_file(&path)?;
        assert!(readable.is_err());
        assert_eq!(protected?, "value");
        Ok(())
    }
}
