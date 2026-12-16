use auth::TransportSecurityMode;
use experiment_service::{
    api::{ApiState, router},
    client::Clients,
    store::Store,
};
use persistence::Domain;
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};
use service_runtime::http_transport;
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
    workspace_service_client_id: String,
    supervisor_base_url: String,
    resource_base_url: String,
    workspace_base_url: String,
    migrations_root: PathBuf,
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("experiment-service")?;
    let config: Config = serde_yaml::from_slice(&std::fs::read(std::env::var(
        "LABWEAVER_EXPERIMENT_CONFIG",
    )?)?)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let services = service_runtime::discover_service_verifier(
        &config.issuer,
        "labweaver-experiment",
        config.allowed_service_client_ids,
        config.jwt_algorithms.clone(),
        http.clone(),
    )
    .await?;
    let callers = service_runtime::discover_caller_verifier(
        &config.issuer,
        config.allowed_client_ids,
        config.jwt_algorithms,
        http.clone(),
    )
    .await?;
    let tokens = service_runtime::discover_service_tokens(
        &config.issuer,
        config.service_client_id,
        &config.service_client_secret_ref,
        "labweaver-resource",
        BTreeSet::from(["invoke".into()]),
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
        resource: config.resource_base_url.parse()?,
        resources,
    };
    clients.validate()?;
    let (pool, expected) = service_runtime::connect_verified_pool(
        &config.database_url_secret_ref,
        &config.migrations_root,
        Domain::Experiment,
        service_runtime::pool_budget::EXPERIMENT,
    )
    .await?;
    let store = Store { pool: pool.clone() };
    let state = Arc::new(ApiState {
        store: store.clone(),
        callers,
        services,
        resource_service_client_id: config.resource_service_client_id,
        workspace_service_client_id: config.workspace_service_client_id,
        clients: clients.clone(),
    });
    let app = router(state).route(
        "/readyz",
        service_runtime::readiness_handler(pool, expected),
    );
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
async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    tls: http_transport::TlsServerConfig,
    store: Store,
    clients: Clients,
) -> Result<(), http_transport::HttpTransportError> {
    let server = http_transport::serve_tls(listener, app, tls);
    let worker = Box::pin(async move {
        let mut wake = persistence::wake::PgWake::new(
            store.pool.clone(),
            "lw_experiment",
            std::time::Duration::from_secs(2),
        );
        while service_runtime::worker_wake(&mut wake).await {
            if let Err(e) = store.tick_batch(&clients, 8).await {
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
