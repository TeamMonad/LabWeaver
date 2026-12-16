use auth::{
    ServiceTokenClient, ServiceTokenVerifier, TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::Domain;
use resource_service::{
    api::{ApiState, router},
    execution::ExecutionTransport,
    identity::Identity,
    settings::Config,
    store::Store,
    tailnet::sidecar,
    worker::{ClusterClients, Worker},
};
use service_runtime::{http_transport, read_secret as secret};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use uuid::Uuid;
mod virtiofs;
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
    let (pool, expected) = service_runtime::connect_verified_pool(
        &config.database_url_secret_ref,
        &config.migrations_root,
        Domain::Resource,
        if worker_mode {
            service_runtime::pool_budget::RESOURCE_WORKER
        } else {
            service_runtime::pool_budget::RESOURCE_API
        },
    )
    .await?;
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
        operation_projection_cursor: Default::default(),
    };
    resource_service::keys::bind_cluster(worker.kube.clone(), worker.stage);
    let public_base = url::Url::parse(&config.access_base_url)?;
    let primary = resource_service::clusters::Primary::new(
        config.api_server,
        config.kubeconfig_secret_ref.to_str().ok_or("Invalid credential locator")?,
        config.ca_secret_ref.to_str().ok_or("Invalid CA locator")?,
        config.access_base_url,
    )?;
    if worker_mode {
        worker.register_primary(&primary).await?;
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
        primary,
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
    let application = router(Arc::clone(&state), &public_base, &config.issuer)
        .merge(sidecar::routes(state, &config.issuer, config.jwt_algorithms).await?)
        .route("/readyz", service_runtime::readiness_handler(pool, expected));
    let listener = tokio::net::TcpListener::bind(config.bind_address).await?;
    let admission_listener = tokio::net::TcpListener::bind((listener.local_addr()?.ip(), 9443)).await?;
    let tls = http_transport::load_server_config(
        config.certificate_secret_ref,
        config.private_key_secret_ref,
    )?;
    let admission = virtiofs::router(config.stage);
    service_runtime::supervise(
        "resource-service",
        async move {
            tokio::try_join!(
                http_transport::serve_tls(listener, application, Arc::clone(&tls)),
                http_transport::serve_tls(admission_listener, admission, tls),
            )
            .map(|_| ())
        },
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
    config
        .allowed_service_client_ids
        .insert(config.service_client_id.clone());
    if config
        .allowed_service_client_ids
        .iter()
        .chain(&config.allowed_client_ids)
        .any(|id| sidecar::is_restricted_client(id))
    {
        return Err("Restricted clients cannot be general Resource callers".into());
    }
    let callers = service_runtime::discover_caller_verifier(
        &config.issuer,
        config.allowed_client_ids.clone(),
        config.jwt_algorithms.clone(),
        http.clone(),
    )
    .await?;
    let services = service_runtime::discover_service_verifier(
        &config.issuer,
        "labweaver-resource",
        std::mem::take(&mut config.allowed_service_client_ids),
        config.jwt_algorithms.clone(),
        http.clone(),
    )
    .await?;
    let tokens = service_runtime::discover_service_tokens(
        &config.issuer,
        std::mem::take(&mut config.service_client_id),
        &config.service_client_secret_ref,
        "labweaver-supervisor",
        BTreeSet::from(["invoke".into()]),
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
