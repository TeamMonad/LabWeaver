//! TLS-only Workspace process with durable short-claim orchestration.
#![allow(clippy::missing_errors_doc)]
use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::{Domain, MigrationCatalog, SchemaVerifier};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
use workspace_service::{
    api::{ApiState, router},
    store::Store,
    upstream::Supervisor,
    worker::Worker,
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
    client_id: String,
    client_secret_ref: PathBuf,
    allowed_client_ids: BTreeSet<String>,
    allowed_service_client_ids: BTreeSet<String>,
    resource_client_id: String,
    continuation_sources: BTreeMap<String, url::Url>,
    jwt_algorithms: BTreeSet<String>,
    ca_secret_ref: PathBuf,
    certificate_secret_ref: PathBuf,
    private_key_secret_ref: PathBuf,
    database_url_secret_ref: PathBuf,
    migrations_root: PathBuf,
    supervisor_base: url::Url,
    resource_base: url::Url,
    api_base: String,
    pi_profile: contracts::resource::ContainerProfile,
}
fn secret(path: &std::path::Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("Secret reference must be a regular mode0600 file".into());
    }
    Ok(std::fs::read_to_string(path)?.trim().to_owned())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("workspace-service")?;
    let config: Config = serde_yaml::from_slice(&std::fs::read(std::env::var(
        "LABWEAVER_WORKSPACE_CONFIG",
    )?)?)?;
    if config.supervisor_base.scheme() != "https"
        || config.resource_base.scheme() != "https"
        || !config.api_base.starts_with("https://")
    {
        return Err("Internal services and public API require HTTPS".into());
    }
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let callers = CallerTokenVerifier::discover(
        &ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-api".into(),
            config.allowed_client_ids,
            BTreeSet::new(),
            config.jwt_algorithms.clone(),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let services = ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-workspace".into(),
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
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.client_id,
            secret(&config.client_secret_ref)?,
            "labweaver-resource".into(),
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
    let expected = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?
        .domains
        .into_iter()
        .find(|domain| domain.name == Domain::Workspace)
        .ok_or("Workspace migration catalog is missing")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let state = Arc::new(ApiState {
        store: Store { pool: pool.clone() },
        supervisor: Supervisor {
            http: http.clone(),
            base: config.supervisor_base,
            tokens: tokens.clone(),
        },
        resource: resource_client::ResourceClient::new(http, config.resource_base, tokens)?,
        callers,
        services,
        continuation_sources: config.continuation_sources,
        resource_client_id: config.resource_client_id,
        pi_profile: config.pi_profile,
        public_base: url::Url::parse(&config.api_base)?,
        issuer: config.issuer.clone(),
    });
    let worker = Worker {
        state: state.clone(),
        api_base: config.api_base,
        issuer: config.issuer,
    };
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
    let listener = tokio::net::TcpListener::bind(&config.bind_address).await?;
    let tls = http_transport::load_server_config(
        config.certificate_secret_ref,
        config.private_key_secret_ref,
    )?;
    let server = http_transport::serve_tls(listener, application, tls);
    let background = Box::pin(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
        while service_runtime::worker_tick(&mut interval).await {
            if let Err(error) = worker.tick().await {
                tracing::error!(code=%error.code,"Workspace operation remains durably queryable");
            }
        }
        Ok::<(), http_transport::HttpTransportError>(())
    });
    service_runtime::supervise("workspace-service", async move {
        tokio::try_join!(server, background)?;
        Ok::<(), http_transport::HttpTransportError>(())
    })
    .await?;
    Ok(())
}
