use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};

use serde::Deserialize;
use url::Url;

/// TLS policy for auth authority clients.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum TransportSecurityMode {
    /// Require HTTPS and use either the system roots or an exclusive configured CA bundle.
    #[default]
    Strict,
    /// Permit loopback-only HTTP and invalid server certificates for disposable tests.
    InsecureTestOnly,
}

/// Explicit runtime configuration for the Keycloak relying party.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthConfig {
    /// Exact OIDC issuer URL discovered at startup.
    pub issuer: Url,
    /// Client identifier expected by Keycloak and token validation.
    pub client_id: String,
    /// Exact browser callback URL registered at Keycloak.
    pub redirect_uri: Url,
    /// Exact post-logout browser destination registered at Keycloak.
    pub post_logout_redirect_uri: Url,
    /// Required bearer-token audience.
    pub audience: String,
    /// Origins allowed to submit cookie-authenticated mutations.
    pub allowed_origins: BTreeSet<String>,
    /// Absolute BFF session lifetime in seconds.
    pub session_ttl_seconds: u64,
    /// Transport policy applied to Discovery and every discovered endpoint.
    pub transport_security: TransportSecurityMode,
}

/// OIDC fields that vary by deployment.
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
    /// Validates all URL, origin, and lifetime invariants before any listener is opened.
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

    /// Validates auth configuration against an explicit transport policy.
    #[allow(clippy::too_many_arguments, reason = "mirrors the deployment contract")]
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

    /// Resolves a portal path against the configured browser origin.
    /// Query and fragment are retained; external and ambiguous URL forms fail closed.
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

/// Configuration failures that must stop startup.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuthConfigError {
    /// A URL is malformed or violates the transport policy.
    #[error("LW_AUTH_CONFIG_URL_INVALID: invalid {0}")]
    InvalidUrl(&'static str),
    /// Client and audience must be explicit.
    #[error("LW_AUTH_CONFIG_BINDING_MISSING: client ID and audience are required")]
    MissingIdentityBinding,
    /// Sessions cannot be unbounded.
    #[error("LW_AUTH_CONFIG_SESSION_TTL_INVALID: session lifetime must be 60-86400 seconds")]
    InvalidSessionLifetime,
    /// Browser mutation origins must be exact HTTPS origins.
    #[error("LW_AUTH_CONFIG_ORIGIN_INVALID: allowed origins must be non-empty HTTPS origins")]
    InvalidAllowedOrigins,
    /// Deployment YAML was malformed or violated mandatory security invariants.
    #[error("LW_AUTH_CONFIG_BINDING_MISSING: deployment auth configuration is invalid")]
    InvalidDeploymentFile,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{AuthConfig, TransportSecurityMode};

    fn portal_config() -> Result<AuthConfig, super::AuthConfigError> {
        AuthConfig::new(
            "https://issuer.example.test/realms/labweaver",
            "web".into(),
            "https://portal.example.test/auth/callback",
            "https://portal.example.test/",
            "api".into(),
            BTreeSet::from(["https://portal.example.test".into()]),
            900,
        )
    }

    #[test]
    fn login_return_target_keeps_local_path_query_and_fragment()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = portal_config()?;
        assert_eq!(
            config.login_return_url(None)?.as_str(),
            "https://portal.example.test/"
        );
        assert_eq!(
            config
                .login_return_url(Some("/researcher/workspaces?project=p#active"))?
                .as_str(),
            "https://portal.example.test/researcher/workspaces?project=p#active"
        );
        for invalid in [
            "",
            "https://attacker.invalid/",
            "https://portal.example.test/",
            "//attacker.invalid/",
            "/\\attacker.invalid/",
            " /work",
            "/work\r\nLocation: https://attacker.invalid",
            "javascript:alert(1)",
            "../work",
        ] {
            assert!(
                config.login_return_url(Some(invalid)).is_err(),
                "accepted {invalid:?}"
            );
        }
        assert!(
            config
                .login_return_url(Some(&format!("/{}", "a".repeat(2048))))
                .is_err()
        );
        // An encoded slash stays a path on our origin; it is never decoded into an authority.
        assert_eq!(
            config
                .login_return_url(Some("/%2f%2fattacker.invalid"))?
                .origin(),
            config.redirect_uri.origin()
        );
        Ok(())
    }

    #[test]
    fn callback_and_default_destination_are_pinned() -> Result<(), Box<dyn std::error::Error>> {
        let valid = portal_config()?;
        for callback in [
            "https://portal.example.test/wrong",
            "https://portal.example.test/auth/callback?next=x",
            "https://portal.example.test/auth/callback#fragment",
            "https://user:pass@portal.example.test/auth/callback",
        ] {
            assert!(
                AuthConfig::new(
                    valid.issuer.as_str(),
                    "web".into(),
                    callback,
                    valid.post_logout_redirect_uri.as_str(),
                    "api".into(),
                    valid.allowed_origins.clone(),
                    900
                )
                .is_err()
            );
        }
        for destination in [
            "https://attacker.invalid/",
            "https://user:pass@portal.example.test/",
        ] {
            assert!(
                AuthConfig::new(
                    valid.issuer.as_str(),
                    "web".into(),
                    valid.redirect_uri.as_str(),
                    destination,
                    "api".into(),
                    valid.allowed_origins.clone(),
                    900
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn configuration_rejects_insecure_issuer_and_unbounded_session() {
        let origins = BTreeSet::from(["https://portal.example.test/".to_owned()]);
        assert!(
            AuthConfig::new(
                "http://issuer.example.test/realms/labweaver",
                "web".into(),
                "https://portal.example.test/auth/callback",
                "https://portal.example.test/",
                "labweaver-api".into(),
                origins.clone(),
                900,
            )
            .is_err()
        );
        assert!(
            AuthConfig::new(
                "https://issuer.example.test/realms/labweaver",
                "web".into(),
                "https://portal.example.test/auth/callback",
                "https://portal.example.test/",
                "labweaver-api".into(),
                origins,
                0,
            )
            .is_err()
        );
    }

    #[test]
    fn insecure_transport_is_explicit_and_loopback_only() {
        let local = AuthConfig::new_with_transport_security(
            "http://127.0.0.1:8081/realms/labweaver",
            "web".into(),
            "http://127.0.0.1:8080/auth/callback",
            "http://127.0.0.1:8080/",
            "api".into(),
            BTreeSet::from(["http://127.0.0.1:8080".to_owned()]),
            900,
            TransportSecurityMode::InsecureTestOnly,
        );
        assert!(local.is_ok());
        let remote = AuthConfig::new_with_transport_security(
            "http://keycloak.example.test/realms/labweaver",
            "web".into(),
            "http://127.0.0.1:8080/auth/callback",
            "http://127.0.0.1:8080/",
            "api".into(),
            BTreeSet::from(["http://127.0.0.1:8080".to_owned()]),
            900,
            TransportSecurityMode::InsecureTestOnly,
        );
        assert!(remote.is_err());
    }
}
