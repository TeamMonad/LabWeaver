use crate::Error;
use auth::{
    ServiceTokenClient,
    caller::{VerifiedCaller, forward_caller},
};
use http::{HeaderMap, Method};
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
    pub resource: reqwest::Url,
    pub resources: resource_client::ResourceClient,
}
impl Clients {
    pub fn validate(&self) -> Result<(), Error> {
        for url in [&self.supervisor, &self.workspace, &self.resource] {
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
            .map_err(|_| crate::downstream())?;
        } else {
            self.tokens
                .bearer_auth_for(&mut headers, audience, &permissions)
                .await
                .map_err(|_| crate::downstream())?;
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
            let code = problem["diagnosticCode"]
                .as_str()
                .filter(|code| contracts::diagnostic::PLATFORM_DIAGNOSTICS.contains(code))
                .unwrap_or("cluster_unavailable");
            return Err(Error::new(
                status,
                code,
                problem["detail"]
                    .as_str()
                    .unwrap_or("Downstream request failed"),
            ));
        }
        response.json().await.map_err(|_| crate::downstream())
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
        Self::decode(r.send().await.map_err(|_| crate::downstream())?).await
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
                Self::decode(request.send().await.map_err(|_| crate::downstream())?).await?;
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
                    .map_err(|_| crate::downstream())?,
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
                Some(_) => return Err(crate::downstream()),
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
    /// A first-party service call to an internal Supervisor endpoint. The endpoint
    /// must accept Experiment's service identity; no caller token is forwarded.
    pub async fn supervisor_json<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: Option<&T>,
        key: Option<&str>,
    ) -> Result<Value, Error> {
        let mut request = self
            .request(
                &self.supervisor,
                "labweaver-supervisor",
                method,
                path,
                None,
                None,
            )
            .await?;
        if let Some(body) = body {
            request = request.json(body);
        }
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        Self::decode(request.send().await.map_err(|_| crate::downstream())?).await
    }
    /// A first-party service call to a service-only Resource endpoint.
    pub async fn resource_json<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: Option<&T>,
    ) -> Result<Value, Error> {
        let mut request = self
            .request(
                &self.resource,
                "labweaver-resource",
                method,
                path,
                None,
                None,
            )
            .await?;
        if let Some(body) = body {
            request = request.json(body);
        }
        Self::decode(request.send().await.map_err(|_| crate::downstream())?).await
    }
    /// `GET /internal/v1/organizations/{id}/members` — a course may only be
    /// created inside an organization its teacher belongs to.
    pub async fn organization_member(
        &self,
        organization: Uuid,
        issuer: &str,
        subject: &str,
    ) -> Result<bool, Error> {
        let path = format!(
            "/internal/v1/organizations/{organization}/members?issuer={}&subjectId={}",
            urlencoding(issuer),
            urlencoding(subject)
        );
        let value = self
            .supervisor_json::<()>(Method::GET, &path, None, None)
            .await?;
        Ok(value["member"].as_bool() == Some(true))
    }
    /// `POST /internal/v1/courses/payer-project` — creates (or replays) the
    /// hidden project that pays for a course inside an organization.
    pub async fn payer_project(
        &self,
        idempotency: &str,
        organization: Uuid,
        name: &str,
    ) -> Result<Uuid, Error> {
        let value = self
            .supervisor_json(
                Method::POST,
                "/internal/v1/courses/payer-project",
                Some(&serde_json::json!({"organizationId":organization,"name":name})),
                Some(idempotency),
            )
            .await?;
        identifier(&value["projectId"])
    }
    /// `POST /internal/v1/courses/student-project` — the hidden project a student
    /// uses inside one course; idempotent on the course and subject/group.
    pub async fn student_project(&self, body: &Value) -> Result<Uuid, Error> {
        let value = self
            .supervisor_json(
                Method::POST,
                "/internal/v1/courses/student-project",
                Some(body),
                None,
            )
            .await?;
        identifier(&value["projectId"])
    }
    /// `POST /internal/v1/directory/resolve` — resolve roster usernames once so an
    /// import does not issue one directory search per student.
    pub async fn directory_resolve(
        &self,
        usernames: &[String],
    ) -> Result<Vec<ResolvedUser>, Error> {
        let value = self
            .supervisor_json(
                Method::POST,
                "/internal/v1/directory/resolve",
                Some(&serde_json::json!({"usernames":usernames})),
                None,
            )
            .await?;
        let mut users = Vec::new();
        for user in value["users"].as_array().into_iter().flatten() {
            let Some(username) = user["username"].as_str() else {
                continue;
            };
            let (Some(issuer), Some(subject)) = (user["issuer"].as_str(), user["subjectId"].as_str())
            else {
                continue;
            };
            users.push(ResolvedUser {
                username: username.to_owned(),
                issuer: issuer.to_owned(),
                subject_id: subject.to_owned(),
                name: user["displayName"].as_str().unwrap_or_default().to_owned(),
            });
        }
        Ok(users)
    }
    /// Create the course pool inside its organization pool. Resource owns the
    /// unique (kind, owner) constraint, so an idempotent replay is a conflict.
    pub async fn ensure_course_pool(
        &self,
        course: Uuid,
        organization: Uuid,
        billing_project: Uuid,
    ) -> Result<(), Error> {
        let pools = self
            .resource_json::<()>(
                Method::GET,
                &format!(
                    "/internal/v1/pools?ownerId={organization}&kind=organization"
                ),
                None,
            )
            .await?;
        let Some(parent) = pools["items"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|pool| pool["id"].as_str())
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "pool_unconfigured",
                "The organization has no pool to hold a course",
            ));
        };
        let body = serde_json::json!({
            "kind": "course",
            "ownerId": course,
            "parentPoolId": parent,
            "creditsAccountProjectId": billing_project,
        });
        match self
            .resource_json::<Value>(Method::POST, "/internal/v1/pools", Some(&body))
            .await
        {
            Ok(_) => Ok(()),
            Err(error)
                if error.status == http::StatusCode::CONFLICT
                    && error.detail.contains("pool already exists") =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
    /// `POST /internal/v1/projects/{id}/purge` on Supervisor: removes a course's
    /// hidden student project after its Resource environments are gone.
    pub async fn purge_project(&self, project: Uuid) -> Result<(), Error> {
        match self
            .supervisor_json::<()>(
                Method::POST,
                &format!("/internal/v1/projects/{project}/purge"),
                None,
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.status == http::StatusCode::NOT_FOUND => Ok(()),
            Err(error) => Err(error),
        }
    }
    /// `POST /internal/v1/notifications` — an in-app notification to one person.
    pub async fn notify(&self, notification: &Value) -> Result<(), Error> {
        self.supervisor_json::<Value>(
            Method::POST,
            "/internal/v1/notifications",
            Some(notification),
            None,
        )
        .await?;
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct ResolvedUser {
    pub username: String,
    pub issuer: String,
    pub subject_id: String,
    pub name: String,
}
fn identifier(value: &Value) -> Result<Uuid, Error> {
    value
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| Error::unavailable("Downstream response lost its identifier"))
}
fn urlencoding(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
