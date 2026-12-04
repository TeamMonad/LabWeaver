//! Consent and personal access tokens with real stage OIDC, Keycloak, database, owning
//! services and gateway code. Only Supervisor's internal consent and audit endpoints
//! are replaced, at their HTTPS boundary, by a stand-in that verifies the gateway's
//! service JWT like Supervisor does.
use super::{
    oidc_navigation::{cookie_pair, provider_callback},
    relays::{Abort, serve_tls, tls_material},
    *,
};
use access_gateway::config::{Config, Route};
use axum::{
    Json, Router,
    extract::{Query, State as Shared},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};
use tokio::net::TcpListener;

#[derive(Clone, Copy)]
pub(super) enum Answer {
    Accepted,
    Pending,
    Unavailable,
}
/// Supervisor's consent and audit boundary as seen by the gateway.
pub(super) struct Supervisor {
    services: ServiceTokenVerifier,
    answer: Mutex<Answer>,
    /// `(issuer, subject)` of every consent query.
    pub(super) consent_calls: Mutex<Vec<(String, String)>>,
    /// Bodies of every accepted audit event.
    pub(super) events: Mutex<Vec<Value>>,
}
impl Supervisor {
    pub(super) fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = answer;
    }
    pub(super) fn events(&self) -> Vec<Value> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    fn calls(&self) -> usize {
        self.consent_calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
    /// Service JWT for this audience with `invoke`, and never a forwarded caller token.
    async fn admitted(&self, headers: &HeaderMap) -> bool {
        !headers.contains_key("x-labweaver-caller-token")
            && self
                .services
                .authenticate_with_permission(headers, "invoke")
                .await
                .is_ok()
    }
}
async fn consent(
    Shared(supervisor): Shared<Arc<Supervisor>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !supervisor.admitted(&headers).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (Some(issuer), Some(subject)) = (query.get("issuer"), query.get("subject")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    supervisor
        .consent_calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((issuer.clone(), subject.clone()));
    let answer = *supervisor
        .answer
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match answer {
        Answer::Accepted => {
            Json(json!({"accepted": true, "terms": 1, "privacy": 1, "accountStatus": "active"}))
                .into_response()
        }
        Answer::Pending => {
            Json(json!({"accepted": false, "terms": 2, "privacy": 1, "accountStatus": "active"}))
                .into_response()
        }
        Answer::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
async fn audit_events(
    Shared(supervisor): Shared<Arc<Supervisor>>,
    headers: HeaderMap,
    Json(event): Json<Value>,
) -> StatusCode {
    if !supervisor.admitted(&headers).await {
        return StatusCode::UNAUTHORIZED;
    }
    supervisor
        .events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(event);
    StatusCode::NO_CONTENT
}
/// Public policy read routed to Supervisor: proves the consent exemption reaches it.
async fn current_policies() -> Json<Value> {
    Json(json!({"terms": {"version": 2}, "privacy": {"version": 1}}))
}

/// A listening stand-in; [`point`] routes the gateway's Supervisor calls to it.
pub(super) async fn listen() -> TestResult<(TcpListener, url::Url)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = url::Url::parse(&format!(
        "https://localhost:{}/",
        listener.local_addr()?.port()
    ))?;
    Ok((listener, base))
}
pub(super) fn point(config: &mut Config, base: &url::Url) -> TestResult {
    let audience = config.supervisor()?.audience.clone();
    config.routes.push(Route {
        prefixes: vec!["/api/v1/policies".into()],
        base_url: base.clone(),
        audience,
        enabled: true,
    });
    config.supervisor_base = base.clone();
    Ok(())
}
pub(super) struct StandIn {
    pub(super) supervisor: Arc<Supervisor>,
    _server: Abort,
}
pub(super) async fn serve(
    app: &State,
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
) -> TestResult<StandIn> {
    let services = ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &app.config.issuer,
            app.config.supervisor()?.audience.clone(),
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
    let supervisor = Arc::new(Supervisor {
        services,
        answer: Mutex::new(Answer::Accepted),
        consent_calls: Mutex::default(),
        events: Mutex::default(),
    });
    let routes = Router::new()
        .route("/internal/v1/consent", get(consent))
        .route("/internal/v1/audit-events", post(audit_events))
        .route("/api/v1/policies/current", get(current_policies))
        .with_state(Arc::clone(&supervisor));
    Ok(StandIn {
        supervisor,
        _server: Abort(tokio::spawn(serve_tls(listener, routes, tls))),
    })
}

/// One request through the real router with a browser session cookie (and CSRF when unsafe).
async fn browser_call(
    app: &State,
    routes: &axum::Router,
    cookie: &str,
    csrf: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> TestResult<(StatusCode, HeaderMap, Value)> {
    let mut req = request(app, method.clone(), path).header(
        header::COOKIE,
        format!("{}={cookie}", browser::SESSION_COOKIE),
    );
    if method != Method::GET {
        req = req.header("x-csrf-token", csrf);
    }
    let body = match body {
        Some(body) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&body)?)
        }
        None => Body::empty(),
    };
    let response = routes.clone().oneshot(req.body(body)?).await?;
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 1_048_576).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, headers, value))
}

