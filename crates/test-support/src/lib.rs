use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};
pub mod local;
pub mod postgres;
pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub fn var(name: &str) -> TestResult<String> {
    std::env::var(name).map_err(|error| format!("{name}: {error}").into())
}
pub fn set(name: &str) -> TestResult<BTreeSet<String>> {
    Ok(var(name)?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}
pub fn https(name: &str) -> TestResult<url::Url> {
    let url = url::Url::parse(&var(name)?)?;
    if url.scheme() != "https" {
        return Err(format!("{name} must use TLS").into());
    }
    Ok(url)
}
#[cfg(unix)]
pub fn protected(path: &Path) -> TestResult<String> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("Verification secrets must be protected".into());
    }
    Ok(std::fs::read_to_string(path)?.trim().to_owned())
}
#[cfg(not(unix))]
pub fn protected(_path: &Path) -> TestResult<String> {
    Err("Verification secrets require Unix file mode protection".into())
}
pub fn secret(name: &str) -> TestResult<String> {
    protected(Path::new(&var(name)?))
}
pub fn issuer() -> TestResult<String> {
    var("LABWEAVER_TEST_OIDC_ISSUER")
}
pub fn ca() -> TestResult<Vec<u8>> {
    Ok(std::fs::read(var("LABWEAVER_TEST_CA_FILE")?)?)
}
pub fn allowed_client_ids() -> TestResult<BTreeSet<String>> {
    set("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")
}
pub fn http() -> TestResult<reqwest::Client> {
    Ok(auth::no_redirect_http_client(
        Some(&ca()?),
        TransportSecurityMode::Strict,
    )?)
}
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
pub fn bearer(token: &str) -> TestResult<HeaderMap> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
    value.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, value);
    Ok(headers)
}
pub async fn verified_caller(
    token_file: &str,
) -> TestResult<(auth::caller::VerifiedCaller, HeaderMap)> {
    let verifier = caller_verifier(http()?).await?;
    let headers = bearer(&secret(token_file)?)?;
    Ok((verifier.authenticate(&headers).await?, headers))
}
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
pub fn verification_auth(issuer: &str) -> TestResult<Value> {
    let auth: Value =
        serde_json::from_slice(&std::fs::read(var("LABWEAVER_VERIFICATION_AUTH_FILE")?)?)?;
    if auth["issuer"].as_str() != Some(issuer) {
        return Err("Verification realm mismatch".into());
    }
    Ok(auth)
}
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
