use crate::Error;
use auth::{
    ServiceTokenClient, ServiceTokenVerifier,
    caller::{CallerTokenVerifier, VerifiedCaller, forward_caller},
};
use contracts::{
    platform::{Consumer, EffectiveProjectRole, Page, Project},
    resource::{OwnerService, Resource, ResourceKind},
};
use http::{HeaderMap, StatusCode};
use persistence::mutation::MutationScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use uuid::Uuid;
#[derive(Clone)]
pub struct AuthCache(moka::sync::Cache<(String, String, String, Uuid), (Uuid, EffectiveProjectRole)>);
impl Default for AuthCache {
    fn default() -> Self {
        Self(
            moka::sync::Cache::builder()
                .max_capacity(8_192)
                .time_to_live(Duration::from_secs(2))
                .build(),
        )
    }
}
impl AuthCache {
    fn get(&self, key: &(String, String, String, Uuid)) -> Option<(Uuid, EffectiveProjectRole)> {
        self.0.get(key)
    }
    fn put(&self, key: (String, String, String, Uuid), billing: Uuid, role: EffectiveProjectRole) {
        self.0.insert(key, (billing, role));
    }
}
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
impl Actor {
    /// Only a verified caller resolved by Supervisor has this scope. A durable
    /// Workspace continuation has its own request-bound authority instead.
    pub(crate) fn workspace_client(&self) -> Option<Uuid> {
        self.caller.as_ref()?.client_id().strip_prefix("lw-workspace-")?.parse().ok()
    }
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
    pub auth_cache: AuthCache,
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
        if crate::tailnet::sidecar::is_restricted_client(caller.client_id()) {
            return Err(Error::forbidden());
        }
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
        let endpoint = self.scenarios.get(&service.client_id).ok_or_else(|| {
            tracing::warn!(event = "resource.continuation.rejected.scenario");
            Error::forbidden()
        })?;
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
            tracing::warn!(event = "resource.continuation.rejected.target");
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
            let status = response.status().as_u16();
            tracing::warn!(event = %format!("resource.continuation.rejected.fetch.{status}"));
            return Err(Error::forbidden());
        }
        let facts: Value = response.json().await?;
        if facts["operationId"].as_str() != Some(&operation.to_string())
            || !["accepted", "running", "succeeded"]
                .contains(&facts["status"].as_str().unwrap_or(""))
        {
            tracing::warn!(event = %format!(
                "resource.continuation.rejected.facts.{operation}.{}.{}",
                facts["operationId"].as_str().unwrap_or("-"),
                facts["status"].as_str().unwrap_or("-")
            ));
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
        if matches!(facts["action"].as_str(), Some("pi_create" | "pi_resume" | "pi_stop"))
            && (client_id.starts_with("lw-workspace-")
                || !matches!(&scope, MutationScope::User { issuer: i, subject: s, client_id: c }
                    if i == &issuer && s == &subject && c == &client_id))
        {
            return Err(Error::forbidden());
        }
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
        if actor.client_id.starts_with("lw-workspace-") {
            auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
            let workspace = actor.workspace_client().ok_or_else(Error::forbidden)?;
            let policy: contracts::platform::CallerAuthorization =
                self.supervisor_get(actor, "/internal/v1/authorization").await?;
            if policy.workspace_id != Some(workspace) || policy.platform_admin || policy.project_id.is_none() {
                return Err(Error::forbidden());
            }
            actor.admin = false;
            actor.mapped_project = policy.project_id;
            return Ok(());
        }
        if self.interactive.contains(&actor.client_id) {
            auth::caller::delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
            return Ok(());
        }
        let consumer: Consumer = match self.supervisor_get(actor, "/internal/v1/consumer").await {
            Ok(consumer) => consumer,
            Err(error) if error.status == StatusCode::NOT_FOUND => {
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
    pub async fn authorize(
        &self,
        actor: &Actor,
        project: Uuid,
        access: Access,
    ) -> Result<Authorized, Error> {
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
            return Ok(Authorized {
                billing,
                role: None,
            });
        }
        // Cache only non-delegated read checks so mutations, billing checks, and delegated subjects
        // always observe authoritative Supervisor state immediately.
        let cacheable = access == Access::View && actor.delegation.is_empty();
        let cache_key = (
            actor.issuer.clone(),
            actor.subject.clone(),
            actor.client_id.clone(),
            project,
        );
        let (billing, role) = if cacheable
            && let Some(hit) = self.auth_cache.get(&cache_key)
        {
            hit
        } else {
            let visible: Project = self
                .supervisor_get(actor, &format!("/api/v1/projects/{project}"))
                .await?;
            let pair = (visible.billing_project_id.as_uuid(), visible.access.role);
            // Course transfers and removals revoke hidden-project access immediately.
            if cacheable && !visible.hidden {
                self.auth_cache.put(cache_key, pair.0, pair.1);
            }
            pair
        };
        if !(actor.admin || actor.mapped_project == Some(project)) {
            permits(role, access)?;
        }
        Ok(Authorized {
            billing,
            role: Some(role),
        })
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
    // Only continuation() populates these facts, by calling the configured scenario
    // over authenticated TLS. A forwarded caller is not an Experiment worker.
    pub(crate) fn experiment_operation<'a>(&self, actor: &'a Actor) -> Option<&'a Value> {
        let endpoint = self.scenarios.get(actor.service.as_ref()?)?;
        if endpoint.owner_service == OwnerService::Experiment && actor.caller.is_none() {
            actor.continuation.as_ref()
        } else {
            None
        }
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
        let intent = facts
            .get("intent")
            .or_else(|| facts.get("result").and_then(|v| v.get("intent")))
            .ok_or_else(Error::forbidden)?;
        let object = if self.experiment_operation(actor).is_some()
            && facts["action"] == "experimentSubmit"
            && method == "POST"
            && route == "/api/v1/resources/{id}/artifacts"
        {
            intent.get("workspaceId")
        } else if facts["action"] == "reclaim_volume" {
            // A project directory's first Workspace owns the physical volume,
            // but any of its deleted aliases can request the same exact delete.
            self.owner_allowed(actor, OwnerService::Workspace)?;
            let target = match (method, route) {
                ("DELETE", "/api/v1/resources/{id}") => &intent["sharedVolumeId"],
                ("POST", "/api/v1/resources/operations/{id}/retry") => &intent["resourceOperationId"],
                _ => return Err(Error::forbidden()),
            };
            if !target.is_string() || target != &params["id"] || facts["status"] != "running" {
                return Err(Error::forbidden());
            }
            intent.get("ownerWorkspaceId")
        } else {
            facts
                .get("objectId")
                .or_else(|| facts.get("workspaceId"))
                .or_else(|| facts.get("sandboxId"))
        };
        if object.and_then(Value::as_str) != Some(&owner_id.to_string()) {
            return Err(Error::forbidden());
        }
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
pub(crate) fn reclaim_target(facts: &Value, resource: &Resource) -> Result<(), Error> {
    let intent = &facts["intent"];
    if resource.kind != ResourceKind::Volume
        || resource.owner.owner_service != OwnerService::Workspace
        || resource.spec["shared"] != true
        || resource.spec["private"] != false
        || resource.spec["deletePolicy"] != "retain"
        || facts["projectId"] != serde_json::json!(resource.project_id)
        || intent["clusterId"] != serde_json::json!(resource.cluster_id)
        || intent["ownerWorkspaceId"] != serde_json::json!(resource.owner.owner_id)
        || intent["sharedVolumeId"] != serde_json::json!(resource.resource_id)
    {
        return Err(Error::forbidden());
    }
    Ok(())
}

// Bind read-only requests too. In particular a freeze must not turn into a
// project-wide file, terminal, artifact or log capability.
pub(crate) fn experiment_route(facts: &Value, method: &str, route: &str) -> Result<(), Error> {
    let allowed = match facts["action"].as_str() {
        Some("experimentSubmit") => matches!(
            (method, route),
            ("GET", "/api/v1/resources/{id}") | ("POST", "/api/v1/resources/{id}/artifacts")
        ),
        Some("experimentEvaluate" | "experimentRegrade") => matches!(
            (method, route),
            ("POST", "/api/v1/resources")
                | ("GET", "/api/v1/resources/{id}")
                | ("GET", "/api/v1/resources/operations/{id}")
                | ("GET", "/api/v1/resources/{id}/artifacts")
                | ("GET", "/api/v1/artifacts/{artifactId}")
                | ("GET", "/api/v1/artifacts/{artifactId}/download")
        ),
        Some("experimentCancelEvaluation") => matches!(
            (method, route),
            ("GET", "/api/v1/resources/{id}")
                | ("GET", "/api/v1/resources/operations/{id}")
                | ("POST", "/api/v1/resources/{id}/stop")
        ),
        _ => false,
    };
    if !allowed || !matches!(facts["status"].as_str(), Some("accepted" | "running")) {
        return Err(Error::forbidden());
    }
    Ok(())
}
pub(crate) fn fact_id(value: &Value) -> Result<Uuid, Error> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(Error::forbidden)
}
pub(crate) fn experiment_target(facts: &Value, resource: &Resource) -> Result<(), Error> {
    let intent = &facts["intent"];
    let matches = if facts["action"] == "experimentSubmit" {
        let request = &intent["resourceRequests"][0];
        resource.owner.owner_service == OwnerService::Workspace
            && matches!(resource.kind, ResourceKind::Container | ResourceKind::Vm)
            && fact_id(&intent["workspaceId"])? == resource.owner.owner_id
            && fact_id(&intent["resourceId"])? == resource.resource_id
            && fact_id(&intent["projectId"])? == resource.project_id
            && request["method"] == "POST"
            && request["routeTemplate"] == "/api/v1/resources/{id}/artifacts"
            && request["pathParameters"]["id"] == intent["resourceId"]
    } else {
        resource.owner.owner_service == OwnerService::Experiment
            && resource.kind == ResourceKind::Task
            && fact_id(&facts["objectId"])? == resource.owner.owner_id
            && (facts["action"] != "experimentCancelEvaluation"
                || fact_id(&intent["resourceId"])? == resource.resource_id)
    };
    if !matches || fact_id(&facts["projectId"])? != resource.project_id {
        return Err(Error::not_found());
    }
    Ok(())
}
#[derive(Clone, Copy, Debug)]
pub struct Authorized {
    pub billing: Uuid,
    pub role: Option<EffectiveProjectRole>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    View,
    Operate,
    Mutate,
}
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
    use super::{OwnerService, Resource, experiment_route, experiment_target, secret_values_blanked};
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn reclaim_from_an_alias_is_limited_to_the_original_retained_directory()
    -> Result<(), serde_json::Error> {
        let project = Uuid::from_u128(1);
        let owner = Uuid::from_u128(2);
        let alias = Uuid::from_u128(3);
        let volume = Uuid::from_u128(4);
        let cluster = Uuid::from_u128(5);
        let mut target: Resource = serde_json::from_value(json!({
            "resourceId":volume,"projectId":project,"billingProjectId":project,"clusterId":cluster,
            "owner":{"projectId":project,"ownerService":"workspace","ownerId":owner},
            "kind":"volume","status":"ready","references":[],"conditions":[],
            "spec":{"shared":true,"private":false,"deletePolicy":"retain"},
            "createdAt":"2026-01-01T00:00:00.000Z","revision":1
        }))?;
        let facts = json!({
            "action":"reclaim_volume","status":"running","workspaceId":alias,"projectId":project,
            "intent":{"ownerWorkspaceId":owner,"sharedVolumeId":volume,"clusterId":cluster}
        });
        assert!(super::reclaim_target(&facts, &target).is_ok());
        for key in ["ownerWorkspaceId", "sharedVolumeId", "clusterId"] {
            let mut wrong = facts.clone();
            wrong["intent"][key] = json!(alias);
            assert!(super::reclaim_target(&wrong, &target).is_err());
        }
        target.spec["private"] = json!(true);
        assert!(super::reclaim_target(&facts, &target).is_err());
        target.spec["private"] = json!(false);
        target.spec["deletePolicy"] = json!("delete");
        assert!(super::reclaim_target(&facts, &target).is_err());
        Ok(())
    }
    #[test]
    fn evaluation_freeze_binds_workspace_resource_and_project() -> Result<(), serde_json::Error> {
        let project = Uuid::from_u128(1);
        let workspace = Uuid::from_u128(2);
        let id = Uuid::from_u128(3);
        let mut resource: Resource = serde_json::from_value(json!({
            "resourceId":id, "projectId":project, "billingProjectId":project, "clusterId":Uuid::from_u128(4),
            "owner":{"projectId":project,"ownerService":"workspace","ownerId":workspace},
            "kind":"container","status":"ready","spec":{},"references":[],"conditions":[],
            "createdAt":"2026-01-01T00:00:00.000Z","revision":1
        }))?;
        let mut facts = json!({
            "action":"experimentSubmit","status":"running","objectId":Uuid::from_u128(5),
            "projectId":project,"intent":{"projectId":project,"workspaceId":workspace,"resourceId":id,
                "resourceRequests":[{"method":"POST","routeTemplate":"/api/v1/resources/{id}/artifacts",
                    "pathParameters":{"id":id},"body":{"paths":["main.cpp"],"retentionSeconds":null}}]}
        });
        assert!(experiment_target(&facts, &resource).is_ok());
        resource.owner.owner_service = OwnerService::Project;
        assert!(experiment_target(&facts, &resource).is_err());
        resource.owner.owner_service = OwnerService::Workspace;
        for key in ["workspaceId", "projectId", "resourceId"] {
            let mut other = facts.clone();
            other["intent"][key] = json!(Uuid::from_u128(6));
            assert!(experiment_target(&other, &resource).is_err());
        }
        facts["intent"]["resourceRequests"][0]["pathParameters"]["id"] = json!(Uuid::from_u128(7));
        assert!(experiment_target(&facts, &resource).is_err());
        Ok(())
    }

    #[test]
    fn evaluation_capabilities_end_with_the_operation_and_do_not_cross_actions() {
        let download = "/api/v1/artifacts/{artifactId}/download";
        let publish = "/api/v1/resources/{id}/artifacts";
        let mut facts = json!({"action":"experimentSubmit","status":"running"});
        assert!(experiment_route(&facts, "POST", publish).is_ok());
        assert!(experiment_route(&facts, "GET", publish).is_err());
        assert!(experiment_route(&facts, "GET", download).is_err());
        assert!(experiment_route(&facts, "GET", "/api/v1/resources/{id}/files").is_err());
        facts["action"] = json!("experimentRegrade");
        assert!(experiment_route(&facts, "GET", download).is_ok());
        assert!(experiment_route(&facts, "POST", publish).is_err());
        assert!(experiment_route(&facts, "DELETE", "/api/v1/artifacts/{artifactId}").is_err());
        facts["status"] = json!("succeeded");
        assert!(experiment_route(&facts, "GET", download).is_err());
    }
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
