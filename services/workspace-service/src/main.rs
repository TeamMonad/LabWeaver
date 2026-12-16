//! TLS-only Workspace process with durable short-claim orchestration.
#![allow(clippy::missing_errors_doc)]
use auth::TransportSecurityMode;
use persistence::Domain;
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
use service_runtime::http_transport;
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
    let callers = service_runtime::discover_caller_verifier(
        &config.issuer,
        config.allowed_client_ids,
        config.jwt_algorithms.clone(),
        http.clone(),
    )
    .await?;
    let services = service_runtime::discover_service_verifier(
        &config.issuer,
        "labweaver-workspace",
        config.allowed_service_client_ids,
        config.jwt_algorithms,
        http.clone(),
    )
    .await?;
    let tokens = service_runtime::discover_service_tokens(
        &config.issuer,
        config.client_id,
        &config.client_secret_ref,
        "labweaver-resource",
        BTreeSet::from(["invoke".into()]),
        http.clone(),
    )
    .await?;
    let (pool, expected) = service_runtime::connect_verified_pool(
        &config.database_url_secret_ref,
        &config.migrations_root,
        Domain::Workspace,
        service_runtime::pool_budget::WORKSPACE,
    )
    .await?;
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
        service_runtime::readiness_handler(pool, expected),
    );
    let listener = tokio::net::TcpListener::bind(&config.bind_address).await?;
    let tls = http_transport::load_server_config(
        config.certificate_secret_ref,
        config.private_key_secret_ref,
    )?;
    let server = http_transport::serve_tls(listener, application, tls);
    let wake_pool = worker.state.store.pool.clone();
    let background = Box::pin(async move {
        let mut wake = persistence::wake::PgWake::new(
            wake_pool,
            "lw_workspace",
            std::time::Duration::from_secs(2),
        );
        while service_runtime::worker_wake(&mut wake).await {
            for _ in 0..16 {
                match worker.tick().await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        tracing::error!(code=%error.code,"Workspace operation remains durably queryable");
                        break;
                    }
                }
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
