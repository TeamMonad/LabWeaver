
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use async_trait::async_trait;
use aws_config::BehaviorVersion;
use aws_credential_types::Credentials;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{Builder as S3ConfigBuilder, Region};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use contracts::{ArtifactId, ArtifactRef, UtcTimestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;
mod stream;
pub use stream::VerifiedObjectFile;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3StoreConfig {
    pub binding: String,
    pub endpoint: Url,
    #[serde(default)]
    pub presign_endpoint: Option<Url>,
    pub bucket: String,
    pub region: String,
    pub object_prefix: String,
    pub upload_ttl_seconds: u64,
    pub max_object_bytes: u64,
    pub force_path_style: bool,
    #[serde(default)]
    pub ca_bundle_file: Option<String>,
}
impl S3StoreConfig {
    pub fn validate(&self) -> Result<(), ObjectStoreError> {
        if self.presign_endpoint.as_ref().is_some_and(|url| {
            url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
        }) {
            return Err(ObjectStoreError::ConfigurationInvalid);
        }
        if self.binding.trim().is_empty()
            || self.bucket.trim().is_empty()
            || self.region.trim().is_empty()
            || self.object_prefix.trim_matches('/').is_empty()
            || self.upload_ttl_seconds == 0
            || self.upload_ttl_seconds > 14_400
            || self.max_object_bytes == 0
            || self.endpoint.scheme() != "https"
            || self.endpoint.host_str().is_none()
        {
            return Err(ObjectStoreError::ConfigurationInvalid);
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct S3Credential {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}
impl std::fmt::Debug for S3Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("S3Credential([REDACTED])")
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresignedUpload {
    pub url: String,
    pub required_headers: BTreeMap<String, String>,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresignedDownload {
    pub url: String,
    pub required_headers: BTreeMap<String, String>,
    pub expires_at: UtcTimestamp,
}
#[async_trait]
pub trait ImmutableObjectStore: Send + Sync {
    fn binding(&self) -> &str;
    async fn read_verified_file(&self, key: &str, expected: &ArtifactRef) -> Result<VerifiedObjectFile, ObjectStoreError>;
    async fn list_key_versions(&self, _key: &str) -> Result<Vec<String>, ObjectStoreError> {
        Ok(Vec::new())
    }
    async fn delete_orphan(&self, key: &str, version: &str) -> Result<(), ObjectStoreError>;
}
#[derive(Clone, Debug)]
pub struct S3ImmutableObjectStore {
    config: S3StoreConfig,
    client: Client,
    signer: Client,
}
impl S3ImmutableObjectStore {
    pub async fn new(
        config: S3StoreConfig,
        credential: S3Credential,
    ) -> Result<Self, ObjectStoreError> {
        config.validate()?;
        Self::build(config, credential).await
    }
    async fn build(
        config: S3StoreConfig,
        credential: S3Credential,
    ) -> Result<Self, ObjectStoreError> {
        if credential.access_key_id.trim().is_empty() || credential.secret_access_key.is_empty() {
            return Err(ObjectStoreError::ConfigurationInvalid);
        }
        let credentials = Credentials::new(
            credential.access_key_id,
            credential.secret_access_key,
            credential.session_token,
            None,
            "labweaver-secret-locator",
        );
        let mut loader = aws_config::defaults(BehaviorVersion::latest())
            .region(Region::new(config.region.clone()))
            .credentials_provider(credentials)
            .endpoint_url(config.endpoint.as_str());
        if let Some(ca_file) = config.ca_bundle_file.as_deref() {
            let ca_pem =
                std::fs::read(ca_file).map_err(|_| ObjectStoreError::ConfigurationInvalid)?;
            let certs: Result<Vec<_>, _> = rustls_pemfile::certs(&mut &ca_pem[..]).collect();
            let certs = certs.map_err(|_| ObjectStoreError::ConfigurationInvalid)?;
            let mut roots = rustls::RootCertStore::empty();
            for cert in certs {
                let c = rustls::Certificate(cert.as_ref().to_vec());
                roots
                    .add(&c)
                    .map_err(|_| ObjectStoreError::ConfigurationInvalid)?;
            }
            let tls_config = rustls::ClientConfig::builder()
                .with_safe_defaults()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let connector = hyper_rustls::HttpsConnectorBuilder::new()
                .with_tls_config(tls_config)
                .https_only()
                .enable_http1()
                .enable_http2()
                .build();
            let http_client =
                aws_smithy_runtime::client::http::hyper_014::HyperClientBuilder::new()
                    .build(connector);
            loader = loader.http_client(http_client);
        }
        let shared = loader.load().await;
        let service = S3ConfigBuilder::from(&shared)
            .force_path_style(config.force_path_style)
            .build();
        let native_roots_loaded = rustls_native_certs::load_native_certs()
            .map(|certs| certs.len())
            .map_err(|error| error.to_string());
        tracing::info!(
            event = "artifact_store.s3_client_ready",
            binding = %config.binding,
            endpoint = %config.endpoint,
            native_roots_loaded = ?native_roots_loaded,
        );
        let client = Client::from_conf(service);
        let signer = if let Some(endpoint) = &config.presign_endpoint {
            Client::from_conf(
                S3ConfigBuilder::from(&shared)
                    .force_path_style(config.force_path_style)
                    .endpoint_url(endpoint.as_str())
                    .build(),
            )
        } else {
            client.clone()
        };
        Ok(Self {
            config,
            client,
            signer,
        })
    }
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn binding(&self) -> &str {
        &self.config.binding
    }
    pub fn scoped_key(&self, suffix: &str) -> Result<String, ObjectStoreError> {
        let prefix = self.config.object_prefix.trim_matches('/');
        let suffix = suffix.trim_start_matches('/');
        let key = format!("{prefix}/{suffix}");
        self.validate_key(&key)?;
        Ok(key)
    }
    pub async fn presign_browser_download(
        &self,
        key: &str,
        version: &str,
        expected_size: u64,
        media_type: &str,
        now: UtcTimestamp,
    ) -> Result<PresignedDownload, ObjectStoreError> {
        self.sign_download(key, version, expected_size, media_type, now, true)
            .await
    }
    async fn sign_download(
        &self,
        key: &str,
        version: &str,
        expected_size: u64,
        media_type: &str,
        now: UtcTimestamp,
        browser: bool,
    ) -> Result<PresignedDownload, ObjectStoreError> {
        self.validate_key(key)?;
        if version.trim().is_empty()
            || expected_size > self.config.max_object_bytes
            || media_type.trim().is_empty()
            || media_type.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        let seconds = if browser {
            300
        } else {
            self.config.upload_ttl_seconds
        };
        let expires = Duration::from_secs(seconds);
        let client = if browser { &self.signer } else { &self.client };
        let request = client
            .get_object()
            .bucket(&self.config.bucket)
            .key(key)
            .version_id(version)
            .presigned(
                PresigningConfig::expires_in(expires)
                    .map_err(|_| ObjectStoreError::ConfigurationInvalid)?,
            )
            .await
            .map_err(|_| ObjectStoreError::SigningFailed)?;
        let required_headers = request
            .headers()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let ttl = time::Duration::seconds(
            i64::try_from(seconds).map_err(|_| ObjectStoreError::ConfigurationInvalid)?,
        );
        let expires_at = UtcTimestamp::from_utc(now.get() + ttl)
            .map_err(|_| ObjectStoreError::ConfigurationInvalid)?;
        Ok(PresignedDownload {
            url: request.uri().to_string(),
            required_headers,
            expires_at,
        })
    }
    #[must_use]
    pub const fn max_object_bytes(&self) -> u64 {
        self.config.max_object_bytes
    }
    pub async fn presign_browser_upload_exact(
        &self,
        key: &str,
        size_bytes: u64,
        media_type: &str,
        now: UtcTimestamp,
    ) -> Result<PresignedUpload, ObjectStoreError> {
        self.validate_key(key)?;
        if size_bytes == 0
            || size_bytes > self.config.max_object_bytes
            || media_type.trim().is_empty()
            || media_type.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        let ttl = self.config.upload_ttl_seconds;
        let request = self
            .signer
            .put_object()
            .bucket(&self.config.bucket)
            .key(key)
            .content_length(
                i64::try_from(size_bytes).map_err(|_| ObjectStoreError::ObjectIdentityInvalid)?,
            )
            .content_type(media_type)
            .if_none_match("*")
            .presigned(
                PresigningConfig::builder()
                    .start_time(system_time_from_utc(now)?)
                    .expires_in(Duration::from_secs(ttl))
                    .build()
                    .map_err(|_| ObjectStoreError::ConfigurationInvalid)?,
            )
            .await
            .map_err(|_| ObjectStoreError::SigningFailed)?;
        Ok(PresignedUpload {
            url: request.uri().to_string(),
            required_headers: request
                .headers()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            expires_at: expiry(now, ttl)?,
        })
    }
    pub async fn presign_transfer_download(
        &self,
        key: &str,
        version: &str,
        lifetime_seconds: u64,
        now: UtcTimestamp,
    ) -> Result<PresignedDownload, ObjectStoreError> {
        self.validate_key(key)?;
        if version.trim().is_empty() {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        let request = self
            .client
            .get_object()
            .bucket(&self.config.bucket)
            .key(key)
            .version_id(version)
            .presigned(transfer_presigning(now, lifetime_seconds)?)
            .await
            .map_err(|_| ObjectStoreError::SigningFailed)?;
        Ok(PresignedDownload {
            url: request.uri().to_string(),
            required_headers: request
                .headers()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            expires_at: expiry(now, lifetime_seconds)?,
        })
    }
    pub async fn presign_transfer_upload(
        &self,
        key: &str,
        lifetime_seconds: u64,
        now: UtcTimestamp,
    ) -> Result<PresignedUpload, ObjectStoreError> {
        self.validate_key(key)?;
        let request = self
            .client
            .put_object()
            .bucket(&self.config.bucket)
            .key(key)
            .presigned(transfer_presigning(now, lifetime_seconds)?)
            .await
            .map_err(|_| ObjectStoreError::SigningFailed)?;
        Ok(PresignedUpload {
            url: request.uri().to_string(),
            required_headers: request
                .headers()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            expires_at: expiry(now, lifetime_seconds)?,
        })
    }
    pub async fn head_current(&self, key: &str) -> Result<(String, u64, String), ObjectStoreError> {
        self.validate_key(key)?;
        let result = self
            .client
            .head_object()
            .bucket(&self.config.bucket)
            .key(key)
            .send()
            .await
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        let version = result
            .version_id()
            .filter(|v| !v.is_empty() && *v != "null")
            .ok_or(ObjectStoreError::VersioningRequired)?
            .to_owned();
        let size = result
            .content_length()
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(ObjectStoreError::ObjectIdentityInvalid)?;
        let media_type = result
            .content_type()
            .unwrap_or("binary/octet-stream")
            .to_owned();
        Ok((version, size, media_type))
    }
    pub async fn delete_all_versions(&self, key: &str) -> Result<(), ObjectStoreError> {
        for version in self.list_key_versions(key).await? {
            self.delete_orphan(key, &version).await?;
        }
        Ok(())
    }
    pub async fn put_versioned_file(
        &self,
        key: &str,
        path: &std::path::Path,
        size_bytes: u64,
        media_type: &str,
    ) -> Result<ArtifactRef, ObjectStoreError> {
        self.validate_key(key)?;
        if size_bytes > self.config.max_object_bytes || media_type.is_empty() {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        let body = ByteStream::from_path(path)
            .await
            .map_err(|_| ObjectStoreError::UploadFailed)?;
        let result = self
            .client
            .put_object()
            .bucket(&self.config.bucket)
            .key(key)
            .content_type(media_type)
            .content_length(
                i64::try_from(size_bytes).map_err(|_| ObjectStoreError::ObjectTooLarge)?,
            )
            .if_none_match("*")
            .body(body)
            .send()
            .await
            .map_err(|_| ObjectStoreError::UploadFailed)?;
        let version = result
            .version_id()
            .filter(|v| !v.is_empty() && *v != "null")
            .ok_or(ObjectStoreError::VersioningRequired)?;
        Ok(ArtifactRef {
            artifact_id: ArtifactId::new(),
            store_binding: self.config.binding.clone(),
            object_version: version.to_owned(),
            size_bytes,
            media_type: media_type.to_owned(),
        })
    }
    pub async fn current_version(&self, key: &str) -> Result<(String, u64), ObjectStoreError> {
        self.validate_key(key)?;
        let result = self
            .client
            .head_object()
            .bucket(&self.config.bucket)
            .key(key)
            .send()
            .await
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        let version = result
            .version_id()
            .filter(|v| !v.is_empty() && *v != "null")
            .ok_or(ObjectStoreError::VersioningRequired)?
            .to_owned();
        let size = u64::try_from(
            result
                .content_length()
                .ok_or(ObjectStoreError::ObjectIdentityInvalid)?,
        )
        .map_err(|_| ObjectStoreError::ObjectIdentityInvalid)?;
        Ok((version, size))
    }
    async fn stream_read_verified_file(
        &self,
        key: &str,
        expected: &ArtifactRef,
    ) -> Result<VerifiedObjectFile, ObjectStoreError> {
        self.validate_key(key)?;
        if expected.store_binding != self.config.binding
            || expected.object_version.trim().is_empty()
            || expected.size_bytes > self.config.max_object_bytes
            || expected.media_type.trim().is_empty()
            || expected
                .media_type
                .bytes()
                .any(|byte| byte.is_ascii_control())
        {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        let response = self
            .client
            .get_object()
            .bucket(&self.config.bucket)
            .key(key)
            .version_id(&expected.object_version)
            .send()
            .await
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        stream::response_to_tempfile(response, expected.clone(), self.config.max_object_bytes).await
    }
    fn validate_key(&self, key: &str) -> Result<(), ObjectStoreError> {
        let prefix = self.config.object_prefix.trim_matches('/');
        let in_prefix = key == prefix
            || key
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/'));
        if key.is_empty()
            || !in_prefix
            || key.contains("..")
            || key.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        Ok(())
    }
}
pub const MAX_TRANSFER_LIFETIME_SECONDS: u64 = 7_200;
fn transfer_presigning(
    now: UtcTimestamp,
    lifetime_seconds: u64,
) -> Result<PresigningConfig, ObjectStoreError> {
    if lifetime_seconds == 0 || lifetime_seconds > MAX_TRANSFER_LIFETIME_SECONDS {
        return Err(ObjectStoreError::ConfigurationInvalid);
    }
    PresigningConfig::builder()
        .start_time(system_time_from_utc(now)?)
        .expires_in(Duration::from_secs(lifetime_seconds))
        .build()
        .map_err(|_| ObjectStoreError::ConfigurationInvalid)
}
fn expiry(now: UtcTimestamp, seconds: u64) -> Result<UtcTimestamp, ObjectStoreError> {
    let ttl = time::Duration::seconds(
        i64::try_from(seconds).map_err(|_| ObjectStoreError::ConfigurationInvalid)?,
    );
    UtcTimestamp::from_utc(now.get() + ttl).map_err(|_| ObjectStoreError::ConfigurationInvalid)
}
fn system_time_from_utc(timestamp: UtcTimestamp) -> Result<SystemTime, ObjectStoreError> {
    let value = timestamp.get();
    let seconds = value.unix_timestamp();
    if seconds < 0 {
        return Err(ObjectStoreError::ConfigurationInvalid);
    }
    UNIX_EPOCH
        .checked_add(Duration::from_secs(
            u64::try_from(seconds).map_err(|_| ObjectStoreError::ConfigurationInvalid)?,
        ))
        .and_then(|time| time.checked_add(Duration::from_nanos(u64::from(value.nanosecond()))))
        .ok_or(ObjectStoreError::ConfigurationInvalid)
}
#[async_trait]
impl ImmutableObjectStore for S3ImmutableObjectStore {
    fn binding(&self) -> &str {
        self.config.binding.as_str()
    }
    async fn read_verified_file(
        &self,
        key: &str,
        expected: &ArtifactRef,
    ) -> Result<VerifiedObjectFile, ObjectStoreError> {
        self.stream_read_verified_file(key, expected).await
    }
    async fn list_key_versions(&self, key: &str) -> Result<Vec<String>, ObjectStoreError> {
        self.validate_key(key)?;
        let mut key_marker = None;
        let mut version_marker = None;
        let mut versions = std::collections::BTreeSet::new();
        loop {
            let page = self
                .client
                .list_object_versions()
                .bucket(&self.config.bucket)
                .prefix(key)
                .max_keys(1000)
                .set_key_marker(key_marker.clone())
                .set_version_id_marker(version_marker.clone())
                .send()
                .await
                .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
            for version in page.versions() {
                if version.key() == Some(key) {
                    let id = version
                        .version_id()
                        .filter(|id| !id.is_empty() && *id != "null")
                        .ok_or(ObjectStoreError::VersioningRequired)?;
                    versions.insert(id.to_owned());
                }
            }
            for marker in page.delete_markers() {
                if marker.key() == Some(key) {
                    let id = marker
                        .version_id()
                        .filter(|id| !id.is_empty() && *id != "null")
                        .ok_or(ObjectStoreError::VersioningRequired)?;
                    versions.insert(id.to_owned());
                }
            }
            if page.is_truncated() != Some(true) {
                break;
            }
            let next_key = page
                .next_key_marker()
                .ok_or(ObjectStoreError::ObjectUnavailable)?;
            let next_version = page.next_version_id_marker().map(str::to_owned);
            if !next_key.starts_with(key)
                || (key_marker.as_deref() == Some(next_key) && version_marker == next_version)
            {
                return Err(ObjectStoreError::ObjectUnavailable);
            }
            key_marker = Some(next_key.to_owned());
            version_marker = next_version;
        }
        Ok(versions.into_iter().collect())
    }
    async fn delete_orphan(&self, key: &str, version: &str) -> Result<(), ObjectStoreError> {
        self.validate_key(key)?;
        if version.trim().is_empty() {
            return Err(ObjectStoreError::ObjectIdentityInvalid);
        }
        self.client
            .delete_object()
            .bucket(&self.config.bucket)
            .key(key)
            .version_id(version)
            .send()
            .await
            .map_err(|_| ObjectStoreError::DeleteFailed)?;
        Ok(())
    }
}
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ObjectStoreError {
    #[error("LW_OBJECT_STORE_CONFIG_INVALID")]
    ConfigurationInvalid,
    #[error("LW_OBJECT_IDENTITY_INVALID")]
    ObjectIdentityInvalid,
    #[error("LW_OBJECT_TOO_LARGE")]
    ObjectTooLarge,
    #[error("LW_OBJECT_UPLOAD_SIGNING_FAILED")]
    SigningFailed,
    #[error("LW_OBJECT_UPLOAD_FAILED")]
    UploadFailed,
    #[error("LW_OBJECT_UNAVAILABLE")]
    ObjectUnavailable,
    #[error("LW_OBJECT_NOT_FOUND")]
    ObjectNotFound,
    #[error("LW_OBJECT_IDENTITY_MISMATCH")]
    ObjectIdentityMismatch,
    #[error("LW_OBJECT_CLEANUP_FAILED")]
    DeleteFailed,
    #[error("LW_OBJECT_VERSIONING_REQUIRED")]
    VersioningRequired,
    #[error("LW_OBJECT_LOCK_REQUIRED")]
    ObjectLockRequired,
    #[error("LW_OBJECT_LOCK_IDENTITY_MISMATCH")]
    ObjectLockIdentityMismatch,
    #[error("LW_OBJECT_STREAMING_UNSUPPORTED")]
    StreamingUnsupported,
}
impl ObjectStoreError {
    #[must_use]
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::ConfigurationInvalid => "LW_OBJECT_STORE_CONFIG_INVALID",
            Self::ObjectIdentityInvalid => "LW_OBJECT_IDENTITY_INVALID",
            Self::ObjectTooLarge => "LW_OBJECT_TOO_LARGE",
            Self::SigningFailed => "LW_OBJECT_UPLOAD_SIGNING_FAILED",
            Self::UploadFailed => "LW_OBJECT_UPLOAD_FAILED",
            Self::ObjectUnavailable => "LW_OBJECT_UNAVAILABLE",
            Self::ObjectNotFound => "LW_OBJECT_NOT_FOUND",
            Self::ObjectIdentityMismatch => "LW_OBJECT_IDENTITY_MISMATCH",
            Self::DeleteFailed => "LW_OBJECT_CLEANUP_FAILED",
            Self::VersioningRequired => "LW_OBJECT_VERSIONING_REQUIRED",
            Self::ObjectLockRequired => "LW_OBJECT_LOCK_REQUIRED",
            Self::ObjectLockIdentityMismatch => "LW_OBJECT_LOCK_IDENTITY_MISMATCH",
            Self::StreamingUnsupported => "LW_OBJECT_STREAMING_UNSUPPORTED",
        }
    }
}
