//! Loopback stand-in for the two external systems the Supervisor workers call:
//! the Keycloak realm (discovery, client-credentials token endpoint and the admin
//! REST users, role-mapping, logout, consent, action-email, password and event
//! endpoints) and Resource's internal offboarding and project purge endpoints.
//! Supervisor code and the stage database stay real; only these HTTP boundaries
//! are replaced, so tests can script failures and observe every side effect.
use axum::{
    Form, Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header::AUTHORIZATION},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use supervisor_service::{
    accounts::{AccountWorker, ResourceClient},
    keycloak::KeycloakAdmin,
};
use test_support::TestResult;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

/// Realm roles that exist in the stand-in realm.
const REALM_ROLES: [&str; 2] = ["teacher", "offline_access"];

/// Observable realm and Resource state.
#[derive(Default)]
pub struct Realm {
    /// User representations by realm user ID.
    pub users: BTreeMap<String, Value>,
    /// Directly assigned realm roles by user ID.
    pub roles: BTreeMap<String, BTreeSet<String>>,
    /// Client IDs with a stored consent (or offline token) by user ID.
    pub consents: BTreeMap<String, BTreeSet<String>>,
    /// `reset-password` bodies in arrival order.
    pub passwords: Vec<(String, Value)>,
    /// `execute-actions-email` calls: user ID, `lifespan` and the action list.
    pub action_emails: Vec<(String, Option<String>, Value)>,
    /// Events served by `GET events`.
    pub events: Vec<Value>,
    /// Query pairs of every `GET events` call.
    pub event_queries: Vec<Vec<(String, String)>>,
    /// Bodies of Resource offboarding calls.
    pub offboarded: Vec<Value>,
    /// Project IDs of Resource purge calls.
    pub purges: Vec<Uuid>,
    /// Purge answers (`status`, remaining resources); none left answers 503.
    pub purge_replies: VecDeque<(&'static str, u32)>,
    /// Every authenticated call as `METHOD path` (admin or Resource relative path).
    pub calls: Vec<String>,
    /// `(call, occurrence)`: the n-th (1-based) occurrence of `call` answers 503.
    pub failures: Vec<(String, usize)>,
}
impl Realm {
    /// Adds a realm user that existed before any command ran.
    pub fn seed_user(&mut self, id: &str, username: &str, consents: &[&str]) {
        self.users.insert(
            id.to_owned(),
            json!({"id": id, "username": username, "enabled": true, "createdTimestamp": 0}),
        );
        self.consents.insert(
            id.to_owned(),
            consents.iter().map(|c| (*c).to_owned()).collect(),
        );
    }
    /// The user named `username` (Keycloak stores usernames in lowercase).
    pub fn user_named(&self, username: &str) -> Option<&Value> {
        self.users
            .values()
            .find(|u| u["username"].as_str() == Some(&username.to_lowercase()))
    }
    /// Calls matching `METHOD path` exactly.
    pub fn count(&self, call: &str) -> usize {
        self.calls.iter().filter(|c| *c == call).count()
    }
}

struct Shared {
    realm: Mutex<Realm>,
    token: String,
    issuer: String,
}
impl Shared {
    fn realm(&self) -> MutexGuard<'_, Realm> {
        self.realm.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct FakeKeycloak {
    shared: Arc<Shared>,
    origin: String,
    server: JoinHandle<()>,
}
impl Drop for FakeKeycloak {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl FakeKeycloak {
    pub async fn start() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let claims = json!({"aud": ["realm-management", "labweaver-resource"], "azp": "labweaver-supervisor-admin"});
        let access = format!(
            "{}.{}.stand-in",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
        );
        let shared = Arc::new(Shared {
            realm: Mutex::new(Realm::default()),
            token: access,
            issuer: format!("{origin}/realms/fake"),
        });
        let routes = Router::new()
            .route(
                "/realms/fake/.well-known/openid-configuration",
                get(discovery),
            )
            .route(
                "/realms/fake/certs",
                get(|| async { Json(json!({"keys": []})) }),
            )
            .route("/realms/fake/token", post(token))
            .fallback(handle)
            .with_state(Arc::clone(&shared));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, routes).await;
        });
        Ok(Self {
            shared,
            origin,
            server,
        })
    }
    /// Runs `f` on the realm state.
    pub fn with<R>(&self, f: impl FnOnce(&mut Realm) -> R) -> R {
        f(&mut self.shared.realm())
    }
    async fn tokens(&self, http: &reqwest::Client) -> TestResult<auth::ServiceTokenClient> {
        Ok(auth::ServiceTokenClient::discover(
            auth::ServiceTokenClientConfig::new(
                &self.shared.issuer,
                "labweaver-supervisor-admin".into(),
                "stand-in-secret".into(),
                "realm-management".into(),
                BTreeSet::new(),
                30,
                auth::TransportSecurityMode::InsecureTestOnly,
            )?,
            http.clone(),
        )
        .await?)
    }
    /// The Keycloak admin client the Supervisor workers use, aimed at this realm.
    pub async fn admin(&self, keys: auth::KeyRing) -> TestResult<KeycloakAdmin> {
        let http =
            auth::no_redirect_http_client(None, auth::TransportSecurityMode::InsecureTestOnly)?;
        Ok(KeycloakAdmin {
            tokens: self.tokens(&http).await?,
            http,
            admin_base: format!("{}/admin/realms/fake/", self.origin).parse()?,
            // Only consumer client provisioning writes credential files.
            credential_directory: std::env::temp_dir(),
            credential_keys: keys,
        })
    }
    /// The account worker with this realm and this Resource stand-in.
    pub async fn worker(
        &self,
        keys: auth::KeyRing,
        issuer: &str,
        smtp: bool,
    ) -> TestResult<AccountWorker> {
        let admin = self.admin(keys.clone()).await?;
        Ok(AccountWorker {
            resource: ResourceClient {
                http: admin.http.clone(),
                tokens: admin.tokens.clone(),
                base: format!("{}/resource/", self.origin).parse()?,
            },
            admin,
            keys,
            issuer: issuer.to_owned(),
            smtp,
        })
    }
}

