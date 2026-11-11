//! Durable Keycloak administration. Network side effects never hold a business lock.
use crate::Error;
use auth::ServiceTokenClient;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct KeycloakAdmin {
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub admin_base: reqwest::Url,
    /// Provisioned mode 0700 outside the checkout; only filenames are returned.
    pub credential_directory: PathBuf,
    pub credential_keys: auth::KeyRing,
}
impl KeycloakAdmin {
    pub fn validate(&self) -> Result<(), Error> {
        if self.admin_base.scheme() != "https"
            || !self.admin_base.path().ends_with('/')
            || !self.admin_base.username().is_empty()
            || self.admin_base.password().is_some()
        {
            return Err(Error::invalid(
                "Keycloak admin base must be an HTTPS realm URL without credentials",
            ));
        }
        let metadata = std::fs::symlink_metadata(&self.credential_directory)
            .map_err(|_| Error::invalid("Protected credential directory is missing"))?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::invalid(
                "Credential directory must be a real mode 0700 directory",
            ));
        }
        Ok(())
    }
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, Error> {
        let url = self
            .admin_base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Keycloak admin URL"))?;
        let token = self
            .tokens
            .access_token()
            .await
            .map_err(|_| unavailable())?;
        let request = self
            .http
            .request(method, url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(30));
        let response = if let Some(body) = body {
            request.json(body)
        } else {
            request
        }
        .send()
        .await
        .map_err(|_| unavailable())?;
        // Never expose Keycloak response bodies, token errors or request headers.
        if !response.status().is_success() {
            return Err(unavailable());
        }
        Ok(response)
    }
    async fn find(&self, client_id: &str, consumer_id: Uuid) -> Result<Option<Value>, Error> {
        let mut url = self
            .admin_base
            .join("clients")
            .map_err(|_| Error::invalid("Invalid admin URL"))?;
        url.query_pairs_mut()
            .append_pair("clientId", client_id)
            .append_pair("search", "false");
        let relative = url
            .as_str()
            .strip_prefix(self.admin_base.as_str())
            .ok_or_else(unavailable)?;
        let clients: Vec<Value> = self
            .request(reqwest::Method::GET, relative, None)
            .await?
            .json()
            .await
            .map_err(|_| unavailable())?;
        let mut matched = clients
            .into_iter()
            .filter(|c| c["clientId"].as_str() == Some(client_id));
        let Some(client) = matched.next() else {
            return Ok(None);
        };
        if matched.next().is_some()
            || client["attributes"]["labweaver.consumerId"].as_str()
                != Some(consumer_id.to_string().as_str())
        {
            return Err(Error::conflict("OAuth client ID belongs to another owner"));
        }
        Ok(Some(client))
    }
    async fn apply(
        &self,
        operation_id: Uuid,
        consumer_id: Uuid,
        client_id: &str,
        kind: &str,
        settings: &Value,
    ) -> Result<(String, Option<PathBuf>), Error> {
        let existing = self.find(client_id, consumer_id).await?;
        if kind == "disable" && existing.is_none() {
            return Ok((String::new(), None));
        }
        let secret_path = self
            .credential_directory
            .join(format!("{consumer_id}-{operation_id}.json"));
        let needs_secret = matches!(kind, "create" | "rotate") || existing.is_none();
        let secret = if needs_secret {
            Some(load_or_create_secret(&secret_path, client_id)?)
        } else {
            None
        };
        let mut representation=existing.unwrap_or_else(||json!({
            "clientId":client_id,"protocol":"openid-connect","publicClient":false,
            "serviceAccountsEnabled":true,"standardFlowEnabled":false,"directAccessGrantsEnabled":false,
            "attributes":{"labweaver.consumerId":consumer_id.to_string()},
            "protocolMappers":[{"name":"labweaver-api-audience","protocol":"openid-connect","protocolMapper":"oidc-audience-mapper","config":{"included.client.audience":"labweaver-api","id.token.claim":"false","access.token.claim":"true"}}]
        }));
        // Never round-trip a provider's masked/existing secret during a settings update.
        representation
            .as_object_mut()
            .ok_or_else(unavailable)?
            .remove("secret");
        representation["enabled"] =
            json!(kind != "disable" && settings["enabled"].as_bool().unwrap_or(false));
        if let Some(secret) = &secret {
            representation["secret"] = json!(secret);
        }
        let keycloak_id = if let Some(id) = representation.get("id").and_then(Value::as_str) {
            if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(unavailable());
            }
            self.request(
                reqwest::Method::PUT,
                &format!("clients/{id}"),
                Some(&representation),
            )
            .await?;
            id.to_owned()
        } else {
            self.request(reqwest::Method::POST, "clients", Some(&representation))
                .await?;
            let client = self
                .find(client_id, consumer_id)
                .await?
                .ok_or_else(unavailable)?;
            client["id"].as_str().ok_or_else(unavailable)?.to_owned()
        };
        Ok((keycloak_id, needs_secret.then_some(secret_path)))
    }
    /// Claims at most one durable command; leases permit crash recovery without a held lock.
    pub async fn tick(&self, pool: &PgPool) -> Result<bool, Error> {
        let token = Uuid::now_v7();
        let row=sqlx::query("UPDATE platform.client_commands SET lease_token=$1,lease_until=now()+interval '120 seconds' WHERE operation_id=(SELECT operation_id FROM platform.client_commands WHERE completed_at IS NULL AND (lease_until IS NULL OR lease_until<now()) ORDER BY created_at,operation_id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING *").bind(token).fetch_optional(pool).await?;
        let Some(row) = row else { return Ok(false) };
        let operation_id: Uuid = row.try_get("operation_id")?;
        let consumer_id: Uuid = row.try_get("consumer_id")?;
        let kind: String = row.try_get("kind")?;
        let settings: Value = row.try_get("settings")?;
        sqlx::query("UPDATE platform.operations SET status='running',updated_at=now() WHERE operation_id=$1 AND status='accepted'").bind(operation_id).execute(pool).await?;
        let client_id: String = sqlx::query_scalar(
            "SELECT client_id FROM platform.service_clients WHERE consumer_id=$1",
        )
        .bind(consumer_id)
        .fetch_one(pool)
        .await?;
        let result = self
            .apply(operation_id, consumer_id, &client_id, &kind, &settings)
            .await;
        let mut tx = pool.begin().await?;
        if sqlx::query("SELECT operation_id FROM platform.client_commands WHERE operation_id=$1 AND lease_token=$2 FOR UPDATE").bind(operation_id).bind(token).fetch_optional(&mut *tx).await?.is_none(){return Ok(true)}
        let (status, body) = match result {
            Ok((keycloak_id, path)) => {
                let enabled = kind != "disable" && settings["enabled"].as_bool().unwrap_or(false);
                sqlx::query("UPDATE platform.service_clients SET keycloak_id=NULLIF($2,''),provisioning_state='ready',enabled=$3 WHERE consumer_id=$1").bind(consumer_id).bind(keycloak_id).bind(enabled).execute(&mut *tx).await?;
                if let Some(path) = &path {
                    let secret = read_secret(path, &client_id)?;
                    let encrypted = self
                        .credential_keys
                        .encrypt(secret.as_bytes(), operation_id.as_bytes())
                        .map_err(|_| unavailable())?;
                    sqlx::query("UPDATE platform.operations SET credential_ciphertext=$2,credential_key_id=$3 WHERE operation_id=$1 AND credential_delivered_at IS NULL")
                        .bind(operation_id).bind(encrypted.payload).bind(encrypted.key_id).execute(&mut *tx).await?;
                }
                (
                    "succeeded",
                    json!({"consumerId":consumer_id,"clientId":client_id,"credentialFile":path}),
                )
            }
            Err(error) => {
                sqlx::query("UPDATE platform.service_clients SET enabled=false,provisioning_state='failed' WHERE consumer_id=$1").bind(consumer_id).execute(&mut *tx).await?;
                (
                    "failed",
                    json!({"consumerId":consumer_id,"diagnosticCode":error.code,"detail":error.detail}),
                )
            }
        };
        sqlx::query("UPDATE platform.operations SET status=$2,result=$3,updated_at=now() WHERE operation_id=$1").bind(operation_id).bind(status).bind(&body).execute(&mut *tx).await?;
        sqlx::query("UPDATE platform.user_operations SET status=$2 WHERE source_service='supervisor' AND source_operation_id=$1").bind(operation_id).bind(status).execute(&mut *tx).await?;
        sqlx::query("UPDATE platform.client_commands SET completed_at=now(),lease_until=NULL WHERE operation_id=$1 AND lease_token=$2").bind(operation_id).bind(token).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
}
fn unavailable() -> Error {
    Error::new(
        http::StatusCode::SERVICE_UNAVAILABLE,
        "cluster_unavailable",
        "Keycloak administrative operation failed",
    )
}
fn load_or_create_secret(path: &Path, client_id: &str) -> Result<String, Error> {
    if path.exists() {
        return read_secret(path, client_id);
    }
    let directory = path.parent().ok_or_else(unavailable)?;
    let temporary = directory.join(format!(".{}", Uuid::now_v7()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|_| unavailable())?;
    let mut random = [0u8; 48];
    rand::rng().fill_bytes(&mut random);
    let secret = URL_SAFE_NO_PAD.encode(random);
    let payload = serde_json::to_vec(&json!({"clientId":client_id,"clientSecret":secret}))
        .map_err(|_| unavailable())?;
    let result = (|| {
        file.write_all(&payload).map_err(|_| unavailable())?;
        file.sync_all().map_err(|_| unavailable())?;
        match std::fs::hard_link(&temporary, path) {
            Ok(()) => Ok(secret),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_secret(path, client_id),
            Err(_) => Err(unavailable()),
        }
    })();
    std::fs::remove_file(temporary).map_err(|_| unavailable())?;
    result
}
fn read_secret(path: &Path, client_id: &str) -> Result<String, Error> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(unavailable());
    }
    let value: Value = serde_json::from_slice(&std::fs::read(path).map_err(|_| unavailable())?)
        .map_err(|_| unavailable())?;
    if value["clientId"].as_str() != Some(client_id) {
        return Err(unavailable());
    }
    value["clientSecret"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(unavailable)
}
