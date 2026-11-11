//! CA-verifying REST edges. No cross-schema reads and no persisted user tokens.
use crate::Error;
use auth::{
    ServiceTokenClient,
    caller::{VerifiedCaller, forward_caller},
};
use http::{HeaderMap, Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone)]
pub struct Clients {
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub supervisor: reqwest::Url,
    pub workspace: reqwest::Url,
    pub resources: resource_client::ResourceClient,
}
impl Clients {
    pub fn validate(&self) -> Result<(), Error> {
        for url in [&self.supervisor, &self.workspace] {
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(Error::invalid(
                    "Service URL must be HTTPS without credentials/query/fragment",
                ));
            }
        }
        Ok(())
    }
    pub async fn request(
        &self,
        base: &reqwest::Url,
        audience: &str,
        method: Method,
        path: &str,
        caller: Option<&VerifiedCaller>,
        operation: Option<Uuid>,
    ) -> Result<reqwest::RequestBuilder, Error> {
        let url = base
            .join(path)
            .map_err(|_| Error::invalid("Invalid service path"))?;
        if url.origin() != base.origin() {
            return Err(Error::invalid("Service path escaped origin"));
        }
        let permissions = BTreeSet::from(["invoke".to_owned()]);
        let mut headers = HeaderMap::new();
        if let Some(caller) = caller {
            forward_caller(
                &mut headers,
                caller,
                &self.tokens,
                &url,
                audience,
                &permissions,
            )
            .await
            .map_err(|_| Error::unavailable())?;
        } else {
            self.tokens
                .bearer_auth_for(&mut headers, audience, &permissions)
                .await
                .map_err(|_| Error::unavailable())?;
            if let Some(id) = operation {
                headers.insert(
                    "x-labweaver-on-behalf-of-operation",
                    http::HeaderValue::from_str(&id.to_string())
                        .map_err(|_| Error::invalid("Invalid operation ID"))?,
                );
            }
        }
        Ok(self
            .http
            .request(method, url)
            .headers(headers)
            .timeout(std::time::Duration::from_secs(20)))
    }
    pub async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, Error> {
        let status = response.status();
        if !status.is_success() {
            let problem: Value = response.json().await.unwrap_or(Value::Null);
            return Err(Error::new(
                status,
                problem["diagnosticCode"]
                    .as_str()
                    .unwrap_or("downstream_error"),
                problem["detail"]
                    .as_str()
                    .unwrap_or("Downstream request failed"),
            ));
        }
        response.json().await.map_err(|_| Error::unavailable())
    }
    pub async fn workspace<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: Option<&T>,
        operation: Uuid,
        key: Option<&str>,
    ) -> Result<Value, Error> {
        let mut r = self
            .request(
                &self.workspace,
                "labweaver-workspace",
                method,
                path,
                None,
                Some(operation),
            )
            .await?;
        if let Some(body) = body {
            r = r.json(body);
        }
        if let Some(key) = key {
            r = r.header("Idempotency-Key", key);
        }
        Self::decode(r.send().await.map_err(|_| Error::unavailable())?).await
    }
    pub async fn actor(&self, caller: &VerifiedCaller) -> Result<crate::store::Actor, Error> {
        let mut visible = Vec::new();
        let mut writable = Vec::new();
        let mut owned = Vec::new();
        let mut cursor: Option<String> = None;
        let mut billing = std::collections::BTreeMap::new();
        loop {
            let mut request = self
                .request(
                    &self.supervisor,
                    "labweaver-supervisor",
                    Method::GET,
                    "/api/v1/projects",
                    Some(caller),
                    None,
                )
                .await?
                .query(&[("limit", "200")]);
            if let Some(cursor) = &cursor {
                request = request.query(&[("cursor", cursor)]);
            }
            let page: contracts::platform::Page<contracts::platform::Project> =
                Self::decode(request.send().await.map_err(|_| Error::unavailable())?).await?;
            for project in page.items {
                let id = project.id.as_uuid();
                visible.push(id);
                billing.insert(id, project.billing_project_id.as_uuid());
                if caller.platform_admin() {
                    writable.push(id);
                    owned.push(id);
                    continue;
                }
                let mut url = self
                    .supervisor
                    .join(&format!("/api/v1/projects/{id}/members/"))
                    .map_err(|_| Error::invalid("Invalid project URL"))?;
                url.path_segments_mut()
                    .map_err(|()| Error::invalid("Invalid project URL"))?
                    .pop_if_empty()
                    .push(&caller.claims.sub);
                let member: contracts::platform::ProjectMember = Self::decode(
                    self.request(
                        &self.supervisor,
                        "labweaver-supervisor",
                        Method::GET,
                        url.path(),
                        Some(caller),
                        None,
                    )
                    .await?
                    .query(&[("issuer", &caller.issuer)])
                    .send()
                    .await
                    .map_err(|_| Error::unavailable())?,
                )
                .await?;
                if member.role != contracts::platform::ProjectRole::Viewer {
                    writable.push(id);
                }
                if member.role == contracts::platform::ProjectRole::Owner {
                    owned.push(id);
                }
            }
            match page.next_cursor {
                Some(next) if cursor.as_ref() != Some(&next) => cursor = Some(next),
                Some(_) => return Err(Error::unavailable()),
                None => break,
            }
        }
        Ok(crate::store::Actor {
            issuer: caller.issuer.clone(),
            subject: caller.claims.sub.clone(),
            client_id: caller.client_id().to_owned(),
            admin: caller.platform_admin(),
            visible_projects: visible,
            writable_projects: writable,
            owned_projects: owned,
            project_billings: billing,
        })
    }
}
impl From<resource_client::Error> for Error {
    fn from(e: resource_client::Error) -> Self {
        match e {
            resource_client::Error::Problem { status, problem } => Self::new(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                problem
                    .as_ref()
                    .and_then(|p| serde_json::to_value(p).ok())
                    .as_ref()
                    .and_then(|p| p["diagnosticCode"].as_str())
                    .unwrap_or("downstream_error"),
                "Resource request failed",
            ),
            _ => Self::unavailable(),
        }
    }
}
