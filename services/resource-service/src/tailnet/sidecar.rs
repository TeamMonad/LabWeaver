//! The VPN pods have one narrowly bound OAuth client each, never the Resource
//! application configuration. Their service tokens are not general Resource callers.
use crate::{Error, api::ApiState};
use auth::{
    ServiceAuthConfig, ServiceTokenClient, ServiceTokenClientConfig, ServiceTokenVerifier,
    TransportSecurityMode,
};
use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use http::{HeaderMap, Method, header};
use serde::Deserialize;
use std::{collections::BTreeSet, path::PathBuf, sync::Arc, time::Duration};
use url::Url;

const AUDIENCE: &str = "labweaver-resource";
const DNS: &str = "labweaver-tailnet-dns";
const AUDIT: &str = "labweaver-access-audit";
const DNS_PATH: &str = "/internal/v1/tailnet/dns-records";
const FLOWS_PATH: &str = "/internal/v1/tailnet/flows";

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Role {
    Dns,
    Audit,
}

impl Role {
    fn binding(self) -> (&'static str, Method, &'static str) {
        match self {
            Self::Dns => (DNS, Method::GET, DNS_PATH),
            Self::Audit => (AUDIT, Method::POST, FLOWS_PATH),
        }
    }
}

pub fn is_sidecar(id: &str) -> bool {
    matches!(id, DNS | AUDIT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    issuer: String,
    ca_secret_ref: PathBuf,
    service_client_id: String,
    service_client_secret_ref: PathBuf,
    internal_base: Url,
    dns_records_path: Option<PathBuf>,
    network: Option<String>,
}

enum Destination {
    Records(PathBuf),
    Flows(String),
}

impl Config {
    fn parse(role: Role, bytes: &[u8]) -> Result<(Self, Destination), &'static str> {
        // A YAML decoding error can contain an entire line of the supplied file.
        let mut config: Self = serde_yaml::from_slice(bytes).map_err(|_| "Invalid sidecar YAML")?;
        if config.service_client_id != role.binding().0 {
            return Err("Sidecar client does not match the selected mode");
        }
        let base = &config.internal_base;
        if base.scheme() != "https"
            || base.path() != "/"
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("Sidecar internalBase must be an HTTPS origin");
        }
        if !config.ca_secret_ref.is_absolute() || !config.service_client_secret_ref.is_absolute() {
            return Err("Sidecar secret references must be absolute paths");
        }
        let destination = match (role, config.dns_records_path.take(), config.network.take()) {
            (Role::Dns, Some(path), None) if path.is_absolute() && path.file_name().is_some() => {
                Destination::Records(path)
            }
            (Role::Audit, None, Some(network)) => {
                crate::attached_network::validate_access_block(&network)
                    .map_err(|_| "Invalid sidecar access network")?;
                Destination::Flows(network)
            }
            _ => return Err("Specify only dnsRecordsPath for DNS or network for access audit"),
        };
        Ok((config, destination))
    }
}

pub(crate) struct Client {
    http: reqwest::Client,
    tokens: ServiceTokenClient,
    method: Method,
    target: Url,
}

impl Client {
    pub(crate) async fn request(&self) -> Result<reqwest::RequestBuilder, Error> {
        let mut headers = HeaderMap::new();
        self.tokens
            .bearer_auth(&mut headers)
            .await
            .map_err(|_| Error::unavailable("Resource authentication unavailable"))?;
        Ok(self
            .http
            .request(self.method.clone(), self.target.clone())
            .headers(headers)
            .timeout(Duration::from_secs(20)))
    }
}

