//! Agent capabilities derive from a Workspace operation and its private PVC, never a
//! profile name, user environment or the fact that a container belongs to a Workspace.
use crate::{Error, identity::{Identity, fact_id}};
use contracts::resource::{ContainerResourceSpec, DockerMode, OwnerService, Resource, ResourceKind};
use http::HeaderMap;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(crate) const PRIVATE: &str = "/var/lib/labweaver";
pub(crate) const COMMAND: &str = "/internal/v1/resources/{id}/pi/{op}";
pub(crate) const CREDENTIALS: &str = "/internal/v1/resources/{id}/pi/credentials";

pub(crate) fn private_volume(spec: &Value) -> Option<Uuid> {
    let mount = spec["volumes"].as_array()?.iter().find(|m| m["mountPath"] == PRIVATE)?;
    mount["resourceId"].as_str()?.parse().ok()
}

pub(crate) fn is_agent(resource: &Resource) -> bool {
    resource.kind == ResourceKind::Container
        && resource.owner.owner_service == OwnerService::Workspace
        && private_volume(&resource.spec).is_some()
}

pub(crate) fn step<'a>(facts: &'a Value, expected: &str) -> Result<&'a Value, Error> {
    let intent = &facts["intent"];
    if !matches!(facts["status"].as_str(), Some("accepted" | "running"))
        || intent["step"] != expected
        || !matches!((facts["action"].as_str(), expected),
            (Some("pi_create"), "agentVolume" | "agentCreate" | "agentCredentials" | "piStart")
            | (Some("pi_resume"), "piStart") | (Some("pi_stop"), "piStop"))
        || (expected != "piStop" && intent["piEnabled"] != true)
        || (expected.starts_with("agent") && intent["creationOperationId"] != facts["operationId"])
    {
        return Err(Error::forbidden());
    }
    Ok(intent)
}

pub(crate) fn agent_create(facts: Option<&Value>, spec: &ContainerResourceSpec) -> Result<bool, Error> {
    let Some(mount) = spec.volumes.iter().find(|m| m.mount_path == PRIVATE) else {
        return Ok(false);
    };
    let intent = step(facts.ok_or_else(Error::forbidden)?, "agentCreate")?;
    if fact_id(&intent["privateVolumeId"])? != mount.resource_id
        || spec.volumes.len() != 2
        || !spec.volumes.iter().any(|m| m.mount_path == "/workspace"
            && m.resource_id != mount.resource_id && intent["sharedVolumeId"] == json!(m.resource_id))
        || !intent["agentResourceId"].is_null()
        || !spec.profile.image_id.is_nil() || spec.profile.image_name.as_deref() != Some("pi")
        || spec.profile.sudo || spec.profile.docker_mode != DockerMode::None
        || !spec.ports.is_empty() || !spec.interfaces.is_empty() || !spec.secret_env.is_empty()
        || !spec.env.is_empty() || spec.max_expires_at.is_some()
        || spec.volumes.iter().any(|m| m.read_only || m.sub_path.is_some()
            || (m.mount_path != PRIVATE && m.mount_path != "/workspace"))
    {
        return Err(Error::forbidden());
    }
    Ok(true)
}

pub(crate) fn bound_step<'a>(resource: &Resource, facts: &'a Value, expected: &str) -> Result<&'a Value, Error> {
    let intent = step(facts, expected)?;
    if !is_agent(resource)
        || fact_id(&facts["workspaceId"])? != resource.owner.owner_id
        || fact_id(&facts["projectId"])? != resource.project_id
        || fact_id(&intent["agentResourceId"])? != resource.resource_id
        || Some(fact_id(&intent["privateVolumeId"])?) != private_volume(&resource.spec)
        || intent["credentialDelivered"] != (expected != "agentCredentials")
    {
        return Err(Error::forbidden());
    }
    Ok(intent)
}

/// A deterministic Pod name alone isn't proof that a sensitive request will
/// reach this Agent. Pin its controller UID and the actual writable PVC mount.
pub(crate) fn verify_pod(resource: &Resource, pod: &k8s_openapi::api::core::v1::Pod) -> Result<(), Error> {
    let private = private_volume(&resource.spec).ok_or_else(Error::forbidden)?;
    let spec = pod.spec.as_ref().ok_or_else(Error::forbidden)?;
    let runtime = spec.containers.iter().find(|c| c.name == "runtime").ok_or_else(Error::forbidden)?;
    let mount = runtime.volume_mounts.iter().flatten().find(|m| m.mount_path == PRIVATE)
        .ok_or_else(Error::forbidden)?;
    let claim = spec.volumes.iter().flatten().find(|v| v.name == mount.name)
        .and_then(|v| v.persistent_volume_claim.as_ref()).ok_or_else(Error::forbidden)?;
    if !pod.metadata.owner_references.iter().flatten().any(|owner|
        owner.controller == Some(true) && owner.kind == "StatefulSet"
        && resource.references.iter().any(|r| r.kind == owner.kind && r.uid == owner.uid))
        || spec.automount_service_account_token != Some(false)
        || runtime.security_context.as_ref().and_then(|s| s.allow_privilege_escalation) != Some(false)
        || !runtime.env.iter().flatten().any(|e| e.name == "LW_PI_AGENT" && e.value.as_deref() == Some("true"))
        || mount.sub_path.is_some() || mount.sub_path_expr.is_some() || mount.read_only == Some(true)
        || claim.read_only == Some(true) || claim.claim_name != format!("r-{}", private.simple())
    {
        return Err(Error::forbidden());
    }
    Ok(())
}

