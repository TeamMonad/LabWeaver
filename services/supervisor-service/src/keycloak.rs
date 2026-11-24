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
        // Never expose Keycloak response bodies, token errors or request headers;
        // the status alone tells a missing realm-management grant (403) from an outage.
        if !response.status().is_success() {
            let mut error = unavailable();
            error.upstream_status = Some(response.status().as_u16());
            return Err(error);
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

/// Realm user administration for accounts (requires `manage-users` and
/// `view-events` on the supervisor-admin service account).
impl KeycloakAdmin {
    fn relative(&self, path: &str, query: &[(&str, &str)]) -> Result<String, Error> {
        let mut url = self
            .admin_base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Keycloak admin URL"))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        url.as_str()
            .strip_prefix(self.admin_base.as_str())
            .map(str::to_owned)
            .ok_or_else(unavailable)
    }
    /// Like `request` but returns non-success responses to the caller.
    async fn send(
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
        if let Some(body) = body {
            request.json(body)
        } else {
            request
        }
        .send()
        .await
        .map_err(|_| unavailable())
    }
    async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        self.request(reqwest::Method::GET, path, None)
            .await?
            .json()
            .await
            .map_err(|_| unavailable())
    }
    pub async fn find_user(&self, username: &str) -> Result<Option<Value>, Error> {
        let path = self.relative(
            "users",
            &[
                ("username", username),
                ("exact", "true"),
                ("briefRepresentation", "false"),
            ],
        )?;
        let users: Vec<Value> = self.json(&path).await?;
        Ok(users
            .into_iter()
            .find(|u| u["username"].as_str() == Some(username)))
    }
    pub async fn get_user(&self, id: &str) -> Result<Value, Error> {
        self.json(&format!("users/{}", user_id(id)?)).await
    }
    /// Creates a realm user that must change its password at first login. A user
    /// that already existed before `not_before_ms` belongs to someone else.
    pub async fn create_user(
        &self,
        username: &str,
        display_name: &str,
        email: Option<&str>,
        not_before_ms: i64,
    ) -> Result<String, Error> {
        if let Some(existing) = self.find_user(username).await? {
            return adopt(&existing, not_before_ms);
        }
        let (first, last) = realm_names(display_name, username);
        let mut user = json!({
            "username": username, "enabled": true, "firstName": first,
            "requiredActions": ["UPDATE_PASSWORD"],
        });
        if let Some(last) = last {
            user["lastName"] = json!(last);
        }
        if let Some(email) = email {
            user["email"] = json!(email);
        }
        let response = self
            .send(reqwest::Method::POST, "users", Some(&user))
            .await?;
        if !(response.status().is_success() || response.status() == http::StatusCode::CONFLICT) {
            return Err(unavailable());
        }
        let created = self.find_user(username).await?.ok_or_else(unavailable)?;
        adopt(&created, not_before_ms)
    }
    /// Grants a realm role. The role is resolved from the user's available
    /// mappings, which `manage-users` may read (unlike `GET /roles/{name}`).
    pub async fn grant_realm_role(&self, id: &str, role: &str) -> Result<(), Error> {
        let id = user_id(id)?;
        let assigned: Vec<Value> = self
            .json(&format!("users/{id}/role-mappings/realm"))
            .await?;
        if assigned.iter().any(|r| r["name"].as_str() == Some(role)) {
            return Ok(());
        }
        let available: Vec<Value> = self
            .json(&format!("users/{id}/role-mappings/realm/available"))
            .await?;
        let representation = available
            .into_iter()
            .find(|r| r["name"].as_str() == Some(role))
            .ok_or_else(|| {
                Error::new(
                    http::StatusCode::SERVICE_UNAVAILABLE,
                    "capability_unavailable",
                    format!("Realm role {role} is not configured"),
                )
            })?;
        self.request(
            reqwest::Method::POST,
            &format!("users/{id}/role-mappings/realm"),
            Some(&json!([representation])),
        )
        .await?;
        Ok(())
    }
    /// Removes a directly assigned realm role; absent is already done.
    pub async fn revoke_realm_role(&self, id: &str, role: &str) -> Result<(), Error> {
        let id = user_id(id)?;
        let assigned: Vec<Value> = self
            .json(&format!("users/{id}/role-mappings/realm"))
            .await?;
        let Some(representation) = assigned
            .into_iter()
            .find(|r| r["name"].as_str() == Some(role))
        else {
            return Ok(());
        };
        self.request(
            reqwest::Method::DELETE,
            &format!("users/{id}/role-mappings/realm"),
            Some(&json!([representation])),
        )
        .await?;
        Ok(())
    }
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), Error> {
        let path = format!("users/{}", user_id(id)?);
        let response = self.send(reqwest::Method::GET, &path, None).await?;
        if response.status() == http::StatusCode::NOT_FOUND && !enabled {
            // A deleted realm user is already unable to sign in.
            return Ok(());
        }
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let mut user: Value = response.json().await.map_err(|_| unavailable())?;
        if user["enabled"].as_bool() == Some(enabled) {
            return Ok(());
        }
        user["enabled"] = json!(enabled);
        self.request(reqwest::Method::PUT, &path, Some(&user))
            .await?;
        Ok(())
    }
    /// Ends every browser session and revokes offline tokens of every client.
    pub async fn logout_everywhere(&self, id: &str) -> Result<(), Error> {
        let id = user_id(id)?;
        let response = self
            .send(reqwest::Method::POST, &format!("users/{id}/logout"), None)
            .await?;
        if response.status() == http::StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let consents: Vec<Value> = self.json(&format!("users/{id}/consents")).await?;
        for consent in consents {
            let Some(client) = consent["clientId"].as_str() else {
                continue;
            };
            let path = format!("users/{id}/consents/{}", client_segment(client)?);
            let response = self.send(reqwest::Method::DELETE, &path, None).await?;
            if !(response.status().is_success() || response.status() == http::StatusCode::NOT_FOUND)
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
    /// Emails a 72-hour `UPDATE_PASSWORD` action link through the realm SMTP server.
    pub async fn send_password_email(&self, id: &str) -> Result<(), Error> {
        let path = self.relative(
            &format!("users/{}/execute-actions-email", user_id(id)?),
            &[("lifespan", "259200")],
        )?;
        self.request(
            reqwest::Method::PUT,
            &path,
            Some(&json!(["UPDATE_PASSWORD"])),
        )
        .await?;
        Ok(())
    }
    pub async fn set_temporary_password(&self, id: &str, password: &str) -> Result<(), Error> {
        self.request(
            reqwest::Method::PUT,
            &format!("users/{}/reset-password", user_id(id)?),
            Some(&json!({"type": "password", "value": password, "temporary": true})),
        )
        .await?;
        Ok(())
    }
    /// One page of login events at or after `from_ms`, newest first.
    pub async fn events(&self, from_ms: i64, first: u32) -> Result<Vec<Value>, Error> {
        let from = from_ms.to_string();
        let first = first.to_string();
        let path = self.relative(
            "events",
            &[
                ("type", "LOGIN"),
                ("type", "LOGIN_ERROR"),
                ("type", "LOGOUT"),
                ("type", "UPDATE_PASSWORD"),
                ("dateFrom", &from),
                ("first", &first),
                ("max", "500"),
            ],
        )?;
        self.json(&path).await
    }
}
fn adopt(user: &Value, not_before_ms: i64) -> Result<String, Error> {
    let created = user["createdTimestamp"].as_i64().unwrap_or(0);
    if created < not_before_ms {
        return Err(Error::conflict("The username already exists in the realm"));
    }
    user["id"]
        .as_str()
        .map(user_id)
        .transpose()?
        .map(str::to_owned)
        .ok_or_else(unavailable)
}
/// `firstName`/`lastName` for a display name: split at the first whitespace so
/// Keycloak's "first last" rendering reproduces it. Characters Keycloak's
/// `person-name-prohibited-characters` validator rejects are dropped (the platform
/// keeps the display name verbatim); an empty result falls back to the username.
fn realm_names(display_name: &str, username: &str) -> (String, Option<String>) {
    let allowed = |c: &char| !c.is_control() && !"<>&\"$%!#?§;*~/\\|^=[]{}()".contains(*c);
    let cleaned: String = display_name.chars().filter(allowed).collect();
    let mut parts = cleaned.trim().splitn(2, char::is_whitespace);
    let first = parts.next().filter(|p| !p.is_empty()).unwrap_or(username);
    let last = parts.next().map(str::trim).filter(|p| !p.is_empty());
    (first.to_owned(), last.map(str::to_owned))
}
fn user_id(id: &str) -> Result<&str, Error> {
    if !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(id)
    } else {
        Err(unavailable())
    }
}
fn client_segment(id: &str) -> Result<&str, Error> {
    if !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    {
        Ok(id)
    } else {
        Err(unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::realm_names;

    #[test]
    fn realm_names_reproduce_the_display_name_without_prohibited_characters() {
        let names = |display: &str| realm_names(display, "u2024001");
        assert_eq!(names("张三"), ("张三".to_owned(), None));
        assert_eq!(
            names("Alice  van Dyke"),
            ("Alice".to_owned(), Some("van Dyke".to_owned()))
        );
        assert_eq!(
            names("M8B 学生"),
            ("M8B".to_owned(), Some("学生".to_owned()))
        );
        assert_eq!(names("Bob (TA)"), ("Bob".to_owned(), Some("TA".to_owned())));
        assert_eq!(names("<$>"), ("u2024001".to_owned(), None));
    }
}
