//! TLS-only Sandbox API/MCP and durable continuation worker.
#![allow(clippy::missing_errors_doc)]
use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::{Domain, MigrationCatalog, SchemaVerifier};
use sandbox_service::{
    api::{ApiState, router},
    profiles::Profiles,
    store::Store,
    upstream::Upstream,
    worker::Worker,
};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};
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
    resource_service_client_ids: BTreeSet<String>,
    jwt_algorithms: BTreeSet<String>,
    ca_secret_ref: PathBuf,
    certificate_secret_ref: PathBuf,
    private_key_secret_ref: PathBuf,
    database_url_secret_ref: PathBuf,
    service_client_id: String,
    service_client_secret_ref: PathBuf,
    supervisor_base: url::Url,
    resource_base: url::Url,
    public_base: url::Url,
    default_cluster_id: uuid::Uuid,
    python_data_image_digest: String,
    migrations_root: PathBuf,
}
fn secret(path: &std::path::Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("secret reference must be a protected regular file".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("sandbox-service")?;
    let config: Config =
        serde_yaml::from_slice(&std::fs::read(std::env::var("LABWEAVER_SANDBOX_CONFIG")?)?)?;
    config.validate_urls()?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let caller_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-api".into(),
        config.allowed_client_ids.clone(),
        BTreeSet::new(),
        config.jwt_algorithms.clone(),
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let internal_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-sandbox".into(),
        config.allowed_service_client_ids,
        BTreeSet::from(["invoke".into()]),
        config.jwt_algorithms,
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let services = ServiceTokenVerifier::discover(internal_config, http.clone()).await?;
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id,
            secret(&config.service_client_secret_ref)?,
            "labweaver-supervisor".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .connect(&secret(&config.database_url_secret_ref)?)
        .await?;
    let catalog = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?;
    let expected = catalog
        .domains
        .into_iter()
        .find(|d| d.name == Domain::Sandbox)
        .ok_or("sandbox migrations absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let profiles = Profiles { pool: pool.clone() };
    profiles.seed(config.python_data_image_digest).await?;
    let store = Store { pool: pool.clone() };
    let supervisor = Upstream {
        http: http.clone(),
        tokens: tokens.clone(),
        base: config.supervisor_base,
        audience: "labweaver-supervisor".into(),
    };
    let resource = resource_client::ResourceClient::new(http, config.resource_base, tokens)?;
    let worker = Worker {
        store: store.clone(),
        resource: resource.clone(),
        supervisor: supervisor.clone(),
    };
    let state = Arc::new(ApiState {
        store,
        profiles,
        callers,
        services,
        interactive_clients: config.allowed_client_ids,
        resource_services: config.resource_service_client_ids,
        supervisor,
        resource,
        default_cluster_id: config.default_cluster_id,
        issuer: config.issuer,
        public_base: config.public_base,
    });
    start(
        &config.bind_address,
        config.certificate_secret_ref,
        config.private_key_secret_ref,
        state,
        worker,
        pool,
        expected,
    )
    .await
}
async fn start(
    bind: &str,
    certificate: PathBuf,
    key: PathBuf,
    state: Arc<ApiState>,
    worker: Worker,
    pool: sqlx::PgPool,
    expected: persistence::CatalogDomain,
) -> Result<(), Box<dyn std::error::Error>> {
    let application = router(state).route(
        "/readyz",
        axum::routing::get(move || {
            let pool = pool.clone();
            let expected = expected.clone();
            async move {
                if SchemaVerifier::classify(&pool, &expected).await
                    == persistence::SchemaStatus::Ready
                {
                    http::StatusCode::OK
                } else {
                    http::StatusCode::SERVICE_UNAVAILABLE
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let tls = http_transport::load_server_config(certificate, key)?;
    service_runtime::supervise("sandbox-service", serve(listener, application, tls, worker))
        .await?;
    Ok(())
}
async fn serve(
    listener: tokio::net::TcpListener,
    application: axum::Router,
    tls: Arc<rustls::ServerConfig>,
    worker: Worker,
) -> Result<(), http_transport::HttpTransportError> {
    let server = http_transport::serve_tls(listener, application, tls);
    let work = Box::pin(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(200));
        while service_runtime::worker_tick(&mut interval).await {
            if let Err(error) = worker.tick().await {
                tracing::error!(
                    event = "sandbox.continuation.failed",
                    diagnostic_code = error.code
                );
            }
        }
        Ok::<(), http_transport::HttpTransportError>(())
    });
    tokio::try_join!(server, work)?;
    Ok(())
}

impl Config {
    fn validate_urls(&self) -> Result<(), Box<dyn std::error::Error>> {
        for base in [
            &self.supervisor_base,
            &self.resource_base,
            &self.public_base,
        ] {
            if base.scheme() != "https"
                || !base.username().is_empty()
                || base.password().is_some()
                || base.query().is_some()
                || base.fragment().is_some()
            {
                return Err(
                    "service/public URLs must be HTTPS without credentials/query/fragment".into(),
                );
            }
        }
        Ok(())
    }
}
