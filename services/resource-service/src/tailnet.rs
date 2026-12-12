use crate::attached_network;
use crate::identity::Actor;
use crate::settings::AccessSettings;
use crate::worker::Worker;
use crate::Error;
pub mod sidecar;
use base64::Engine as _;
use contracts::platform::{AccessSubjectRef, ListQuery, Page, PagePosition};
use contracts::resource::{
    TailnetDevice, TailnetDeviceList, TailnetDnsRecord, TailnetFlowBatch, TailnetFlowRecord,
};
use http::HeaderMap;
use axum::{Extension, Json, extract::{Query, State}};
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::ByteString;
use kube::api::{Patch, PatchParams, PostParams};
use kube::Api;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

// Headscale 0.29 policy usernames must contain "@" (ErrInvalidUsername).
const ROUTER_USER: &str = "lw-router@labweaver.internal";
const ROUTER_TAG: &str = "tag:lw-router";
const PLACEHOLDER: &str = "pending-resource-tailnet-loop";
const ADMIN_GROUP: &str = "group:lw-platform-admin";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HsUser {
    id: String,
    name: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HsNode {
    id: String,
    name: String,
    #[serde(default)]
    ip_addresses: Vec<String>,
    #[serde(default)]
    user: Option<HsUser>,
    #[serde(default)]
    last_seen: Option<String>,
}
#[derive(Debug, Deserialize)]
struct NodePage {
    #[serde(default)]
    nodes: Vec<HsNode>,
}
#[derive(Debug, Deserialize)]
struct UserPage {
    #[serde(default)]
    users: Vec<HsUser>,
}
#[derive(Debug, Deserialize)]
struct CreatedUser {
    user: HsUser,
}
#[derive(Debug, Deserialize)]
struct CreatedPreAuthKey {
    #[serde(rename = "preAuthKey")]
    pre_auth_key: PreAuthKey,
}
#[derive(Debug, Deserialize)]
struct PreAuthKey {
    key: String,
}
#[derive(Debug, Deserialize)]
struct KeyPage {
    #[serde(default, rename = "apiKeys")]
    api_keys: Vec<ApiKey>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKey {
    id: String,
    prefix: String,
    #[serde(default)]
    created_at: Option<String>,
}
#[derive(Debug, Deserialize)]
struct CreatedApiKey {
    #[serde(rename = "apiKey")]
    api_key: String,
}

struct Headscale<'a> {
    http: &'a reqwest::Client,
    base: url::Url,
    key: String,
}
impl<'a> Headscale<'a> {
    fn new(http: &'a reqwest::Client, base: &url::Url, key: String) -> Result<Self, Error> {
        let mut base = base.clone();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self { http, base, key })
    }
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<reqwest::Response, Error> {
        let target = self
            .base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Headscale API URL"))?;
        let mut request = self
            .http
            .request(method, target)
            .bearer_auth(&self.key)
            .timeout(Duration::from_secs(20));
        if let Some(body) = body {
            request = request.json(&body);
        }
        request
            .send()
            .await
            .map_err(|_| Error::unavailable("Headscale API unavailable"))
    }
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, Error> {
        let response = self.request(method, path, body).await?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            tracing::warn!(
                event = "resource.tailnet.headscale_error",
                status,
                path
            );
            return Err(Error::unavailable(format!(
                "Headscale API returned HTTP {status}"
            )));
        }
        response
            .json()
            .await
            .map_err(|_| Error::unavailable("Headscale API returned an invalid payload"))
    }
    async fn nodes(&self) -> Result<Vec<HsNode>, Error> {
        Ok(self
            .json::<NodePage>(reqwest::Method::GET, "node", None)
            .await?
            .nodes)
    }
    async fn delete_node(&self, id: &str) -> Result<(), Error> {
        let response = self
            .request(
                reqwest::Method::DELETE,
                &format!("node/{id}"),
                None,
            )
            .await?;
        if !response.status().is_success() && response.status().as_u16() != 404 {
            return Err(Error::unavailable("Headscale node deletion failed"));
        }
        Ok(())
    }
    async fn users(&self) -> Result<Vec<HsUser>, Error> {
        Ok(self
            .json::<UserPage>(reqwest::Method::GET, "user", None)
            .await?
            .users)
    }
    async fn router_user(&self) -> Result<HsUser, Error> {
        if let Some(user) = self.users().await?.into_iter().find(|u| u.name == ROUTER_USER) {
            return Ok(user);
        }
        Ok(self
            .json::<CreatedUser>(
                reqwest::Method::POST,
                "user",
                Some(json!({"name": ROUTER_USER})),
            )
            .await?
            .user)
    }
    async fn preauth_key(&self, user: &str) -> Result<String, Error> {
        let expiration = (time::OffsetDateTime::now_utc() + time::Duration::days(365))
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::invalid("Invalid preauth expiration"))?;
        Ok(self
            .json::<CreatedPreAuthKey>(
                reqwest::Method::POST,
                "preauthkey",
                Some(json!({
                    "user": user,
                    "reusable": true,
                    "ephemeral": false,
                    "expiration": expiration,
                    "aclTags": [ROUTER_TAG]
                })),
            )
            .await?
            .pre_auth_key
            .key)
    }
    async fn set_policy(&self, policy: &Value) -> Result<(), Error> {
        let text = serde_json::to_string(policy)?;
        let response = self
            .request(
                reqwest::Method::PUT,
                "policy",
                Some(json!({"policy": text})),
            )
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let body = body.chars().take(400).collect::<String>();
            return Err(Error::unavailable(format!(
                "Headscale policy update returned HTTP {status}: {body}"
            )));
        }
        Ok(())
    }
    async fn api_keys(&self) -> Result<Vec<ApiKey>, Error> {
        Ok(self
            .json::<KeyPage>(reqwest::Method::GET, "apikey", None)
            .await?
            .api_keys)
    }
    async fn create_api_key(&self, days: u64) -> Result<String, Error> {
        let expiration = (time::OffsetDateTime::now_utc() + time::Duration::days(days as i64))
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::invalid("Invalid API key expiration"))?;
        Ok(self
            .json::<CreatedApiKey>(
                reqwest::Method::POST,
                "apikey",
                Some(json!({"expiration": expiration})),
            )
            .await?
            .api_key)
    }
    async fn delete_api_key(&self, prefix: &str) -> Result<(), Error> {
        let response = self
            .request(
                reqwest::Method::DELETE,
                &format!("apikey/{prefix}"),
                None,
            )
            .await?;
        if !response.status().is_success() {
            return Err(Error::unavailable("Headscale API key deletion failed"));
        }
        Ok(())
    }
}
fn api_key_prefix(key: &str) -> String {
    if let Some(rest) = key.strip_prefix("hskey-api-") {
        let prefix = rest.split('-').next().unwrap_or_default();
        return format!("hskey-api-{prefix}-***");
    }
    format!("{}***", key.chars().take(7).collect::<String>())
}
fn api_key_id(key: &str) -> String {
    if let Some(rest) = key.strip_prefix("hskey-api-") {
        rest.split('-').next().unwrap_or_default().to_owned()
    } else {
        key.chars().take(7).collect()
    }
}
fn read_api_key(access: &AccessSettings) -> Result<String, Error> {
    let key = crate::settings::read_secret(&access.headscale_api_key_secret_ref)
        .map_err(|_| Error::unavailable("Headscale API key is unreadable"))?;
    if key.is_empty() || key.starts_with("pending-") {
        return Err(Error::unavailable("Headscale API key is not configured"));
    }
    Ok(key)
}
static KEY_MISSING_LOGGED: AtomicBool = AtomicBool::new(false);
fn note_missing(message: &str) {
    if !KEY_MISSING_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::warn!(event = "resource.tailnet.unconfigured", detail = message);
    }
}
/// The leader loop entry point: policy, nodes, router key and API key rotation.
pub async fn tick(worker: &Worker) -> Result<(), Error> {
    let Some(access) = &worker.platform.access else {
        return Ok(());
    };
    let key = match read_api_key(access) {
        Ok(key) => key,
        Err(error) => {
            note_missing(&error.detail);
            return Ok(());
        }
    };
    KEY_MISSING_LOGGED.store(false, Ordering::Relaxed);
    let headscale = Headscale::new(&worker.outbound_http, &access.headscale_api, key.clone())?;
    let snapshot = access_snapshot(worker).await?;
    apply_metadata(&worker.store.pool, &snapshot).await?;
    let nodes = headscale.nodes().await?;
    sync_nodes(&worker.store.pool, &headscale, &nodes).await?;
    let router = headscale.router_user().await?;
    ensure_router_key(worker, access, &headscale, &router).await?;
    set_policy(
        &worker.store.pool,
        &headscale,
        access,
        &snapshot.platform_admins,
    )
    .await?;
    rotate_api_key(worker, access, &headscale, &key).await?;
    ensure_partitions(&worker.store.pool).await?;
    Ok(())
}
async fn access_snapshot(worker: &Worker) -> Result<contracts::platform::AccessSnapshot, Error> {
    let mut target = worker
        .supervisor_base
        .join("/internal/v1/access-snapshot")
        .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
    target.query_pairs_mut().append_pair("since", "0");
    let mut headers = HeaderMap::new();
    worker
        .outbound_tokens
        .bearer_auth_for(
            &mut headers,
            "labweaver-supervisor",
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
    let response = worker
        .outbound_http
        .get(target)
        .headers(headers)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Error::unavailable("Supervisor access snapshot unavailable"));
    }
    Ok(response.json().await?)
}
async fn apply_metadata(
    pool: &PgPool,
    snapshot: &contracts::platform::AccessSnapshot,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    for project in &snapshot.projects {
        if project.deleted {
            continue;
        }
        if let Some(label) = &project.dns_label {
            sqlx::query("UPDATE resource.access_projects SET dns_label=$2 WHERE project_id=$1")
                .bind(project.project_id.as_uuid())
                .bind(label)
                .execute(&mut *tx)
                .await?;
        }
    }
    for subject in &snapshot.subjects {
        if let Some(username) = &subject.username {
            sqlx::query(
                "UPDATE resource.access_subjects SET username=$3 WHERE issuer=$1 AND subject_id=$2",
            )
            .bind(&subject.issuer)
            .bind(&subject.subject_id)
            .bind(username)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
async fn sync_nodes(pool: &PgPool, headscale: &Headscale<'_>, nodes: &[HsNode]) -> Result<(), Error> {
    let rows = sqlx::query("SELECT issuer,subject_id,username FROM resource.access_subjects")
        .fetch_all(pool)
        .await?;
    let mut by_name: HashMap<String, (String, String)> = HashMap::new();
    for row in &rows {
        let issuer: String = row.try_get("issuer")?;
        let subject: String = row.try_get("subject_id")?;
        if let Some(username) = row.try_get::<Option<String>, _>("username")? {
            by_name.insert(username, (issuer.clone(), subject.clone()));
        }
        by_name.insert(subject.clone(), (issuer, subject));
    }
    let mut remote = Vec::with_capacity(nodes.len());
    for node in nodes {
        remote.push(node.id.clone());
        let Some(ip) = node
            .ip_addresses
            .iter()
            .find_map(|ip| ip.parse::<std::net::IpAddr>().ok().filter(|ip| ip.is_ipv4()))
        else {
            continue;
        };
        let (issuer, subject) = node
            .user
            .as_ref()
            .and_then(|user| by_name.get(&user.name).cloned())
            .unwrap_or_default();
        let last_seen = node
            .last_seen
            .as_deref()
            .and_then(|value| {
                time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                    .ok()
            })
            .unwrap_or_else(time::OffsetDateTime::now_utc);
        sqlx::query(
            "INSERT INTO resource.tailnet_nodes(node_id,ip,issuer,subject,hostname,last_seen) VALUES($1,$2::text::inet,$3,$4,$5,$6) \
             ON CONFLICT(node_id) DO UPDATE SET ip=EXCLUDED.ip,issuer=EXCLUDED.issuer,subject=EXCLUDED.subject,hostname=EXCLUDED.hostname,last_seen=EXCLUDED.last_seen",
        )
        .bind(&node.id)
        .bind(ip.to_string())
        .bind(&issuer)
        .bind(&subject)
        .bind(&node.name)
        .bind(last_seen)
        .execute(pool)
        .await?;
    }
    if !remote.is_empty() {
        sqlx::query("DELETE FROM resource.tailnet_nodes WHERE node_id <> ALL($1)")
            .bind(&remote)
            .execute(pool)
            .await?;
    }
    let disabled: Vec<String> = sqlx::query_scalar(
        "SELECT n.node_id FROM resource.tailnet_nodes n JOIN resource.access_subjects s ON s.issuer=n.issuer AND s.subject_id=n.subject WHERE s.account_status='disabled'",
    )
    .fetch_all(pool)
    .await?;
    for node in disabled {
        headscale.delete_node(&node).await?;
        sqlx::query("DELETE FROM resource.tailnet_nodes WHERE node_id=$1")
            .bind(&node)
            .execute(pool)
            .await?;
    }
    Ok(())
}
async fn ensure_router_key(
    worker: &Worker,
    access: &AccessSettings,
    headscale: &Headscale<'_>,
    router: &HsUser,
) -> Result<(), Error> {
    let api: Api<Secret> = Api::namespaced(worker.kube.clone(), &access.vpn_namespace);
    let current = api
        .get_opt(&access.router_secret)
        .await
        .map_err(|_| Error::unavailable("Router preauth Secret is unreadable"))?
        .and_then(|secret| secret.data)
        .and_then(|data| data.get(&access.router_secret_key).cloned())
        .map(|value| String::from_utf8_lossy(&value.0).to_string());
    if current
        .as_deref()
        .is_some_and(|value| !value.is_empty() && value != PLACEHOLDER)
    {
        return Ok(());
    }
    let key = headscale.preauth_key(&router.id).await?;
    let data = BTreeMap::from([(
        access.router_secret_key.clone(),
        ByteString(key.into_bytes()),
    )]);
    match api.get_opt(&access.router_secret).await {
        Ok(Some(_)) => {
            api.patch(
                &access.router_secret,
                &PatchParams::default(),
                &Patch::Merge(json!({"data": data})),
            )
            .await
            .map_err(|_| Error::unavailable("Router preauth Secret update failed"))?;
        }
        Ok(None) => {
            api.create(
                &PostParams::default(),
                &Secret {
                    metadata: kube::core::ObjectMeta {
                        name: Some(access.router_secret.clone()),
                        namespace: Some(access.vpn_namespace.clone()),
                        ..Default::default()
                    },
                    data: Some(data),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| Error::unavailable("Router preauth Secret creation failed"))?;
        }
        Err(_) => return Err(Error::unavailable("Router preauth Secret is unreadable")),
    }
    tracing::info!(
        event = "resource.tailnet.router_key_installed",
        namespace = %access.vpn_namespace,
        secret = %access.router_secret
    );
    Ok(())
}
async fn set_policy(
    pool: &PgPool,
    headscale: &Headscale<'_>,
    access: &AccessSettings,
    admins: &[AccessSubjectRef],
) -> Result<(), Error> {
    let projects: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT project_id,cidr::text FROM resource.access_subnets ORDER BY project_id")
            .fetch_all(pool)
            .await?;
    let members: Vec<(Uuid, Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT m.project_id,s.username,s.email,m.subject_id FROM resource.access_members m \
         LEFT JOIN resource.access_subjects s ON s.issuer=m.issuer AND s.subject_id=m.subject_id",
    )
    .fetch_all(pool)
    .await?;
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (project, username, email, subject) in members {
        let group = format!("group:lw-{}", project.simple());
        // Headscale 0.29 names OIDC users by their email and requires policy
        // usernames to contain '@'; fall back to the display name only when
        // the snapshot has no address yet.
        let mut name = email.or(username).unwrap_or(subject);
        // Headscale 0.29's policy parser rejects usernames without '@'; the
        // router account is created without an address, so qualify it.
        if !name.contains('@') {
            name.push('@');
        }
        groups.entry(group).or_default().push(name);
    }
    let admin_names: Vec<String> = if admins.is_empty() {
        Vec::new()
    } else {
        let mut names = Vec::new();
        for admin in admins {
            let name = sqlx::query_scalar::<_, Option<String>>(
                "SELECT email FROM resource.access_subjects WHERE issuer=$1 AND subject_id=$2",
            )
            .bind(&admin.issuer)
            .bind(&admin.subject_id)
            .fetch_optional(pool)
            .await?
            .flatten()
            .unwrap_or_else(|| admin.subject_id.clone());
            names.push(name);
        }
        names
    };
    groups.insert(ADMIN_GROUP.into(), admin_names);
    for members in groups.values_mut() {
        members.sort();
        members.dedup();
    }
    let mut grants = Vec::new();
    for (project, cidr) in &projects {
        grants.push(json!({
            "src": [format!("group:lw-{}", project.simple())],
            "dst": [cidr.to_string()],
            "ip": ["*"]
        }));
    }
    grants.push(json!({
        "src": [ADMIN_GROUP],
        "dst": [access.network.clone()],
        "ip": ["*"]
    }));
    let tag_owners = json!({ROUTER_TAG: [ROUTER_USER]});
    let mut routes = serde_json::Map::new();
    routes.insert(access.network.clone(), json!([ROUTER_TAG]));
    let policy = json!({
        "groups": groups,
        "tagOwners": tag_owners,
        "autoApprovers": {"routes": routes},
        "grants": grants
    });
    headscale.set_policy(&policy).await
}
async fn rotate_api_key(
    worker: &Worker,
    access: &AccessSettings,
    headscale: &Headscale<'_>,
    key: &str,
) -> Result<(), Error> {
    let prefix = api_key_prefix(key);
    let Some(current) = headscale
        .api_keys()
        .await?
        .into_iter()
        .find(|candidate| candidate.prefix == prefix)
    else {
        tracing::warn!(
            event = "resource.tailnet.api_key_rotation_skipped",
            detail = "the configured API key is not listed by Headscale"
        );
        return Ok(());
    };
    let created = current
        .created_at
        .as_deref()
        .and_then(|value| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
        });
    let age = created.map(|created| time::OffsetDateTime::now_utc() - created);
    if age.is_none_or(|age| age.whole_days() < access.api_key_rotation_days as i64) {
        return Ok(());
    }
    let replacement = headscale
        .create_api_key(access.api_key_rotation_days)
        .await?;
    let api: Api<Secret> = Api::namespaced(worker.kube.clone(), &access.api_key_secret_namespace);
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(replacement.as_bytes());
    api.patch(
        &access.api_key_secret_name,
        &PatchParams::default(),
        &Patch::Merge(json!({"data": {access.api_key_secret_key.clone(): encoded}})),
    )
    .await
    .map_err(|_| Error::unavailable("Headscale API key Secret update failed"))?;
    if let Err(error) = headscale.delete_api_key(&api_key_id(key)).await {
        tracing::warn!(
            event = "resource.tailnet.api_key_delete_failed",
            diagnostic_code = error.code
        );
    }
    tracing::info!(
        event = "resource.tailnet.api_key_rotated",
        expiry_days = access.api_key_rotation_days,
        current = %current.id
    );
    Ok(())
}
static LAST_PARTITION_DROP: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
async fn ensure_partitions(pool: &PgPool) -> Result<(), Error> {
    sqlx::query("SELECT resource.ensure_tailnet_flow_partitions(2)")
        .execute(pool)
        .await?;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if now - LAST_PARTITION_DROP.load(Ordering::Relaxed) >= 86_400
        && LAST_PARTITION_DROP
            .compare_exchange(
                LAST_PARTITION_DROP.load(Ordering::Relaxed),
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    {
        sqlx::query("SELECT resource.drop_tailnet_flow_partitions(365)")
            .execute(pool)
            .await?;
    }
    Ok(())
}
pub async fn devices(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
) -> Result<TailnetDeviceList, Error> {
    let rows = sqlx::query(
        "SELECT node_id,host(ip) AS ip,issuer,subject,hostname,first_seen,last_seen FROM resource.tailnet_nodes WHERE issuer=$1 AND subject=$2 ORDER BY hostname,node_id",
    )
    .bind(issuer)
    .bind(subject)
    .fetch_all(pool)
    .await?;
    Ok(TailnetDeviceList {
        items: rows.iter().map(device_row).collect::<Result<_, _>>()?,
    })
}
pub async fn all_devices(pool: &PgPool) -> Result<TailnetDeviceList, Error> {
    let rows = sqlx::query(
        "SELECT node_id,host(ip) AS ip,issuer,subject,hostname,first_seen,last_seen FROM resource.tailnet_nodes ORDER BY hostname,node_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(TailnetDeviceList {
        items: rows.iter().map(device_row).collect::<Result<_, _>>()?,
    })
}
fn device_row(row: &sqlx::postgres::PgRow) -> Result<TailnetDevice, Error> {
    Ok(TailnetDevice {
        id: row.try_get("node_id")?,
        hostname: row.try_get("hostname")?,
        ip: row.try_get("ip")?,
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        first_seen: crate::timestamp(row.try_get("first_seen")?)?,
        last_seen: crate::timestamp(row.try_get("last_seen")?)?,
    })
}
pub async fn delete_device(
    worker: &Worker,
    actor: &Actor,
    id: &str,
    admin: bool,
) -> Result<(), Error> {
    let Some(access) = &worker.platform.access else {
        return Err(Error::new(
            http::StatusCode::CONFLICT,
            "capability_unavailable",
            "The stage tailnet is not configured",
        ));
    };
    let owner: Option<(String, String)> = sqlx::query_as(
        "SELECT issuer,subject FROM resource.tailnet_nodes WHERE node_id=$1",
    )
    .bind(id)
    .fetch_optional(&worker.store.pool)
    .await?;
    let Some((issuer, subject)) = owner else {
        return Err(Error::not_found());
    };
    if !admin && (issuer != actor.issuer || subject != actor.subject) {
        return Err(Error::not_found());
    }
    let key = read_api_key(access).map_err(|_| {
        Error::new(
            http::StatusCode::CONFLICT,
            "capability_unavailable",
            "The stage tailnet is not configured",
        )
    })?;
    let headscale = Headscale::new(&worker.outbound_http, &access.headscale_api, key)?;
    headscale.delete_node(id).await?;
    sqlx::query("DELETE FROM resource.tailnet_nodes WHERE node_id=$1")
        .bind(id)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
pub async fn dns_records(worker: &Worker) -> Result<Vec<TailnetDnsRecord>, Error> {
    let Some(access) = &worker.platform.access else {
        return Ok(Vec::new());
    };
    let rows = sqlx::query(
        "SELECT dns_name,host(ip) AS ip FROM resource.access_addresses ORDER BY dns_name",
    )
    .fetch_all(&worker.store.pool)
    .await?;
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("dns_name")?;
        let ip: String = row.try_get("ip")?;
        records.push(TailnetDnsRecord {
            name: format!("{name}.{}", access.base_domain),
            ip,
        });
    }
    Ok(records)
}
pub async fn record_flows(worker: &Worker, batch: &TailnetFlowBatch) -> Result<(), Error> {
    let Some(access) = &worker.platform.access else {
        return Ok(());
    };
    if batch.flows.len() > 500 {
        return Err(Error::invalid("At most 500 flows per batch"));
    }
    let mut tx = worker.store.pool.begin().await?;
    for flow in &batch.flows {
        if flow.proto.is_empty()
            || flow.proto.len() > 16
            || !flow.proto.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::invalid("Invalid flow protocol"));
        }
        let src: std::net::IpAddr = flow
            .src_ip
            .parse()
            .map_err(|_| Error::invalid("Invalid flow source"))?;
        let dst: std::net::IpAddr = flow
            .dst_ip
            .parse()
            .map_err(|_| Error::invalid("Invalid flow destination"))?;
        if !attached_network::contains("100.64.0.0/10", src)
            || !attached_network::contains(&access.network, dst)
        {
            return Err(Error::invalid("Flow leaves the access network policy"));
        }
        let node = sqlx::query("SELECT node_id,subject FROM resource.tailnet_nodes WHERE ip=$1::text::inet")
            .bind(src.to_string())
            .fetch_optional(&mut *tx)
            .await?;
        let address = sqlx::query("SELECT resource_id,project_id FROM resource.access_addresses WHERE ip=$1::text::inet")
            .bind(dst.to_string())
            .fetch_optional(&mut *tx)
            .await?;
        let (node_id, subject): (Option<String>, Option<String>) = match node {
            Some(row) => (row.try_get("node_id").ok(), row.try_get("subject").ok()),
            None => (None, None),
        };
        let (resource_id, project_id): (Option<Uuid>, Option<Uuid>) = match address {
            Some(row) => (row.try_get("resource_id").ok(), row.try_get("project_id").ok()),
            None => (None, None),
        };
        sqlx::query(
            "INSERT INTO resource.tailnet_flows(at,src_ip,node_id,subject,dst_ip,dst_port,proto,resource_id,project_id) VALUES($1,$2::text::inet,$3,$4,$5::text::inet,$6,$7,$8,$9)",
        )
        .bind(flow.at.get())
        .bind(src.to_string())
        .bind(&node_id)
        .bind(&subject)
        .bind(dst.to_string())
        .bind(i32::from(flow.dst_port))
        .bind(&flow.proto)
        .bind(resource_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
        if let Some(resource_id) = resource_id {
            sqlx::query(
                "INSERT INTO resource.activity(resource_id,last_flow_at) VALUES($1,$2) \
                 ON CONFLICT(resource_id) DO UPDATE SET last_flow_at=GREATEST(resource.activity.last_flow_at,$2)",
            )
            .bind(resource_id)
            .bind(flow.at.get())
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
async fn run_dns(
    client: sidecar::Client,
    path: std::path::PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        match client.request().await?.send().await {
            Ok(response) if response.status().is_success() => {
                match response.json::<Vec<TailnetDnsRecord>>().await {
                    Ok(records) => {
                        let headscale: Vec<Value> = records
                            .into_iter()
                            .map(|record| {
                                json!({"name": record.name, "type": "A", "value": record.ip})
                            })
                            .collect();
                        let body = serde_json::to_vec(&headscale)?;
                        let unchanged = std::fs::read(&path)
                            .map(|current| current == body)
                            .unwrap_or(false);
                        if !unchanged {
                            write_atomic(&path, &body)?;
                            tracing::info!(
                                event = "resource.tailnet.dns_records_written",
                                records = headscale.len()
                            );
                        }
                    }
                    Err(_) => tracing::warn!(event = "resource.tailnet.dns_records_invalid"),
                }
            }
            Ok(response) => tracing::warn!(
                event = "resource.tailnet.dns_records_fetch_failed",
                status = response.status().as_u16()
            ),
            Err(_) => tracing::warn!(event = "resource.tailnet.dns_records_fetch_failed"),
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
fn write_atomic(path: &std::path::Path, body: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let directory = path.parent().ok_or("dns records path has no parent")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(0o640))?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub async fn my_devices(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<TailnetDeviceList>, Error> {
    Ok(Json(
        devices(&s.store.pool, &actor.issuer, &actor.subject).await?,
    ))
}
pub async fn delete_my_device(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
    Extension(actor): Extension<Actor>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<http::StatusCode, Error> {
    delete_device(&s.worker, &actor, &id, false).await?;
    Ok(http::StatusCode::NO_CONTENT)
}
pub async fn admin_devices(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<TailnetDeviceList>, Error> {
    if !actor.admin {
        return Err(Error::forbidden());
    }
    Ok(Json(all_devices(&s.store.pool).await?))
}
pub async fn admin_flows(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<TailnetFlowRecord>>, Error> {
    if !actor.admin
        || actor.caller.is_none()
        || !actor.delegation.is_empty()
        || actor.service.as_ref().is_some_and(|id| !s.gateway_clients.contains(id))
    {
        return Err(Error::forbidden());
    }
    let limit = usize::from(query.limit().map_err(Error::invalid)?);
    let position = query.cursor.as_deref()
        .map(|value| s.worker.secrets.flow_position(value))
        .transpose()?;
    // A tuple bound rather than OFFSET or a nullable OR keeps deep pages
    // indexable even when PostgreSQL switches to a generic query plan.
    let rows = sqlx::query(
        "SELECT id,at,host(src_ip) AS src_ip,node_id,subject,host(dst_ip) AS dst_ip, \
         dst_port,proto,resource_id,project_id FROM resource.tailnet_flows \
         WHERE (at,id) < (COALESCE($1::timestamptz,'infinity'::timestamptz),$2::uuid) \
         ORDER BY at DESC,id DESC LIMIT $3",
    )
    .bind(position.as_ref().map(|p| p.created_at.get()))
    .bind(position.map(|p| p.id))
    .bind((limit + 1) as i64)
    .fetch_all(&s.store.pool)
    .await?;
    let next_cursor = if rows.len() > limit {
        let last = &rows[limit - 1];
        Some(s.worker.secrets.flow_cursor(PagePosition {
            created_at: crate::timestamp(last.try_get("at")?)?,
            id: last.try_get("id")?,
        })?)
    } else {
        None
    };
    let items = rows.into_iter().take(limit).map(|row| {
        Ok(TailnetFlowRecord {
            at: crate::timestamp(row.try_get("at")?)?,
            src_ip: row.try_get("src_ip")?,
            node_id: row.try_get("node_id")?,
            subject: row.try_get("subject")?,
            dst_ip: row.try_get("dst_ip")?,
            dst_port: u16::try_from(row.try_get::<i32, _>("dst_port")?)
                .map_err(|_| Error::invalid("Invalid stored destination port"))?,
            proto: row.try_get("proto")?,
            resource_id: row.try_get("resource_id")?,
            project_id: row.try_get("project_id")?,
        })
    }).collect::<Result<Vec<_>, Error>>()?;
    Ok(Json(Page { items, next_cursor }))
}
async fn internal_dns_records(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
) -> Result<Json<Vec<TailnetDnsRecord>>, Error> {
    Ok(Json(dns_records(&s.worker).await?))
}
async fn internal_flows(
    State(s): State<std::sync::Arc<crate::api::ApiState>>,
    Json(batch): Json<TailnetFlowBatch>,
) -> Result<http::StatusCode, Error> {
    record_flows(&s.worker, &batch).await?;
    Ok(http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod sidecar_tests {
    use super::*;

    #[test]
    fn dns_updates_replace_the_file_and_are_readable_by_the_shared_group() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("extra-records.json");
        write_atomic(&path, b"[]").unwrap();
        let before = std::fs::File::open(&path).unwrap();
        let records = br#"[{"name":"machine.project.internal","type":"A","value":"10.4.1.7"}]"#;
        write_atomic(&path, records).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), records);
        assert_eq!(before.metadata().unwrap().len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
    }
}
