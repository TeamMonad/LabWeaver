//! CA-verified Supervisor calls and per-request project authorization.
use crate::Error;
use auth::{
    ServiceTokenClient,
    caller::{VerifiedCaller, forward_caller},
};
use http::{HeaderMap, Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;
use uuid::Uuid;
#[derive(Clone)]
pub struct Supervisor {
    pub http: reqwest::Client,
    pub base: url::Url,
    pub tokens: ServiceTokenClient,
}
impl Supervisor {
    pub async fn call<T: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&T>,
        caller: Option<&VerifiedCaller>,
    ) -> Result<R, Error> {
        let url = self
            .base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Supervisor path"))?;
        if url.scheme() != "https" || url.origin() != self.base.origin() {
            return Err(Error::invalid("Supervisor TLS origin mismatch"));
        }
        let mut headers = HeaderMap::new();
        let permissions = BTreeSet::from(["invoke".to_owned()]);
        if let Some(caller) = caller {
            forward_caller(
                &mut headers,
                caller,
                &self.tokens,
                &url,
                "labweaver-supervisor",
                &permissions,
            )
            .await
            .map_err(|_| Error::unavailable("Supervisor service authentication failed"))?;
        } else {
            self.tokens
                .bearer_auth_for(&mut headers, "labweaver-supervisor", &permissions)
                .await
                .map_err(|_| Error::unavailable("Supervisor service authentication failed"))?;
        }
        let mut request = self.http.request(method, url).headers(headers);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| Error::unavailable("Supervisor transport failed"))?;
        let status = response.status();
        if !status.is_success() {
            let value: serde_json::Value = response.json().await.unwrap_or_default();
            return Err(Error::new(
                status,
                value["diagnosticCode"]
                    .as_str()
                    .unwrap_or("cluster_unavailable"),
                value["detail"]
                    .as_str()
                    .unwrap_or("Supervisor authorization failed"),
            ));
        }
        response
            .json()
            .await
            .map_err(|_| Error::unavailable("Invalid Supervisor response"))
    }
    pub async fn authorize(
        &self,
        caller: &VerifiedCaller,
        project: Uuid,
        write: bool,
    ) -> Result<(), Error> {
        let access: serde_json::Value = self
            .call::<(), _>(
                Method::GET,
                &format!("/internal/v1/projects/{project}/authorization"),
                None,
                Some(caller),
            )
            .await?;
        if access["projectId"] != serde_json::json!(project) {
            return Err(Error::not_found());
        }
        if !write || matches!(access["role"].as_str(), Some("owner" | "editor")) {
            Ok(())
        } else {
            Err(Error::forbidden())
        }
    }
    pub async fn projects(&self, caller: &VerifiedCaller) -> Result<Vec<Uuid>, Error> {
        let mut projects = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut url = self
                .base
                .join("/api/v1/projects")
                .map_err(|_| Error::invalid("Invalid Supervisor base"))?;
            url.query_pairs_mut().append_pair("limit", "200");
            if let Some(value) = &cursor {
                url.query_pairs_mut().append_pair("cursor", value);
            }
            let path = format!("{}?{}", url.path(), url.query().unwrap_or(""));
            let page: contracts::platform::Page<contracts::platform::Project> = self
                .call::<(), _>(Method::GET, &path, None, Some(caller))
                .await?;
            projects.extend(page.items.into_iter().map(|project| project.id.as_uuid()));
            if page.next_cursor.is_none() {
                return Ok(projects);
            }
            cursor = page.next_cursor;
        }
    }
}
impl From<resource_client::Error> for Error {
    fn from(error: resource_client::Error) -> Self {
        match error {
            resource_client::Error::Problem { status, problem } => Self::new(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                problem
                    .as_ref()
                    .map_or("cluster_unavailable".into(), |problem| {
                        problem.diagnostic_code.as_str().to_owned()
                    }),
                problem.map_or("Resource request failed".into(), |problem| problem.detail),
            ),
            _ => Self::unavailable("Resource transport or authentication failed"),
        }
    }
}
