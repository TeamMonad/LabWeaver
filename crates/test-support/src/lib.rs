//! Verification inputs shared by the integration tests that run in the stage test Job.
//!
//! The runner (`containers/cluster-tests.py` with `cluster_auth.py`) exports every
//! `LABWEAVER_TEST_*` variable read here; secret values arrive as 0600 files. Each reader
//! fails when its variable, file or endpoint is missing or malformed. Nothing is skipped:
//! a test without its inputs is a failed test.
#![allow(
    clippy::missing_errors_doc,
    reason = "every reader fails the same way: the input is absent or malformed"
)]
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

pub mod postgres;

/// Result of one test or fixture step.
pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The value of an environment variable, naming it when absent.
pub fn var(name: &str) -> TestResult<String> {
    std::env::var(name).map_err(|error| format!("{name}: {error}").into())
}

/// A comma-separated variable as a set; blank entries are dropped.
pub fn set(name: &str) -> TestResult<BTreeSet<String>> {
    Ok(var(name)?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

/// A variable holding an `https` URL.
pub fn https(name: &str) -> TestResult<url::Url> {
    let url = url::Url::parse(&var(name)?)?;
    if url.scheme() != "https" {
        return Err(format!("{name} must use TLS").into());
    }
    Ok(url)
}

/// The trimmed content of a secret file that only its owner may read.
pub fn protected(path: &Path) -> TestResult<String> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("Verification secrets must be protected".into());
    }
    Ok(std::fs::read_to_string(path)?.trim().to_owned())
}

/// The trimmed content of the protected file a `*_FILE` variable points at
/// (access tokens, passwords, client secrets).
pub fn secret(name: &str) -> TestResult<String> {
    protected(Path::new(&var(name)?))
}

/// `LABWEAVER_TEST_OIDC_ISSUER`: the stage realm.
pub fn issuer() -> TestResult<String> {
    var("LABWEAVER_TEST_OIDC_ISSUER")
}

/// `LABWEAVER_TEST_CA_FILE`: the PEM bundle trusted for the realm and the stage services.
pub fn ca() -> TestResult<Vec<u8>> {
    Ok(std::fs::read(var("LABWEAVER_TEST_CA_FILE")?)?)
}

/// `LABWEAVER_TEST_ALLOWED_CLIENT_IDS`: the interactive clients a caller token may come from.
pub fn allowed_client_ids() -> TestResult<BTreeSet<String>> {
    set("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")
}

/// A strict, non-redirecting HTTPS client trusting the stage CA.
pub fn http() -> TestResult<reqwest::Client> {
    Ok(auth::no_redirect_http_client(
        Some(&ca()?),
        TransportSecurityMode::Strict,
    )?)
}

/// The caller-token verifier of an API service: audience `labweaver-api`, RS256,
/// 600 s max age, 5 s skew, over the stage realm's discovery document.
pub async fn caller_verifier(http: reqwest::Client) -> TestResult<CallerTokenVerifier> {
    Ok(CallerTokenVerifier::discover(
        &ServiceAuthConfig::new(
            &issuer()?,
            "labweaver-api".into(),
            allowed_client_ids()?,
            BTreeSet::new(),
            BTreeSet::from(["RS256".into()]),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http,
    )
    .await?)
}

/// `Authorization: Bearer <token>`, marked sensitive.
pub fn bearer(token: &str) -> TestResult<HeaderMap> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
    value.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, value);
    Ok(headers)
}

/// Verifies the access token in the file `token_file` names (for example
/// `LABWEAVER_TEST_USER_A_TOKEN_FILE`) exactly as an API service would, returning the
/// caller and the bearer headers that carried it.
pub async fn verified_caller(
    token_file: &str,
) -> TestResult<(auth::caller::VerifiedCaller, HeaderMap)> {
    let verifier = caller_verifier(http()?).await?;
    let headers = bearer(&secret(token_file)?)?;
    Ok((verifier.authenticate(&headers).await?, headers))
}

/// A client-credentials token source for Keycloak's `realm-management` audience at
/// `issuer`, from the client id variable and the protected secret file variable (the
/// Supervisor's directory and admin clients).
pub async fn realm_management_tokens(
    http: &reqwest::Client,
    issuer: &str,
    client_id: &str,
    secret_file: &str,
) -> TestResult<auth::ServiceTokenClient> {
    Ok(auth::ServiceTokenClient::discover(
        auth::ServiceTokenClientConfig::new(
            issuer,
            var(client_id)?,
            secret(secret_file)?,
            "realm-management".into(),
            BTreeSet::new(),
            30,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?)
}

/// `LABWEAVER_VERIFICATION_AUTH_FILE`: the runner's description of the verification realm
/// (`passwordClient`, `users`, `admin`, ...), refused unless it describes `issuer`.
pub fn verification_auth(issuer: &str) -> TestResult<Value> {
    let auth: Value =
        serde_json::from_slice(&std::fs::read(var("LABWEAVER_VERIFICATION_AUTH_FILE")?)?)?;
    if auth["issuer"].as_str() != Some(issuer) {
        return Err("Verification realm mismatch".into());
    }
    Ok(auth)
}

/// Mints an access token for `user` (an entry of `auth["users"]` or `auth["admin"]`) with
/// the verification realm's password client at `token_endpoint`.
pub async fn password_grant(
    http: &reqwest::Client,
    token_endpoint: &str,
    auth: &Value,
    user: &Value,
) -> TestResult<String> {
    let client = &auth["passwordClient"];
    let field = |value: &Value, name: &str| -> TestResult<String> {
        Ok(value[name]
            .as_str()
            .ok_or_else(|| format!("Verification auth lacks {name}"))?
            .to_owned())
    };
    let form = [
        ("grant_type", "password".to_owned()),
        ("client_id", field(client, "clientId")?),
        ("client_secret", field(client, "clientSecret")?),
        ("username", field(user, "username")?),
        ("password", field(user, "password")?),
    ];
    let response: Value = http
        .post(token_endpoint)
        .form(&form)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(response["access_token"]
        .as_str()
        .ok_or("Token response lacks access_token")?
        .to_owned())
}
