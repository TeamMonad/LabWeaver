use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};
use serde::Deserialize;
use url::Url;
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum TransportSecurityMode {
    #[default]
    Strict,
    InsecureTestOnly,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthConfig {
    pub issuer: Url,
    pub client_id: String,
    pub redirect_uri: Url,
    pub post_logout_redirect_uri: Url,
    pub audience: String,
    pub allowed_origins: BTreeSet<String>,
    pub session_ttl_seconds: u64,
    pub transport_security: TransportSecurityMode,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[allow(
    missing_docs,
    reason = "YAML keys are documented by deploy/config/access-auth.yaml.example"
)]
#[serde(deny_unknown_fields)]
pub struct OidcFileConfig {
    pub issuer: String,
    pub client_id: String,
    pub audience: String,
    pub redirect_uri: String,
    pub post_logout_redirect_uri: String,
    pub trusted_ca_file: String,
    pub role_claim_path: Vec<String>,
    pub role_mappings: BTreeMap<String, String>,
    pub jwt_algorithms: BTreeSet<String>,
    pub jwks_refresh_seconds: u64,
    pub jwks_retry_seconds: u64,
}
impl AuthConfig {
    pub fn new(
        issuer: &str,
        client_id: String,
        redirect_uri: &str,
        post_logout_redirect_uri: &str,
        audience: String,
        allowed_origins: BTreeSet<String>,
        session_ttl_seconds: u64,
    ) -> Result<Self, AuthConfigError> {
        Self::new_with_transport_security(
            issuer,
            client_id,
            redirect_uri,
            post_logout_redirect_uri,
            audience,
            allowed_origins,
            session_ttl_seconds,
            TransportSecurityMode::Strict,
        )
    }
    pub fn new_with_transport_security(
        issuer: &str,
        client_id: String,
        redirect_uri: &str,
        post_logout_redirect_uri: &str,
        audience: String,
        allowed_origins: BTreeSet<String>,
        session_ttl_seconds: u64,
        transport_security: TransportSecurityMode,
    ) -> Result<Self, AuthConfigError> {
        let issuer = transport_url("issuer", issuer, transport_security)?;
        let redirect_uri = browser_url("redirect URI", redirect_uri, transport_security)?;
        let post_logout_redirect_uri = browser_url(
            "post-logout redirect URI",
            post_logout_redirect_uri,
            transport_security,
        )?;
        if redirect_uri.path() != "/auth/callback"
            || redirect_uri.query().is_some()
            || !redirect_uri.username().is_empty()
            || redirect_uri.password().is_some()
            || !post_logout_redirect_uri.username().is_empty()
            || post_logout_redirect_uri.password().is_some()
            || redirect_uri.origin() != post_logout_redirect_uri.origin()
        {
            return Err(AuthConfigError::InvalidUrl("browser redirect"));
        }
        if client_id.trim().is_empty() || audience.trim().is_empty() {
            return Err(AuthConfigError::MissingIdentityBinding);
        }
        if !(60..=86_400).contains(&session_ttl_seconds) {
            return Err(AuthConfigError::InvalidSessionLifetime);
        }
        if allowed_origins.is_empty()
            || allowed_origins
                .iter()
                .any(|origin| !is_exact_allowed_origin(origin, transport_security))
        {
            return Err(AuthConfigError::InvalidAllowedOrigins);
        }
        Ok(Self {
            issuer,
            client_id,
            redirect_uri,
            post_logout_redirect_uri,
            audience,
            allowed_origins,
            session_ttl_seconds,
            transport_security,
        })
    }
    pub fn login_return_url(&self, return_to: Option<&str>) -> Result<Url, AuthConfigError> {
        let Some(path) = return_to else {
            return Ok(self.post_logout_redirect_uri.clone());
        };
        if path.len() > 2048
            || !path.starts_with('/')
            || path.starts_with("//")
            || path.contains('\\')
            || path.chars().any(char::is_control)
        {
            return Err(AuthConfigError::InvalidUrl("return-to URL"));
        }
        let url = self
            .redirect_uri
            .join(path)
            .map_err(|_| AuthConfigError::InvalidUrl("return-to URL"))?;
        if url.origin() != self.redirect_uri.origin() {
            return Err(AuthConfigError::InvalidUrl("return-to URL"));
        }
        Ok(url)
    }
}
fn is_exact_allowed_origin(value: &str, mode: TransportSecurityMode) -> bool {
    let Ok(url) = Url::from_str(value) else {
        return false;
    };
    let transport_allowed = match mode {
        TransportSecurityMode::Strict => url.scheme() == "https",
        TransportSecurityMode::InsecureTestOnly => {
            matches!(url.scheme(), "http" | "https") && url_host_is_loopback(&url)
        }
    };
    transport_allowed
        && url.host_str().is_some()
        && value == url.origin().ascii_serialization()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}
fn url_host_is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}
fn https_url(role: &'static str, value: &str) -> Result<Url, AuthConfigError> {
    let url = Url::parse(value).map_err(|_| AuthConfigError::InvalidUrl(role))?;
    if url.scheme() != "https" || url.host_str().is_none() || url.query().is_some() {
        return Err(AuthConfigError::InvalidUrl(role));
    }
    Ok(url)
}
fn transport_url(
    role: &'static str,
    value: &str,
    mode: TransportSecurityMode,
) -> Result<Url, AuthConfigError> {
    if mode == TransportSecurityMode::Strict {
        return https_url(role, value);
    }
    let url = Url::parse(value).map_err(|_| AuthConfigError::InvalidUrl(role))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url_host_is_loopback(&url)
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AuthConfigError::InvalidUrl(role));
    }
    Ok(url)
}
fn https_or_loopback_url(role: &'static str, value: &str) -> Result<Url, AuthConfigError> {
    let url = Url::parse(value).map_err(|_| AuthConfigError::InvalidUrl(role))?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || url.fragment().is_some()
    {
        return Err(AuthConfigError::InvalidUrl(role));
    }
    Ok(url)
}
fn browser_url(
    role: &'static str,
    value: &str,
    mode: TransportSecurityMode,
) -> Result<Url, AuthConfigError> {
    if mode == TransportSecurityMode::InsecureTestOnly {
        transport_url(role, value, mode)
    } else {
        https_or_loopback_url(role, value)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuthConfigError {
    #[error("LW_AUTH_CONFIG_URL_INVALID: invalid {0}")]
    InvalidUrl(&'static str),
    #[error("LW_AUTH_CONFIG_BINDING_MISSING: client ID and audience are required")]
    MissingIdentityBinding,
    #[error("LW_AUTH_CONFIG_SESSION_TTL_INVALID: session lifetime must be 60-86400 seconds")]
    InvalidSessionLifetime,
    #[error("LW_AUTH_CONFIG_ORIGIN_INVALID: allowed origins must be non-empty HTTPS origins")]
    InvalidAllowedOrigins,
    #[error("LW_AUTH_CONFIG_BINDING_MISSING: deployment auth configuration is invalid")]
    InvalidDeploymentFile,
}
