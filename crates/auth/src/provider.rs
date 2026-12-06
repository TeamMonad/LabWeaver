
use std::sync::Arc;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use openidconnect::{
    AdditionalProviderMetadata, AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret,
    CsrfToken, IssuerUrl, JsonWebKeySetUrl, LogoutProviderMetadata, LogoutRequest, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, PostLogoutRedirectUrl,
    ProviderMetadata, RedirectUrl, Scope, SignatureVerificationError, TokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthenticationFlow, CoreClaimName, CoreClaimType, CoreClient,
        CoreClientAuthMethod, CoreGrantType, CoreIdToken, CoreJsonWebKey, CoreJsonWebKeySet,
        CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm, CoreResponseMode,
        CoreResponseType, CoreSubjectIdentifierType,
    },
};
use reqwest::redirect::Policy;
use serde::Deserialize;
use time::OffsetDateTime;
use tokio::sync::Mutex;
use url::Url;
use crate::{AuthConfig, OidcTransaction, TransportSecurityMode};
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
}
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
struct RevocationMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revocation_endpoint: Option<Url>,
}
impl AdditionalProviderMetadata for RevocationMetadata {}
type Metadata = ProviderMetadata<
    LogoutProviderMetadata<RevocationMetadata>,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;
#[derive(Clone)]
pub struct OidcProvider {
    metadata: Metadata,
    jwks_cache: Arc<Mutex<JwksCache>>,
    client_id: String,
    client_secret: Option<String>,
    redirect_uri: String,
    scopes: Vec<String>,
}
#[derive(Clone)]
struct JwksCache {
    keys: CoreJsonWebKeySet,
    generation: u64,
}
impl OidcProvider {
    pub async fn discover(
        config: &AuthConfig,
        client_secret: Option<String>,
        trusted_ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcProviderError> {
        let http = no_redirect_http_client(trusted_ca_pem, config.transport_security)?;
        Self::discover_with_http_client(config, http)
            .await
            .map(|mut provider| {
                provider.client_secret = client_secret;
                provider
            })
    }
    pub async fn discover_with_http_client(
        config: &AuthConfig,
        http: reqwest::Client,
    ) -> Result<Self, OidcProviderError> {
        let metadata = Metadata::discover_async(
            IssuerUrl::new(config.issuer.to_string()).map_err(|_| OidcProviderError::Issuer)?,
            &http,
        )
        .await
        .map_err(|_| OidcProviderError::Discovery)?;
        if metadata
            .additional_metadata()
            .end_session_endpoint
            .is_none()
        {
            return Err(OidcProviderError::EndSessionEndpoint);
        }
        validate_discovered_endpoints(&metadata, config.transport_security)?;
        Ok(Self {
            jwks_cache: Arc::new(Mutex::new(JwksCache {
                keys: metadata.jwks().clone(),
                generation: 0,
            })),
            metadata,
            client_id: config.client_id.clone(),
            client_secret: None,
            redirect_uri: config.redirect_uri.to_string(),
            scopes: vec!["email".to_owned()],
        })
    }
    #[must_use]
    pub fn public_client(
        &self,
        client_id: String,
        redirect_uri: &Url,
        scopes: Vec<String>,
    ) -> Self {
        Self {
            metadata: self.metadata.clone(),
            jwks_cache: Arc::clone(&self.jwks_cache),
            client_id,
            client_secret: None,
            redirect_uri: redirect_uri.to_string(),
            scopes,
        }
    }
    pub fn authorization_url(
        &self,
        transaction: &OidcTransaction,
    ) -> Result<Url, OidcProviderError> {
        let verifier = PkceCodeVerifier::new(transaction.pkce_verifier.clone());
        let client = CoreClient::from_provider_metadata(
            self.metadata.clone(),
            ClientId::new(self.client_id.clone()),
            None,
        )
        .set_redirect_uri(
            RedirectUrl::new(self.redirect_uri.clone())
                .map_err(|_| OidcProviderError::RedirectUri)?,
        );
        let state = transaction.state.clone();
        let nonce = transaction.nonce.clone();
        let (url, _, _) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                move || CsrfToken::new(state),
                move || Nonce::new(nonce),
            )
            .add_scopes(self.scopes.iter().cloned().map(Scope::new))
            .set_pkce_challenge(PkceCodeChallenge::from_code_verifier_sha256(&verifier))
            .url();
        Ok(url)
    }
    pub async fn exchange_code(
        &self,
        code: String,
        transaction: &OidcTransaction,
        http: &reqwest::Client,
    ) -> Result<VerifiedOidcIdentity, OidcProviderError> {
        self.exchange_code_with_tokens(code, transaction, http)
            .await
            .map(|(identity, _)| identity)
    }
    pub async fn exchange_code_with_tokens(
        &self,
        code: String,
        transaction: &OidcTransaction,
        http: &reqwest::Client,
    ) -> Result<(VerifiedOidcIdentity, BrowserTokens), OidcProviderError> {
        let (jwks, jwks_generation) = {
            let cache = self.jwks_cache.lock().await;
            (cache.keys.clone(), cache.generation)
        };
        let client = CoreClient::from_provider_metadata(
            self.metadata.clone().set_jwks(jwks),
            ClientId::new(self.client_id.clone()),
            self.client_secret.clone().map(ClientSecret::new),
        )
        .set_redirect_uri(
            RedirectUrl::new(self.redirect_uri.clone())
                .map_err(|_| OidcProviderError::RedirectUri)?,
        );
        let response = client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|_| OidcProviderError::TokenEndpoint)?
            .set_pkce_verifier(PkceCodeVerifier::new(transaction.pkce_verifier.clone()))
            .request_async(http)
            .await
            .map_err(|_| OidcProviderError::TokenExchange)?;
        let id_token = response
            .id_token()
            .ok_or(OidcProviderError::IdTokenMissing)?;
        let claims = match id_token.claims(
            &client.id_token_verifier(),
            &Nonce::new(transaction.nonce.clone()),
        ) {
            Ok(claims) => claims,
            Err(ClaimsVerificationError::SignatureVerification(
                SignatureVerificationError::NoMatchingKey,
            )) => {
                let refreshed_jwks = self
                    .refresh_jwks_after_key_miss(jwks_generation, http)
                    .await?;
                let refreshed_client = CoreClient::from_provider_metadata(
                    self.metadata.clone().set_jwks(refreshed_jwks),
                    ClientId::new(self.client_id.clone()),
                    self.client_secret.clone().map(ClientSecret::new),
                )
                .set_redirect_uri(
                    RedirectUrl::new(self.redirect_uri.clone())
                        .map_err(|_| OidcProviderError::RedirectUri)?,
                );
                id_token
                    .claims(
                        &refreshed_client.id_token_verifier(),
                        &Nonce::new(transaction.nonce.clone()),
                    )
                    .map_err(|_| OidcProviderError::IdTokenRejected)?
            }
            Err(_) => return Err(OidcProviderError::IdTokenRejected),
        };
        if claims.authorized_party().map(|azp| azp.as_str()) != Some(self.client_id.as_str()) {
            return Err(OidcProviderError::AuthorizedPartyRejected);
        }
        let encoded = id_token.to_string();
        let payload = encoded
            .split('.')
            .nth(1)
            .ok_or(OidcProviderError::IdTokenRejected)?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| OidcProviderError::IdTokenRejected)?;
        let raw: RawIdTokenClaims =
            serde_json::from_slice(&payload).map_err(|_| OidcProviderError::IdTokenRejected)?;
        let expires_at = OffsetDateTime::from_unix_timestamp(raw.exp)
            .map_err(|_| OidcProviderError::IdTokenRejected)?;
        let identity = VerifiedOidcIdentity {
            subject: claims.subject().as_str().to_owned(),
            expires_at,
            sid: raw.sid,
            claims: serde_json::Value::Object(raw.claims),
            logout_hint: encoded,
        };
        identity.validate_expiry_at(OffsetDateTime::now_utc())?;
        let tokens = BrowserTokens {
            access_token: response.access_token().secret().clone(),
            refresh_token: response.refresh_token().map(|token| token.secret().clone()),
        };
        Ok((identity, tokens))
    }
    pub async fn refresh_browser_tokens(
        &self,
        refresh_token: &str,
        http: &reqwest::Client,
    ) -> Result<BrowserTokens, OidcProviderError> {
        let endpoint = self
            .metadata
            .token_endpoint()
            .ok_or(OidcProviderError::TokenEndpoint)?;
        let mut request = http.post(endpoint.as_str()).form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", self.client_id.as_str()),
        ]);
        if let Some(secret) = &self.client_secret {
            request = request.basic_auth(&self.client_id, Some(secret));
        }
        let response = request
            .send()
            .await
            .map_err(|_| OidcProviderError::TokenExchange)?;
        let status = response.status();
        if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::UNAUTHORIZED
        {
            #[derive(Deserialize)]
            struct OAuthErrorBody {
                error: String,
            }
            let rejected = response
                .json::<OAuthErrorBody>()
                .await
                .is_ok_and(|body| body.error == "invalid_grant");
            return Err(if rejected {
                OidcProviderError::RefreshRejected
            } else {
                OidcProviderError::TokenExchange
            });
        }
        response
            .error_for_status()
            .map_err(|_| OidcProviderError::TokenExchange)?
            .json()
            .await
            .map_err(|_| OidcProviderError::TokenExchange)
    }
    pub async fn revoke_refresh_token(
        &self,
        refresh_token: &str,
        http: &reqwest::Client,
    ) -> Result<(), OidcProviderError> {
        let endpoint = self
            .metadata
            .additional_metadata()
            .additional_metadata
            .revocation_endpoint
            .as_ref()
            .ok_or(OidcProviderError::RevocationEndpoint)?;
        let mut request = http.post(endpoint.as_str()).form(&[
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", self.client_id.as_str()),
        ]);
        if let Some(secret) = &self.client_secret {
            request = request.basic_auth(&self.client_id, Some(secret));
        }
        request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map(drop)
            .map_err(|_| OidcProviderError::TokenExchange)
    }
    async fn refresh_jwks_after_key_miss(
        &self,
        observed_generation: u64,
        http: &reqwest::Client,
    ) -> Result<CoreJsonWebKeySet, OidcProviderError> {
        let mut cache = self.jwks_cache.lock().await;
        cache
            .refresh_after_key_miss(observed_generation, self.metadata.jwks_uri(), http)
            .await?;
        Ok(cache.keys.clone())
    }
    pub fn logout_url(
        &self,
        id_token_hint: &str,
        post_logout_redirect_uri: &str,
    ) -> Result<Url, OidcProviderError> {
        let endpoint = self
            .metadata
            .additional_metadata()
            .end_session_endpoint
            .clone()
            .ok_or(OidcProviderError::EndSessionEndpoint)?;
        let id_token = id_token_hint
            .parse::<CoreIdToken>()
            .map_err(|_| OidcProviderError::IdTokenRejected)?;
        let redirect = PostLogoutRedirectUrl::new(post_logout_redirect_uri.to_owned())
            .map_err(|_| OidcProviderError::RedirectUri)?;
        Ok(LogoutRequest::from(endpoint)
            .set_id_token_hint(&id_token)
            .set_client_id(ClientId::new(self.client_id.clone()))
            .set_post_logout_redirect_uri(redirect)
            .http_get_url())
    }
}
impl JwksCache {
    async fn refresh_after_key_miss(
        &mut self,
        observed_generation: u64,
        jwks_uri: &JsonWebKeySetUrl,
        http: &reqwest::Client,
    ) -> Result<(), OidcProviderError> {
        if self.generation != observed_generation {
            return Ok(());
        }
        self.keys = CoreJsonWebKeySet::fetch_async(jwks_uri, http)
            .await
            .map_err(|_| OidcProviderError::JwksUnavailable)?;
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }
}
pub fn no_redirect_http_client(
    trusted_ca_pem: Option<&[u8]>,
    transport_security: TransportSecurityMode,
) -> Result<reqwest::Client, OidcProviderError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(64)
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .redirect(Policy::none());
    if transport_security == TransportSecurityMode::Strict {
        builder = builder.https_only(true);
    } else {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if let Some(pem) = trusted_ca_pem {
        let certificates =
            reqwest::Certificate::from_pem_bundle(pem).map_err(|_| OidcProviderError::TrustedCa)?;
        if certificates.is_empty() {
            return Err(OidcProviderError::TrustedCa);
        }
        if transport_security == TransportSecurityMode::Strict {
            builder = builder.tls_built_in_root_certs(false);
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    builder.build().map_err(|_| OidcProviderError::HttpClient)
}
fn validate_discovered_endpoints(
    metadata: &Metadata,
    transport_security: TransportSecurityMode,
) -> Result<(), OidcProviderError> {
    let token_endpoint = metadata
        .token_endpoint()
        .ok_or(OidcProviderError::TokenEndpoint)?;
    let logout_endpoint = metadata
        .additional_metadata()
        .end_session_endpoint
        .as_ref()
        .ok_or(OidcProviderError::EndSessionEndpoint)?;
    let revocation = metadata
        .additional_metadata()
        .additional_metadata
        .revocation_endpoint
        .as_ref();
    let endpoints = [
        Some(metadata.authorization_endpoint().url()),
        Some(token_endpoint.url()),
        Some(metadata.jwks_uri().url()),
        Some(logout_endpoint.url()),
        revocation,
    ];
    if endpoints
        .iter()
        .flatten()
        .any(|url| !endpoint_transport_allowed(url, transport_security))
    {
        return Err(OidcProviderError::EndpointTransport);
    }
    Ok(())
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedOidcIdentity {
    pub subject: String,
    pub expires_at: OffsetDateTime,
    pub sid: Option<String>,
    pub claims: serde_json::Value,
    pub logout_hint: String,
}
impl VerifiedOidcIdentity {
    pub fn validate_expiry_at(&self, now: OffsetDateTime) -> Result<(), OidcProviderError> {
        if self.expires_at <= now {
            return Err(OidcProviderError::IdTokenRejected);
        }
        Ok(())
    }
}
#[derive(Deserialize)]
struct RawIdTokenClaims {
    exp: i64,
    #[serde(default)]
    sid: Option<String>,
    #[serde(flatten)]
    claims: serde_json::Map<String, serde_json::Value>,
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OidcProviderError {
    #[error("LW_AUTH_OIDC_HTTP_CLIENT_FAILED")]
    HttpClient,
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    Issuer,
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    RedirectUri,
    #[error("LW_AUTH_JWKS_UNAVAILABLE")]
    Discovery,
    #[error("LW_AUTH_JWKS_UNAVAILABLE")]
    JwksUnavailable,
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    EndSessionEndpoint,
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    TrustedCa,
    #[error("LW_AUTH_OIDC_TOKEN_EXCHANGE_FAILED")]
    TokenEndpoint,
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    RevocationEndpoint,
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    EndpointTransport,
    #[error("LW_AUTH_OIDC_TOKEN_EXCHANGE_FAILED")]
    TokenExchange,
    #[error("LW_AUTH_OIDC_REFRESH_REJECTED")]
    RefreshRejected,
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    IdTokenMissing,
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    IdTokenRejected,
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    AuthorizedPartyRejected,
}
