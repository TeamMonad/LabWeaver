//! TLS-only Supervisor process; configuration contains secret references, not secrets.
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
use supervisor_service::{
    api::{ApiState, router},
    keycloak::KeycloakAdmin,
    store::Store,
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
    operation_sources: BTreeMap<String, String>,
    resource_service_client_id: String,
    jwt_algorithms: BTreeSet<String>,
    ca_secret_ref: PathBuf,
    certificate_secret_ref: PathBuf,
    private_key_secret_ref: PathBuf,
    database_url_secret_ref: PathBuf,
    keycloak_admin_base: String,
    keycloak_admin_client_id: String,
    keycloak_admin_secret_ref: PathBuf,
    credential_directory: PathBuf,
    credential_keyring_secret_ref: PathBuf,
    active_credential_key_id: String,
    directory_client_id: String,
    directory_secret_ref: PathBuf,
    migrations_root: PathBuf,
}
fn read_secret(path: &std::path::Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("secret reference must identify a protected regular file".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("supervisor-service")?;
    let path = std::env::var("LABWEAVER_SUPERVISOR_CONFIG")?;
    let config: Config = serde_yaml::from_slice(&std::fs::read(path)?)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let (credential_keys, directory, admin) = keycloak_dependencies(&config, http.clone()).await?;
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
        "labweaver-supervisor".into(),
        config.allowed_service_client_ids,
        BTreeSet::from(["invoke".into()]),
        config.jwt_algorithms,
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let services = ServiceTokenVerifier::discover(internal_config, http.clone()).await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .connect(&read_secret(&config.database_url_secret_ref)?)
        .await?;
    let catalog = MigrationCatalog::load(&config.migrations_root.join("catalog.yaml"))?;
    let expected = catalog
        .domains
        .into_iter()
        .find(|d| d.name == Domain::Platform)
        .ok_or("platform domain absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let state = Arc::new(ApiState {
        store: Store { pool: pool.clone() },
        credential_keys,
        directory,
        callers,
        services,
        interactive_clients: config.allowed_client_ids,
        operation_sources: config.operation_sources,
        resource_service_client_id: config.resource_service_client_id,
    });
    let ready_pool = pool.clone();
    let application = router(state).route(
        "/readyz",
        axum::routing::get(move || {
            let pool = ready_pool.clone();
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
    service_runtime::supervise(
        "supervisor-service",
        serve(listener, application, tls, admin, pool),
    )
    .await?;
    Ok(())
}

async fn keycloak_dependencies(
    config: &Config,
    http: reqwest::Client,
) -> Result<
    (
        auth::KeyRing,
        supervisor_service::directory::Directory,
        KeycloakAdmin,
    ),
    Box<dyn std::error::Error>,
> {
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.keycloak_admin_client_id.clone(),
            read_secret(&config.keycloak_admin_secret_ref)?,
            "realm-management".into(),
            BTreeSet::new(),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let credential_keys = auth::KeyRing::parse(
        config.active_credential_key_id.clone(),
        &read_secret(&config.credential_keyring_secret_ref)?,
    )?;
    let directory_tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.directory_client_id.clone(),
            read_secret(&config.directory_secret_ref)?,
            "realm-management".into(),
            BTreeSet::new(),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let directory = supervisor_service::directory::Directory {
        http: http.clone(),
        tokens: directory_tokens,
        admin_base: reqwest::Url::parse(&config.keycloak_admin_base)?,
        issuer: config.issuer.clone(),
    };
    directory.validate()?;
    let admin = KeycloakAdmin {
        http,
        tokens,
        admin_base: reqwest::Url::parse(&config.keycloak_admin_base)?,
        credential_directory: config.credential_directory.clone(),
        credential_keys: credential_keys.clone(),
    };
    admin.validate()?;
    Ok((credential_keys, directory, admin))
}

async fn serve(
    listener: tokio::net::TcpListener,
    application: axum::Router,
    tls: Arc<rustls::ServerConfig>,
    admin: KeycloakAdmin,
    pool: sqlx::PgPool,
) -> Result<(), http_transport::HttpTransportError> {
    let server = http_transport::serve_tls(listener, application, tls);
    // One allocation for the process-long HTTP/SQL worker state machine keeps
    // the supervisor's polling stack bounded; there is no per-tick boxing.
    let worker = Box::pin(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        while service_runtime::worker_tick(&mut interval).await {
            if let Err(error) = admin.tick(&pool).await {
                tracing::error!(
                    event = "supervisor.client_command.failed",
                    diagnostic_code = error.code
                );
            }
        }
        Ok::<(), http_transport::HttpTransportError>(())
    });
    tokio::try_join!(server, worker)?;
    Ok(())
}
