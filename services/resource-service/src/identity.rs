//! Dual-JWT caller resolution and REST-only Supervisor authorization.
use crate::Error;
use auth::{
    ServiceTokenClient, ServiceTokenVerifier,
    caller::{CallerTokenVerifier, VerifiedCaller, forward_caller},
};
use contracts::{
    platform::{AccessSnapshot, Consumer, EffectiveProjectRole, Page, Project},
    resource::OwnerService,
};
use http::{HeaderMap, StatusCode};
use persistence::mutation::MutationScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub admin: bool,
    pub scope: MutationScope,
    pub service: Option<String>,
    pub mapped_project: Option<Uuid>,
    #[serde(skip)]
    pub caller: Option<VerifiedCaller>,
    #[serde(skip)]
    pub delegation: HeaderMap,
    #[serde(skip)]
    pub continuation: Option<Value>,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScenarioEndpoint {
    pub owner_service: OwnerService,
    pub base_url: url::Url,
    pub audience: String,
    pub operation_path: String,
}
#[derive(Clone)]
pub struct Identity {
    pub callers: CallerTokenVerifier,
    pub services: ServiceTokenVerifier,
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub supervisor: url::Url,
    pub interactive: BTreeSet<String>,
    pub scenarios: BTreeMap<String, ScenarioEndpoint>,
}
impl Identity {
    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<Actor, Error> {
        let unauthorized = || {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Service and original caller credentials must be valid",
            )
        };
        if !headers.contains_key(auth::caller::CALLER_TOKEN)
            && headers.contains_key("x-labweaver-on-behalf-of-operation")
        {
            return self.continuation(headers).await;
        }
        let (service, caller) = if headers.contains_key(auth::caller::CALLER_TOKEN) {
            let (service, caller) = self
                .callers
                .authenticate_forwarded(&self.services, headers)
                .await
                .map_err(|_| unauthorized())?;
            (Some(service.client_id), caller)
        } else {
            (
                None,
                self.callers
                    .authenticate(headers)
                    .await
                    .map_err(|_| unauthorized())?,
            )
        };
        let issuer = caller.issuer.clone();
        let subject = caller.claims.sub.clone();
        let client_id = caller.client_id().to_owned();
        let mut actor = Actor {
            issuer: issuer.clone(),
            subject: subject.clone(),
            client_id: client_id.clone(),
            admin: caller.platform_admin(),
            scope: MutationScope::User {
                issuer,
                client_id,
                subject,
            },
            service,
            mapped_project: None,
            caller: Some(caller),
            delegation: HeaderMap::new(),
            continuation: None,
        };
        self.resolve_consumer(&mut actor, headers).await?;
        Ok(actor)
    }
    async fn continuation(&self, headers: &HeaderMap) -> Result<Actor, Error> {
        let service = self
            .services
            .authenticate_with_permission(headers, "invoke")
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::UNAUTHORIZED,
                    "unauthenticated",
                    "Invalid continuation service credentials",
                )
            })?;
        let endpoint = self
            .scenarios
            .get(&service.client_id)
            .ok_or_else(Error::forbidden)?;
        let operation: Uuid = headers
            .get("x-labweaver-on-behalf-of-operation")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::invalid("Invalid continuation operation UUID"))?;
        let target = endpoint
            .base_url
            .join(
                &endpoint
                    .operation_path
                    .replace("{id}", &operation.to_string()),
            )
            .map_err(|_| Error::invalid("Invalid scenario operation URL"))?;
        if target.scheme() != "https" || target.origin() != endpoint.base_url.origin() {
            return Err(Error::forbidden());
        }
        let mut auth_headers = HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut auth_headers,
                &endpoint.audience,
                &BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| Error::unavailable("Scenario authentication unavailable"))?;
        let response = self.http.get(target).headers(auth_headers).send().await?;
        if !response.status().is_success() {
            return Err(Error::forbidden());
        }
        let facts: Value = response.json().await?;
        if facts["operationId"].as_str() != Some(&operation.to_string())
            || !["accepted", "running", "succeeded"]
                .contains(&facts["status"].as_str().unwrap_or(""))
        {
            return Err(Error::forbidden());
        }
        Self::continuation_actor(service.client_id, facts)
    }
    fn continuation_actor(service: String, facts: Value) -> Result<Actor, Error> {
        let get = |value: &Value, name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(Error::forbidden)
        };
        let (issuer, subject, client_id) = if facts["actor"].is_object() {
            (
                get(&facts["actor"], "issuer")?,
                get(&facts["actor"], "subject")?,
                get(&facts["actor"], "clientId")?,
            )
        } else {
            (
                get(&facts, "actorIssuer")?,
                get(&facts, "actor")?,
                get(&facts, "clientId")?,
            )
        };
        let scope = MutationScope::deserialize(facts.get("scope").ok_or_else(|| {
            Error::invalid("Accepted operation lacks verified idempotency scope")
        })?)?;
        Ok(Actor {
            issuer,
            subject,
            client_id,
            admin: false,
            scope,
            service: Some(service),
            mapped_project: None,
            caller: None,
            delegation: HeaderMap::new(),
            continuation: Some(facts),
        })
    }
    /// Service-JWT-only actor for internal endpoints called without an end user
    /// (sandbox readiness and profile validation). Never an administrator.
    pub async fn authenticate_service(&self, headers: &HeaderMap) -> Result<Actor, Error> {
        let service = self
            .services
            .authenticate_with_permission(headers, "invoke")
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::UNAUTHORIZED,
                    "unauthenticated",
                    "Service credentials must be valid",
                )
            })?;
        Ok(Actor {
            issuer: service.issuer.clone(),
            subject: service.subject.clone(),
            client_id: service.client_id.clone(),
            admin: false,
            scope: MutationScope::User {
                issuer: service.issuer,
                client_id: service.client_id.clone(),
                subject: service.subject,
            },
            service: Some(service.client_id),
            mapped_project: None,
            caller: None,
            delegation: HeaderMap::new(),
            continuation: None,
        })
    }
    async fn resolve_consumer(&self, actor: &mut Actor, headers: &HeaderMap) -> Result<(), Error> {
        if self.interactive.contains(&actor.client_id) {
            auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
            return Ok(());
        }
        let consumer: Consumer = match self.supervisor_get(actor, "/internal/v1/consumer").await {
            Ok(consumer) => consumer,
            Err(error) if error.status == StatusCode::NOT_FOUND => {
                // Supervisor will recheck restricted Workspace identities at the project boundary.
                auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if !consumer.settings.enabled {
            return Err(Error::forbidden());
        }
        if let Some((tenant, subject)) =
            auth::caller::delegation_headers(headers, consumer.settings.can_delegate_subject)
                .map_err(|_| Error::forbidden())?
        {
            if !consumer.settings.allowed_tenants.contains(&tenant) {
                return Err(Error::forbidden());
            }
            actor
                .delegation
                .insert(auth::caller::TENANT, headers[auth::caller::TENANT].clone());
            actor.delegation.insert(
                auth::caller::SUBJECT,
                headers[auth::caller::SUBJECT].clone(),
            );
            actor.scope = MutationScope::Delegated {
                issuer: actor.issuer.clone(),
                consumer_id: consumer.consumer_id,
                tenant_id: tenant,
                subject_id: subject,
            };
        }
        let target = self
            .supervisor
            .join("/internal/v1/external-subjects/resolve")
            .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
        let mut auth_headers = actor.delegation.clone();
        forward_caller(
            &mut auth_headers,
            actor.caller.as_ref().ok_or_else(Error::forbidden)?,
            &self.tokens,
            &target,
            "labweaver-supervisor",
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
        let key = format!(
            "resource-resolve-{}",
            persistence::Sha256Digest::of_canonical(&actor.scope)
                .map_err(|_| Error::invalid("Invalid identity scope"))?
        );
        let response = self
            .http
            .post(target)
            .headers(auth_headers)
            .header("Idempotency-Key", key)
            .send()
            .await?;
        let project: Project = decode(response).await?;
        actor.mapped_project = Some(project.id.as_uuid());
        Ok(())
    }
    pub async fn supervisor_get<T: serde::de::DeserializeOwned>(
        &self,
        actor: &Actor,
        path: &str,
    ) -> Result<T, Error> {
        let target = self
            .supervisor
            .join(path)
            .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
        let mut h = actor.delegation.clone();
        forward_caller(
            &mut h,
            actor.caller.as_ref().ok_or_else(Error::forbidden)?,
            &self.tokens,
            &target,
            "labweaver-supervisor",
            &BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
        decode(self.http.get(target).headers(h).send().await?).await
    }
    /// Supervisor's full membership snapshot, read with Resource's own service
    /// identity (no end user: offboarding is a service-to-service call).
    pub async fn access_snapshot(&self) -> Result<AccessSnapshot, Error> {
        let target = self
            .supervisor
            .join("/internal/v1/access-snapshot?since=0")
            .map_err(|_| Error::invalid("Invalid Supervisor URL"))?;
        let mut h = HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut h,
                "labweaver-supervisor",
                &BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| Error::unavailable("Supervisor authentication unavailable"))?;
        let response = self.http.get(target).headers(h).send().await?;
        if !response.status().is_success() {
            return Err(Error::unavailable(format!(
                "Supervisor access snapshot returned HTTP {}",
                response.status().as_u16()
            )));
        }
        Ok(response.json().await?)
    }
    /// The project's billing identity once the caller's effective role (the
    /// Supervisor project read's `access.role`) permits `access`.
    pub async fn authorize(
        &self,
        actor: &Actor,
        project: Uuid,
        access: Access,
    ) -> Result<(Uuid, Option<Uuid>), Error> {
        if let Some(facts) = &actor.continuation {
            if facts["projectId"].as_str() != Some(&project.to_string()) {
                return Err(Error::not_found());
            }
            let billing = facts["billingProjectId"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| {
                    Error::invalid("Accepted operation lacks billing project snapshot")
                })?;
            return Ok((billing, None));
        }
        let visible: Project = self
            .supervisor_get(actor, &format!("/api/v1/projects/{project}"))
            .await?;
        if actor.admin || actor.mapped_project == Some(project) {
            return Ok((visible.billing_project_id.as_uuid(), None));
        }
        permits(visible.access.role, access)?;
        Ok((visible.billing_project_id.as_uuid(), None))
    }
    pub async fn projects(&self, actor: &Actor) -> Result<Vec<Uuid>, Error> {
        if let Some(facts) = &actor.continuation {
            return Ok(vec![
                facts["projectId"]
                    .as_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(Error::forbidden)?,
            ]);
        }
        let mut ids = Vec::new();
        let mut cursor = None;
        loop {
            let path = cursor.as_ref().map_or_else(
                || "/api/v1/projects?limit=200".into(),
                |c: &String| format!("/api/v1/projects?limit=200&cursor={c}"),
            );
            let page: Page<Project> = self.supervisor_get(actor, &path).await?;
            ids.extend(page.items.into_iter().map(|p| p.id.as_uuid()));
            if page.next_cursor.is_none() {
                break;
            }
            cursor = page.next_cursor;
        }
        Ok(ids)
    }
    pub fn owner_allowed(&self, actor: &Actor, owner: OwnerService) -> Result<(), Error> {
        let actual = actor
            .service
            .as_ref()
            .and_then(|s| self.scenarios.get(s))
            .map(|s| s.owner_service);
        if owner == OwnerService::Project {
            if actual.is_some() {
                return Err(Error::forbidden());
            }
        } else if actual != Some(owner) {
            return Err(Error::forbidden());
        }
        Ok(())
    }
    pub fn continuation_request(
        &self,
        actor: &Actor,
        method: &str,
        route: &str,
        params: &Value,
        body: &Value,
        owner_id: Uuid,
    ) -> Result<(), Error> {
        let Some(facts) = &actor.continuation else {
            return Ok(());
        };
        let object = facts
            .get("objectId")
            .or_else(|| facts.get("workspaceId"))
            .or_else(|| facts.get("sandboxId"))
            .and_then(Value::as_str);
        if object != Some(&owner_id.to_string()) {
            return Err(Error::forbidden());
        }
        let intent = facts
            .get("intent")
            .or_else(|| facts.get("result").and_then(|v| v.get("intent")))
            .ok_or_else(Error::forbidden)?;
        let requests = intent["resourceRequests"]
            .as_array()
            .ok_or_else(Error::forbidden)?;
        let wanted = secret_values_blanked(
            serde_json::json!({"method":method,"routeTemplate":route,"pathParameters":params,"body":body}),
        );
        let digest = persistence::Sha256Digest::of_canonical(&wanted)
            .map_err(|_| Error::invalid("Invalid continuation payload"))?;
        if !requests.iter().any(|r| {
            persistence::Sha256Digest::of_canonical(&secret_values_blanked(r.clone()))
                .is_ok_and(|d| d == digest)
        }) {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}
/// What a request does to a project's resources.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    /// Read state, files, logs, metrics, operations; download artifacts.
    View,
    /// Stop, terminals, consoles/VNC/tunnels, file writes and executions:
    /// operating what exists without creating, starting, changing or deleting it.
    Operate,
    /// Create, start, update, delete, manifests, artifact publish/delete, retries.
    Mutate,
}
/// Effective-role gate shared by every authorization: viewers only read;
/// organization administrators also operate but never mutate.
pub fn permits(role: EffectiveProjectRole, access: Access) -> Result<(), Error> {
    let allowed = match role {
        EffectiveProjectRole::Owner
        | EffectiveProjectRole::Editor
        | EffectiveProjectRole::PlatformAdmin => true,
        EffectiveProjectRole::OrgAdmin => access != Access::Mutate,
        EffectiveProjectRole::Viewer => access == Access::View,
    };
    if allowed {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
/// Scenario intents never hold clear secrets (they store their own HMACs), so
/// continuation matching pins `spec.secretEnv` names and ignores the values.
fn secret_values_blanked(mut request: Value) -> Value {
    if let Some(secrets) = request
        .pointer_mut("/body/spec/secretEnv")
        .and_then(Value::as_object_mut)
    {
        for value in secrets.values_mut() {
            *value = Value::String(String::new());
        }
    }
    request
}
async fn decode<T: serde::de::DeserializeOwned>(r: reqwest::Response) -> Result<T, Error> {
    match r.status() {
        StatusCode::NOT_FOUND => Err(Error::not_found()),
        StatusCode::FORBIDDEN => Err(Error::forbidden()),
        s if s.is_success() => Ok(r.json().await?),
        _ => Err(Error::unavailable("Supervisor authorization unavailable")),
    }
}
#[cfg(test)]
mod continuation_tests {
    use super::secret_values_blanked;
    use serde_json::json;
    #[test]
    fn secret_values_are_ignored_but_names_stay_pinned() {
        let request = |secrets: serde_json::Value| {
            json!({"method":"POST","routeTemplate":"/api/v1/resources","pathParameters":{},
                "body":{"kind":"container","spec":{"env":{"A":"1"},"secretEnv":secrets}}})
        };
        let clear = secret_values_blanked(request(json!({"TOKEN":"s3cr3t"})));
        let hashed = secret_values_blanked(request(json!({"TOKEN":"hmac-sha256:ab12"})));
        assert_eq!(clear, hashed);
        assert!(!clear.to_string().contains("s3cr3t"));
        let renamed = secret_values_blanked(request(json!({"OTHER":"s3cr3t"})));
        assert_ne!(clear, renamed);
        let plain = request(json!(null));
        assert_eq!(secret_values_blanked(plain.clone()), plain);
    }
}
#[cfg(test)]
mod access_tests {
    use super::{Access, permits};
    use contracts::platform::EffectiveProjectRole as Role;
    #[test]
    fn effective_roles_follow_the_permission_table() {
        let table = [
            (Role::Owner, [true, true, true]),
            (Role::Editor, [true, true, true]),
            (Role::PlatformAdmin, [true, true, true]),
            (Role::OrgAdmin, [true, true, false]),
            (Role::Viewer, [true, false, false]),
        ];
        for (role, expected) in table {
            for (access, allowed) in [Access::View, Access::Operate, Access::Mutate]
                .into_iter()
                .zip(expected)
            {
                let result = permits(role, access);
                assert_eq!(result.is_ok(), allowed, "{role:?} {access:?}");
                if let Err(error) = result {
                    assert_eq!(error.status, http::StatusCode::FORBIDDEN);
                }
            }
        }
    }
}
