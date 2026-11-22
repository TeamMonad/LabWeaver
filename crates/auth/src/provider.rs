//! OIDC Discovery and authorization-request construction.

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

/// Provider tokens for encrypted server-side BFF storage only; deliberately not Debug.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserTokens {
    /// Original API audience access token, verified by the gateway before forwarding.
    pub access_token: String,
    /// Rotating provider refresh credential; never expose to a browser.
    pub refresh_token: Option<String>,
}

/// RFC 7009 token revocation endpoint, advertised by Keycloak discovery.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
struct RevocationMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revocation_endpoint: Option<Url>,
}
impl AdditionalProviderMetadata for RevocationMetadata {}

/// Discovery metadata with RP-Initiated Logout and token revocation endpoints.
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

/// Discovered Keycloak relying-party client.
#[derive(Clone)]
pub struct OidcProvider {
    metadata: Metadata,
    jwks_cache: Arc<Mutex<JwksCache>>,
    client_id: String,
    client_secret: Option<String>,
    redirect_uri: String,
    /// Scopes requested beside `openid`.
    scopes: Vec<String>,
}

#[derive(Clone)]
struct JwksCache {
    keys: CoreJsonWebKeySet,
    generation: u64,
}

impl OidcProvider {
    /// Performs Discovery through a no-redirect HTTP client to avoid SSRF redirect chains.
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

    /// Performs discovery with an explicitly configured trust store. This is
    /// intended for controlled deployments and disposable TLS integration tests.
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

    /// A public (secretless) PKCE client of the same discovered realm, sharing its
    /// metadata and JWKS cache, e.g. the offline personal-access-token client.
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

    /// Builds an authorization-code request with mandatory PKCE S256, state and nonce.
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

    /// Exchanges an authorization code, validates the signed ID token, and
    /// returns only the values needed to create a local session. OIDC tokens
    /// are deliberately not returned or persisted.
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

    /// Exchanges and verifies OIDC identity while retaining tokens for an encrypted BFF session.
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
        // `IdToken::claims` validates the token against the provider library's
        // current clock. Recheck the extracted expiry before returning the
        // identity so callers have an explicit, testable callback boundary.
        identity.validate_expiry_at(OffsetDateTime::now_utc())?;
        let tokens = BrowserTokens {
            access_token: response.access_token().secret().clone(),
            refresh_token: response.refresh_token().map(|token| token.secret().clone()),
        };
        Ok((identity, tokens))
    }

    /// Uses the discovered HTTPS token endpoint to rotate a server-side refresh credential.
    ///
    /// Only an OAuth `invalid_grant` answer (HTTP 400/401) means the refresh credential is
    /// definitively dead ([`OidcProviderError::RefreshRejected`]); transport failures,
    /// server errors and unreadable responses stay [`OidcProviderError::TokenExchange`].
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

    /// Revokes a refresh (including offline) credential at the discovered RFC 7009
    /// endpoint. Keycloak answers 200 for already invalid tokens, so success means the
    /// credential can no longer be used; any other outcome is [`OidcProviderError::TokenExchange`].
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
        // Hold the cache lock across the bounded fetch so concurrent callbacks coalesce a key
        // rotation into one refresh. A generation change means another callback already fetched
        // the verified metadata JWKS, so this request reuses that result.
        let mut cache = self.jwks_cache.lock().await;
        cache
            .refresh_after_key_miss(observed_generation, self.metadata.jwks_uri(), http)
            .await?;
        Ok(cache.keys.clone())
    }

    /// Builds a standards-based RP-Initiated Logout URL from Discovery
    /// metadata and the verified ID token retained only in encrypted session
    /// storage.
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

/// Builds the controlled OIDC HTTP client. Redirects are disabled and a
/// configured private CA replaces the system roots in strict mode.
pub fn no_redirect_http_client(
    trusted_ca_pem: Option<&[u8]>,
    transport_security: TransportSecurityMode,
) -> Result<reqwest::Client, OidcProviderError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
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

/// Verified identity attributes safe to hand to the local actor mapper.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedOidcIdentity {
    /// Opaque issuer-local subject, never logged or returned by an API.
    pub subject: String,
    /// ID-token hard expiry.
    pub expires_at: OffsetDateTime,
    /// Provider session identifier used only as a digest for back-channel logout.
    pub sid: Option<String>,
    /// Signed claim payload used for deployment-configured role extraction.
    pub claims: serde_json::Value,
    /// Verified ID token retained only long enough to encrypt a logout hint in
    /// the server-side session; it must never be sent to a browser API.
    pub logout_hint: String,
}

