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
    tailnet::sidecar,
    worker::{ClusterClients, Worker},
};
use service_runtime::read_secret as secret;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use uuid::Uuid;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("resource-service")?;
    let (mode, bytes) = load_options()?;
    if let Mode::Sidecar(role) = mode {
        return sidecar::run(role, &bytes).await;
    }
    let mut config: Config = serde_yaml::from_slice(&bytes)?;
    drop(bytes);
    let worker_mode = mode == Mode::Worker;
    let staging = prepare_staging(&config)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let (callers, services, tokens) = load_authentication(&mut config, http.clone()).await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(32)
        .min_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
        .connect(&secret(&config.database_url_secret_ref)?)
        .await?;
    let expected = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?
        .domains
        .into_iter()
        .find(|d| d.name == Domain::Resource)
        .ok_or("Resource migrations absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let clients = selected_cluster(&config).await?;
    let artifact_prefix = config.s3.object_prefix.clone();
    let (platform, secrets) = (config.platform()?, config.secret_keys()?);
    let s3_access_key = secret(&config.s3_access_key_secret_ref)?;
    let s3_secret_key = secret(&config.s3_secret_key_secret_ref)?;
    let backup = resource_service::backup::from_config(
        &config,
        &platform,
        s3_access_key.clone(),
        s3_secret_key.clone(),
    )?;
    let artifacts = Arc::new(
        artifact_store::S3ImmutableObjectStore::new(
            config.s3,
            artifact_store::S3Credential {
                access_key_id: s3_access_key,
                secret_access_key: s3_secret_key,
                session_token: None,
            },
        )
        .await?,
    );
    let store = Store { pool: pool.clone() };
    let worker = Worker {
        store: store.clone(),
        kube: clients.request.clone(),
        watch_kube: clients.watch,
        stream_kube: clients.stream,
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
        transport: ExecutionTransport::new(clients.request, Duration::from_mins(5)),
        artifacts,
        staging,
        outbound_http: http.clone(),
        outbound_tokens: tokens.clone(),
        supervisor_base: config.supervisor_base.clone(),
        secrets,
        backup,
        prometheus: config.prometheus_base.clone(),
    };
    resource_service::keys::bind_cluster(worker.kube.clone(), worker.stage);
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
        auth_cache: Default::default(),
    };
    let state = Arc::new(ApiState {
        store,
        identity,
        worker,
        platform,
        prometheus: config.prometheus_base,
        artifact_prefix,
        gateway_clients: config.gateway_client_ids,
        ca_pem: ca.clone(),
        experiment_base: config.experiment_base,
    });
    let public_base = url::Url::parse(&config.access_base_url)?;
    if public_base.scheme() != "https" {
        return Err("Resource accessBaseUrl must be HTTPS".into());
    }
    let mut application = router(Arc::clone(&state), &public_base, &config.issuer);
    if state.platform.access.is_some() {
        application = application.merge(
            sidecar::routes(state, &config.issuer, config.jwt_algorithms).await?,
        );
    }
    let application = with_readiness(application, pool, expected);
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &config.staging_directory,
            std::fs::Permissions::from_mode(0o700),
        )?;
    }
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
    config
        .allowed_service_client_ids
        .insert(config.service_client_id.clone());
    if config
        .allowed_service_client_ids
        .iter()
        .any(|id| sidecar::is_sidecar(id))
    {
        return Err("VPN sidecar clients cannot be general Resource callers".into());
    }
    let service_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-resource".into(),
        std::mem::take(&mut config.allowed_service_client_ids),
        BTreeSet::from(["invoke".into()]),
        config.jwt_algorithms.clone(),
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
async fn selected_cluster(config: &Config) -> Result<ClusterClients, Box<dyn std::error::Error>> {
    secret(&config.kubeconfig_secret_ref)?;
    let credentials = kube::config::Kubeconfig::read_from(&config.kubeconfig_secret_ref)?;
    let connection = kube::Config::from_custom_kubeconfig(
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
    Ok(ClusterClients::new(connection)?)
}
fn with_readiness(
    application: axum::Router,
    pool: sqlx::PgPool,
    expected: persistence::CatalogDomain,
) -> axum::Router {
    application.route(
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
fn load_options() -> Result<(Mode, Vec<u8>), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--mode") {
        return Err("Usage: resource-service --mode api|worker|tailnet-dns|access-audit".into());
    }
    let mode = match args.next().as_deref() {
        Some("api") => Mode::Api,
        Some("worker") => Mode::Worker,
        Some("tailnet-dns") => Mode::Sidecar(sidecar::Role::Dns),
        Some("access-audit") => Mode::Sidecar(sidecar::Role::Audit),
        _ => {
            return Err(
                "Usage: resource-service --mode api|worker|tailnet-dns|access-audit".into(),
            );
        }
    };
    if args.next().is_some() {
        return Err("Usage: resource-service --mode api|worker|tailnet-dns|access-audit".into());
    }
    let path = std::env::var("LABWEAVER_RESOURCE_CONFIG")?;
    Ok((mode, std::fs::read(path)?))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Api,
    Worker,
    Sidecar(sidecar::Role),
}