#[tokio::test]
async fn consent_is_required_for_interactive_users_cached_per_subject_and_never_fails_open()
-> TestResult {
    postgres::run(|pool| async move {
        let (ca, tls) = tls_material()?;
        let (listener, base) = listen().await?;
        let app = fixture_with(pool, ca.as_bytes(), |config| {
            point(config, &base)?;
            config.consent_cache_seconds = 2;
            Ok(())
        })
        .await?;
        let stand_in = serve(&app, listener, tls).await?;
        let supervisor = &stand_in.supervisor;
        let routes = router(app.clone());
        let ids = Identities::new(&app)?;
        let bearer = ids.token(0).await?;
        let (cookie, csrf) = session(&app, bearer.clone()).await?;
        let caller = app.callers.authenticate(&browser::bearer(&bearer)?).await?;
        let browser_get = |path: &'static str| {
            let (app, routes, cookie, csrf) = (&app, &routes, &cookie, &csrf);
            async move { browser_call(app, routes, cookie, csrf, Method::GET, path, None).await }
        };

        supervisor.answer(Answer::Pending);
        let (status, _, problem) = browser_get("/api/v1/clusters").await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        assert_eq!(problem["diagnosticCode"], "consent_required");
        assert_eq!(problem["type"], "urn:labweaver:problem:consent_required");
        assert_eq!(problem["title"], "consent_required");
        assert_eq!(problem["status"], 403);
        assert_eq!(problem["retryable"], false);
        assert!(
            problem["instance"]
                .as_str()
                .is_some_and(|i| i.starts_with("urn:labweaver:request:")),
            "{problem}"
        );
        assert_ne!(problem["detail"], "consent_required");
        let (status, problem) = call(
            &app,
            &routes,
            &bearer,
            Method::GET,
            "/api/v1/clusters",
            &[],
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        assert_eq!(problem["diagnosticCode"], "consent_required");
        // Terminal handoffs are /api/v1 calls too.
        let (status, problem) = call(
            &app,
            &routes,
            &bearer,
            Method::POST,
            &format!("/api/v1/terminals/{}/connect", Uuid::now_v7()),
            &[],
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        // Exempt: the policies themselves (routed to Supervisor) and the gateway session.
        let (status, _, policies) = browser_get("/api/v1/policies/current").await?;
        assert_eq!(status, StatusCode::OK, "{policies}");
        assert_eq!(policies["terms"]["version"], 2);
        let (status, _, _) = browser_get("/api/v1/auth/session").await?;
        assert_eq!(status, StatusCode::OK);
        // One Supervisor query per subject per TTL, carrying the verified identity.
        assert_eq!(
            *supervisor
                .consent_calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            [(caller.issuer.clone(), caller.claims.sub.clone())]
        );

        supervisor.answer(Answer::Accepted);
        let (status, _, _) = browser_get("/api/v1/clusters").await?;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "answer is cached for the TTL"
        );
        tokio::time::sleep(Duration::from_millis(2_100)).await;
        let (status, _, clusters) = browser_get("/api/v1/clusters").await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");
        let (status, clusters) = call(
            &app,
            &routes,
            &bearer,
            Method::GET,
            "/api/v1/clusters",
            &[],
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");
        assert_eq!(supervisor.calls(), 2);

        supervisor.answer(Answer::Unavailable);
        tokio::time::sleep(Duration::from_millis(2_100)).await;
        let (status, _, problem) = browser_get("/api/v1/clusters").await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{problem}");
        assert_eq!(problem["diagnosticCode"], "cluster_unavailable");
        Ok(())
    })
    .await
}

/// Supervisor's disable as the gateway sees it: the account row's status, committed in
/// the same transaction that accepts the disable command, read through the real
/// `platform.disabled_accounts` view.
pub(super) async fn set_account(
    pool: &sqlx::PgPool,
    issuer: &str,
    subject: &str,
    disabled: bool,
) -> TestResult {
    sqlx::query("INSERT INTO platform.accounts(id,issuer,subject,username,status,disabled_at,created_by) VALUES($1,$2,$3,$4,CASE WHEN $5 THEN 'disabled' ELSE 'active' END,CASE WHEN $5 THEN now() END,'gateway-test') ON CONFLICT(issuer,subject) DO UPDATE SET status=excluded.status,disabled_at=excluded.disabled_at")
        .bind(Uuid::now_v7()).bind(issuer).bind(subject).bind(format!("gw-{}", Uuid::now_v7().simple())).bind(disabled)
        .execute(pool).await?;
    Ok(())
}

/// A disabled account is 401 `account_disabled` on every `/api/v1` path, exempt ones
/// and the gateway's own session/CSRF routes too, from the moment the disable commits
/// and for as long as it lasts — no wait for the consent cache or the access token's
/// lifetime. Its browser session is revoked for good: after the enable it is only
/// `unauthenticated`, and a new login works. Another identity is never told about it.
#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one disable lifecycle: immediate answers, the 70 s window, other identity, enable"
)]
async fn disabled_account_is_unauthenticated_at_once_and_loses_its_session() -> TestResult {
    postgres::run(|pool| async move {
        // The gateway's runtime role reads only the narrow view, never the account table.
        let grants: (bool, bool, bool) = sqlx::query_as("SELECT has_schema_privilege('lw_access_runtime','platform','USAGE'),has_table_privilege('lw_access_runtime','platform.disabled_accounts','SELECT'),has_table_privilege('lw_access_runtime','platform.accounts','SELECT')")
            .fetch_one(&pool).await?;
        assert_eq!(grants, (true, true, false));
        let (ca, tls) = tls_material()?;
        let (listener, base) = listen().await?;
        let app = fixture_with(pool.clone(), ca.as_bytes(), |config| {
            point(config, &base)?;
            config.consent_cache_seconds = 300;
            Ok(())
        })
        .await?;
        let _stand_in = serve(&app, listener, tls).await?;
        let routes = router(app.clone());
        let ids = Identities::new(&app)?;
        let bearer = ids.token(0).await?;
        let caller = app.callers.authenticate(&browser::bearer(&bearer)?).await?;
        let (cookie, csrf) = session(&app, bearer.clone()).await?;
        let browser_get = |path: &'static str| {
            let (app, routes, cookie, csrf) = (&app, &routes, &cookie, &csrf);
            async move { browser_call(app, routes, cookie, csrf, Method::GET, path, None).await }
        };
        let bearer_get = |path: &'static str| {
            let (app, routes, bearer) = (&app, &routes, &bearer);
            async move { call(app, routes, bearer, Method::GET, path, &[], None).await }
        };
        set_account(&pool, &caller.issuer, &caller.claims.sub, false).await?;
        let (status, _, clusters) = browser_get("/api/v1/clusters").await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");

        set_account(&pool, &caller.issuer, &caller.claims.sub, true).await?;
        let disabled_at = std::time::Instant::now();
        // Every /api/v1 answer names the disable, for as long as it lasts: the first
        // request revokes the session, and every later one still resolves the subject
        // behind the ended session.
        for path in [
            "/api/v1/me",
            "/api/v1/auth/session",
            "/api/v1/auth/csrf",
            "/api/v1/clusters",
            "/api/v1/resources",
        ] {
            let (status, _, problem) = browser_get(path).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {problem}");
            assert_eq!(problem["diagnosticCode"], "account_disabled", "{path}");
        }
        // Past the reauthorization cadence of a console stream, and past one access
        // token lifetime of the session's stored credential: still the same answer.
        let other = app.callers.authenticate(&browser::bearer(&ids.token(1).await?)?).await?;
        assert_ne!(other.claims.sub, caller.claims.sub);
        tokio::time::sleep(Duration::from_secs(70)).await;
        for path in [
            "/api/v1/me",
            "/api/v1/auth/session",
            "/api/v1/auth/csrf",
            "/api/v1/clusters",
            "/api/v1/resources",
        ] {
            let (status, _, problem) = browser_get(path).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {problem}");
            assert_eq!(problem["diagnosticCode"], "account_disabled", "{path}");
        }
        assert!(disabled_at.elapsed() >= Duration::from_secs(70));
        // A new terminal handoff of the same ended session names the disable too.
        let connect = format!("/api/v1/terminals/{}/connect", Uuid::now_v7());
        let (status, _, problem) = browser_call(
            &app,
            &routes,
            &cookie,
            &csrf,
            Method::POST,
            &connect,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
        assert_eq!(problem["diagnosticCode"], "account_disabled");
        for path in ["/api/v1/me", "/api/v1/resources", "/api/v1/clusters"] {
            let (status, problem) = bearer_get(path).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {problem}");
            assert_eq!(problem["diagnosticCode"], "account_disabled", "{path}");
        }
        // Another identity is never told about this account's disable.
        let (cookie_b, csrf_b) = session(&app, ids.token(1).await?).await?;
        let (status, _, clusters) =
            browser_call(&app, &routes, &cookie_b, &csrf_b, Method::GET, "/api/v1/clusters", None)
                .await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");
        let (status, _, problem) =
            browser_call(&app, &routes, &cookie_b, &csrf_b, Method::GET, "/api/v1/auth/session", None)
                .await?;
        assert_eq!(status, StatusCode::OK, "{problem}");

        // The ended browser session stays dead once the account is enabled again, and a
        // new login works.
        set_account(&pool, &caller.issuer, &caller.claims.sub, false).await?;
        for path in [
            "/api/v1/me",
            "/api/v1/auth/session",
            "/api/v1/auth/csrf",
            "/api/v1/clusters",
            "/api/v1/resources",
        ] {
            let (status, _, problem) = browser_get(path).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {problem}");
            assert_eq!(problem["diagnosticCode"], "unauthenticated", "{path}");
        }
        let (fresh_cookie, fresh_csrf) = session(&app, ids.token(0).await?).await?;
        let (status, _, clusters) = browser_call(
            &app,
            &routes,
            &fresh_cookie,
            &fresh_csrf,
            Method::GET,
            "/api/v1/clusters",
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");
        let (status, clusters) = bearer_get("/api/v1/clusters").await?;
        assert_eq!(status, StatusCode::OK, "{clusters}");
        Ok(())
    })
    .await
}

