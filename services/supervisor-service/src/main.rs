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
    accounts::{AccountWorker, ResourceClient},
    api::{ApiState, router},
    keycloak::KeycloakAdmin,
    notify::{MailSettings, Mailer},
    store::Store,
    workspace_clients::{self, ClientState},
};
#[path = "../../http_transport.rs"]
mod http_transport;
#[path = "../../service_runtime.rs"]
mod service_runtime;
use service_runtime::read_secret;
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
    service_client_id: String,
    service_client_secret_ref: PathBuf,
    resource_base: String,
    public_base: String,
    #[serde(default)]
    platform_stage: String,
    #[serde(default)]
    smtp: Option<SmtpConfig>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SmtpConfig {
    host: String,
    port: u16,
    from: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password_secret_ref: Option<PathBuf>,
    tls: SmtpTls,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum SmtpTls {
    Starttls,
    Implicit,
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("supervisor-service")?;
    let path = std::env::var("LABWEAVER_SUPERVISOR_CONFIG")?;
    let config: Config = serde_yaml::from_slice(&std::fs::read(path)?)?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let (credential_keys, directory, admin) = keycloak_dependencies(&config, http.clone()).await?;
    let workers = workers(&config, http.clone(), &ca, admin.clone(), credential_keys.clone()).await?;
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
        config.allowed_service_client_ids.clone(),
        BTreeSet::from(["invoke".into()]),
        config.jwt_algorithms,
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let resource_tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id.clone(),
            read_secret(&config.service_client_secret_ref)?,
            "labweaver-resource".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let resource_base = reqwest::Url::parse(&config.resource_base)?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let services = ServiceTokenVerifier::discover(internal_config, http.clone()).await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(32)
        .min_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .idle_timeout(std::time::Duration::from_secs(300))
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
        store: Store {
            pool: pool.clone(),
            smtp: workers.mailer.is_some(),
        },
        credential_keys,
        directory,
        callers,
        services,
        interactive_clients: config.allowed_client_ids,
        operation_sources: config.operation_sources,
        resource_service_client_id: config.resource_service_client_id,
        resource: ResourceClient {
            http: http.clone(),
            tokens: resource_tokens,
            base: resource_base,
        },
        platform_stage: config.platform_stage,
    });
    // Workspace credential delivery is service-only: workspace-service presents
    // its own service token without a forwarded caller, so this router keeps its
    // own authentication outside the caller-token middleware.
    let workspace_client_router = workspace_clients::router(Arc::new(ClientState {
        pool: pool.clone(),
        services: state.services.clone(),
        allowed_clients: state.operation_sources.iter()
            .filter(|(_, source)| source.as_str() == "workspace")
            .map(|(client, _)| client.clone())
            .collect(),
        admin: admin.clone(),
    }));
    let ready_pool = pool.clone();
    let application = router(state).merge(workspace_client_router).route(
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
        Box::pin(serve(listener, application, tls, workers, pool)),
    )
    .await?;
    Ok(())
}
struct Workers {
    admin: KeycloakAdmin,
    accounts: AccountWorker,
    mailer: Option<Mailer>,
    issuer: String,
}
async fn workers(
    config: &Config,
    http: reqwest::Client,
    ca: &[u8],
    admin: KeycloakAdmin,
    credential_keys: auth::KeyRing,
) -> Result<Workers, Box<dyn std::error::Error>> {
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id.clone(),
            read_secret(&config.service_client_secret_ref)?,
            "labweaver-resource".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let base = reqwest::Url::parse(&config.resource_base)?;
    if base.scheme() != "https" || !base.path().ends_with('/') {
        return Err("resourceBase must be an HTTPS URL ending with '/'".into());
    }
    let public_base = reqwest::Url::parse(&config.public_base)?;
    if public_base.scheme() != "https" {
        return Err("publicBase must be an HTTPS origin".into());
    }
    let mailer = config
        .smtp
        .as_ref()
        .map(|smtp| {
            Mailer::new(MailSettings {
                host: smtp.host.clone(),
                port: smtp.port,
                from: smtp.from.clone(),
                username: smtp.username.clone(),
                password: smtp
                    .password_secret_ref
                    .as_deref()
                    .map(read_secret)
                    .transpose()?,
                implicit_tls: matches!(smtp.tls, SmtpTls::Implicit),
                ca_pem: Some(ca.to_vec()),
                public_base: public_base.clone(),
            })
        })
        .transpose()?;
    Ok(Workers {
        accounts: AccountWorker {
            admin: admin.clone(),
            resource: ResourceClient { http, tokens, base },
            keys: credential_keys,
            issuer: config.issuer.clone(),
            smtp: mailer.is_some(),
        },
        admin,
        mailer,
        issuer: config.issuer.clone(),
    })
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
    workers: Workers,
    pool: sqlx::PgPool,
) -> Result<(), http_transport::HttpTransportError> {
    use std::time::{Duration, Instant};
    let server = http_transport::serve_tls(listener, application, tls);
    let worker = Box::pin(async move {
        let log = |event: &'static str, error: supervisor_service::Error| {
            tracing::error!(
                event,
                diagnostic_code = error.code,
                problem_detail = error.detail,
                http_status = error.upstream_status
            );
        };
        let mut wake =
            persistence::wake::PgWake::new(pool.clone(), "lw_supervisor", Duration::from_secs(5));
        let (mut events_at, mut retention_at, mut maintenance_at) =
            (None::<Instant>, None::<Instant>, None::<Instant>);
        let due =
            |last: Option<Instant>, every: Duration| last.is_none_or(|t| t.elapsed() >= every);
        while service_runtime::worker_wake(&mut wake).await {
            if let Err(error) = workers.admin.tick(&pool).await {
                log("supervisor.client_command.failed", error);
            }
            for _ in 0..10 {
                match workers.accounts.tick(&pool).await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        log("supervisor.account_command.failed", error);
                        break;
                    }
                }
            }
            if let Some(mailer) = &workers.mailer {
                for _ in 0..10 {
                    match mailer.tick(&pool).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => {
                            log("supervisor.email.failed", error);
                            break;
                        }
                    }
                }
            }
            if due(events_at, Duration::from_mins(1)) {
                events_at = Some(Instant::now());
                if let Err(error) = supervisor_service::audit::pull_login_events(
                    &pool,
                    &workers.admin,
                    &workers.issuer,
                )
                .await
                {
                    log("supervisor.keycloak_events.failed", error);
                }
            }
            if due(retention_at, Duration::from_mins(5)) {
                retention_at = Some(Instant::now());
                if let Err(error) = workers
                    .accounts
                    .retention(&pool, workers.mailer.is_some())
                    .await
                {
                    log("supervisor.retention.failed", error);
                }
            }
            if due(maintenance_at, Duration::from_hours(24)) {
                maintenance_at = Some(Instant::now());
                if let Err(error) = supervisor_service::audit::maintain(&pool).await {
                    log("supervisor.audit_maintenance.failed", error);
                }
            }
        }
        Ok::<(), http_transport::HttpTransportError>(())
    });
    tokio::try_join!(server, worker)?;
    Ok(())
}
