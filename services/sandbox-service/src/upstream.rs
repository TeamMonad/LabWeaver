//! TLS-only service calls with independently verified caller propagation.
use crate::Error;
use auth::{
    ServiceTokenClient,
    caller::{VerifiedCaller, forward_caller},
};
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone)]
pub struct Upstream {
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub base: url::Url,
    pub audience: String,
}
impl Upstream {
    pub async fn headers(
        &self,
        caller: &VerifiedCaller,
        original: &HeaderMap,
    ) -> Result<HeaderMap, Error> {
        let mut headers = HeaderMap::new();
        for name in [auth::caller::TENANT, auth::caller::SUBJECT] {
            if let Some(value) = original.get(name) {
                headers.insert(name, value.clone());
            }
        }
        forward_caller(
            &mut headers,
            caller,
            &self.tokens,
            &self.base,
            &self.audience,
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::forbidden())?;
        Ok(headers)
    }
    /// Service-only credentials (no caller, no continuation), e.g. profile validation and
    /// builtin image lookup on Resource's service-only internal routes.
    pub async fn service_headers(&self) -> Result<HeaderMap, Error> {
        let mut headers = HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut headers,
                &self.audience,
                &BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| Error::forbidden())?;
        Ok(headers)
    }
    pub async fn worker_headers(&self, operation: Uuid) -> Result<HeaderMap, Error> {
        let mut headers = self.service_headers().await?;
        headers.insert(
            "x-labweaver-on-behalf-of-operation",
            http::HeaderValue::from_str(&operation.to_string())
                .map_err(|_| Error::invalid("invalid operation"))?,
        );
        Ok(headers)
    }
    pub async fn json(
        &self,
        method: http::Method,
        path: &str,
        headers: HeaderMap,
        body: Option<&Value>,
    ) -> Result<Value, Error> {
        let target = self
            .base
            .join(path)
            .map_err(|_| Error::invalid("Invalid service path"))?;
        if target.scheme() != "https" || target.origin() != self.base.origin() {
            return Err(Error::forbidden());
        }
        let mut request = self.http.request(method, target).headers(headers);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status();
        if !status.is_success() {
            // A non-JSON or empty error body (e.g. a router 404) must not become a
            // transport failure; the upstream status is the fact to relay.
            let body = response.json::<Value>().await.unwrap_or(Value::Null);
            return Err(problem(status, &body));
        }
        if status == http::StatusCode::NO_CONTENT {
            Ok(Value::Null)
        } else {
            Ok(response.json().await?)
        }
    }
}
/// Upstream problem relayed with its HTTP status, registered diagnostic code and detail.
#[must_use]
pub fn problem(status: http::StatusCode, body: &Value) -> Error {
    Error::new(
        status,
        crate::known_code(body["diagnosticCode"].as_str()),
        body["detail"]
            .as_str()
            .unwrap_or("Upstream rejected request"),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resource_profile_rejections_are_relayed_unchanged() {
        for (status, code) in [
            (
                http::StatusCode::UNPROCESSABLE_ENTITY,
                "image_capability_missing",
            ),
            (http::StatusCode::CONFLICT, "capability_unavailable"),
            (http::StatusCode::CONFLICT, "egress_unavailable"),
            (http::StatusCode::UNPROCESSABLE_ENTITY, "volume_requires_vm"),
        ] {
            let error = problem(
                status,
                &json!({"diagnosticCode":code,"detail":"image lacks docker=ok","status":status.as_u16()}),
            );
            assert_eq!(
                (error.status, error.code.as_str(), error.detail.as_str()),
                (status, code, "image lacks docker=ok")
            );
        }
        let unknown = problem(
            http::StatusCode::BAD_GATEWAY,
            &json!({"diagnosticCode":"LW_SOMETHING"}),
        );
        assert_eq!(unknown.code, "cluster_unavailable");
        assert_eq!(unknown.status, http::StatusCode::BAD_GATEWAY);
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub admin: bool,
    pub scope: persistence::mutation::MutationScope,
    pub consumer_key: String,
    pub tenant: String,
    pub consumer: Option<contracts::platform::Consumer>,
}
impl Actor {
    pub fn from_caller(
        caller: &VerifiedCaller,
        consumer: Option<contracts::platform::Consumer>,
        headers: &HeaderMap,
    ) -> Result<Self, Error> {
        let mut subject = caller.claims.sub.clone();
        let mut tenant = String::new();
        let (scope, consumer_key) = if let Some(consumer) = &consumer {
            if !consumer.settings.enabled || consumer.client_id != caller.client_id() {
                return Err(Error::forbidden());
            }
            if let Some((t, s)) =
                auth::caller::delegation_headers(headers, consumer.settings.can_delegate_subject)
                    .map_err(|_| Error::forbidden())?
            {
                tenant = t;
                subject = s;
            } else {
                tenant = caller.client_id().into();
            }
            if !consumer.settings.allowed_tenants.contains(&tenant) {
                return Err(Error::forbidden());
            }
            (
                persistence::mutation::MutationScope::Delegated {
                    issuer: caller.issuer.clone(),
                    consumer_id: consumer.consumer_id,
                    tenant_id: tenant.clone(),
                    subject_id: subject.clone(),
                },
                consumer.consumer_id.to_string(),
            )
        } else {
            auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
            let scope = persistence::mutation::MutationScope::User {
                issuer: caller.issuer.clone(),
                client_id: caller.client_id().into(),
                subject: subject.clone(),
            };
            let key =
                persistence::Sha256Digest::of_canonical(&(&caller.issuer, caller.client_id()))
                    .map_err(|_| Error::invalid("Invalid caller scope"))?
                    .to_string();
            (scope, key)
        };
        Ok(Self {
            issuer: caller.issuer.clone(),
            subject,
            client_id: caller.client_id().into(),
            admin: caller.platform_admin(),
            scope,
            consumer_key,
            tenant,
            consumer,
        })
    }
}
