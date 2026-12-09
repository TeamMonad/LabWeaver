use crate::Error;
use serde::Deserialize;
use std::{collections::BTreeSet, net::{IpAddr, SocketAddr}, path::PathBuf};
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

/// A trusted network for the public PROXY v2 listener (M12 4.3): a base
/// address plus a prefix length, written as CIDR ("49.52.27.63/32"). Only a
/// PROXY v2 source address inside one of these belongs to a haproxy
/// public-entry node; everything else is closed without a response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrustedCidr {
    network: IpAddr,
    prefix: u8,
}

impl TrustedCidr {
    #[must_use]
    pub fn contains(&self, address: IpAddr) -> bool {
        match (self.network, address) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                if self.prefix > 32 {
                    return false;
                }
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                u32::from(network) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                if self.prefix > 128 {
                    return false;
                }
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.prefix)
                };
                u128::from(network) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }
}

impl std::str::FromStr for TrustedCidr {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (address, prefix) = text
            .split_once('/')
            .ok_or_else(|| "trustedProxyCidrs entry must use CIDR notation".to_owned())?;
        let network: IpAddr = address
            .parse()
            .map_err(|_| "trustedProxyCidrs entry has an invalid address".to_owned())?;
        let prefix: u8 = prefix
            .parse()
            .map_err(|_| "trustedProxyCidrs entry has an invalid prefix".to_owned())?;
        let limit = if network.is_ipv4() { 32 } else { 128 };
        if prefix > limit {
            return Err("trustedProxyCidrs prefix out of range".to_owned());
        }
        Ok(Self { network, prefix })
    }
}

impl<'de> serde::Deserialize<'de> for TrustedCidr {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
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
    pub supervisor_base: url::Url,
    pub consent_cache_seconds: u32,
    pub pat_client_id: String,
    /// The public listener that requires a PROXY v2 preamble from the haproxy
    /// public entry (M12 4.3). Absent means no public PROXY v2 listener runs;
    /// 8443 keeps serving every caller.
    #[serde(default)]
    pub public_bind_address: Option<SocketAddr>,
    /// Only PROXY v2 source addresses inside these networks (the haproxy
    /// public-entry nodes) are accepted on the public listener; anything else
    /// is closed without a response.
    #[serde(default)]
    pub trusted_proxy_cidrs: Vec<TrustedCidr>,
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
        if self.public_bind_address.is_some() && self.trusted_proxy_cidrs.is_empty() {
            return Err("publicBindAddress requires at least one trustedProxyCidrs entry".into());
        }
        Ok(())
    }
    pub fn supervisor(&self) -> Result<&Route, Error> {
        self.routes
            .iter()
            .rev()
            .find(|r| r.base_url == self.supervisor_base)
            .ok_or_else(crate::unavailable)
    }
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
            .ok_or_else(Error::not_found)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_cidr_matches_only_its_network() {
        let single: TrustedCidr = "49.52.27.63/32".parse().unwrap();
        assert!(single.contains("49.52.27.63".parse().unwrap()));
        assert!(!single.contains("49.52.27.64".parse().unwrap()));
        let quarter: TrustedCidr = "49.52.27.0/24".parse().unwrap();
        assert!(quarter.contains("49.52.27.200".parse().unwrap()));
        assert!(!quarter.contains("49.52.28.0".parse().unwrap()));
        let v6: TrustedCidr = "2001:db8::/32".parse().unwrap();
        assert!(v6.contains("2001:db8::1".parse().unwrap()));
        assert!(!v6.contains("49.52.27.63".parse().unwrap()));
        assert!("49.52.27.63/33".parse::<TrustedCidr>().is_err());
        assert!("2001:db8::/129".parse::<TrustedCidr>().is_err());
        assert!("not-a-cidr".parse::<TrustedCidr>().is_err());
    }

    #[test]
    fn trusted_cidrs_deserialize_from_camel_case_strings() {
        // The exact shape deploy/cluster_service_configs.py renders for the
        // access-gateway: camelCase keys, CIDR strings, absent when unused.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Holder {
            #[serde(default)]
            trusted_proxy_cidrs: Vec<TrustedCidr>,
            #[serde(default)]
            public_bind_address: Option<SocketAddr>,
        }
        let holder: Holder =
            serde_yaml::from_str("publicBindAddress: 0.0.0.0:8444\ntrustedProxyCidrs: ['49.52.27.63/32', '49.52.27.97/32']\n").unwrap();
        assert_eq!(holder.public_bind_address.unwrap().to_string(), "0.0.0.0:8444");
        assert_eq!(holder.trusted_proxy_cidrs.len(), 2);
        let absent: Holder = serde_yaml::from_str("{}\n").unwrap();
        assert_eq!(absent.public_bind_address, None);
        assert!(absent.trusted_proxy_cidrs.is_empty());
    }
}