impl VerifiedOidcIdentity {
    /// Validates that the provider ID token is still acceptable at the point
    /// where the authorization callback is creating local session state.
    ///
    /// This is deliberately separate from the local BFF session lifetime. An
    /// ID token proves the authentication event; its expiry does not shorten a
    /// session whose absolute lifetime is governed by Access configuration.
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

/// Provider failures expose no upstream payload and retain stable diagnostic categories.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OidcProviderError {
    /// Secure HTTP client construction failed.
    #[error("LW_AUTH_OIDC_HTTP_CLIENT_FAILED")]
    HttpClient,
    /// Configured issuer could not become an OIDC issuer URL.
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    Issuer,
    /// Redirect URI cannot be represented by the OIDC client.
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    RedirectUri,
    /// Discovery or provider metadata validation failed.
    #[error("LW_AUTH_JWKS_UNAVAILABLE")]
    Discovery,
    /// A key-miss refresh could not retrieve a usable JWKS from the discovered endpoint.
    #[error("LW_AUTH_JWKS_UNAVAILABLE")]
    JwksUnavailable,
    /// Discovery metadata omitted the mandatory RP-Initiated Logout endpoint.
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    EndSessionEndpoint,
    /// The configured private trust anchor was malformed.
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    TrustedCa,
    /// Discovery metadata omitted a usable token endpoint.
    #[error("LW_AUTH_OIDC_TOKEN_EXCHANGE_FAILED")]
    TokenEndpoint,
    /// Discovery metadata omitted the RFC 7009 revocation endpoint.
    #[error("LW_AUTH_CONFIG_BINDING_MISSING")]
    RevocationEndpoint,
    /// A discovered endpoint violated the configured transport policy.
    #[error("LW_AUTH_CONFIG_URL_INVALID")]
    EndpointTransport,
    /// The authorization server did not complete the code exchange.
    #[error("LW_AUTH_OIDC_TOKEN_EXCHANGE_FAILED")]
    TokenExchange,
    /// The authorization server answered `invalid_grant`: the refresh credential is revoked or expired.
    #[error("LW_AUTH_OIDC_REFRESH_REJECTED")]
    RefreshRejected,
    /// The provider did not return a signed ID token.
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    IdTokenMissing,
    /// ID-token signature, issuer, audience, expiry, or nonce validation failed.
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    IdTokenRejected,
    /// The token did not bind its authorized party to this client.
    #[error("LW_AUTH_OIDC_TOKEN_INVALID")]
    AuthorizedPartyRejected,
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{Json, Router, routing::get};
    use time::{Duration, OffsetDateTime};
    use tokio::net::TcpListener;

    use super::{
        CoreJsonWebKeySet, JsonWebKeySetUrl, JwksCache, OidcProviderError, TransportSecurityMode,
        Url, VerifiedOidcIdentity, endpoint_transport_allowed, no_redirect_http_client,
    };

