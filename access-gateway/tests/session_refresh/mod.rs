//! Browser session refresh with real stage callers, database and gateway code; only the
//! Keycloak token endpoint is replaced, at its HTTPS boundary, by a scripted stand-in
//! that returns real access tokens minted by the stage realm.
use super::{
    relays::{Abort, serve_tls, tls_material},
    *,
};
use axum::{
    Form, Json, Router,
    extract::State as Shared,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Mutex, PoisonError},
};
use tokio::net::TcpListener;

enum Reply {
    Unavailable,
    InvalidGrant,
    Tokens(String),
}
#[derive(Default)]
struct TokenEndpoint {
    replies: Mutex<VecDeque<Reply>>,
    refresh_tokens: Mutex<Vec<String>>,
}
async fn token_endpoint(
    Shared(endpoint): Shared<Arc<TokenEndpoint>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    endpoint
        .refresh_tokens
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(form.get("refresh_token").cloned().unwrap_or_default());
    let reply = endpoint
        .replies
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop_front();
    match reply {
        Some(Reply::Tokens(access)) => Json(json!({
            "access_token": access,
            "refresh_token": "refresh-2",
            "token_type": "Bearer",
        }))
        .into_response(),
        Some(Reply::InvalidGrant) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response(),
        Some(Reply::Unavailable) | None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

struct Harness {
    app: Arc<State>,
    endpoint: Arc<TokenEndpoint>,
    identities: Identities,
    _server: Abort,
}
impl Harness {
    async fn new(pool: sqlx::PgPool) -> TestResult<Self> {
        let (ca, tls) = tls_material()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let issuer = format!(
            "https://localhost:{}/realms/stand-in",
            listener.local_addr()?.port()
        );
        let metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/auth"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/certs"),
            "end_session_endpoint": format!("{issuer}/logout"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        });
        let endpoint = Arc::new(TokenEndpoint::default());
        let routes = Router::new()
            .route(
                "/realms/stand-in/.well-known/openid-configuration",
                get(move || async move { Json(metadata) }),
            )
            .route(
                "/realms/stand-in/certs",
                get(|| async { Json(json!({"keys": []})) }),
            )
            .route("/realms/stand-in/token", post(token_endpoint))
            .with_state(Arc::clone(&endpoint));
        let server = Abort(tokio::spawn(serve_tls(listener, routes, tls)));
        let app = fixture_with(pool, ca.as_bytes(), |_| Ok(())).await?;
        let mut state = Arc::into_inner(app).ok_or("fixture state is shared")?;
        let mut auth = state.config.auth().map_err(|e| e.to_string())?;
        auth.issuer = url::Url::parse(&issuer)?;
        state.provider = OidcProvider::discover_with_http_client(&auth, state.http.clone()).await?;
        let app = Arc::new(state);
        Ok(Self {
            identities: Identities::new(&app)?,
            app,
            endpoint,
            _server: server,
        })
    }
    fn script(&self, replies: impl IntoIterator<Item = Reply>) {
        self.endpoint
            .replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(replies);
    }
    fn refresh_tokens(&self) -> Vec<String> {
        self.endpoint
            .refresh_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    /// A session for verification user `index` whose access token no longer verifies,
    /// so the next request must use its refresh credential.
    async fn stale_session(&self, index: usize) -> TestResult<(String, Uuid)> {
        let token = self.identities.token(index).await?;
        let caller = self
            .app
            .callers
            .authenticate(&browser::bearer(&token)?)
            .await?;
        let cookie = store::create_session(
            &self.app.pool,
            &self.app.keys,
            store::NewSession {
                issuer: &caller.issuer,
                subject: &caller.claims.sub,
                client: caller.client_id(),
                sid: None,
                ttl: 300,
                idle: 300,
                secrets: store::Secrets {
                    tokens: BrowserTokens {
                        access_token: "stale-access-token".into(),
                        refresh_token: Some("refresh-1".into()),
                    },
                    csrf: store::random()?,
                    logout_hint: store::random()?,
                },
            },
        )
        .await?;
        let id = store::load_session(&self.app.pool, &self.app.keys, &cookie, 300)
            .await?
            .id;
        Ok((cookie, id))
    }
    async fn get_session(&self, cookie: &str) -> TestResult<(StatusCode, Value)> {
        let response = router(self.app.clone())
            .oneshot(
                request(&self.app, Method::GET, "/api/v1/auth/session")
                    .header(
                        header::COOKIE,
                        format!("{}={cookie}", browser::SESSION_COOKIE),
                    )
                    .body(Body::empty())?,
            )
            .await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1_048_576).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }
    /// `(revoked, refresh claim held)` for a stored session.
    async fn state(&self, id: Uuid) -> TestResult<(bool, bool)> {
        Ok(sqlx::query_as(
            "SELECT revoked_at IS NOT NULL,refresh_until IS NOT NULL FROM access.browser_sessions WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&self.app.pool)
        .await?)
    }
}

#[tokio::test]
async fn transient_refresh_failure_keeps_session_and_next_request_refreshes() -> TestResult {
    postgres::run(|pool| async move {
        let h = Harness::new(pool).await?;
        let (cookie, id) = h.stale_session(0).await?;
        let fresh = h.identities.token(0).await?;
        h.script([Reply::Unavailable, Reply::Tokens(fresh.clone())]);

        let (status, problem) = h.get_session(&cookie).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{problem}");
        assert_eq!(problem["diagnosticCode"], "cluster_unavailable");
        assert_eq!(
            h.state(id).await?,
            (false, false),
            "session kept, claim released"
        );

        let (status, body) = h.get_session(&cookie).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(h.refresh_tokens(), ["refresh-1", "refresh-1"]);
        let session = store::load_session(&h.app.pool, &h.app.keys, &cookie, 300).await?;
        // Do not let assertion diagnostics print a real access token.
        let stored_fresh_token = session.secrets.tokens.access_token == fresh;
        assert!(stored_fresh_token);
        assert_eq!(
            session.secrets.tokens.refresh_token.as_deref(),
            Some("refresh-2")
        );
        assert_eq!(h.state(id).await?, (false, false));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn invalid_grant_or_identity_change_revokes_the_session() -> TestResult {
    postgres::run(|pool| async move {
        let h = Harness::new(pool).await?;
        let (rejected, rejected_id) = h.stale_session(0).await?;
        let (switched, switched_id) = h.stale_session(0).await?;
        let other_user = h.identities.token(1).await?;
        h.script([Reply::InvalidGrant, Reply::Tokens(other_user)]);
        for (cookie, id) in [(&rejected, rejected_id), (&switched, switched_id)] {
            let (status, problem) = h.get_session(cookie).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
            assert!(h.state(id).await?.0, "session revoked");
            let (status, _) = h.get_session(cookie).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(h.refresh_tokens(), ["refresh-1", "refresh-1"]);
        Ok(())
    })
    .await
}