async fn discovery(State(s): State<Arc<Shared>>) -> Json<Value> {
    let issuer = &s.issuer;
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/auth"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/certs"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    }))
}

async fn token(
    State(s): State<Arc<Shared>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if form.get("grant_type").map(String::as_str) != Some("client_credentials") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        )
            .into_response();
    }
    Json(json!({"access_token": s.token, "token_type": "Bearer", "expires_in": 300}))
        .into_response()
}

fn now_ms() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}

async fn handle(
    State(s): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let bearer = format!("Bearer {}", s.token);
    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(bearer.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let query: Vec<(String, String)> = uri
        .query()
        .map(|q| {
            reqwest::Url::parse(&format!("http://q/?{q}"))
                .map(|u| u.query_pairs().into_owned().collect())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let body: Value = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        }
    };
    let path = uri.path();
    let (admin, rest) = if let Some(rest) = path.strip_prefix("/admin/realms/fake/") {
        (true, rest)
    } else if let Some(rest) = path.strip_prefix("/resource/") {
        (false, rest)
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut realm = s.realm();
    let call = format!("{method} {rest}");
    realm.calls.push(call.clone());
    let occurrence = realm.count(&call);
    if let Some(index) = realm
        .failures
        .iter()
        .position(|(c, n)| *c == call && *n == occurrence)
    {
        realm.failures.remove(index);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if admin {
        admin_call(&mut realm, &method, &segments, &query, body)
    } else {
        resource_call(&mut realm, &method, &segments, body)
    }
}

fn role(name: &str) -> Value {
    json!({"id": format!("role-{name}"), "name": name, "composite": false, "clientRole": false})
}

#[allow(
    clippy::too_many_lines,
    reason = "one match arm per stood-in admin endpoint"
)]
fn admin_call(
    realm: &mut Realm,
    method: &Method,
    segments: &[&str],
    query: &[(String, String)],
    body: Value,
) -> Response {
    let param = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    match (method.as_str(), segments) {
        ("GET", ["users"]) => {
            let wanted = param("username").unwrap_or_default().to_lowercase();
            let users: Vec<Value> = realm
                .users
                .values()
                .filter(|u| u["username"].as_str() == Some(wanted.as_str()))
                .cloned()
                .collect();
            Json(users).into_response()
        }
        ("POST", ["users"]) => {
            let Some(username) = body["username"].as_str().map(str::to_lowercase) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if realm.user_named(&username).is_some() {
                return StatusCode::CONFLICT.into_response();
            }
            let id = Uuid::new_v4().to_string();
            let mut user = body;
            user["id"] = json!(id);
            user["username"] = json!(username);
            user["createdTimestamp"] = json!(now_ms());
            realm.users.insert(id.clone(), user);
            realm.roles.insert(id.clone(), BTreeSet::new());
            StatusCode::CREATED.into_response()
        }
        (_, ["users", id, ..]) if !realm.users.contains_key(*id) => {
            StatusCode::NOT_FOUND.into_response()
        }
        ("GET", ["users", id]) => Json(realm.users[*id].clone()).into_response(),
        ("PUT", ["users", id]) => {
            let Some(user) = realm.users.get_mut(*id) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let created = user["createdTimestamp"].clone();
            *user = body;
            user["id"] = json!(id);
            user["createdTimestamp"] = created;
            StatusCode::NO_CONTENT.into_response()
        }
        ("GET", ["users", id, "role-mappings", "realm"]) => {
            let assigned = realm.roles.get(*id).cloned().unwrap_or_default();
            Json(assigned.iter().map(|r| role(r)).collect::<Vec<_>>()).into_response()
        }
        ("GET", ["users", id, "role-mappings", "realm", "available"]) => {
            let assigned = realm.roles.get(*id).cloned().unwrap_or_default();
            Json(
                REALM_ROLES
                    .iter()
                    .filter(|r| !assigned.contains(**r))
                    .map(|r| role(r))
                    .collect::<Vec<_>>(),
            )
            .into_response()
        }
        (verb @ ("POST" | "DELETE"), ["users", id, "role-mappings", "realm"]) => {
            let Some(names) = body.as_array().map(|roles| {
                roles
                    .iter()
                    .filter_map(|r| r["name"].as_str())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            }) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if names.iter().any(|n| !REALM_ROLES.contains(&n.as_str())) {
                return StatusCode::NOT_FOUND.into_response();
            }
            let assigned = realm.roles.entry((*id).to_owned()).or_default();
            for name in names {
                if verb == "POST" {
                    assigned.insert(name);
                } else {
                    assigned.remove(&name);
                }
            }
            StatusCode::NO_CONTENT.into_response()
        }
        ("POST", ["users", _, "logout"]) => StatusCode::NO_CONTENT.into_response(),
        ("GET", ["users", id, "consents"]) => Json(
            realm
                .consents
                .get(*id)
                .into_iter()
                .flatten()
                .map(|c| json!({"clientId": c, "grantedClientScopes": []}))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        ("DELETE", ["users", id, "consents", client]) => {
            if realm
                .consents
                .get_mut(*id)
                .is_some_and(|c| c.remove(*client))
            {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        ("PUT", ["users", id, "execute-actions-email"]) => {
            realm
                .action_emails
                .push(((*id).to_owned(), param("lifespan"), body));
            StatusCode::NO_CONTENT.into_response()
        }
        ("PUT", ["users", id, "reset-password"]) => {
            realm.passwords.push(((*id).to_owned(), body));
            StatusCode::NO_CONTENT.into_response()
        }
        ("GET", ["events"]) => {
            realm.event_queries.push(query.to_vec());
            let types: BTreeSet<&str> = query
                .iter()
                .filter(|(k, _)| k == "type")
                .map(|(_, v)| v.as_str())
                .collect();
            let from = param("dateFrom")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let first = param("first")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let max = param("max")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100);
            let mut events: Vec<Value> = realm
                .events
                .iter()
                .filter(|e| e["time"].as_i64().is_some_and(|t| t >= from))
                .filter(|e| {
                    types.is_empty() || e["type"].as_str().is_some_and(|t| types.contains(t))
                })
                .cloned()
                .collect();
            events.sort_by_key(|e| std::cmp::Reverse(e["time"].as_i64()));
            Json(events.into_iter().skip(first).take(max).collect::<Vec<_>>()).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn resource_call(realm: &mut Realm, method: &Method, segments: &[&str], body: Value) -> Response {
    match (method.as_str(), segments) {
        ("POST", ["internal", "v1", "subjects", "offboard"]) => {
            realm.offboarded.push(body);
            Json(json!({})).into_response()
        }
        ("POST", ["internal", "v1", "projects", project, "purge"]) => {
            let Ok(project) = project.parse::<Uuid>() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            realm.purges.push(project);
            let Some((status, remaining)) = realm.purge_replies.pop_front() else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            let completed = (status == "succeeded").then_some("2026-11-23T00:00:01.000Z");
            Json(json!({
                "projectId": project, "operationId": Uuid::now_v7(), "status": status,
                "statusUrl": format!("/internal/v1/projects/{project}/purge"),
                "remainingResources": remaining, "remainingArtifacts": 0,
                "requestedAt": "2026-11-23T00:00:00.000Z", "completedAt": completed,
            }))
            .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