    #[test]
    fn discovered_endpoint_transport_is_strict_or_loopback_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let secure = Url::parse("https://keycloak.example.test/token")?;
        let local_http = Url::parse("http://127.0.0.1:18080/token")?;
        let remote_http = Url::parse("http://keycloak.example.test/token")?;
        assert!(endpoint_transport_allowed(
            &secure,
            TransportSecurityMode::Strict
        ));
        assert!(!endpoint_transport_allowed(
            &local_http,
            TransportSecurityMode::Strict
        ));
        assert!(endpoint_transport_allowed(
            &local_http,
            TransportSecurityMode::InsecureTestOnly
        ));
        assert!(!endpoint_transport_allowed(
            &remote_http,
            TransportSecurityMode::InsecureTestOnly
        ));
        Ok(())
    }

    #[test]
    fn expired_id_token_is_rejected_at_callback_time() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::seconds(120);
        let identity = VerifiedOidcIdentity {
            subject: "subject".to_owned(),
            expires_at: now - Duration::seconds(1),
            sid: None,
            claims: serde_json::Value::Object(serde_json::Map::new()),
            logout_hint: "verified-token".to_owned(),
        };

        assert_eq!(
            identity.validate_expiry_at(now),
            Err(OidcProviderError::IdTokenRejected)
        );
    }

    #[tokio::test]
    async fn jwks_key_miss_refresh_fetches_once_per_generation()
    -> Result<(), Box<dyn std::error::Error>> {
        let fetches = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/jwks",
            get({
                let fetches = Arc::clone(&fetches);
                move || async move {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({"keys": []}))
                }
            }),
        );
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let jwks_uri = JsonWebKeySetUrl::new(format!("http://{address}/jwks"))?;
        let http = no_redirect_http_client(None, TransportSecurityMode::InsecureTestOnly)?;
        let mut cache = JwksCache {
            keys: CoreJsonWebKeySet::default(),
            generation: 0,
        };

        cache.refresh_after_key_miss(0, &jwks_uri, &http).await?;
        cache.refresh_after_key_miss(0, &jwks_uri, &http).await?;

        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert_eq!(cache.generation, 1);
        server.abort();
        Ok(())
    }

    /// Only `invalid_grant` on 400/401 is a definitive refusal; every other failure
    /// (other OAuth errors, 5xx, unreadable bodies) stays a transient token-exchange error.
    /// Revocation succeeds only on a 2xx from the discovered endpoint, and a public
    /// client derived from the same discovery requests only its own scopes.
    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one discovered stand-in covers refresh, revocation and derived client"
    )]
    async fn refresh_classifies_only_invalid_grant_as_rejected_and_revocation_needs_2xx()
    -> Result<(), Box<dyn std::error::Error>> {
        use axum::{Form, http::StatusCode, response::IntoResponse, routing::post};
        use std::collections::HashMap;

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let issuer = format!("http://{}/realms/test", listener.local_addr()?);
        let metadata = serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/auth"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/certs"),
            "end_session_endpoint": format!("{issuer}/logout"),
            "revocation_endpoint": format!("{issuer}/revoke"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
        });
        let app = Router::new()
            .route(
                "/realms/test/.well-known/openid-configuration",
                get(move || async move { Json(metadata) }),
            )
            .route(
                "/realms/test/certs",
                get(|| async { Json(serde_json::json!({"keys": []})) }),
            )
            .route(
                "/realms/test/token",
                post(|Form(form): Form<HashMap<String, String>>| async move {
                    let error = |status, code| {
                        (status, Json(serde_json::json!({"error": code}))).into_response()
                    };
                    match form.get("refresh_token").map(String::as_str) {
                        Some("expired-400") => error(StatusCode::BAD_REQUEST, "invalid_grant"),
                        Some("expired-401") => error(StatusCode::UNAUTHORIZED, "invalid_grant"),
                        Some("bad-client") => error(StatusCode::UNAUTHORIZED, "invalid_client"),
                        Some("unreadable") => (StatusCode::BAD_REQUEST, "<html>").into_response(),
                        Some("ok") => Json(serde_json::json!({
                            "access_token": "new-access",
                            "refresh_token": "new-refresh",
                            "token_type": "Bearer",
                        }))
                        .into_response(),
                        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    }
                }),
            )
            .route(
                "/realms/test/revoke",
                post(|Form(form): Form<HashMap<String, String>>| async move {
                    let valid = form.get("token_type_hint").map(String::as_str)
                        == Some("refresh_token")
                        && form.get("client_id").map(String::as_str) == Some("pat");
                    match form.get("token").map(String::as_str) {
                        Some("offline") if valid => StatusCode::OK,
                        _ => StatusCode::SERVICE_UNAVAILABLE,
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let config = crate::AuthConfig::new_with_transport_security(
            &issuer,
            "browser".into(),
            "http://127.0.0.1:8080/auth/callback",
            "http://127.0.0.1:8080/",
            "labweaver-api".into(),
            std::collections::BTreeSet::from(["http://127.0.0.1:8080".into()]),
            300,
            TransportSecurityMode::InsecureTestOnly,
        )?;
        let http = no_redirect_http_client(None, TransportSecurityMode::InsecureTestOnly)?;
        let provider =
            super::OidcProvider::discover_with_http_client(&config, http.clone()).await?;

        for (refresh, expected) in [
            ("expired-400", OidcProviderError::RefreshRejected),
            ("expired-401", OidcProviderError::RefreshRejected),
            ("bad-client", OidcProviderError::TokenExchange),
            ("unreadable", OidcProviderError::TokenExchange),
            ("unavailable", OidcProviderError::TokenExchange),
        ] {
            let outcome = provider.refresh_browser_tokens(refresh, &http).await;
            assert_eq!(outcome.err(), Some(expected), "{refresh}");
        }
        let tokens = provider.refresh_browser_tokens("ok", &http).await?;
        assert_eq!(tokens.access_token, "new-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("new-refresh"));
        let pat = provider.public_client(
            "pat".into(),
            &Url::parse("http://127.0.0.1:8080/auth/tokens/callback")?,
            vec!["offline_access".into()],
        );
        assert_eq!(pat.revoke_refresh_token("offline", &http).await, Ok(()));
        assert_eq!(
            pat.revoke_refresh_token("unavailable", &http).await,
            Err(OidcProviderError::TokenExchange)
        );
        let url = pat.authorization_url(&crate::OidcTransaction::generate()?)?;
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["scope"], "openid offline_access");
        assert_eq!(query["client_id"], "pat");
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(
            query["redirect_uri"],
            "http://127.0.0.1:8080/auth/tokens/callback"
        );
        server.abort();
        Ok(())
    }
}
