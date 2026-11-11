//! Human CLI Device Authorization Grant and private native token storage.
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

/// User-facing authorization instructions. The device code is never logged.
#[derive(Deserialize)]
pub struct DeviceAuthorization {
    device_code: String,
    /// Code the user enters at the identity provider.
    pub user_code: String,
    /// Identity provider's HTTPS verification page.
    pub verification_uri: Url,
    /// Provider URL already containing the user code, if supplied.
    pub verification_uri_complete: Option<Url>,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}
const fn default_interval() -> u64 {
    5
}

/// Native short-lived token set; serialization is only for private storage.
#[derive(Serialize, Deserialize)]
pub struct NativeTokens {
    /// Current access token.
    pub access_token: String,
    /// Native provider refresh token, not a fixed platform credential.
    pub refresh_token: Option<String>,
    /// Lifetime returned by the identity provider.
    pub expires_in: u64,
    /// Standard token type, validated as Bearer.
    pub token_type: String,
}
#[derive(Deserialize)]
struct Discovery {
    issuer: Url,
    device_authorization_endpoint: Url,
    token_endpoint: Url,
}
/// Concrete public-client OAuth device flow for `labweaver-cli`.
pub struct DeviceClient {
    http: reqwest::Client,
    device_endpoint: Url,
    token_endpoint: Url,
}
impl DeviceClient {
    /// Uses the deployment CA client and rejects insecure or mismatched discovery.
    pub async fn discover(issuer: &Url, http: reqwest::Client) -> Result<Self, DeviceError> {
        require_https(issuer)?;
        let mut discovery = issuer.clone();
        discovery.set_path(&format!(
            "{}/.well-known/openid-configuration",
            issuer.path().trim_end_matches('/')
        ));
        let metadata: Discovery = http
            .get(discovery)
            .send()
            .await
            .map_err(|_| DeviceError::Provider)?
            .error_for_status()
            .map_err(|_| DeviceError::Provider)?
            .json()
            .await
            .map_err(|_| DeviceError::Provider)?;
        if metadata.issuer != *issuer {
            return Err(DeviceError::Provider);
        }
        require_https(&metadata.device_authorization_endpoint)?;
        require_https(&metadata.token_endpoint)?;
        Ok(Self {
            http,
            device_endpoint: metadata.device_authorization_endpoint,
            token_endpoint: metadata.token_endpoint,
        })
    }
    /// Begins a real provider authorization; the user must complete verification.
    pub async fn begin(&self) -> Result<DeviceAuthorization, DeviceError> {
        let authorization: DeviceAuthorization = self
            .http
            .post(self.device_endpoint.clone())
            .form(&[
                ("client_id", "labweaver-cli"),
                ("scope", "openid profile offline_access"),
            ])
            .send()
            .await
            .map_err(|_| DeviceError::Provider)?
            .error_for_status()
            .map_err(|_| DeviceError::Provider)?
            .json()
            .await
            .map_err(|_| DeviceError::Provider)?;
        require_https(&authorization.verification_uri)?;
        if let Some(url) = &authorization.verification_uri_complete {
            require_https(url)?;
        }
        Ok(authorization)
    }
    /// Polls only for this expiring grant, honoring `authorization_pending` and `slow_down`.
    pub async fn complete(
        &self,
        authorization: &DeviceAuthorization,
    ) -> Result<NativeTokens, DeviceError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(authorization.expires_in);
        let mut interval = Duration::from_secs(authorization.interval.max(1));
        loop {
            if tokio::time::Instant::now() + interval >= deadline {
                return Err(DeviceError::Expired);
            }
            tokio::time::sleep(interval).await;
            let response = self
                .http
                .post(self.token_endpoint.clone())
                .form(&[
                    ("client_id", "labweaver-cli"),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", authorization.device_code.as_str()),
                ])
                .send()
                .await
                .map_err(|_| DeviceError::Provider)?;
            if response.status().is_success() {
                return validate_tokens(response.json().await.map_err(|_| DeviceError::Provider)?);
            }
            let error: serde_json::Value =
                response.json().await.map_err(|_| DeviceError::Provider)?;
            match error["error"].as_str() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += Duration::from_secs(5),
                Some("expired_token") => return Err(DeviceError::Expired),
                Some("access_denied") => return Err(DeviceError::Denied),
                _ => return Err(DeviceError::Provider),
            }
        }
    }
    /// Refreshes native tokens using the same public client and provider.
    pub async fn refresh(&self, refresh_token: &str) -> Result<NativeTokens, DeviceError> {
        let response = self
            .http
            .post(self.token_endpoint.clone())
            .form(&[
                ("client_id", "labweaver-cli"),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await
            .map_err(|_| DeviceError::Provider)?
            .error_for_status()
            .map_err(|_| DeviceError::Provider)?;
        validate_tokens(response.json().await.map_err(|_| DeviceError::Provider)?)
    }
}
fn validate_tokens(tokens: NativeTokens) -> Result<NativeTokens, DeviceError> {
    if !tokens.token_type.eq_ignore_ascii_case("bearer")
        || tokens.access_token.is_empty()
        || tokens.expires_in == 0
    {
        Err(DeviceError::Provider)
    } else {
        Ok(tokens)
    }
}
fn require_https(url: &Url) -> Result<(), DeviceError> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        Err(DeviceError::Provider)
    } else {
        Ok(())
    }
}

/// Required XDG token location for the invoking local account.
pub fn token_file() -> Result<PathBuf, DeviceError> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or(DeviceError::Storage)?;
    Ok(root.join("labweaver/tokens.json"))
}
/// Atomically saves native tokens as mode 0600 in the private `LabWeaver` directory.
pub fn save_tokens(path: &Path, tokens: &NativeTokens) -> Result<(), DeviceError> {
    let directory = path.parent().ok_or(DeviceError::Storage)?;
    if !directory.exists() {
        std::fs::create_dir_all(directory).map_err(|_| DeviceError::Storage)?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| DeviceError::Storage)?;
    }
    let metadata = std::fs::symlink_metadata(directory).map_err(|_| DeviceError::Storage)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(DeviceError::Storage);
    }
    let temporary = directory.join(format!(".tokens-{}", uuid::Uuid::now_v7()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|_| DeviceError::Storage)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(tokens).map_err(|_| DeviceError::Storage)?)
            .map_err(|_| DeviceError::Storage)?;
        file.sync_all().map_err(|_| DeviceError::Storage)?;
        std::fs::rename(&temporary, path).map_err(|_| DeviceError::Storage)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}
/// Reads only a regular protected token file, never a shared/symlink credential.
pub fn load_tokens(path: &Path) -> Result<NativeTokens, DeviceError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| DeviceError::Storage)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(DeviceError::Storage);
    }
    validate_tokens(
        serde_json::from_slice(&std::fs::read(path).map_err(|_| DeviceError::Storage)?)
            .map_err(|_| DeviceError::Storage)?,
    )
}
/// Logout removes this account's native token file; it does not revoke other users.
pub fn logout(path: &Path) -> Result<(), DeviceError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DeviceError::Storage),
    }
}
/// Safe device-flow diagnostics never contain a token or provider body.
#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    /// Discovery or token exchange failed.
    #[error("OAuth provider request failed")]
    Provider,
    /// User rejected the grant.
    #[error("OAuth device grant denied")]
    Denied,
    /// Device authorization expired.
    #[error("OAuth device grant expired")]
    Expired,
    /// Local private-token storage was unavailable or insecure.
    #[error("OAuth private token storage unavailable")]
    Storage,
}