struct Grant {
    id: String,
    secret: String,
}
/// Browser session → `POST /api/v1/me/tokens` → real Keycloak `labweaver-pat` login →
/// gateway callback → one-time reveal.
async fn grant(
    app: &State,
    routes: &axum::Router,
    keycloak: &reqwest::Client,
    (cookie, csrf): (&str, &str),
    name: &str,
) -> TestResult<Grant> {
    let response = routes
        .clone()
        .oneshot(
            request(app, Method::POST, "/api/v1/me/tokens")
                .header(
                    header::COOKIE,
                    format!("{}={cookie}", browser::SESSION_COOKIE),
                )
                .header("x-csrf-token", csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(
                    &json!({"name": name, "expiresInDays": 7}),
                )?))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let binding = cookie_pair(
        response
            .headers()
            .get(header::SET_COOKIE)
            .ok_or("grant binding cookie missing")?,
    )?;
    assert!(binding.starts_with("__Host-labweaver_pat_"));
    let started: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65_536).await?)?;
    let authorization = started["authorizationUrl"]
        .as_str()
        .ok_or("authorizationUrl missing")?;
    let query: HashMap<_, _> = url::Url::parse(authorization)?
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(query["client_id"], app.config.pat_client_id);
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(query["scope"].split(' ').any(|s| s == "offline_access"));
    let callback_uri = app.config.portal_origin.join("auth/tokens/callback")?;
    let callback = provider_callback(keycloak, authorization, &callback_uri).await?;
    let response = routes
        .clone()
        .oneshot(
            request(
                app,
                Method::GET,
                &format!(
                    "{}?{}",
                    callback.path(),
                    callback.query().ok_or("callback query missing")?
                ),
            )
            .header(
                header::COOKIE,
                format!("{binding}; {}={cookie}", browser::SESSION_COOKIE),
            )
            .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = url::Url::parse(
        response
            .headers()
            .get(header::LOCATION)
            .ok_or("callback redirect missing")?
            .to_str()?,
    )?;
    assert_eq!(location.path(), "/account/tokens");
    let id = location
        .query_pairs()
        .find(|(key, _)| key == "created")
        .map(|(_, value)| value.into_owned())
        .ok_or_else(|| format!("grant failed: {location}"))?;
    let reveal = format!("/api/v1/me/tokens/{id}/reveal");
    let (status, _, secret) =
        browser_call(app, routes, cookie, csrf, Method::POST, &reveal, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(secret["id"], id.as_str());
    let secret = secret["token"].as_str().ok_or("token missing")?.to_owned();
    let shape = secret.len() == 49
        && secret.starts_with("lwpat_")
        && secret[6..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    assert!(shape, "lwpat_ + base64url(32 bytes)");
    let (status, _, _) =
        browser_call(app, routes, cookie, csrf, Method::POST, &reveal, None).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the secret is shown exactly once"
    );
    Ok(Grant { id, secret })
}
fn keycloak_client(app: &State) -> TestResult<reqwest::Client> {
    let ca = std::fs::read(&app.config.ca_secret_ref)?;
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20));
    for cert in reqwest::Certificate::from_pem_bundle(&ca)? {
        builder = builder.add_root_certificate(cert);
    }
    Ok(builder.build()?)
}
/// `(revoked, provider credential still held)` of a stored token.
async fn stored(app: &State, id: &str) -> TestResult<(bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT revoked_at IS NOT NULL,encrypted_refresh IS NOT NULL FROM access.personal_tokens WHERE id=$1::uuid",
    )
    .bind(id)
    .fetch_one(&app.pool)
    .await?)
}