pub async fn run(role: Role, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let (config, destination) = Config::parse(role, bytes)?;
    let (_, method, path) = role.binding();
    let target = config.internal_base.join(path)?;
    let ca = std::fs::read(config.ca_secret_ref)?;
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let tokens = ServiceTokenClient::discover(
        ServiceTokenClientConfig::new(
            &config.issuer,
            config.service_client_id,
            crate::settings::read_secret(&config.service_client_secret_ref)?,
            AUDIENCE.into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let client = Client { http, tokens, method, target };
    match destination {
        Destination::Records(path) => super::run_dns(client, path).await,
        Destination::Flows(network) => crate::access_audit::run(client, network).await,
    }
}

/// Deliberately separate from the verifier for service and forwarded-user routes.
pub async fn routes(
    state: Arc<ApiState>,
    issuer: &str,
    algorithms: BTreeSet<String>,
) -> Result<Router, Box<dyn std::error::Error>> {
    let verifier = ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            issuer,
            AUDIENCE.into(),
            BTreeSet::from([DNS.into(), AUDIT.into()]),
            BTreeSet::from(["invoke".into()]),
            algorithms,
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        state.identity.http.clone(),
    )
    .await?;
    Ok(Router::new()
        .route(DNS_PATH, get(super::internal_dns_records))
        .route(FLOWS_PATH, post(super::internal_flows))
        .route_layer(middleware::from_fn_with_state(verifier, authenticate))
        .with_state(state))
}

fn allowed(client_id: &str, method: &Method, path: &str) -> bool {
    [Role::Dns, Role::Audit].into_iter().any(|role| {
        let (client, verb, route) = role.binding();
        client_id == client && method == verb && path == route
    })
}

async fn authenticate(
    State(verifier): State<ServiceTokenVerifier>,
    request: Request,
    next: Next,
) -> Result<Response, Error> {
    let headers = request.headers();
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1
        || headers.contains_key(header::COOKIE)
        || headers.keys().any(|name| name.as_str().starts_with("x-labweaver-"))
    {
        return Err(Error::unauthenticated());
    }
    let service = verifier
        .authenticate_with_permission(headers, "invoke")
        .await
        .map_err(|_| Error::unauthenticated())?;
    if service.permissions.len() != 1
        || !allowed(&service.client_id, request.method(), request.uri().path())
    {
        return Err(Error::forbidden());
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vpn_client_cannot_cross_roles_or_use_other_resource_routes() {
        assert!(allowed(DNS, &Method::GET, DNS_PATH));
        assert!(allowed(AUDIT, &Method::POST, FLOWS_PATH));
        assert!(!allowed(DNS, &Method::POST, FLOWS_PATH));
        assert!(!allowed(AUDIT, &Method::GET, DNS_PATH));
        assert!(!allowed(DNS, &Method::HEAD, DNS_PATH));
        assert!(!allowed(AUDIT, &Method::GET, FLOWS_PATH));
        for client in [DNS, AUDIT] {
            assert!(!allowed(client, &Method::GET, "/internal/v1/usage"));
            assert!(!allowed(client, &Method::GET, "/api/v1/admin/devices/flows"));
        }
        assert!(!allowed("labweaver-access-gateway", &Method::GET, DNS_PATH));
    }

    #[test]
    fn sidecars_reject_application_secrets_wrong_mode_and_unsafe_targets() {
        let mut config = json!({
            "issuer":"https://issuer.example/realms/test", "caSecretRef":"/etc/ca.pem",
            "serviceClientSecretRef":"/etc/oauth", "serviceClientId":DNS,
            "internalBase":"https://resource-service.example:8443/", "dnsRecordsPath":"/shared/extra.json"
        });
        let valid = |role, value: &serde_json::Value| Config::parse(role, &serde_json::to_vec(value).unwrap()).is_ok();
        assert!(valid(Role::Dns, &config));
        assert!(!valid(Role::Audit, &config));
        for (key, value) in [
            ("databaseUrlSecretRef", "/etc/db"),
            ("serviceClientId", "labweaver-resource"),
            ("internalBase", "http://resource-service.example/"),
            ("internalBase", "https://user@resource-service.example/"),
            ("dnsRecordsPath", "relative"),
            ("network", "10.0.0.0/16"),
        ] {
            let mut invalid = config.clone();
            invalid[key] = json!(value);
            assert!(!valid(Role::Dns, &invalid));
        }
        config.as_object_mut().unwrap().remove("dnsRecordsPath");
        config["serviceClientId"] = json!(AUDIT);
        config["network"] = json!("10.0.0.0/16");
        assert!(valid(Role::Audit, &config));
        config["network"] = json!("10.0.0.0/27");
        assert!(!valid(Role::Audit, &config));
    }
}
