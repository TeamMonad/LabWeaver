//! TLS Resource API or per-cluster active worker process.
#![allow(clippy::missing_errors_doc)]
#[path = "../../http_transport.rs"]
mod http_transport;
#[path = "../../service_runtime.rs"]
mod service_runtime;
use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::{Domain, MigrationCatalog, SchemaVerifier};
use resource_service::{
    api::{ApiState, router},
    execution::ExecutionTransport,
    identity::Identity,
    settings::Config,
    store::Store,
    worker::Worker,
};
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};
use uuid::Uuid;
fn secret(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("Secret reference must be a protected regular file".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("resource-service")?;
    let (worker_mode, mut config) = load_options()?;
    let staging = prepare_staging(&config)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let (callers, services, tokens) = load_authentication(&mut config, http.clone()).await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .connect(&secret(&config.database_url_secret_ref)?)
        .await?;
    let expected = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?
        .domains
        .into_iter()
        .find(|d| d.name == Domain::Resource)
        .ok_or("Resource migrations absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let (kube, watch_kube) = selected_cluster(&config).await?;
    let artifact_prefix = config.s3.object_prefix.clone();
    let (platform, secrets) = (config.platform()?, config.secret_keys()?);
    let artifacts = Arc::new(
        artifact_store::S3ImmutableObjectStore::new(
            config.s3,
            artifact_store::S3Credential {
                access_key_id: secret(&config.s3_access_key_secret_ref)?,
                secret_access_key: secret(&config.s3_secret_key_secret_ref)?,
                session_token: None,
            },
        )
        .await?,
    );
    let store = Store { pool: pool.clone() };
    let worker = Worker {
        store: store.clone(),
        kube: kube.clone(),
        watch_kube,
        cluster_id: config.cluster_id,
        stage: config.stage,
        namespace: format!("lw-{}", config.stage.as_str()),
        holder: format!("resource-{}", Uuid::now_v7()),
        lease_name: config
            .worker_lease_name
            .unwrap_or_else(|| format!("resource-{}", config.cluster_id.simple())),
        worker_service_account: config.worker_service_account,
        project_scope: None,
        facts: config.network,
        endpoints: config.platform_endpoints,
        platform: platform.clone(),
        transport: ExecutionTransport::new(kube, Duration::from_mins(5)),
        artifacts,
        staging,
        outbound_http: http.clone(),
        outbound_tokens: tokens.clone(),
        supervisor_base: config.supervisor_base.clone(),
        secrets,
    };
    if worker_mode {
        worker
            .register_primary(
                &config.api_server,
                config
                    .kubeconfig_secret_ref
                    .to_str()
                    .ok_or("Invalid credential locator")?,
                config.ca_secret_ref.to_str().ok_or("Invalid CA locator")?,
                &config.access_base_url,
            )
            .await?;
        // One process-long allocation bounds the composed worker state-machine frame.
        let worker = Box::pin(worker.run());
        return Ok(service_runtime::supervise("resource-service", worker).await?);
    }
    let identity = Identity {
        callers,
        services,
        http,
        tokens,
        supervisor: config.supervisor_base,
        interactive: config.allowed_client_ids,
        scenarios: config.scenarios,
    };
    let state = Arc::new(ApiState {
        store,
        identity,
        worker,
        platform,
        prometheus: config.prometheus_base,
        artifact_prefix,
        gateway_clients: config.gateway_client_ids,
    });
    let application = with_readiness(state, pool, expected);
    let listener = tokio::net::TcpListener::bind(config.bind_address).await?;
    let tls = http_transport::load_server_config(
        config.certificate_secret_ref,
        config.private_key_secret_ref,
    )?;
    service_runtime::supervise(
        "resource-service",
        http_transport::serve_tls(listener, application, tls),
    )
    .await?;
    Ok(())
}

fn prepare_staging(config: &Config) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    if config.supervisor_base.scheme() != "https"
        || config
            .scenarios
            .values()
            .any(|endpoint| endpoint.base_url.scheme() != "https")
        || config.s3.upload_ttl_seconds != 300
    {
        return Err("Internal endpoints require HTTPS; presigns require 300-second TTL".into());
    }
    std::fs::create_dir_all(&config.staging_directory)?;
    std::fs::set_permissions(
        &config.staging_directory,
        std::fs::Permissions::from_mode(0o700),
    )?;
    Ok(std::fs::canonicalize(&config.staging_directory)?)
}
async fn load_authentication(
    config: &mut Config,
    http: reqwest::Client,
) -> Result<
    (
        CallerTokenVerifier,
        ServiceTokenVerifier,
        ServiceTokenClient,
    ),
    Box<dyn std::error::Error>,
> {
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
    let service_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-resource".into(),
        std::mem::take(&mut config.allowed_service_client_ids),
        BTreeSet::from(["invoke".into()]),
        std::mem::take(&mut config.jwt_algorithms),
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let services = ServiceTokenVerifier::discover(service_config, http.clone()).await?;
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            std::mem::take(&mut config.service_client_id),
            secret(&config.service_client_secret_ref)?,
            "labweaver-supervisor".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http,
    )
    .await?;
    Ok((callers, services, tokens))
}
/// Request client and watch client for the selected cluster. Watches wait up to
/// 290 s for events, so their client must not have the 20 s request read timeout
/// (it would end every idle watch, mark objects unknown and relist every 20 s).
async fn selected_cluster(
    config: &Config,
) -> Result<(kube::Client, kube::Client), Box<dyn std::error::Error>> {
    // Only explicitly selected credentials; never the host's default admin config.
    secret(&config.kubeconfig_secret_ref)?;
    let credentials = kube::config::Kubeconfig::read_from(&config.kubeconfig_secret_ref)?;
    let mut connection = kube::Config::from_custom_kubeconfig(
        credentials,
        &kube::config::KubeConfigOptions::default(),
    )
    .await?;
    if connection.accept_invalid_certs
        || connection.cluster_url.to_string().trim_end_matches('/')
            != config.api_server.trim_end_matches('/')
    {
        return Err("Kubernetes TLS/API identity differs from selected cluster".into());
    }
    connection.connect_timeout = Some(Duration::from_secs(10));
    connection.write_timeout = Some(Duration::from_secs(20));
    let mut watch = connection.clone();
    connection.read_timeout = Some(Duration::from_secs(20));
    watch.read_timeout = Some(Duration::from_mins(5));
    Ok((
        kube::Client::try_from(connection)?,
        kube::Client::try_from(watch)?,
    ))
}
fn with_readiness(
    state: Arc<ApiState>,
    pool: sqlx::PgPool,
    expected: persistence::CatalogDomain,
) -> axum::Router {
    router(state).route(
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
    )
}

fn load_options() -> Result<(bool, Config), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--mode") {
        return Err("Usage: resource-service --mode api|worker".into());
    }
    let mode = args.next().ok_or("Process mode is required")?;
    if args.next().is_some() || !["api", "worker"].contains(&mode.as_str()) {
        return Err("Usage: resource-service --mode api|worker".into());
    }
    let path = std::env::var("LABWEAVER_RESOURCE_CONFIG")?;
    Ok((
        mode == "worker",
        serde_yaml::from_slice(&std::fs::read(path)?)?,
    ))
}
