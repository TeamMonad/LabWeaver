//! Shared process lifecycle, secret loading, worker wakeups, readiness, and TLS HTTP transport.
pub mod http_transport;

use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::{CatalogDomain, Domain, MigrationCatalog, SchemaVerifier};
use std::{collections::BTreeSet, path::Path, time::Duration};

const DRAIN_TIMEOUT: Duration = Duration::from_secs(20);
/// Fixed per-process PostgreSQL pool ceilings for the seven database-backed
/// workloads. Production runs two replicas of each workload and CNPG allows
/// roughly 88 client backends after fixed process pids (including Barman);
/// this budget keeps 56 connections for services and leaves headroom for test
/// runners, migrations, and rolling updates. Pool acquisition timeouts are
/// unchanged; callers must not retry on timeout.
pub mod pool_budget {
    pub const ACCESS_GATEWAY: u32 = 2;
    pub const EXPERIMENT: u32 = 4;
    pub const RESOURCE_API: u32 = 4;
    pub const RESOURCE_WORKER: u32 = 6;
    pub const SANDBOX: u32 = 4;
    pub const SUPERVISOR: u32 = 5;
    pub const WORKSPACE: u32 = 3;

    /// Total connections for one replica of every workload.
    pub const PER_REPLICA_SET_TOTAL: u32 = ACCESS_GATEWAY
        + EXPERIMENT
        + RESOURCE_API
        + RESOURCE_WORKER
        + SANDBOX
        + SUPERVISOR
        + WORKSPACE;

    /// Total connections across production's two-replica deployment.
    pub const PROD_DOUBLE_REPLICA_TOTAL: u32 = PER_REPLICA_SET_TOTAL * 2;

    const _: () = assert!(PER_REPLICA_SET_TOTAL == 28);
    const _: () = assert!(PROD_DOUBLE_REPLICA_TOTAL == 56);
}
static SHUTDOWN: std::sync::LazyLock<tokio::sync::watch::Sender<bool>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(false).0);

pub fn read_secret(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err("secret reference must identify a protected regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("secret reference must identify a protected regular file".into());
        }
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}

/// Connects a PostgreSQL pool with standard LabWeaver pool timeouts and verifies
/// the domain's sequential migration state against `catalog.yaml`.
pub async fn connect_verified_pool(
    database_url_secret_ref: &Path,
    migrations_root: &Path,
    domain: Domain,
    max_connections: u32,
) -> Result<(sqlx::PgPool, CatalogDomain), Box<dyn std::error::Error>> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
        .connect(&read_secret(database_url_secret_ref)?)
        .await?;
    let expected = MigrationCatalog::load(&migrations_root.join("catalog.yaml"))?
        .domains
        .into_iter()
        .find(|d| d.name == domain)
        .ok_or_else(|| format!("{} migration catalog is absent", domain.schema()))?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    Ok((pool, expected))
}

pub async fn discover_caller_verifier(
    issuer: &str,
    allowed_client_ids: BTreeSet<String>,
    jwt_algorithms: BTreeSet<String>,
    http: reqwest::Client,
) -> Result<CallerTokenVerifier, Box<dyn std::error::Error>> {
    let config = ServiceAuthConfig::new(
        issuer,
        "labweaver-api".into(),
        allowed_client_ids,
        BTreeSet::new(),
        jwt_algorithms,
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    Ok(CallerTokenVerifier::discover(&config, http).await?)
}

pub async fn discover_service_verifier(
    issuer: &str,
    audience: &str,
    allowed_service_client_ids: BTreeSet<String>,
    jwt_algorithms: BTreeSet<String>,
    http: reqwest::Client,
) -> Result<ServiceTokenVerifier, Box<dyn std::error::Error>> {
    let config = ServiceAuthConfig::new(
        issuer,
        audience.into(),
        allowed_service_client_ids,
        BTreeSet::from(["invoke".into()]),
        jwt_algorithms,
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    Ok(ServiceTokenVerifier::discover(config, http).await?)
}

pub async fn discover_service_tokens(
    issuer: &str,
    client_id: String,
    secret_ref: &Path,
    audience: &str,
    scopes: BTreeSet<String>,
    http: reqwest::Client,
) -> Result<ServiceTokenClient, Box<dyn std::error::Error>> {
    let config = ServiceTokenClientConfig::new(
        issuer,
        client_id,
        read_secret(secret_ref)?,
        audience.into(),
        scopes,
        30,
        TransportSecurityMode::Strict,
    )?;
    Ok(ServiceTokenClient::discover(config, http).await?)
}

fn shutdown_sender() -> &'static tokio::sync::watch::Sender<bool> {
    &SHUTDOWN
}

#[must_use]
pub fn subscribe_shutdown() -> tokio::sync::watch::Receiver<bool> {
    shutdown_sender().subscribe()
}

#[must_use]
pub fn is_stopping() -> bool {
    *shutdown_sender().borrow()
}

pub fn request_shutdown() {
    shutdown_sender().send_replace(true);
}

pub async fn wait_for_shutdown() {
    let mut receiver = subscribe_shutdown();
    if !*receiver.borrow_and_update() {
        let _ = receiver.changed().await;
    }
}

pub async fn worker_tick(interval: &mut tokio::time::Interval) -> bool {
    tokio::select! {
        biased;
        () = wait_for_shutdown() => false,
        _ = interval.tick() => !is_stopping(),
    }
}

pub async fn worker_wake(wake: &mut persistence::wake::PgWake) -> bool {
    tokio::select! {
        biased;
        () = wait_for_shutdown() => false,
        () = wake.wait() => !is_stopping(),
    }
}

/// Shared `/readyz` handler verifying schema migration readiness against PostgreSQL.
pub fn readiness_handler(
    pool: sqlx::PgPool,
    expected: persistence::CatalogDomain,
) -> axum::routing::MethodRouter {
    axum::routing::get(move || {
        let pool = pool.clone();
        let expected = expected.clone();
        async move {
            if persistence::SchemaVerifier::classify(&pool, &expected).await
                == persistence::SchemaStatus::Ready
            {
                http::StatusCode::OK
            } else {
                http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    })
}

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

#[cfg(all(test, unix))]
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