/// Gateway handoffs (including reauthorization) must still refer to the live,
/// enabled Workspace binding. Resource authenticates the caller separately.
pub(crate) async fn live_session(
    identity: &Identity, resource: &Resource, session: Uuid, mode: &str,
) -> Result<(), Error> {
    let endpoint = identity.scenarios.values().find(|e| e.owner_service == OwnerService::Workspace)
        .ok_or_else(Error::forbidden)?;
    let target = endpoint.base_url.join(&format!(
        "/internal/v1/workspaces/{}/pi-sessions/{session}", resource.owner.owner_id,
    )).map_err(|_| Error::invalid("Invalid Workspace URL"))?;
    if target.scheme() != "https" || target.origin() != endpoint.base_url.origin() {
        return Err(Error::forbidden());
    }
    let mut headers = HeaderMap::new();
    identity.tokens.bearer_auth_for(&mut headers, &endpoint.audience, &BTreeSet::from(["invoke".into()]))
        .await.map_err(|_| Error::unavailable("Workspace authentication unavailable"))?;
    let response = identity.http.get(target).headers(headers).send().await?;
    if !response.status().is_success() {
        return Err(Error::forbidden());
    }
    let binding: Value = response.json().await?;
    if binding["sessionId"] != json!(session) || binding["mode"] != mode
        || binding["workspaceId"] != json!(resource.owner.owner_id)
        || binding["projectId"] != json!(resource.project_id)
        || binding["resourceId"] != json!(resource.resource_id)
        || binding["privateVolumeId"] != json!(private_volume(&resource.spec))
    {
        return Err(Error::forbidden());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_private_mount_requires_the_creation_intent_and_builtin_image() -> Result<(), Box<dyn std::error::Error>> {
        let operation = Uuid::from_u128(1);
        let private = Uuid::from_u128(2);
        let shared = Uuid::from_u128(3);
        let facts = json!({"operationId":operation,"action":"pi_create","status":"running",
            "intent":{"creationOperationId":operation,"step":"agentCreate","piEnabled":true,
                "privateVolumeId":private,"sharedVolumeId":shared}});
        let mut spec: ContainerResourceSpec = serde_json::from_value(json!({
            "profile":{"name":"pi-agent","imageId":Uuid::nil(),"imageName":"pi","cpu":"1",
                "memory":"1Gi","diskGiB":5,"egressPolicy":"workspace-agent","maxTimeoutSeconds":60},
            "volumes":[{"resourceId":private,"mountPath":PRIVATE},{"resourceId":shared,"mountPath":"/workspace"}]
        }))?;
        assert!(agent_create(Some(&facts), &spec)?);
        assert!(agent_create(None, &spec).is_err());
        let mut other = facts.clone();
        other["action"] = json!("add_resource");
        assert!(agent_create(Some(&other), &spec).is_err());
        spec.profile.image_id = Uuid::from_u128(4);
        spec.profile.image_name = None;
        assert!(agent_create(Some(&facts), &spec).is_err());
        spec.volumes.clear();
        assert!(!agent_create(None, &spec)?);
        Ok(())
    }

    #[test]
    fn pi_credentials_require_the_active_creator_and_exact_agent_and_pvc() -> Result<(), Box<dyn std::error::Error>> {
        let id = Uuid::from_u128(1);
        let project = Uuid::from_u128(2);
        let workspace = Uuid::from_u128(3);
        let volume = Uuid::from_u128(4);
        let operation = Uuid::from_u128(5);
        let mut resource: Resource = serde_json::from_value(json!({
            "resourceId":id,"projectId":project,"billingProjectId":project,"clusterId":Uuid::from_u128(6),
            "owner":{"projectId":project,"ownerService":"workspace","ownerId":workspace},
            "kind":"container","status":"ready","spec":{"volumes":[{"mountPath":PRIVATE,"resourceId":volume}]},
            "references":[],"conditions":[],"createdAt":"2026-01-01T00:00:00.000Z","revision":1
        }))?;
        let facts = json!({"workspaceId":workspace,"projectId":project,"operationId":operation,
            "status":"running","action":"pi_create","intent":{"step":"agentCredentials","piEnabled":true,
            "agentResourceId":id,"privateVolumeId":volume,"creationOperationId":operation,"credentialDelivered":false}});
        assert!(bound_step(&resource, &facts, "agentCredentials").is_ok());
        for path in ["/workspaceId", "/projectId", "/intent/agentResourceId", "/intent/privateVolumeId",
            "/intent/creationOperationId", "/intent/step", "/action", "/status", "/intent/piEnabled", "/intent/credentialDelivered"] {
            let mut changed = facts.clone();
            *changed.pointer_mut(path).ok_or("missing fact")? = Value::Null;
            assert!(bound_step(&resource, &changed, "agentCredentials").is_err(), "{path}");
        }
        let mut start = facts.clone();
        start["intent"]["step"] = json!("piStart");
        assert!(bound_step(&resource, &start, "piStart").is_err());
        start["intent"]["credentialDelivered"] = json!(true);
        assert!(bound_step(&resource, &start, "piStart").is_ok());
        start["status"] = json!("succeeded");
        assert!(bound_step(&resource, &start, "piStart").is_err());
        start["status"] = json!("running");
        start["intent"]["piEnabled"] = json!(false);
        assert!(bound_step(&resource, &start, "piStart").is_err());
        start["action"] = json!("pi_stop");
        start["intent"]["step"] = json!("piStop");
        assert!(bound_step(&resource, &start, "piStop").is_ok());
        resource.spec = json!({"profile":{"name":"pi-agent"},"env":{"PI_CODING_AGENT_DIR":"/var/lib/labweaver/pi-config"}});
        assert!(bound_step(&resource, &facts, "agentCredentials").is_err());
        Ok(())
    }
}
