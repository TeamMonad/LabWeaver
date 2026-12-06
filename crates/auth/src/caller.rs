use crate::{
    BearerClaims, ServiceAuthConfig, ServiceAuthError, ServiceIdentity, ServiceTokenClient,
    ServiceTokenClientError, ServiceTokenVerifier,
};
use http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use jwt_authorizer::{Authorizer, JwtAuthorizer, Refresh, RefreshStrategy, Validation};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
pub const CALLER_TOKEN: &str = "x-labweaver-caller-token";
pub const TENANT: &str = "x-labweaver-tenant";
pub const SUBJECT: &str = "x-labweaver-subject";
#[derive(Clone)]
pub struct VerifiedCaller {
    pub claims: BearerClaims,
    pub issuer: String,
    token: String,
}
impl VerifiedCaller {
    #[must_use]
    pub fn client_id(&self) -> &str {
        self.claims.azp.as_deref().unwrap_or("")
    }
    #[must_use]
    pub fn platform_admin(&self) -> bool {
        self.claims
            .claims
            .get("realm_access")
            .and_then(|v| v.get("roles"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|roles| roles.iter().any(|v| v.as_str() == Some("platform_admin")))
    }
}
#[derive(Clone)]
pub struct CallerTokenVerifier {
    authorizer: Arc<Authorizer<BearerClaims>>,
    issuer: String,
}
impl CallerTokenVerifier {
    pub async fn discover(
        config: &ServiceAuthConfig,
        http: reqwest::Client,
    ) -> Result<Self, ServiceAuthError> {
        if config.audience != "labweaver-api" {
            return Err(ServiceAuthError::InvalidConfig);
        }
        let algorithms = super::jwt::parse_algorithms(&config.jwt_algorithms)
            .map_err(|_| ServiceAuthError::InvalidConfig)?;
        let authorizer = JwtAuthorizer::from_oidc(config.issuer.as_str())
            .http_client(http)
            .validation(
                Validation::new()
                    .iss(&[config.issuer.as_str()])
                    .aud(&["labweaver-api"])
                    .nbf(true)
                    .leeway(0)
                    .algs(algorithms),
            )
            .check(|claims: &BearerClaims| {
                !claims.sub.is_empty() && claims.azp.as_ref().is_some_and(|v| !v.is_empty())
            })
            .refresh(Refresh {
                strategy: RefreshStrategy::KeyNotFound,
                refresh_interval: Duration::from_secs(config.jwks_refresh_seconds),
                retry_interval: Duration::from_secs(config.jwks_retry_seconds),
            })
            .build()
            .await
            .map_err(|_| ServiceAuthError::JwksUnavailable)?;
        Ok(Self {
            authorizer: Arc::new(authorizer),
            issuer: config.issuer.to_string(),
        })
    }
    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> Result<VerifiedCaller, ServiceAuthError> {
        if headers.get_all(AUTHORIZATION).iter().count() != 1 {
            return Err(ServiceAuthError::CredentialsMissing);
        }
        let header = headers
            .get(AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .ok_or(ServiceAuthError::CredentialsMissing)?;
        let token = header
            .strip_prefix("Bearer ")
            .filter(|v| !v.is_empty())
            .ok_or(ServiceAuthError::CredentialsMissing)?;
        self.verify(token).await
    }
    async fn verify(&self, token: &str) -> Result<VerifiedCaller, ServiceAuthError> {
        let claims = self
            .authorizer
            .check_auth(token)
            .await
            .map_err(|error| match error {
                jwt_authorizer::error::AuthError::JwksRefreshError(_) => {
                    ServiceAuthError::JwksUnavailable
                }
                _ => ServiceAuthError::TokenRejected,
            })?
            .claims;
        if claims.exp <= time::OffsetDateTime::now_utc().unix_timestamp() {
            return Err(ServiceAuthError::TokenExpired);
        }
        Ok(VerifiedCaller {
            claims,
            issuer: self.issuer.clone(),
            token: token.to_owned(),
        })
    }
    pub async fn authenticate_forwarded(
        &self,
        service: &ServiceTokenVerifier,
        headers: &HeaderMap,
    ) -> Result<(ServiceIdentity, VerifiedCaller), ServiceAuthError> {
        let identity = service
            .authenticate_with_permission(headers, "invoke")
            .await?;
        if headers.get_all(CALLER_TOKEN).iter().count() != 1 {
            return Err(ServiceAuthError::CredentialsMissing);
        }
        let token = headers
            .get(CALLER_TOKEN)
            .and_then(|h| h.to_str().ok())
            .ok_or(ServiceAuthError::CredentialsMissing)?;
        Ok((identity, self.verify(token).await?))
    }
}
pub async fn forward_caller(
    headers: &mut HeaderMap,
    caller: &VerifiedCaller,
    tokens: &ServiceTokenClient,
    target: &url::Url,
    audience: &str,
    permissions: &BTreeSet<String>,
) -> Result<(), ServiceTokenClientError> {
    if target.scheme() != "https" {
        return Err(ServiceTokenClientError::InvalidConfig(
            crate::ServiceAuthConfigError::InvalidIssuer,
        ));
    }
    headers.remove(CALLER_TOKEN);
    headers.remove(AUTHORIZATION);
    let mut value = HeaderValue::from_str(&caller.token).map_err(|_| {
        ServiceTokenClientError::InvalidConfig(crate::ServiceAuthConfigError::MissingBinding)
    })?;
    value.set_sensitive(true);
    headers.insert(CALLER_TOKEN, value);
    tokens.bearer_auth_for(headers, audience, permissions).await
}
pub fn delegation_headers(
    headers: &HeaderMap,
    may_delegate: bool,
) -> Result<Option<(String, String)>, ServiceAuthError> {
    let tenant = headers.get(TENANT);
    let subject = headers.get(SUBJECT);
    if tenant.is_none() && subject.is_none() {
        return Ok(None);
    }
    if !may_delegate
        || headers.get_all(TENANT).iter().count() != 1
        || headers.get_all(SUBJECT).iter().count() != 1
    {
        return Err(ServiceAuthError::PermissionDenied);
    }
    let parse = |value: Option<&HeaderValue>| {
        value
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or(ServiceAuthError::PermissionDenied)
    };
    Ok(Some((parse(tenant)?, parse(subject)?)))
}
