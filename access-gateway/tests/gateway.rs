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
    let pat = access_gateway::tokens::Pat::new(&provider, &config).map_err(|e| e.to_string())?;
    Ok(Arc::new(State {
        web_http: config.web.client().map_err(|e| e.to_string())?,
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
/// Password-grant verification identities, re-minted before Keycloak's 5 minute expiry
/// (the runner's token files are minted once, before a multi-minute container start).
struct Identities {
    http: reqwest::Client,
    endpoint: String,
    auth: serde_json::Value,
    cache: std::sync::Mutex<std::collections::BTreeMap<usize, (String, std::time::Instant)>>,
}
impl Identities {
    fn new(app: &State) -> TestResult<Self> {
        let auth: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "LABWEAVER_VERIFICATION_AUTH_FILE",
        )?)?)?;
        if auth["issuer"].as_str() != Some(app.config.issuer.as_str()) {
            return Err("Verification realm mismatch".into());
        }
        Ok(Self {
            http: app.http.clone(),
            endpoint: format!("{}/protocol/openid-connect/token", app.config.issuer),
            auth,
            cache: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        })
    }
    /// Verification user `index` (0 = user A, 1 = user B).
    async fn token(&self, index: usize) -> TestResult<String> {
        if let Some((token, minted)) = self.cache.lock().map_err(|_| "cache")?.get(&index)
            && minted.elapsed() < std::time::Duration::from_mins(2)
        {
            return Ok(token.clone());
        }
        let field = |value: &serde_json::Value, name: &str| -> TestResult<String> {
            Ok(value[name]
                .as_str()
                .ok_or_else(|| format!("Verification auth lacks {name}"))?
                .to_owned())
        };
        let (client, user) = (&self.auth["passwordClient"], &self.auth["users"][index]);
        let form = [
            ("grant_type", "password".to_owned()),
            ("client_id", field(client, "clientId")?),
            ("client_secret", field(client, "clientSecret")?),
            ("username", field(user, "username")?),
            ("password", field(user, "password")?),
        ];
        let response: serde_json::Value = self
            .http
            .post(&self.endpoint)
            .form(&form)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let token = response["access_token"]
            .as_str()
            .ok_or("Token response lacks access_token")?
            .to_owned();
        self.cache
            .lock()
            .map_err(|_| "cache")?
            .insert(index, (token.clone(), std::time::Instant::now()));
        Ok(token)
    }
}
/// One Bearer request through the real gateway router to the stage's owning service.
async fn call(
    app: &State,
    routes: &axum::Router,
    token: &str,
    method: Method,
    path: &str,
    headers: &[(&str, String)],
    body: Option<serde_json::Value>,
) -> TestResult<(StatusCode, serde_json::Value)> {
    let mut req =
        request(app, method.clone(), path).header(header::AUTHORIZATION, format!("Bearer {token}"));
    if method != Method::GET {
        req = req.header("idempotency-key", Uuid::now_v7().to_string());
    }
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    let body = match body {
        Some(body) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&body)?)
        }
        None => Body::empty(),
    };
    let response = routes.clone().oneshot(req.body(body)?).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1_048_576).await?;
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    Ok((status, value))
}
/// Polls the resource until `wanted` (`deleted` also accepts 404); `failed` aborts.
async fn wait_resource(
    app: &State,
    routes: &axum::Router,
    ids: &Identities,
    resource: &str,
    wanted: &str,
) -> TestResult {
    let deadline = std::time::Instant::now() + std::time::Duration::from_mins(8);
    loop {
        let (status, body) = call(
            app,
            routes,
            &ids.token(0).await?,
            Method::GET,
            &format!("/api/v1/resources/{resource}"),
            &[],
            None,
        )
        .await?;
        if status == StatusCode::NOT_FOUND && wanted == "deleted" {
            return Ok(());
        }
        if status != StatusCode::OK {
            return Err(format!("GET resource {resource}: {status} {body}").into());
        }
        let current = body["status"].as_str().unwrap_or_default();
        if current == wanted {
            return Ok(());
        }
        if current == "failed" || std::time::Instant::now() >= deadline {
            return Err(format!("Resource {resource} did not reach {wanted}: {body}").into());
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
/// Owner A's fresh project with verification user B added as viewer; records
/// `(project, revision)` in `created` as soon as the project exists.
async fn viewer_project(
    app: &State,
    routes: &axum::Router,
    ids: &Identities,
    created: &mut (Option<(String, u64)>, Option<String>),
) -> TestResult<String> {
    let a = ids.token(0).await?;
    let (status, project) = call(
        app,
        routes,
        &a,
        Method::POST,
        "/api/v1/projects",
        &[],
        Some(serde_json::json!({"name":format!("gateway-viewer-{}",&Uuid::now_v7().simple().to_string()[24..]),"description":null})),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project_id = project["id"].as_str().ok_or("project id")?.to_owned();
    created.0 = Some((
        project_id.clone(),
        project["revision"].as_u64().ok_or("project revision")?,
    ));
    let viewer = app
        .callers
        .authenticate(&browser::bearer(&ids.token(1).await?)?)
        .await?;
    let (status, body) = call(
        app,
        routes,
        &a,
        Method::POST,
        &format!("/api/v1/projects/{project_id}/members"),
        &[],
        Some(serde_json::json!({"issuer":viewer.issuer,"subjectId":viewer.claims.sub,"role":"viewer"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(project_id)
}
/// Owner A's project with user B as viewer and a ready container terminal owned by A,
/// all created through the gateway; returns the terminal ID. `created` collects
/// `(project, revision, container)` for cleanup as soon as each exists.
async fn viewer_fixture(
    app: &State,
    routes: &axum::Router,
    ids: &Identities,
    created: &mut (Option<(String, u64)>, Option<String>),
) -> TestResult<String> {
    let project_id = viewer_project(app, routes, ids, created).await?;
    let a = ids.token(0).await?;
    let (status, clusters) =
        call(app, routes, &a, Method::GET, "/api/v1/clusters", &[], None).await?;
    assert_eq!(status, StatusCode::OK, "{clusters}");
    let cluster = clusters["items"]
        .as_array()
        .and_then(|items| items.iter().find(|c| c["name"] == "primary"))
        .and_then(|c| c["id"].as_str())
        .ok_or_else(|| format!("No primary cluster: {clusters}"))?
        .to_owned();
    let (status, images) = call(
        app,
        routes,
        &a,
        Method::GET,
        &format!("/api/v1/images?kind=container&projectId={project_id}"),
        &[],
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{images}");
    let image = images["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|i| i["status"] == "ready" && i["name"] == "ubuntu-24.04")
        })
        .and_then(|i| i["imageId"].as_str())
        .ok_or_else(|| format!("Builtin ubuntu-24.04 image is not ready: {images}"))?
        .to_owned();
    let (status, accepted) = call(
        app,
        routes,
        &a,
        Method::POST,
        "/api/v1/resources",
        &[],
        Some(
            serde_json::json!({"projectId":project_id,"clusterId":cluster,
            "owner":{"projectId":project_id,"ownerService":"project","ownerId":project_id},
            "kind":"container","spec":{"env":{},"ports":[],"interfaces":[],"maxExpiresAt":null,
            "profile":{"name":"gateway-viewer","imageId":image,"cpu":"1","memory":"1Gi","diskGiB":5,
            "sudo":false,"dockerMode":"none","gpu":null,"nodeGroup":null,"egressPolicy":"offline",
            "maxTimeoutSeconds":600}}}),
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let operation = accepted["operationId"].as_str().ok_or("operationId")?;
    let (status, op) = call(
        app,
        routes,
        &a,
        Method::GET,
        &format!("/api/v1/resources/operations/{operation}"),
        &[],
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{op}");
    let container = op["resourceId"].as_str().ok_or("resourceId")?.to_owned();
    created.1 = Some(container.clone());
    wait_resource(app, routes, ids, &container, "ready").await?;
    let (status, terminal) = call(
        app,
        routes,
        &ids.token(0).await?,
        Method::POST,
        &format!("/api/v1/resources/{container}/terminals"),
        &[],
        Some(serde_json::json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{terminal}");
    Ok(terminal["terminalId"]
        .as_str()
        .ok_or("terminalId")?
        .to_owned())
}
#[tokio::test]
async fn terminal_connect_unknown_is_404_and_viewer_is_403_without_handoff() -> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let routes = router(app.clone());
        let ids = Identities::new(&app)?;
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
                    format!("Bearer {}", ids.token(0).await?),
                )
                .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let mut created = (None, None);
        let result = async {
            let terminal = viewer_fixture(&app, &routes, &ids, &mut created).await?;
            let connect = |token: String| {
                request(
                    &app,
                    Method::POST,
                    &format!("/api/v1/terminals/{terminal}/connect"),
                )
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
            };
            let response = routes
                .clone()
                .oneshot(connect(ids.token(1).await?)?)
                .await?;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(!response.headers().contains_key(header::SET_COOKIE));
            let handoffs = || async {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM access.endpoint_handoffs")
                    .fetch_one(&app.pool)
                    .await
            };
            assert_eq!(handoffs().await?, 0);
            // Positive control: the owner of the same terminal does get a handoff.
            let response = routes
                .clone()
                .oneshot(connect(ids.token(0).await?)?)
                .await?;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().contains_key(header::SET_COOKIE));
            assert_eq!(handoffs().await?, 1);
            TestResult::Ok(())
        }
        .await;
        let mut cleanup: TestResult = Ok(());
        if let Some(container) = &created.1 {
            let (status, body) = call(
                &app,
                &routes,
                &ids.token(0).await?,
                Method::DELETE,
                &format!("/api/v1/resources/{container}"),
                &[],
                Some(serde_json::Value::Null),
            )
            .await?;
            cleanup = if status == StatusCode::ACCEPTED || status == StatusCode::NOT_FOUND {
                wait_resource(&app, &routes, &ids, container, "deleted").await
            } else {
                Err(format!("Delete {container}: {status} {body}").into())
            };
        }
        if let Some((project, revision)) = &created.0 {
            let (status, body) = call(
                &app,
                &routes,
                &ids.token(0).await?,
                Method::DELETE,
                &format!("/api/v1/projects/{project}"),
                &[("if-match", revision.to_string())],
                None,
            )
            .await?;
            if status != StatusCode::OK && cleanup.is_ok() {
                cleanup = Err(format!("Project {project} deletion: {status} {body}").into());
            }
        }
        result?;
        cleanup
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
/// HTTP/2 requests carry the host only as `:authority` (the URI authority, no `Host`
/// header); isolation must accept the portal's and still 404 any other or none.
#[tokio::test]
async fn http2_authority_is_isolated_like_the_host_header() -> TestResult {
    support::run(|pool| async move {
        let app = fixture(pool).await?;
        let guarded = axum::Router::new()
            .route("/probe", axum::routing::get(|| async { "isolated" }))
            .layer(axum::middleware::from_fn_with_state(
                app.clone(),
                browser::isolate_host,
            ))
            .with_state(app.clone());
        let portal = app.config.portal_origin.clone();
        let host = portal.host_str().unwrap_or_default().to_owned();
        let authority = match portal.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.clone(),
        };
        for (uri, expected) in [
            (format!("https://{authority}/probe"), StatusCode::OK),
            (
                format!("https://{}/probe", authority.to_ascii_uppercase()),
                StatusCode::OK,
            ),
            (
                "https://attacker.invalid/probe".to_owned(),
                StatusCode::NOT_FOUND,
            ),
            (format!("https://{host}:8443/probe"), StatusCode::NOT_FOUND),
            ("/probe".to_owned(), StatusCode::NOT_FOUND),
        ] {
            let request = Request::builder()
                .version(http::Version::HTTP_2)
                .uri(&uri)
                .body(Body::empty())?;
            assert!(!request.headers().contains_key(header::HOST));
            let response = guarded.clone().oneshot(request).await?;
            assert_eq!(response.status(), expected, "{uri}");
        }
        // HTTP/1.1 shape (origin-form URI plus Host) keeps working.
        let response = guarded
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/probe")
                    .header(header::HOST, &authority)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(())
    })
    .await
}

mod oidc_navigation;
mod platform;
mod relays;
mod session_refresh;
