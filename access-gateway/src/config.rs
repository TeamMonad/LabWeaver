//! Deployment-controlled route and identity configuration.
use crate::Error;
use serde::Deserialize;
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    pub prefixes: Vec<String>,
    pub base_url: url::Url,
    pub audience: String,
    pub enabled: bool,
}
impl Route {
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        self.enabled
            && self
                .prefixes
                .iter()
                .any(|p| path == p || path.strip_prefix(p).is_some_and(|s| s.starts_with('/')))
    }
}
/// Static-only origin; never receives platform credentials or service tokens.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Web {
    pub upstream: url::Url,
    pub ca_file: Option<PathBuf>,
}
impl Web {
    pub fn client(&self) -> Result<reqwest::Client, Box<dyn std::error::Error>> {
        let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if let Some(path) = &self.ca_file {
            builder = builder
                .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(path)?)?);
        }
        Ok(builder.build()?)
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub bind_address: String,
    pub portal_origin: url::Url,
    pub runtime_base_domain: String,
    pub issuer: String,
    pub browser_client_id: String,
    pub browser_client_secret_ref: PathBuf,
    pub service_client_id: String,
    pub service_client_secret_ref: PathBuf,
    pub allowed_client_ids: BTreeSet<String>,
    pub jwt_algorithms: BTreeSet<String>,
    pub ca_secret_ref: PathBuf,
    pub certificate_secret_ref: PathBuf,
    pub private_key_secret_ref: PathBuf,
    pub database_url_secret_ref: PathBuf,
    pub session_keyring_secret_ref: PathBuf,
    pub active_session_key_id: String,
    pub migrations_root: PathBuf,
    pub session_ttl_seconds: u32,
    pub session_idle_seconds: u32,
    pub routes: Vec<Route>,
    pub web: Web,
    #[serde(default)]
    pub web_upstream_plain_http_in_cluster: bool,
    /// Supervisor origin of the internal consent and audit endpoints; a route with this
    /// `baseUrl` supplies the service-token audience.
    pub supervisor_base: url::Url,
    /// Seconds a Supervisor consent answer is reused per subject.
    pub consent_cache_seconds: u32,
    /// Public Keycloak client (PKCE S256, `offline_access`) backing personal access tokens.
    pub pat_client_id: String,
}
impl Config {
    pub fn validate(&self) -> Result<(), Box<dyn std::error::Error>> {
        let portal = self
            .portal_origin
            .host_str()
            .ok_or("portal hostname missing")?;
        if self.portal_origin.scheme() != "https"
            || self.portal_origin.path() != "/"
            || self.portal_origin.query().is_some()
            || self.portal_origin.fragment().is_some()
            || !self.portal_origin.username().is_empty()
            || self.portal_origin.password().is_some()
            || !matches!(url::Host::parse(&self.runtime_base_domain), Ok(url::Host::Domain(host)) if host == self.runtime_base_domain && host.contains('.'))
            || portal == self.runtime_base_domain
            || portal.ends_with(&format!(".{}", self.runtime_base_domain))
            || self.session_ttl_seconds == 0
            || self.session_idle_seconds == 0
            || self.session_idle_seconds > self.session_ttl_seconds
        {
            return Err("invalid portal/runtime separation or session policy".into());
        }
        let web = &self.web.upstream;
        if !matches!(web.scheme(), "https" | "http")
            || (web.scheme() == "http" && !self.web_upstream_plain_http_in_cluster)
            || (web.scheme() == "https" && self.web.ca_file.is_none())
            || web.host_str().is_none()
            || web.path() != "/"
            || web.query().is_some()
            || web.fragment().is_some()
            || !web.username().is_empty()
            || web.password().is_some()
        {
            return Err("web requires an HTTPS origin with caFile, or explicit static-only plain HTTP opt-in".into());
        }
        for route in &self.routes {
            if route.base_url.scheme() != "https"
                || route.base_url.host_str().is_none()
                || route.base_url.path() != "/"
                || route.base_url.query().is_some()
                || route.base_url.fragment().is_some()
                || !route.base_url.username().is_empty()
                || route.base_url.password().is_some()
                || route.audience.is_empty()
                || route.prefixes.is_empty()
                || route
                    .prefixes
                    .iter()
                    .any(|p| !p.starts_with('/') || p.ends_with('/'))
            {
                return Err("route requires HTTPS origin, audience and absolute prefixes".into());
            }
        }
        if self.supervisor().is_err() {
            return Err("supervisorBase must equal the baseUrl of a configured route".into());
        }
        if !(1..=300).contains(&self.consent_cache_seconds) || self.pat_client_id.is_empty() {
            return Err("consent cache must be 1..=300 seconds and the PAT client set".into());
        }
        Ok(())
    }
    /// The Supervisor upstream used for internal consent and audit calls.
    pub fn supervisor(&self) -> Result<&Route, Error> {
        self.routes
            .iter()
            .rev()
            .find(|r| r.base_url == self.supervisor_base)
            .ok_or_else(Error::unavailable)
    }
    /// Interactive user clients: the configured allowlist and the PAT client. Service
    /// clients (consumers, including their delegated end users) are not interactive.
    #[must_use]
    pub fn interactive(&self, client_id: &str) -> bool {
        self.allowed_client_ids.contains(client_id) || client_id == self.pat_client_id
    }
    pub fn route(&self, path: &str) -> Result<&Route, Error> {
        self.routes
            .iter()
            .filter(|r| r.matches(path))
            .max_by_key(|r| {
                r.prefixes
                    .iter()
                    .filter(|p| path.starts_with(p.as_str()))
                    .map(String::len)
                    .max()
                    .unwrap_or(0)
            })
            .ok_or(Error(http::StatusCode::NOT_FOUND, "not_found"))
    }
    pub fn auth(&self) -> Result<auth::AuthConfig, Box<dyn std::error::Error>> {
        Ok(auth::AuthConfig::new_with_transport_security(
            &self.issuer,
            self.browser_client_id.clone(),
            self.portal_origin.join("auth/callback")?.as_str(),
            self.portal_origin.as_str(),
            "labweaver-api".into(),
            BTreeSet::from([self.portal_origin.origin().ascii_serialization()]),
            u64::from(self.session_ttl_seconds),
            auth::TransportSecurityMode::Strict,
        )?)
    }
}
