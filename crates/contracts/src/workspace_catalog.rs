//! Workspace REST catalog, also consumed by its real Axum router and SDK generation.
use crate::{
    platform::{AcceptedOperation, Page},
    platform_catalog::{PlatformRoute, register},
    workspace::*,
};
use serde_json::{Value, json};
macro_rules! route {
    ($id:literal,$method:literal,$path:literal,$body:expr,$response:literal,$status:literal,$revision:literal,$list:literal,$internal:literal) => {
        PlatformRoute {
            id: $id,
            method: $method,
            path: $path,
            body: $body,
            response: $response,
            status: $status,
            if_match: $revision,
            list: $list,
            internal: $internal,
        }
    };
}
pub const WORKSPACE_ROUTES: &[PlatformRoute] = &[
    route!(
        "listWorkspaces",
        "get",
        "/api/v1/workspaces",
        None,
        "WorkspacePage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createWorkspace",
        "post",
        "/api/v1/workspaces",
        Some("CreateWorkspace"),
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getWorkspace",
        "get",
        "/api/v1/workspaces/{id}",
        None,
        "Workspace",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateWorkspace",
        "patch",
        "/api/v1/workspaces/{id}",
        Some("UpdateWorkspace"),
        "Workspace",
        200,
        true,
        false,
        false
    ),
    route!(
        "deleteWorkspace",
        "delete",
        "/api/v1/workspaces/{id}",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "startWorkspace",
        "post",
        "/api/v1/workspaces/{id}/start",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "stopWorkspace",
        "post",
        "/api/v1/workspaces/{id}/stop",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "addWorkspaceResource",
        "post",
        "/api/v1/workspaces/{id}/resources",
        Some("WorkspaceTemplateResource"),
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "updateWorkspaceResource",
        "patch",
        "/api/v1/workspaces/{id}/resources/{resourceId}",
        Some("UpdateResource"),
        "AcceptedWorkspaceOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "deleteWorkspaceResource",
        "delete",
        "/api/v1/workspaces/{id}/resources/{resourceId}",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getWorkspaceResourceManifest",
        "get",
        "/api/v1/workspaces/{id}/resources/{resourceId}/manifest",
        None,
        "ResourceManifest",
        200,
        false,
        false,
        false
    ),
    route!(
        "putWorkspaceResourceManifest",
        "put",
        "/api/v1/workspaces/{id}/resources/{resourceId}/manifest",
        Some("ResourceManifest"),
        "AcceptedWorkspaceOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "startWorkspaceResource",
        "post",
        "/api/v1/workspaces/{id}/resources/{resourceId}/start",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "stopWorkspaceResource",
        "post",
        "/api/v1/workspaces/{id}/resources/{resourceId}/stop",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "cancelWorkspaceTask",
        "post",
        "/api/v1/workspaces/{id}/resources/{resourceId}/cancel",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "previewWorkspaceUpgrade",
        "post",
        "/api/v1/workspaces/{id}/upgrade-preview",
        Some("UpgradePreviewRequest"),
        "UpgradePreview",
        200,
        false,
        false,
        false
    ),
    route!(
        "upgradeWorkspace",
        "post",
        "/api/v1/workspaces/{id}/upgrade",
        Some("UpgradeRequest"),
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getWorkspaceOperation",
        "get",
        "/api/v1/workspaces/operations/{id}",
        None,
        "WorkspaceOperation",
        200,
        false,
        false,
        false
    ),
    route!(
        "retryWorkspaceOperation",
        "post",
        "/api/v1/workspaces/operations/{id}/retry",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "listTemplates",
        "get",
        "/api/v1/templates",
        None,
        "WorkspaceTemplatePage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createTemplate",
        "post",
        "/api/v1/templates",
        Some("WorkspaceTemplateInput"),
        "WorkspaceTemplateVersion",
        201,
        false,
        false,
        false
    ),
    route!(
        "createTemplateVersion",
        "post",
        "/api/v1/templates/{id}/versions",
        Some("WorkspaceTemplateInput"),
        "WorkspaceTemplateVersion",
        201,
        false,
        false,
        false
    ),
    route!(
        "getTemplateVersion",
        "get",
        "/api/v1/templates/{id}/versions/{version}",
        None,
        "WorkspaceTemplateVersion",
        200,
        false,
        false,
        false
    ),
    route!(
        "exportTemplateVersion",
        "get",
        "/api/v1/templates/{id}/versions/{version}/export",
        None,
        "WorkspaceTemplateInput",
        200,
        false,
        false,
        false
    ),
    route!(
        "listWorkspacePiSessions",
        "get",
        "/api/v1/workspaces/{id}/pi-sessions",
        None,
        "WorkspacePiSessionPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createWorkspacePiSession",
        "post",
        "/api/v1/workspaces/{id}/pi-sessions",
        Some("CreatePiSession"),
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getPiSession",
        "get",
        "/api/v1/pi-sessions/{id}",
        None,
        "WorkspacePiSession",
        200,
        false,
        false,
        false
    ),
    route!(
        "deletePiSession",
        "delete",
        "/api/v1/pi-sessions/{id}",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "resumePiSession",
        "post",
        "/api/v1/pi-sessions/{id}/resume",
        None,
        "AcceptedWorkspaceOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getRoutingTemplateProof",
        "get",
        "/internal/v1/templates/{id}/routing-sample",
        None,
        "WorkspaceRoutingTemplate",
        200,
        false,
        false,
        true
    ),
    route!(
        "getRoutingWorkspaceProof",
        "get",
        "/internal/v1/workspaces/{id}/routing-sample",
        None,
        "WorkspaceRoutingProof",
        200,
        false,
        false,
        true
    ),
    route!(
        "authorizeWorkspaceOperation",
        "get",
        "/internal/v1/workspaces/operations/{id}",
        None,
        "WorkspaceOperationAuthorization",
        200,
        false,
        false,
        true
    ),
];
pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    register::<Workspace>(document, "Workspace")?;
    register::<CreateWorkspace>(document, "CreateWorkspace")?;
    register::<UpdateWorkspace>(document, "UpdateWorkspace")?;
    register::<Page<Workspace>>(document, "WorkspacePage")?;
    register::<TemplateInput>(document, "WorkspaceTemplateInput")?;
    register::<TemplateResource>(document, "WorkspaceTemplateResource")?;
    register::<TemplateVersion>(document, "WorkspaceTemplateVersion")?;
    register::<Page<TemplateVersion>>(document, "WorkspaceTemplatePage")?;
    register::<UpgradePreviewRequest>(document, "UpgradePreviewRequest")?;
    register::<UpgradePreview>(document, "UpgradePreview")?;
    register::<UpgradeRequest>(document, "UpgradeRequest")?;
    register::<WorkspaceOperation>(document, "WorkspaceOperation")?;
    register::<AcceptedWorkspaceOperation>(document, "AcceptedWorkspaceOperation")?;
    register::<OperationAuthorization>(document, "WorkspaceOperationAuthorization")?;
    if internal {
        register::<RoutingTemplate>(document, "WorkspaceRoutingTemplate")?;
        register::<RoutingWorkspace>(document, "WorkspaceRoutingProof")?;
    }
    register::<CreatePiSession>(document, "CreatePiSession")?;
    register::<PiSession>(document, "WorkspacePiSession")?;
    register::<Page<PiSession>>(document, "WorkspacePiSessionPage")?;
    register::<AcceptedOperation>(document, "AcceptedOperation")?;
    for route in WORKSPACE_ROUTES
        .iter()
        .filter(|route| route.internal == internal)
    {
        let mut parameters = Vec::new();
        for segment in route.path.split('/') {
            if let Some(name) = segment
                .strip_prefix('{')
                .and_then(|segment| segment.strip_suffix('}'))
            {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":if name=="version"{json!({"type":"string"})}else{json!({"type":"string","format":"uuid"})}}));
            }
        }
        if route.list {
            parameters.push(json!({"name":"cursor","in":"query","required":false,"schema":{"type":"string"}}));
            parameters.push(json!({"name":"limit","in":"query","required":false,"schema":{"type":"integer","minimum":1,"maximum":200,"default":50}}));
        }
        if route.id == "deleteWorkspace" {
            parameters.push(json!({"name":"confirmName","in":"query","required":true,"schema":{"type":"string"},"description":"The Workspace name, repeated to confirm destructive deletion"}));
        }
        if route.method != "get" {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if route.if_match {
            parameters.push(
                json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"}}),
            );
        }
        let mut operation = json!({"operationId":route.id,"tags":["Workspace"],"security":if internal{json!([{"serviceJwt":[]}])}else{json!([{"bearerJwt":[]},{"bffSession":[]}])},"parameters":parameters,"responses":{route.status.to_string():{"description":"Authoritative Workspace result","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",route.response)}}}},"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"422":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
        if let Some(body) = route.body {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
            if matches!(route.id, "createTemplate" | "createTemplateVersion") {
                operation["requestBody"]["content"]["application/yaml"] = json!({"schema":{"type":"string"},"description":"YAML decodes the identical TemplateInput DTO"});
            }
        }
        if route.id == "exportTemplateVersion" {
            operation["responses"]["200"]["content"] =
                json!({"application/yaml":{"schema":{"type":"string"}}});
        }
        if document["paths"][route.path].is_null() {
            document["paths"][route.path] = json!({});
        }
        document["paths"][route.path][route.method] = operation;
    }
    Ok(())
}
