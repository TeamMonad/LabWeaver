
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use jsonwebtoken::Algorithm;
use jwt_authorizer::{Authorizer, JwtAuthorizer, Refresh, RefreshStrategy, Validation};
use openidconnect::{
    ClientId, ClientSecret, IssuerUrl, OAuth2TokenResponse,
    core::{CoreClient, CoreProviderMetadata, CoreTokenResponse, CoreTokenType},
};
use serde::Deserialize;
use time::OffsetDateTime;
use url::Url;
use crate::{TransportSecurityMode, no_redirect_http_client};
fn trace_service_auth_failure(
    operation: &'static str,
    failure_stage: &'static str,
    diagnostic_code: &'static str,
    retryable: bool,
) {
    tracing::warn!(
        event = "auth.service_token.failed",
        component = "service-auth",
        operation,
        outcome = "failed",
        failure_stage,
        diagnostic_code,
        retryable,
        safe_detail = "redacted",
    );
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceAuthConfig {
    pub issuer: Url,
    pub audience: String,
    pub allowed_client_ids: BTreeSet<String>,
    pub required_permissions: BTreeSet<String>,
    pub jwt_algorithms: BTreeSet<String>,
    pub jwks_refresh_seconds: u64,
    pub jwks_retry_seconds: u64,
    pub transport_security: TransportSecurityMode,
}
impl ServiceAuthConfig {
    pub fn new(
        issuer: &str,
        audience: String,
        allowed_client_ids: BTreeSet<String>,
        required_permissions: BTreeSet<String>,
        jwt_algorithms: BTreeSet<String>,
        jwks_refresh_seconds: u64,
        jwks_retry_seconds: u64,
        transport_security: TransportSecurityMode,
    ) -> Result<Self, ServiceAuthConfigError> {
        let issuer = transport_url(issuer, transport_security)?;
        if audience.trim().is_empty() || allowed_client_ids.is_empty() {
            return Err(ServiceAuthConfigError::MissingBinding);
        }
        if allowed_client_ids
            .iter()
            .any(|client_id| !valid_binding(client_id))
        {
            return Err(ServiceAuthConfigError::MissingBinding);
        }
        if required_permissions
            .iter()
            .any(|permission| !valid_permission(permission))
        {
            return Err(ServiceAuthConfigError::InvalidPermission);
        }
        if jwt_algorithms.is_empty()
            || jwt_algorithms
                .iter()
                .any(|algorithm| parse_algorithm(algorithm).is_err())
        {
            return Err(ServiceAuthConfigError::AlgorithmRejected);
        }
        if jwks_refresh_seconds == 0 || jwks_retry_seconds == 0 {
            return Err(ServiceAuthConfigError::InvalidRefreshSettings);
        }
        Ok(Self {
            issuer,
            audience,
            allowed_client_ids,
            required_permissions,
            jwt_algorithms,
            jwks_refresh_seconds,
            jwks_retry_seconds,
            transport_security,
        })
    }
}
#[derive(Clone, Eq, PartialEq)]
pub struct ServiceTokenClientConfig {
    pub issuer: Url,
    pub client_id: String,
    client_secret: String,
    pub audience: String,
    pub scopes: BTreeSet<String>,
    pub refresh_skew_seconds: u64,
    pub transport_security: TransportSecurityMode,
}
impl std::fmt::Debug for ServiceTokenClientConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServiceTokenClientConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("audience", &self.audience)
            .field("scopes", &self.scopes)
            .field("refresh_skew_seconds", &self.refresh_skew_seconds)
            .field("transport_security", &self.transport_security)
            .finish()
    }
}
impl ServiceTokenClientConfig {
    pub fn new(
        issuer: &str,
        client_id: String,
        client_secret: String,
        audience: String,
        scopes: BTreeSet<String>,
        refresh_skew_seconds: u64,
        transport_security: TransportSecurityMode,
    ) -> Result<Self, ServiceTokenClientError> {
        let issuer = transport_url(issuer, transport_security)
            .map_err(ServiceTokenClientError::InvalidConfig)?;
        if client_id.trim().is_empty()
            || client_secret.is_empty()
            || audience.trim().is_empty()
            || scopes.iter().any(|scope| !valid_permission(scope))
        {
            return Err(ServiceTokenClientError::InvalidConfig(
                ServiceAuthConfigError::MissingBinding,
            ));
        }
        if refresh_skew_seconds == 0 {
            return Err(ServiceTokenClientError::InvalidConfig(
                ServiceAuthConfigError::InvalidRefreshSettings,
            ));
        }
        Ok(Self {
            issuer,
            client_id,
            client_secret,
            audience,
            scopes,
            refresh_skew_seconds,
            transport_security,
        })
    }
    #[must_use]
    pub fn client_secret(&self) -> &str {
        &self.client_secret
    }
}
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct TokenCacheKey {
    audience: String,
    scopes: Vec<String>,
}
#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at: Instant,
}
#[derive(Clone)]
pub struct ServiceTokenClient {
    metadata: CoreProviderMetadata,
    http: reqwest::Client,
    config: Arc<ServiceTokenClientConfig>,
    cache: Arc<tokio::sync::Mutex<BTreeMap<TokenCacheKey, CachedToken>>>,
}
impl ServiceTokenClient {
    pub async fn discover(
        config: ServiceTokenClientConfig,
        http: reqwest::Client,
    ) -> Result<Self, ServiceTokenClientError> {
        let issuer = IssuerUrl::new(config.issuer.to_string()).map_err(|_| {
            trace_service_auth_failure(
                "service_token_client.discover",
                "issuer_parse",
                "LW_AUTH_SERVICE_DISCOVERY_FAILED",
                false,
            );
            ServiceTokenClientError::Discovery
        })?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &http)
            .await
            .map_err(|_| {
                trace_service_auth_failure(
                    "service_token_client.discover",
                    "oidc_discovery",
                    "LW_AUTH_SERVICE_DISCOVERY_FAILED",
                    true,
                );
                ServiceTokenClientError::Discovery
            })?;
        let token_endpoint = metadata.token_endpoint().ok_or_else(|| {
            trace_service_auth_failure(
                "service_token_client.discover",
                "token_endpoint_missing",
                "LW_AUTH_SERVICE_TOKEN_ENDPOINT_MISSING",
                false,
            );
            ServiceTokenClientError::TokenEndpoint
        })?;
        if !endpoint_transport_allowed(token_endpoint.url(), config.transport_security) {
            trace_service_auth_failure(
                "service_token_client.discover",
                "token_endpoint_transport",
                "LW_AUTH_SERVICE_ENDPOINT_TRANSPORT_REJECTED",
                false,
            );
            return Err(ServiceTokenClientError::EndpointTransport);
        }
        Ok(Self {
            metadata,
            http,
            config: Arc::new(config),
            cache: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        })
    }
    pub async fn discover_with_trust(
        config: ServiceTokenClientConfig,
        trusted_ca_pem: Option<&[u8]>,
    ) -> Result<Self, ServiceTokenClientError> {
        let http =
            no_redirect_http_client(trusted_ca_pem, config.transport_security).map_err(|_| {
                trace_service_auth_failure(
                    "service_token_client.discover",
                    "http_client_build",
                    "LW_AUTH_SERVICE_HTTP_CLIENT_FAILED",
                    false,
                );
                ServiceTokenClientError::HttpClient
            })?;
        Self::discover(config, http).await
    }
    pub async fn access_token(&self) -> Result<String, ServiceTokenClientError> {
        let scopes = self.config.scopes.clone();
        self.access_token_for(&self.config.audience, &scopes).await
    }
    pub async fn access_token_for(
        &self,
        audience: &str,
        scopes: &BTreeSet<String>,
    ) -> Result<String, ServiceTokenClientError> {
        if audience.trim().is_empty() || scopes.iter().any(|scope| !valid_permission(scope)) {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "target_validation",
                "LW_AUTH_SERVICE_TARGET_INVALID",
                false,
            );
            return Err(ServiceTokenClientError::InvalidTarget);
        }
        let key = TokenCacheKey {
            audience: audience.to_owned(),
            scopes: scopes.iter().cloned().collect(),
        };
        let now = Instant::now();
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.get(&key)
            && cached.expires_at > now
        {
            return Ok(cached.value.clone());
        }
        let client = CoreClient::from_provider_metadata(
            self.metadata.clone(),
            ClientId::new(self.config.client_id.clone()),
            Some(ClientSecret::new(self.config.client_secret.clone())),
        );
        let request = client.exchange_client_credentials().map_err(|_| {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_request_build",
                "LW_AUTH_SERVICE_TOKEN_ENDPOINT_INVALID",
                false,
            );
            ServiceTokenClientError::TokenEndpointInvalid
        })?;
        let token_http = TokenHttp(&self.http);
        let response: CoreTokenResponse =
            request.request_async(&token_http).await.map_err(|error| {
                let failure = match error {
                    openidconnect::RequestTokenError::Request(failure) => failure,
                    openidconnect::RequestTokenError::Parse(..) => ServiceTokenExchangeFailure {
                        kind: ServiceTokenFailureKind::Decode,
                        http_status: Some(200),
                    },
                    _ => ServiceTokenExchangeFailure {
                        kind: ServiceTokenFailureKind::Decode,
                        http_status: None,
                    },
                };
                tracing::warn!(
                    event = "auth.service_token.failed",
                    component = "service-auth",
                    operation = "service_token_client.access_token",
                    outcome = "failed",
                    failure_stage = "token_exchange",
                    diagnostic_code = "LW_AUTH_SERVICE_TOKEN_EXCHANGE_FAILED",
                    error_kind = failure.kind.as_str(),
                    http_status = failure.http_status,
                    retryable = failure.kind.retryable(),
                    safe_detail = "redacted",
                );
                ServiceTokenClientError::TokenExchange(failure)
            })?;
        if response.token_type() != &CoreTokenType::Bearer {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_type_validation",
                "LW_AUTH_SERVICE_TOKEN_TYPE_REJECTED",
                false,
            );
            return Err(ServiceTokenClientError::TokenTypeRejected);
        }
        let expires_in = response.expires_in().ok_or_else(|| {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_expiry_missing",
                "LW_AUTH_SERVICE_TOKEN_EXPIRY_MISSING",
                false,
            );
            ServiceTokenClientError::ExpiryMissing
        })?;
        let skew = Duration::from_secs(self.config.refresh_skew_seconds);
        if expires_in <= skew {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_expiry_validation",
                "LW_AUTH_SERVICE_TOKEN_EXPIRY_TOO_SHORT",
                false,
            );
            return Err(ServiceTokenClientError::ExpiryTooShort);
        }
        let value = response.access_token().secret().to_owned();
        if value.is_empty() {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_value_validation",
                "LW_AUTH_SERVICE_TOKEN_EXCHANGE_FAILED",
                false,
            );
            return Err(ServiceTokenClientError::TokenExchange(
                ServiceTokenExchangeFailure {
                    kind: ServiceTokenFailureKind::Decode,
                    http_status: Some(200),
                },
            ));
        }
        if !token_has_audience(&value, audience) {
            trace_service_auth_failure(
                "service_token_client.access_token",
                "token_audience_validation",
                "LW_AUTH_SERVICE_TOKEN_AUDIENCE_REJECTED",
                false,
            );
            return Err(ServiceTokenClientError::TokenAudienceRejected);
        }
        let expires_at = now
            .checked_add(expires_in)
            .and_then(|expiry| expiry.checked_sub(skew))
            .ok_or(ServiceTokenClientError::ExpiryTooShort)?;
        cache.insert(
            key,
            CachedToken {
                value: value.clone(),
                expires_at,
            },
        );
        Ok(value)
    }
    pub async fn bearer_auth(
        &self,
        headers: &mut HeaderMap,
    ) -> Result<(), ServiceTokenClientError> {
        let token = self.access_token().await?;
        let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            trace_service_auth_failure(
                "service_token_client.bearer_auth",
                "authorization_header",
                "LW_AUTH_SERVICE_HEADER_INVALID",
                false,
            );
            ServiceTokenClientError::HeaderInvalid
        })?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
        Ok(())
    }
    pub async fn bearer_auth_for(
        &self,
        headers: &mut HeaderMap,
        audience: &str,
        scopes: &BTreeSet<String>,
    ) -> Result<(), ServiceTokenClientError> {
        let token = self.access_token_for(audience, scopes).await?;
        let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            trace_service_auth_failure(
                "service_token_client.bearer_auth",
                "authorization_header",
                "LW_AUTH_SERVICE_HEADER_INVALID",
                false,
            );
            ServiceTokenClientError::HeaderInvalid
        })?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct ServiceTokenClaims {
    pub sub: String,
    pub exp: i64,
    pub azp: Option<String>,
    #[serde(flatten)]
    pub claims: serde_json::Map<String, serde_json::Value>,
}
impl ServiceTokenClaims {
    fn permissions(&self, audience: &str) -> Result<BTreeSet<String>, ClaimsError> {
        let resources = self
            .claims
            .get("resource_access")
            .and_then(serde_json::Value::as_object)
            .ok_or(ClaimsError::PermissionSourceInvalid)?;
        let resource = resources
            .get(audience)
            .and_then(serde_json::Value::as_object)
            .ok_or(ClaimsError::PermissionSourceInvalid)?;
        let roles = resource
            .get("roles")
            .and_then(serde_json::Value::as_array)
            .ok_or(ClaimsError::PermissionSourceInvalid)?;
        let mut permissions = BTreeSet::new();
        for role in roles {
            let role = role
                .as_str()
                .filter(|value| valid_permission(value))
                .ok_or(ClaimsError::PermissionSourceInvalid)?;
            permissions.insert(role.to_owned());
        }
        Ok(permissions)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClaimsError {
    PermissionSourceInvalid,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceIdentity {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub expires_at: OffsetDateTime,
    pub permissions: BTreeSet<String>,
}
impl ServiceIdentity {
    #[must_use]
    pub fn allows(&self, permission: &str) -> bool {
        self.permissions.contains(permission)
    }
    pub fn require(&self, permission: &str) -> Result<(), ServiceAuthError> {
        if self.allows(permission) {
            Ok(())
        } else {
            Err(ServiceAuthError::PermissionDenied)
        }
    }
}
#[derive(Clone)]
pub struct ServiceTokenVerifier {
    authorizer: Arc<Authorizer<ServiceTokenClaims>>,
    config: Arc<ServiceAuthConfig>,
}
impl ServiceTokenVerifier {
    pub async fn discover(
        config: ServiceAuthConfig,
        http: reqwest::Client,
    ) -> Result<Self, ServiceAuthError> {
        let algorithms = config
            .jwt_algorithms
            .iter()
            .map(|value| parse_algorithm(value))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| {
                trace_service_auth_failure(
                    "service_token_verifier.discover",
                    "algorithm_validation",
                    "LW_AUTH_SERVICE_CONFIG_INVALID",
                    false,
                );
                ServiceAuthError::InvalidConfig
            })?;
        let issuer = IssuerUrl::new(config.issuer.to_string()).map_err(|_| {
            trace_service_auth_failure(
                "service_token_verifier.discover",
                "issuer_parse",
                "LW_AUTH_SERVICE_CONFIG_INVALID",
                false,
            );
            ServiceAuthError::InvalidConfig
        })?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &http)
            .await
            .map_err(|_| {
                trace_service_auth_failure(
                    "service_token_verifier.discover",
                    "oidc_discovery",
                    "LW_AUTH_SERVICE_JWKS_UNAVAILABLE",
                    true,
                );
                ServiceAuthError::JwksUnavailable
            })?;
        if metadata.issuer().as_str() != config.issuer.as_str()
            || !endpoint_transport_allowed(metadata.jwks_uri().url(), config.transport_security)
        {
            trace_service_auth_failure(
                "service_token_verifier.discover",
                "jwks_endpoint_validation",
                "LW_AUTH_SERVICE_ENDPOINT_TRANSPORT_REJECTED",
                false,
            );
            return Err(ServiceAuthError::EndpointTransport);
        }
        let required_permissions = config.required_permissions.clone();
        let allowed_client_ids = config.allowed_client_ids.clone();
        let audience = config.audience.clone();
        let jwks_url = metadata.jwks_uri().url().to_string();
        let authorizer = JwtAuthorizer::from_jwks_url(&jwks_url)
            .http_client(http)
            .validation(
                Validation::new()
                    .iss(&[config.issuer.as_str()])
                    .aud(&[config.audience.as_str()])
                    .nbf(true)
                    .leeway(0)
                    .algs(algorithms),
            )
            .check(move |claims: &ServiceTokenClaims| {
                !claims.sub.is_empty()
                    && claims
                        .azp
                        .as_deref()
                        .is_some_and(|client_id| allowed_client_ids.contains(client_id))
                    && claims
                        .permissions(&audience)
                        .is_ok_and(|permissions| required_permissions.is_subset(&permissions))
            })
            .refresh(Refresh {
                strategy: RefreshStrategy::KeyNotFound,
                refresh_interval: Duration::from_secs(config.jwks_refresh_seconds),
                retry_interval: Duration::from_secs(config.jwks_retry_seconds),
            })
            .build()
            .await
            .map_err(|_| {
                trace_service_auth_failure(
                    "service_token_verifier.discover",
                    "jwks_load",
                    "LW_AUTH_SERVICE_JWKS_UNAVAILABLE",
                    true,
                );
                ServiceAuthError::JwksUnavailable
            })?;
        Ok(Self {
            authorizer: Arc::new(authorizer),
            config: Arc::new(config),
        })
    }
    pub async fn discover_with_trust(
        config: ServiceAuthConfig,
        trusted_ca_pem: Option<&[u8]>,
    ) -> Result<Self, ServiceAuthError> {
        let http =
            no_redirect_http_client(trusted_ca_pem, config.transport_security).map_err(|_| {
                trace_service_auth_failure(
                    "service_token_verifier.discover",
                    "http_client_build",
                    "LW_AUTH_SERVICE_HTTP_CLIENT_FAILED",
                    false,
                );
                ServiceAuthError::HttpClient
            })?;
        Self::discover(config, http).await
    }
    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> Result<ServiceIdentity, ServiceAuthError> {
        let token = self.authorizer.extract_token(headers).ok_or_else(|| {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "credentials_extract",
                "LW_AUTH_SERVICE_CREDENTIALS_MISSING",
                false,
            );
            ServiceAuthError::CredentialsMissing
        })?;
        let claims = self
            .authorizer
            .check_auth(&token)
            .await
            .map_err(|_| {
                trace_service_auth_failure(
                    "service_token_verifier.authenticate",
                    "token_validation",
                    "LW_AUTH_SERVICE_TOKEN_REJECTED",
                    false,
                );
                ServiceAuthError::TokenRejected
            })?
            .claims;
        let expires_at = OffsetDateTime::from_unix_timestamp(claims.exp).map_err(|_| {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "token_expiry_parse",
                "LW_AUTH_SERVICE_TOKEN_REJECTED",
                false,
            );
            ServiceAuthError::TokenRejected
        })?;
        if expires_at <= OffsetDateTime::now_utc() {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "token_expiry_validation",
                "LW_AUTH_SERVICE_TOKEN_EXPIRED",
                false,
            );
            return Err(ServiceAuthError::TokenExpired);
        }
        let client_id = claims.azp.clone().ok_or_else(|| {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "client_binding",
                "LW_AUTH_SERVICE_TOKEN_REJECTED",
                false,
            );
            ServiceAuthError::TokenRejected
        })?;
        if !self.config.allowed_client_ids.contains(&client_id) {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "client_binding",
                "LW_AUTH_SERVICE_TOKEN_REJECTED",
                false,
            );
            return Err(ServiceAuthError::TokenRejected);
        }
        let permissions = claims.permissions(&self.config.audience).map_err(|_| {
            trace_service_auth_failure(
                "service_token_verifier.authenticate",
                "permission_claims",
                "LW_AUTH_SERVICE_TOKEN_REJECTED",
                false,
            );
            ServiceAuthError::TokenRejected
        })?;
        Ok(ServiceIdentity {
            issuer: self.config.issuer.to_string(),
            subject: claims.sub.clone(),
            client_id,
            expires_at,
            permissions,
        })
    }
    pub async fn authenticate_with_permission(
        &self,
        headers: &HeaderMap,
        permission: &str,
    ) -> Result<ServiceIdentity, ServiceAuthError> {
        let identity = self.authenticate(headers).await?;
        identity.require(permission)?;
        Ok(identity)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ServiceAuthConfigError {
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    InvalidIssuer,
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    MissingBinding,
    #[error("LW_AUTH_CONFIG_PERMISSION_INVALID")]
    InvalidPermission,
    #[error("LW_AUTH_CONFIG_ALGORITHM_INVALID")]
    AlgorithmRejected,
    #[error("LW_AUTH_CONFIG_REFRESH_INVALID")]
    InvalidRefreshSettings,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceTokenFailureKind {
    Rejected,
    Tls,
    Timeout,
    Connect,
    Upstream5xx,
    Decode,
}
impl ServiceTokenFailureKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Tls => "tls",
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::Upstream5xx => "upstream_5xx",
            Self::Decode => "decode",
        }
    }
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(self, Self::Timeout | Self::Connect | Self::Upstream5xx)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("LW_AUTH_SERVICE_TOKEN_EXCHANGE_FAILED")]
pub struct ServiceTokenExchangeFailure {
    pub kind: ServiceTokenFailureKind,
    pub http_status: Option<u16>,
}
impl ServiceTokenExchangeFailure {
    fn transport(error: &reqwest::Error, http_status: Option<u16>) -> Self {
        let mut source = std::error::Error::source(error);
        let mut tls = false;
        while let Some(cause) = source {
            tls |= cause.is::<rustls::Error>();
            source = cause
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref)
                .map(|inner| inner as &(dyn std::error::Error + 'static))
                .or_else(|| cause.source());
        }
        let kind = if error.is_timeout() {
            ServiceTokenFailureKind::Timeout
        } else if tls {
            ServiceTokenFailureKind::Tls
        } else if error.is_connect() {
            ServiceTokenFailureKind::Connect
        } else {
            ServiceTokenFailureKind::Decode
        };
        Self { kind, http_status }
    }
}
struct TokenHttp<'a>(&'a reqwest::Client);
impl<'c> openidconnect::AsyncHttpClient<'c> for TokenHttp<'_> {
    type Error = ServiceTokenExchangeFailure;
    type Future = std::pin::Pin<
        Box<
            dyn Future<Output = Result<openidconnect::HttpResponse, Self::Error>>
                + Send
                + Sync
                + 'c,
        >,
    >;
    fn call(&'c self, request: openidconnect::HttpRequest) -> Self::Future {
        Box::pin(token_http_request(self.0, request))
    }
}
async fn token_http_request(
    http: &reqwest::Client,
    request: openidconnect::HttpRequest,
) -> Result<openidconnect::HttpResponse, ServiceTokenExchangeFailure> {
    let decode = ServiceTokenExchangeFailure {
        kind: ServiceTokenFailureKind::Decode,
        http_status: None,
    };
    let request = reqwest::Request::try_from(request).map_err(|_| decode)?;
    let response = http
        .execute(request)
        .await
        .map_err(|error| ServiceTokenExchangeFailure::transport(&error, None))?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        return Err(ServiceTokenExchangeFailure {
            kind: if status.is_server_error() {
                ServiceTokenFailureKind::Upstream5xx
            } else {
                ServiceTokenFailureKind::Rejected
            },
            http_status: Some(status.as_u16()),
        });
    }
    let mut builder = http::Response::builder()
        .status(status)
        .version(response.version());
    for (name, value) in response.headers() {
        builder = builder.header(name, value);
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| ServiceTokenExchangeFailure::transport(&error, Some(status.as_u16())))?;
    builder
        .body(bytes.to_vec())
        .map_err(|_| ServiceTokenExchangeFailure {
            kind: ServiceTokenFailureKind::Decode,
            http_status: Some(status.as_u16()),
        })
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ServiceTokenClientError {
    #[error(transparent)]
    InvalidConfig(ServiceAuthConfigError),
    #[error("LW_AUTH_SERVICE_HTTP_CLIENT_FAILED")]
    HttpClient,
    #[error("LW_AUTH_SERVICE_DISCOVERY_FAILED")]
    Discovery,
    #[error("LW_AUTH_SERVICE_TOKEN_ENDPOINT_MISSING")]
    TokenEndpoint,
    #[error("LW_AUTH_SERVICE_ENDPOINT_TRANSPORT_REJECTED")]
    EndpointTransport,
    #[error("LW_AUTH_SERVICE_TARGET_INVALID")]
    InvalidTarget,
    #[error("LW_AUTH_SERVICE_TOKEN_ENDPOINT_INVALID")]
    TokenEndpointInvalid,
    #[error("LW_AUTH_SERVICE_TOKEN_EXCHANGE_FAILED")]
    TokenExchange(ServiceTokenExchangeFailure),
    #[error("LW_AUTH_SERVICE_TOKEN_TYPE_REJECTED")]
    TokenTypeRejected,
    #[error("LW_AUTH_SERVICE_TOKEN_AUDIENCE_REJECTED")]
    TokenAudienceRejected,
    #[error("LW_AUTH_SERVICE_TOKEN_EXPIRY_MISSING")]
    ExpiryMissing,
    #[error("LW_AUTH_SERVICE_TOKEN_EXPIRY_TOO_SHORT")]
    ExpiryTooShort,
    #[error("LW_AUTH_SERVICE_HEADER_INVALID")]
    HeaderInvalid,
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ServiceAuthError {
    #[error("LW_AUTH_SERVICE_CONFIG_INVALID")]
    InvalidConfig,
    #[error("LW_AUTH_SERVICE_JWKS_UNAVAILABLE")]
    JwksUnavailable,
    #[error("LW_AUTH_SERVICE_ENDPOINT_TRANSPORT_REJECTED")]
    EndpointTransport,
    #[error("LW_AUTH_SERVICE_CREDENTIALS_MISSING")]
    CredentialsMissing,
    #[error("LW_AUTH_SERVICE_TOKEN_REJECTED")]
    TokenRejected,
    #[error("LW_AUTH_SERVICE_TOKEN_EXPIRED")]
    TokenExpired,
    #[error("LW_AUTH_SERVICE_PERMISSION_DENIED")]
    PermissionDenied,
    #[error("LW_AUTH_SERVICE_HTTP_CLIENT_FAILED")]
    HttpClient,
}
fn valid_permission(value: &str) -> bool {
    !value.trim().is_empty()
        && value == value.trim()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
}
fn valid_binding(value: &str) -> bool {
    !value.trim().is_empty()
        && value == value.trim()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
fn token_has_audience(token: &str, expected: &str) -> bool {
    let mut segments = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return false;
    };
    if header.is_empty() || payload.is_empty() || signature.is_empty() {
        return false;
    }
    let Ok(payload) = URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    let Ok(claims) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        return false;
    };
    match claims.get("aud") {
        Some(serde_json::Value::String(audience)) => audience == expected,
        Some(serde_json::Value::Array(audiences)) => audiences
            .iter()
            .any(|audience| audience.as_str() == Some(expected)),
        _ => false,
    }
}
fn parse_algorithm(value: &str) -> Result<Algorithm, ServiceAuthConfigError> {
    match value {
        "RS256" => Ok(Algorithm::RS256),
        "RS384" => Ok(Algorithm::RS384),
        "RS512" => Ok(Algorithm::RS512),
        "PS256" => Ok(Algorithm::PS256),
        "PS384" => Ok(Algorithm::PS384),
        "PS512" => Ok(Algorithm::PS512),
        "ES256" => Ok(Algorithm::ES256),
        "ES384" => Ok(Algorithm::ES384),
        "EdDSA" => Ok(Algorithm::EdDSA),
        _ => Err(ServiceAuthConfigError::AlgorithmRejected),
    }
}
fn transport_url(value: &str, mode: TransportSecurityMode) -> Result<Url, ServiceAuthConfigError> {
    let url = Url::parse(value).map_err(|_| ServiceAuthConfigError::InvalidIssuer)?;
    if url.query().is_some() || url.fragment().is_some() || url.host_str().is_none() {
        return Err(ServiceAuthConfigError::InvalidIssuer);
    }
    if endpoint_transport_allowed(&url, mode) {
        Ok(url)
    } else {
        Err(ServiceAuthConfigError::InvalidIssuer)
    }
}
fn endpoint_transport_allowed(url: &Url, mode: TransportSecurityMode) -> bool {
    if mode == TransportSecurityMode::Strict {
        return url.scheme() == "https";
    }
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        })
}
