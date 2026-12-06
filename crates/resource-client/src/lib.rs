use auth::{
    ServiceTokenClient,
    caller::{VerifiedCaller, forward_caller},
};
use contracts::{
    ProblemDetails,
    resource::{
        AcceptedOperation, Artifact, CancelExecution, CreateExecution, CreateResource,
        CreateTerminal, Execution, ListQuery, Page, PublishArtifacts, PublishedArtifacts, Resource,
        ResourceListQuery, ResourceManifest, ResourceOperation, Terminal,
    },
};
use http::{HeaderMap, Method};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;
use url::Url;
use uuid::Uuid;
#[derive(Clone, Copy)]
pub enum Authorization<'a> {
    Caller(&'a VerifiedCaller),
    Continuation(Uuid),
}
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Resource transport failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("Resource service authentication failed: {0}")]
    Authentication(#[from] auth::ServiceTokenClientError),
    #[error("Resource returned HTTP {status}: {problem:?}")]
    Problem {
        status: u16,
        problem: Option<Box<ProblemDetails>>,
    },
    #[error("Resource base URL must be HTTPS without user credentials, query, or fragment")]
    InvalidBase,
}
impl From<Error> for persistence::HttpError {
    fn from(error: Error) -> Self {
        if let Error::Problem { status, problem } = error {
            let code = problem
                .as_ref()
                .map(|p| p.diagnostic_code.as_str())
                .filter(|code| contracts::diagnostic::PLATFORM_DIAGNOSTICS.contains(code))
                .unwrap_or("cluster_unavailable")
                .to_owned();
            return Self::new(
                http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_GATEWAY),
                code,
                problem.map_or_else(|| "Resource rejected request".into(), |p| p.detail),
            );
        }
        Self::unavailable("Resource service unavailable")
    }
}
#[derive(Clone)]
pub struct ResourceClient {
    http: reqwest::Client,
    base: Url,
    tokens: ServiceTokenClient,
}
impl ResourceClient {
    pub fn new(
        http: reqwest::Client,
        base: Url,
        tokens: ServiceTokenClient,
    ) -> Result<Self, Error> {
        if base.scheme() != "https"
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::InvalidBase);
        }
        Ok(Self { http, base, tokens })
    }
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        authorization: Authorization<'_>,
    ) -> Result<reqwest::RequestBuilder, Error> {
        let target = self.base.join(path).map_err(|_| Error::InvalidBase)?;
        if target.origin() != self.base.origin() {
            return Err(Error::InvalidBase);
        }
        let mut headers = HeaderMap::new();
        let permissions = BTreeSet::from(["invoke".to_owned()]);
        match authorization {
            Authorization::Caller(caller) => {
                forward_caller(
                    &mut headers,
                    caller,
                    &self.tokens,
                    &target,
                    "labweaver-resource",
                    &permissions,
                )
                .await?;
            }
            Authorization::Continuation(id) => {
                self.tokens
                    .bearer_auth_for(&mut headers, "labweaver-resource", &permissions)
                    .await?;
                let value =
                    http::HeaderValue::from_str(&id.to_string()).map_err(|_| Error::InvalidBase)?;
                headers.insert("x-labweaver-on-behalf-of-operation", value);
            }
        }
        Ok(self.http.request(method, target).headers(headers))
    }
    pub async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, Error> {
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Problem {
                status: status.as_u16(),
                problem: response.json::<ProblemDetails>().await.ok().map(Box::new),
            });
        }
        Ok(response.json().await?)
    }
    async fn json<T: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&T>,
        key: Option<&str>,
        authorization: Authorization<'_>,
    ) -> Result<R, Error> {
        let mut request = self.request(method, path, authorization).await?;
        if let Some(body) = body {
            request = request.json(body);
        }
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        Self::decode(request.send().await?).await
    }
    pub async fn create(
        &self,
        body: &CreateResource,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<AcceptedOperation, Error> {
        self.json(
            Method::POST,
            "/api/v1/resources",
            Some(body),
            Some(key),
            auth,
        )
        .await
    }
    pub async fn get(&self, id: Uuid, auth: Authorization<'_>) -> Result<Resource, Error> {
        self.json::<(), _>(
            Method::GET,
            &format!("/api/v1/resources/{id}"),
            None,
            None,
            auth,
        )
        .await
    }
    pub async fn list(
        &self,
        query: &ResourceListQuery,
        auth: Authorization<'_>,
    ) -> Result<Page<Resource>, Error> {
        Self::decode(
            self.request(Method::GET, "/api/v1/resources", auth)
                .await?
                .query(query)
                .send()
                .await?,
        )
        .await
    }
    pub async fn delete(
        &self,
        id: Uuid,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<AcceptedOperation, Error> {
        self.json::<(), _>(
            Method::DELETE,
            &format!("/api/v1/resources/{id}"),
            None,
            Some(key),
            auth,
        )
        .await
    }
    pub async fn operation(
        &self,
        id: Uuid,
        auth: Authorization<'_>,
    ) -> Result<ResourceOperation, Error> {
        self.json::<(), _>(
            Method::GET,
            &format!("/api/v1/resources/operations/{id}"),
            None,
            None,
            auth,
        )
        .await
    }
    pub async fn start(
        &self,
        id: Uuid,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<AcceptedOperation, Error> {
        self.json::<(), _>(
            Method::POST,
            &format!("/api/v1/resources/{id}/start"),
            None,
            Some(key),
            auth,
        )
        .await
    }
    pub async fn stop(
        &self,
        id: Uuid,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<AcceptedOperation, Error> {
        self.json::<(), _>(
            Method::POST,
            &format!("/api/v1/resources/{id}/stop"),
            None,
            Some(key),
            auth,
        )
        .await
    }
    pub async fn manifest(
        &self,
        id: Uuid,
        auth: Authorization<'_>,
    ) -> Result<ResourceManifest, Error> {
        self.json::<(), _>(
            Method::GET,
            &format!("/api/v1/resources/{id}/manifest"),
            None,
            None,
            auth,
        )
        .await
    }
    pub async fn execute(
        &self,
        id: Uuid,
        body: &CreateExecution,
        key: &str,
        wait_seconds: u8,
        auth: Authorization<'_>,
    ) -> Result<Execution, Error> {
        self.json(
            Method::POST,
            &format!("/api/v1/resources/{id}/executions?waitSeconds={wait_seconds}"),
            Some(body),
            Some(key),
            auth,
        )
        .await
    }
    pub async fn execution(
        &self,
        id: Uuid,
        execution_id: Uuid,
        auth: Authorization<'_>,
    ) -> Result<Execution, Error> {
        self.json::<(), _>(
            Method::GET,
            &format!("/api/v1/resources/{id}/executions/{execution_id}"),
            None,
            None,
            auth,
        )
        .await
    }
    pub async fn executions(
        &self,
        id: Uuid,
        query: &ListQuery,
        auth: Authorization<'_>,
    ) -> Result<Page<Execution>, Error> {
        Self::decode(
            self.request(
                Method::GET,
                &format!("/api/v1/resources/{id}/executions"),
                auth,
            )
            .await?
            .query(query)
            .send()
            .await?,
        )
        .await
    }
    pub async fn cancel_execution(
        &self,
        id: Uuid,
        execution_id: Uuid,
        body: &CancelExecution,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<Execution, Error> {
        self.json(
            Method::POST,
            &format!("/api/v1/resources/{id}/executions/{execution_id}/cancel"),
            Some(body),
            Some(key),
            auth,
        )
        .await
    }
    pub async fn publish_artifacts(
        &self,
        id: Uuid,
        body: &PublishArtifacts,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<PublishedArtifacts, Error> {
        self.json(
            Method::POST,
            &format!("/api/v1/resources/{id}/artifacts"),
            Some(body),
            Some(key),
            auth,
        )
        .await
    }
    pub async fn artifact(&self, id: Uuid, auth: Authorization<'_>) -> Result<Artifact, Error> {
        self.json::<(), _>(
            Method::GET,
            &format!("/api/v1/artifacts/{id}"),
            None,
            None,
            auth,
        )
        .await
    }
    pub async fn terminal(
        &self,
        id: Uuid,
        key: &str,
        auth: Authorization<'_>,
    ) -> Result<Terminal, Error> {
        self.json(
            Method::POST,
            &format!("/api/v1/resources/{id}/terminals"),
            Some(&CreateTerminal::default()),
            Some(key),
            auth,
        )
        .await
    }
}
