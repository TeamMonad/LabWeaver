use access_gateway::{State, config::Config, router};
use auth::{
    KeyRing, OidcProvider, ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig,
    TransportSecurityMode, caller::CallerTokenVerifier,
};
use persistence::{Domain, MigrationCatalog, SchemaVerifier};
use std::{collections::BTreeSet, sync::Arc};
#[path = "../../services/http_transport.rs"]
mod http_transport;
#[path = "../../services/service_runtime.rs"]
mod service_runtime;
mod public_listener;
use service_runtime::read_secret;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    telemetry::init("access-gateway")?;
    let config: Config =
        serde_yaml::from_slice(&std::fs::read(std::env::var("LABWEAVER_GATEWAY_CONFIG")?)?)?;
    config.validate()?;
    if config.web.upstream.scheme() == "http" {
        tracing::warn!(
            "Static web upstream uses explicit in-cluster plain HTTP; credentials are never forwarded"
        );
    }
    let web_http = config.web.client()?;
    let ca = std::fs::read(&config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let (callers, provider, tokens) = discover_identity(&config, &http, &ca).await?;
    let keys = KeyRing::parse(
        config.active_session_key_id.clone(),
        &read_secret(&config.session_keyring_secret_ref)?,
    )?;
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
        .find(|d| d.name == Domain::Access)
        .ok_or("access domain absent")?;
    SchemaVerifier::require_ready(&pool, &expected).await?;
    let mut roots = rustls::RootCertStore::empty();
    for certificate in rustls_pemfile::certs(&mut std::io::Cursor::new(&ca)) {
        roots.add(certificate?)?;
    }
    let ws_tls = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let listener = tokio::net::TcpListener::bind(&config.bind_address).await?;
    let tls = http_transport::load_server_config(
        &config.certificate_secret_ref,
        &config.private_key_secret_ref,
    )?;
    let ready_pool = pool.clone();
    let pat = access_gateway::tokens::Pat::new(&provider, &config)?;
    // M12 4.3: capture the public listener inputs before `config` moves into State.
    let public_bind = config.public_bind_address;
    let trusted_proxy_cidrs = config.trusted_proxy_cidrs.clone();
    let state = Arc::new(State {
        web_http,
        config,
        pool,
        keys,
        provider,
        callers,
        tokens,
        http,
        pat,
        consent: access_gateway::supervisor::ConsentCache::default(),
        audit: access_gateway::supervisor::Audit::default(),
        ws_tls,
    });
    let worker = Arc::clone(&state);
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
    // M12 4.3: the public PROXY v2 listener for the haproxy public entry. When
    // the configuration names no publicBindAddress it simply does not run.
    let public = match public_bind {
        Some(bind) => Some((
            tokio::net::TcpListener::bind(bind).await?,
            application.clone(),
            tls.clone(),
            trusted_proxy_cidrs,
        )),
        None => None,
    };
    service_runtime::supervise("access-gateway", async {
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(async move {
            http_transport::serve_tls(listener, application, tls)
                .await
                .map_err(|_| access_gateway::unavailable())
        });
        if let Some((listener, application, tls, trusted)) = public {
            tasks.spawn(async move {
                public_listener::serve(listener, application, tls, &trusted)
                    .await
                    .map_err(|_| access_gateway::unavailable())
            });
        }
        tasks.spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_mins(1));
            while service_runtime::worker_tick(&mut interval).await {
                access_gateway::store::cleanup(&worker.pool).await?;
                access_gateway::tokens::revoke_due(&worker).await?;
            }
            Ok(())
        });
        while let Some(joined) = tasks.join_next().await {
            joined.map_err(|_| access_gateway::unavailable())??;
        }
        Ok::<_, access_gateway::Error>(())
    })
    .await?;
    Ok(())
}
async fn discover_identity(
    config: &Config,
    http: &reqwest::Client,
    ca: &[u8],
) -> Result<(CallerTokenVerifier, OidcProvider, ServiceTokenClient), Box<dyn std::error::Error>> {
    let callers = CallerTokenVerifier::discover(
        &ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-api".into(),
            config.allowed_client_ids.clone(),
            BTreeSet::new(),
            config.jwt_algorithms.clone(),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let provider = OidcProvider::discover(
        &config.auth()?,
        Some(read_secret(&config.browser_client_secret_ref)?),
        Some(ca),
    )
    .await?;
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
    Ok((callers, provider, tokens))
}
