//! TLS-only teaching API and durable command worker.
#![allow(clippy::missing_errors_doc)]
use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use experiment_service::{
    api::{ApiState, router},
    client::Clients,
    store::Store,
};
use persistence::{Domain, MigrationCatalog, SchemaVerifier};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
#[path = "../../http_transport.rs"]
mod http_transport;
#[path = "../../service_runtime.rs"]
mod service_runtime;
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    bind_address: String,
    issuer: String,
    allowed_client_ids: BTreeSet<String>,
    allowed_service_client_ids: BTreeSet<String>,
    jwt_algorithms: BTreeSet<String>,
    ca_secret_ref: PathBuf,
    certificate_secret_ref: PathBuf,
    private_key_secret_ref: PathBuf,
    database_url_secret_ref: PathBuf,
    service_client_id: String,
    service_client_secret_ref: PathBuf,
    resource_service_client_id: String,
    supervisor_base_url: String,
    resource_base_url: String,
    workspace_base_url: String,
    migrations_root: PathBuf,
}
fn secret(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(path)?;
    if !m.is_file() || m.permissions().mode() & 0o077 != 0 {
        return Err("Secret must be a protected regular file".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("experiment-service")?;
    let config: Config = serde_yaml::from_slice(&std::fs::read(std::env::var(
        "LABWEAVER_EXPERIMENT_CONFIG",
    )?)?)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let caller_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-api".into(),
        config.allowed_client_ids,
        BTreeSet::new(),
        config.jwt_algorithms.clone(),
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let services = ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-experiment".into(),
            config.allowed_service_client_ids,
            BTreeSet::from(["invoke".into()]),
            config.jwt_algorithms,
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id,
            secret(&config.service_client_secret_ref)?,
            "labweaver-resource".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let resources = resource_client::ResourceClient::new(
        http.clone(),
        config.resource_base_url.parse()?,
        tokens.clone(),
    )?;
    let clients = Clients {
        http,
        tokens,
        supervisor: config.supervisor_base_url.parse()?,
        workspace: config.workspace_base_url.parse()?,
        resources,
    };
    clients.validate()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .connect(&secret(&config.database_url_secret_ref)?)
        .await?;
    let catalog = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?;
    let expected = catalog
        .domains
        .into_iter()
        .find(|d| d.name == Domain::Experiment)
        .ok_or("Experiment migrations absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let store = Store { pool: pool.clone() };
    let state = Arc::new(ApiState {
        store: store.clone(),
        callers,
        services,
        resource_service_client_id: config.resource_service_client_id,
        clients: clients.clone(),
    });
    let app = router(state).route("/readyz", readiness(pool, expected));
    let listener = tokio::net::TcpListener::bind(config.bind_address).await?;
    let tls = http_transport::load_server_config(
        config.certificate_secret_ref,
        config.private_key_secret_ref,
    )?;
    service_runtime::supervise(
        "experiment-service",
        serve(listener, app, tls, store, clients),
    )
    .await?;
    Ok(())
}
fn readiness(
    pool: sqlx::PgPool,
    expected: persistence::CatalogDomain,
) -> axum::routing::MethodRouter {
    axum::routing::get(move || {
        let pool = pool.clone();
        let expected = expected.clone();
        async move {
            if SchemaVerifier::classify(&pool, &expected).await == persistence::SchemaStatus::Ready
            {
                http::StatusCode::OK
            } else {
                http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    })
}
async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    tls: Arc<rustls::ServerConfig>,
    store: Store,
    clients: Clients,
) -> Result<(), http_transport::HttpTransportError> {
    let server = http_transport::serve_tls(listener, app, tls);
    let worker = Box::pin(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        while service_runtime::worker_tick(&mut interval).await {
            if let Err(e) = store.tick(&clients).await {
                tracing::error!(
                    event = "experiment.command.failed",
                    diagnostic_code = e.code
                );
            }
        }
        Ok::<(), http_transport::HttpTransportError>(())
    });
    tokio::try_join!(server, worker)?;
    Ok(())
}
