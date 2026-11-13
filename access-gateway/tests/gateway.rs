//! Real stage OIDC and owning-service behavior; no business backend substitutes.
#[path = "../../crates/persistence/tests/support/mod.rs"]
mod support;
use access_gateway::{State, browser, config::Config, proxy, router, store};
use auth::{
    KeyRing, OidcProvider, ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig,
    ServiceTokenVerifier, TransportSecurityMode, caller::CallerTokenVerifier,
    provider::BrowserTokens,
};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use std::{collections::BTreeSet, sync::Arc};
use support::TestResult;
use tower::ServiceExt;
use uuid::Uuid;

fn token(name: &str) -> TestResult<String> {
    Ok(std::fs::read_to_string(std::env::var(name)?)?
        .trim()
        .to_owned())
}
async fn fixture(pool: sqlx::PgPool) -> TestResult<Arc<State>> {
    fixture_with(pool, &[], |_| Ok(())).await
}
/// `extra_ca` is trusted in addition to the stage CA, for an owning service replaced
/// only at its HTTPS boundary; `configure` adjusts routes before validation.
async fn fixture_with(
    pool: sqlx::PgPool,
    extra_ca: &[u8],
    configure: impl FnOnce(&mut Config) -> TestResult,
) -> TestResult<Arc<State>> {
    let mut config: Config = serde_yaml::from_slice(&std::fs::read(std::env::var(
        "LABWEAVER_TEST_GATEWAY_CONFIG",
    )?)?)?;
    configure(&mut config)?;
    config.validate().map_err(|e| e.to_string())?;
    let mut ca = std::fs::read(&config.ca_secret_ref)?;
    ca.push(b'\n');
    ca.extend_from_slice(extra_ca);
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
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
        &config.auth().map_err(|e| e.to_string())?,
        Some(
            std::fs::read_to_string(&config.browser_client_secret_ref)?
                .trim()
                .into(),
        ),
        Some(&ca),
    )
    .await?;
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id.clone(),
            std::fs::read_to_string(&config.service_client_secret_ref)?
                .trim()
                .into(),
            "labweaver-resource".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let keys = KeyRing::parse(
        config.active_session_key_id.clone(),
        &std::fs::read_to_string(&config.session_keyring_secret_ref)?,
    )?;
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut std::io::Cursor::new(&ca)) {
        roots.add(cert?)?;
    }
    let ws_tls = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    Ok(Arc::new(State {
        web_http: config.web.client().map_err(|e| e.to_string())?,
        config,
        pool,
        keys,
        provider,
        callers,
        tokens,
        http,
        ws_tls,
    }))
}
async fn session(app: &State, token: String) -> TestResult<(String, String)> {
    let caller = app.callers.authenticate(&browser::bearer(&token)?).await?;
    let csrf = store::random()?;
    let cookie = store::create_session(
        &app.pool,
        &app.keys,
        store::NewSession {
            issuer: &caller.issuer,
            subject: &caller.claims.sub,
            client: caller.client_id(),
            sid: None,
            ttl: 300,
            idle: 300,
            secrets: store::Secrets {
                tokens: BrowserTokens {
                    access_token: token,
                    refresh_token: None,
                },
                csrf: csrf.clone(),
                logout_hint: store::random()?,
            },
        },
    )
    .await?;
    Ok((cookie, csrf))
}
fn request(app: &State, method: Method, path: &str) -> http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(
            header::HOST,
            app.config.portal_origin.host_str().unwrap_or(""),
        )
        .header(
            header::ORIGIN,
            app.config.portal_origin.origin().ascii_serialization(),
        )
}
#[tokio::test]
async fn caller_token_is_stripped_and_replaced_with_verified_original_plus_target_service_jwt()
-> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let original = token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let mut supplied = browser::bearer(&original)?;
        supplied.append("x-labweaver-caller-token", "attacker-one".parse()?);
        supplied.append("x-labweaver-caller-token", "attacker-two".parse()?);
        supplied.insert(
            header::COOKIE,
            "__Host-labweaver_session=never-forward".parse()?,
        );
        supplied.insert("connection", "x-injected".parse()?);
        supplied.insert("x-injected", "discard".parse()?);
        let verified = app.callers.authenticate(&supplied).await?;
        let route = app.config.route("/api/v1/resources")?;
        let forwarded = proxy::upstream_headers(&app, &verified, route, supplied).await?;
        assert_eq!(
            forwarded.get_all("x-labweaver-caller-token").iter().count(),
            1
        );
        assert_eq!(
            forwarded
                .get("x-labweaver-caller-token")
                .ok_or("missing caller")?
                .to_str()?,
            original
        );
        assert!(!forwarded.contains_key(header::COOKIE));
        assert!(!forwarded.contains_key("x-injected"));
        let services = ServiceTokenVerifier::discover(
            ServiceAuthConfig::new(
                &app.config.issuer,
                route.audience.clone(),
                BTreeSet::from([app.config.service_client_id.clone()]),
                BTreeSet::from(["invoke".into()]),
                app.config.jwt_algorithms.clone(),
                600,
                5,
                TransportSecurityMode::Strict,
            )?,
            app.http.clone(),
        )
        .await?;
        let (service, caller) = app
            .callers
            .authenticate_forwarded(&services, &forwarded)
            .await?;
        assert_eq!(service.client_id, app.config.service_client_id);
        assert_eq!(caller.claims.sub, verified.claims.sub);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn csrf_missing_wrong_origin_and_previous_actor_token_are_rejected_before_proxying()
-> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let routes = router(app.clone());
        let (a, csrf_a) = session(&app, token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?).await?;
        let (b, csrf_b) = session(&app, token("LABWEAVER_TEST_USER_B_TOKEN_FILE")?).await?;
        for (cookie, csrf, origin) in [
            (&a, None, None),
            (&b, Some(csrf_a.as_str()), None),
            (&b, Some(csrf_b.as_str()), Some("https://attacker.invalid")),
        ] {
            let mut req = request(&app, Method::POST, "/api/v1/projects").header(
                header::COOKIE,
                format!("{}={cookie}", browser::SESSION_COOKIE),
            );
            if let Some(csrf) = csrf {
                req = req.header("x-csrf-token", csrf);
            }
            if let Some(origin) = origin {
                req = req.header(header::ORIGIN, origin);
            }
            let response = routes.clone().oneshot(req.body(Body::from("{}"))?).await?;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let loaded = store::load_session(&app.pool, &app.keys, &b, 300).await?;
        store::revoke(&app.pool, loaded.id).await?;
        let response = routes
            .oneshot(
                request(&app, Method::GET, "/api/v1/auth/session")
                    .header(header::COOKIE, format!("{}={b}", browser::SESSION_COOKIE))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn terminal_connect_unknown_is_404_and_viewer_is_403_without_handoff() -> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let routes = router(app.clone());
        let response = routes
            .clone()
            .oneshot(
                request(
                    &app,
                    Method::POST,
                    &format!("/api/v1/terminals/{}/connect", Uuid::now_v7()),
                )
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?),
                )
                .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let terminal = std::env::var("LABWEAVER_TEST_VIEWER_TERMINAL_ID")?;
        let response = routes
            .oneshot(
                request(
                    &app,
                    Method::POST,
                    &format!("/api/v1/terminals/{terminal}/connect"),
                )
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", token("LABWEAVER_TEST_VIEWER_TOKEN_FILE")?),
                )
                .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM access.endpoint_handoffs")
                .fetch_one(&app.pool)
                .await?,
            0
        );
        Ok(())
    })
    .await
}
#[tokio::test]
async fn runtime_hosts_never_accept_portal_sessions_or_set_platform_cookies() -> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let routes = router(app.clone());
        let (cookie, _) = session(&app, token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?).await?;
        for host in [
            format!("app.{}", app.config.runtime_base_domain),
            "attacker.invalid".into(),
        ] {
            let response = routes
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/v1/auth/session")
                        .header(header::HOST, host)
                        .header(
                            header::COOKIE,
                            format!("{}={cookie}", browser::SESSION_COOKIE),
                        )
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
        Ok(())
    })
    .await
}

mod oidc_navigation;
mod relays;