/// A personal token is 401 `account_disabled` from the moment its owner's disable
/// commits, even while the gateway still holds a valid access token for it. The disable
/// then logs out the realm's offline sessions, so Keycloak refuses the token's refresh:
/// still `account_disabled` while disabled (the token is kept). Once the account is
/// active again that refusal revokes the dead token → 401 `unauthenticated`; a token
/// created after the enable works.
#[tokio::test]
async fn personal_token_of_a_disabled_account_is_account_disabled() -> TestResult {
    postgres::run(|pool| async move {
        let (ca, tls) = tls_material()?;
        let (listener, base) = listen().await?;
        let app = fixture_with(pool.clone(), ca.as_bytes(), |config| {
            point(config, &base)?;
            config.consent_cache_seconds = 300;
            Ok(())
        })
        .await?;
        let _stand_in = serve(&app, listener, tls).await?;
        let routes = router(app.clone());
        let ids = Identities::new(&app)?;
        let user = ids.token(0).await?;
        let owner = app.callers.authenticate(&browser::bearer(&user)?).await?;
        let (cookie, csrf) = session(&app, user).await?;
        let keycloak = keycloak_client(&app)?;
        let token = grant(&app, &routes, &keycloak, (&cookie, &csrf), "disabled owner").await?;
        let clusters = |secret: &str| {
            let (app, routes, secret) = (&app, &routes, secret.to_owned());
            async move {
                call(
                    app,
                    routes,
                    &secret,
                    Method::GET,
                    "/api/v1/clusters",
                    &[],
                    None,
                )
                .await
            }
        };
        set_account(&pool, &owner.issuer, &owner.claims.sub, false).await?;
        let (status, body) = clusters(&token.secret).await?;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Disable commits; the gateway still caches the token's access token.
        set_account(&pool, &owner.issuer, &owner.claims.sub, true).await?;
        let (status, problem) = clusters(&token.secret).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
        assert_eq!(problem["diagnosticCode"], "account_disabled");
        // The account worker logs out the offline session: Keycloak answers invalid_grant
        // for the stored refresh token just as after its logout of a disabled user.
        let id = uuid::Uuid::parse_str(&token.id)?;
        store::save_personal_refresh(&app.pool, &app.keys, id, "logged-out-offline-session")
            .await?;
        for _ in 0..2 {
            let (status, problem) = clusters(&token.secret).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
            assert_eq!(problem["diagnosticCode"], "account_disabled");
            assert!(!stored(&app, &token.id).await?.0, "kept while disabled");
        }

        set_account(&pool, &owner.issuer, &owner.claims.sub, false).await?;
        let (status, problem) = clusters(&token.secret).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
        assert_eq!(problem["diagnosticCode"], "unauthenticated");
        assert!(
            stored(&app, &token.id).await?.0,
            "revoked once refused for an active account"
        );
        let fresh = grant(&app, &routes, &keycloak, (&cookie, &csrf), "after enable").await?;
        let (status, body) = clusters(&fresh.secret).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one real offline grant journey: create, reveal once, use, delete, expire"
)]
async fn personal_token_is_revealed_once_used_as_bearer_and_refused_after_delete_or_expiry()
-> TestResult {
    postgres::run(|pool| async move {
        let (ca, tls) = tls_material()?;
        let (listener, base) = listen().await?;
        let app = fixture_with(pool, ca.as_bytes(), |config| point(config, &base)).await?;
        let _stand_in = serve(&app, listener, tls).await?;
        let routes = router(app.clone());
        let ids = Identities::new(&app)?;
        let user = ids.token(0).await?;
        let owner = app.callers.authenticate(&browser::bearer(&user)?).await?;
        let (cookie, csrf) = session(&app, user).await?;
        let keycloak = keycloak_client(&app)?;
        let first = grant(&app, &routes, &keycloak, (&cookie, &csrf), "cli laptop").await?;

        // Only the digest and ciphertexts are stored.
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT row_to_json(t)::text FROM access.personal_tokens t")
                .fetch_all(&app.pool)
                .await?;
        let leaked = rows.iter().any(|row| row.contains(&first.secret[6..]));
        assert!(!leaked, "personal token stored in clear");
        let digest: String = sqlx::query_scalar(
            "SELECT token_sha256 FROM access.personal_tokens WHERE id=$1::uuid",
        )
        .bind(&first.id)
        .fetch_one(&app.pool)
        .await?;
        assert_eq!(digest, store::digest(&first.secret));
        assert_eq!(stored(&app, &first.id).await?, (false, true));

        // Used as a bearer: the gateway's own session view and an owning service.
        let (status, me) = call(
            &app, &routes, &first.secret, Method::GET, "/api/v1/auth/session", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!(
            me["actor"]["actorId"],
            store::actor_id(&owner.issuer, &owner.claims.sub).to_string()
        );
        for _ in 0..2 {
            let (status, clusters) = call(
                &app, &routes, &first.secret, Method::GET, "/api/v1/clusters", &[], None,
            )
            .await?;
            assert_eq!(status, StatusCode::OK, "{clusters}");
        }
        let (status, listed) = call(
            &app, &routes, &first.secret, Method::GET, "/api/v1/me/tokens", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let item = listed["items"]
            .as_array()
            .and_then(|items| items.iter().find(|i| i["id"] == first.id.as_str()))
            .ok_or("token not listed")?;
        assert_eq!(item["status"], "active");
        assert_eq!(item["name"], "cli laptop");
        assert!(item["lastUsedAt"].is_string());
        assert!(item.get("token").is_none());

        // Deleted: refused at once and the Keycloak offline credential revoked.
        let (status, _, _) = browser_call(
            &app,
            &routes,
            &cookie,
            &csrf,
            Method::DELETE,
            &format!("/api/v1/me/tokens/{}", first.id),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(stored(&app, &first.id).await?, (true, false));
        let (status, problem) = call(
            &app, &routes, &first.secret, Method::GET, "/api/v1/clusters", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");

        // Expired: 401 token_expired; the worker revokes it at Keycloak.
        let second = grant(&app, &routes, &keycloak, (&cookie, &csrf), "ci").await?;
        let (status, _) = call(
            &app, &routes, &second.secret, Method::GET, "/api/v1/auth/session", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        sqlx::query(
            "UPDATE access.personal_tokens SET expires_at=now()-interval '1 second' WHERE id=$1::uuid",
        )
        .bind(&second.id)
        .execute(&app.pool)
        .await?;
        let (status, problem) = call(
            &app, &routes, &second.secret, Method::GET, "/api/v1/auth/session", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
        assert_eq!(problem["diagnosticCode"], "token_expired");
        access_gateway::tokens::revoke_due(&app).await?;
        assert_eq!(stored(&app, &second.id).await?, (true, false));
        let (status, listed) = call(
            &app, &routes, &ids.token(0).await?, Method::GET, "/api/v1/me/tokens", &[], None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let statuses: Vec<_> = listed["items"]
            .as_array()
            .ok_or("items")?
            .iter()
            .map(|i| i["status"].clone())
            .collect();
        assert_eq!(statuses, [json!("revoked"), json!("revoked")]);
        Ok(())
    })
    .await
}
