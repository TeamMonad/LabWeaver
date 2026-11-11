//! Resource REST operation catalog, shared with generated SDK consumers.
use crate::platform_catalog::{PlatformRoute, register};
use crate::resource::{
    Artifact, CancelExecution, Cluster, ContainerResourceSpec, CreateExecution, CreateResource,
    CreateTerminal, Execution, ExecutionEvent, FileList, FileText, FileWrite, Page,
    PublishArtifacts, PublishedArtifacts, Resource, ResourceManifest, ResourceMetrics,
    ResourceOperation, Terminal, TerminalHandoff, UpdateResource,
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
pub const RESOURCE_ROUTES: &[PlatformRoute] = &[
    route!(
        "getCluster",
        "get",
        "/api/v1/clusters/{id}",
        None,
        "Cluster",
        200,
        false,
        false,
        false
    ),
    route!(
        "listClusters",
        "get",
        "/api/v1/clusters",
        None,
        "ClusterPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "retryResourceOperation",
        "post",
        "/api/v1/resources/operations/{id}/retry",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "invokeResourcePi",
        "post",
        "/internal/v1/resources/{id}/pi/{op}",
        Some("ResourcePiRequest"),
        "AcceptedOperation",
        202,
        false,
        false,
        true
    ),
    route!(
        "deliverResourcePiCredentials",
        "put",
        "/internal/v1/resources/{id}/pi/credentials",
        Some("ResourcePiRequest"),
        "ResourcePiResponse",
        204,
        false,
        false,
        true
    ),
    route!(
        "createResource",
        "post",
        "/api/v1/resources",
        Some("CreateResource"),
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "listResources",
        "get",
        "/api/v1/resources",
        None,
        "ResourcePage",
        200,
        false,
        true,
        false
    ),
    route!(
        "getResource",
        "get",
        "/api/v1/resources/{id}",
        None,
        "Resource",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateResource",
        "patch",
        "/api/v1/resources/{id}",
        Some("UpdateResource"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "deleteResource",
        "delete",
        "/api/v1/resources/{id}",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "startResource",
        "post",
        "/api/v1/resources/{id}/start",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "stopResource",
        "post",
        "/api/v1/resources/{id}/stop",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getResourceManifest",
        "get",
        "/api/v1/resources/{id}/manifest",
        None,
        "ResourceManifest",
        200,
        false,
        false,
        false
    ),
    route!(
        "putResourceManifest",
        "put",
        "/api/v1/resources/{id}/manifest",
        Some("ResourceManifest"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "getResourceOperation",
        "get",
        "/api/v1/resources/operations/{id}",
        None,
        "ResourceOperation",
        200,
        false,
        false,
        false
    ),
    route!(
        "cancelResourceOperation",
        "post",
        "/api/v1/resources/operations/{id}/cancel",
        None,
        "ResourceOperation",
        200,
        false,
        false,
        false
    ),
    route!(
        "createResourceExecution",
        "post",
        "/api/v1/resources/{id}/executions",
        Some("CreateExecution"),
        "Execution",
        202,
        false,
        false,
        false
    ),
    route!(
        "listResourceExecutions",
        "get",
        "/api/v1/resources/{id}/executions",
        None,
        "ExecutionPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "getResourceExecution",
        "get",
        "/api/v1/resources/{id}/executions/{executionId}",
        None,
        "Execution",
        200,
        false,
        false,
        false
    ),
    route!(
        "streamResourceExecutionEvents",
        "get",
        "/api/v1/resources/{id}/executions/{executionId}/events",
        None,
        "ExecutionEvent",
        200,
        false,
        false,
        false
    ),
    route!(
        "cancelResourceExecution",
        "post",
        "/api/v1/resources/{id}/executions/{executionId}/cancel",
        Some("CancelExecution"),
        "Execution",
        200,
        false,
        false,
        false
    ),
    route!(
        "getResourceFiles",
        "get",
        "/api/v1/resources/{id}/files",
        None,
        "FileList",
        200,
        false,
        false,
        false
    ),
    route!(
        "putResourceFile",
        "put",
        "/api/v1/resources/{id}/files",
        None,
        "FileWrite",
        200,
        false,
        false,
        false
    ),
    route!(
        "publishResourceArtifacts",
        "post",
        "/api/v1/resources/{id}/artifacts",
        Some("PublishArtifacts"),
        "PublishedArtifacts",
        201,
        false,
        false,
        false
    ),
    route!(
        "listResourceArtifacts",
        "get",
        "/api/v1/resources/{id}/artifacts",
        None,
        "ArtifactPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "getArtifact",
        "get",
        "/api/v1/artifacts/{artifactId}",
        None,
        "Artifact",
        200,
        false,
        false,
        false
    ),
    route!(
        "downloadArtifact",
        "get",
        "/api/v1/artifacts/{artifactId}/download",
        None,
        "Artifact",
        302,
        false,
        false,
        false
    ),
    route!(
        "createResourceTerminal",
        "post",
        "/api/v1/resources/{id}/terminals",
        Some("CreateTerminal"),
        "Terminal",
        201,
        false,
        false,
        false
    ),
    route!(
        "getResourceTerminal",
        "get",
        "/api/v1/terminals/{terminalId}",
        None,
        "Terminal",
        200,
        false,
        false,
        false
    ),
    route!(
        "getResourceMetrics",
        "get",
        "/api/v1/resources/{id}/metrics",
        None,
        "ResourceMetrics",
        200,
        false,
        false,
        false
    ),
    route!(
        "attachResourceTerminal",
        "get",
        "/internal/v1/terminals/{terminalId}/stream",
        None,
        "Terminal",
        101,
        false,
        false,
        true
    ),
    route!(
        "authorizeResourceTerminal",
        "post",
        "/internal/v1/terminals/{terminalId}/authorize",
        None,
        "Terminal",
        204,
        false,
        false,
        true
    ),
    route!(
        "connectTerminal",
        "post",
        "/api/v1/terminals/{terminalId}/connect",
        None,
        "TerminalHandoff",
        200,
        false,
        false,
        false
    ),
];
pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    macro_rules! schema {
        ($name:literal,$ty:ty) => {
            register::<$ty>(document, $name)?
        };
    }
    schema!("Cluster", Cluster);
    schema!("ClusterPage", Page<Cluster>);
    schema!("ResourcePiRequest", std::collections::BTreeMap<String,Value>);
    schema!("ResourcePiResponse", std::collections::BTreeMap<String,Value>);
    schema!("CreateResource", CreateResource);
    schema!("Resource", Resource);
    schema!("ResourcePage", Page<Resource>);
    schema!("UpdateResource", UpdateResource);
    schema!("ResourceManifest", ResourceManifest);
    schema!("ResourceOperation", ResourceOperation);
    schema!("CreateExecution", CreateExecution);
    schema!("Execution", Execution);
    schema!("ExecutionPage", Page<Execution>);
    schema!("ExecutionEvent", ExecutionEvent);
    schema!("CancelExecution", CancelExecution);
    schema!("FileList", FileList);
    schema!("FileText", FileText);
    schema!("FileWrite", FileWrite);
    schema!("PublishArtifacts", PublishArtifacts);
    schema!("PublishedArtifacts", PublishedArtifacts);
    schema!("Artifact", Artifact);
    schema!("ArtifactPage", Page<Artifact>);
    schema!("CreateTerminal", CreateTerminal);
    schema!("Terminal", Terminal);
    schema!("TerminalHandoff", TerminalHandoff);
    schema!("ResourceMetrics", ResourceMetrics);
    schema!("ContainerResourceSpec", ContainerResourceSpec);
    for route in RESOURCE_ROUTES.iter().filter(|r| r.internal == internal) {
        let mut parameters = Vec::new();
        for segment in route.path.split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":if name=="op"{json!({"type":"string","enum":["piStart","piStatus","piStop","piWriterAcquire","piWriterRelease","piWriterRenew","piInput","piOutput"]})}else{json!({"type":"string","format":"uuid"})}}));
            }
        }
        if route.list {
            parameters.push(query("cursor", json!({"type":"string"})));
            parameters.push(query(
                "limit",
                json!({"type":"integer","minimum":1,"maximum":200,"default":50}),
            ));
        }
        if route.id == "listResources" {
            for name in ["projectId", "clusterId", "ownerId"] {
                parameters.push(query(name, json!({"type":"string","format":"uuid"})));
            }
            parameters.push(query(
                "kind",
                json!({"type":"string","enum":["container","vm","task","volume","network"]}),
            ));
        }
        if route.id == "updateResource" {
            for name in [
                "X-Labweaver-Expected-Generation",
                "X-Labweaver-Expected-Spec-Sha256",
            ] {
                parameters.push(json!({"name":name,"in":"header","required":false,"schema":{"type":"string"},"description":"Scenario service native preview precondition; both headers must be supplied together"}));
            }
        }
        if route.id == "createResourceExecution" {
            parameters.push(query(
                "waitSeconds",
                json!({"type":"integer","minimum":0,"maximum":60,"default":0}),
            ));
        }
        if route.id == "streamResourceExecutionEvents" {
            parameters.push(query("after", json!({"type":"string"})));
            parameters
                .push(json!({"name":"Last-Event-ID","in":"header","required":false,"schema":{"type":"string"}}));
        }
        if ["getResourceFiles", "putResourceFile"].contains(&route.id) {
            parameters.push(query("path", json!({"type":"string"})));
            if route.method == "get" {
                parameters.push(query(
                    "view",
                    json!({"type":"string","enum":["list","content","text"],"default":"list"}),
                ));
                parameters.push(query("cursor", json!({"type":"string"})));
                parameters.push(query(
                    "limit",
                    json!({"type":"integer","minimum":1,"maximum":200,"default":50}),
                ));
            } else {
                parameters.push(json!({"name":"If-Match","in":"header","required":false,"schema":{"type":"string"},"description":"Optional lowercase content SHA256"}));
            }
        }
        // Credential handoffs create no business operation and are deliberately one-use.
        if route.method != "get" && !route.internal && route.id != "connectTerminal" {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if route.if_match {
            parameters.push(
                json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"}}),
            );
        }
        let mut response = json!({"description":"Authoritative Resource result","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",route.response)}}}});
        if route.id == "getResourceFiles" {
            response["content"] = json!({"application/json":{"schema":{"oneOf":[{"$ref":"#/components/schemas/FileList"},{"$ref":"#/components/schemas/FileText"}]}},"application/octet-stream":{"schema":{"type":"string","format":"binary"}}});
        }
        if route.id == "streamResourceExecutionEvents" {
            response["content"] = json!({"text/event-stream":{"schema":{"$ref":"#/components/schemas/ExecutionEvent"}}});
        }
        if route.status == 302 {
            response = json!({"description":"Fresh authenticated five-minute presign","headers":{"Location":{"schema":{"type":"string","format":"uri"}}}});
        }
        if route.status == 204 || route.status == 101 {
            response = json!({"description":"Authorized connection"});
        }
        let mut op = json!({"operationId":route.id,"tags":["Resource"],"security":[{"bearerJwt":[]}],"parameters":parameters,"responses":{route.status.to_string():response}});
        if route.id == "invokeResourcePi" {
            op["responses"]["200"] = json!({"description":"Read-only piStatus or editor-only piOutput observation","content":{"application/json":{"schema":{"$ref":"#/components/schemas/ResourcePiResponse"}}}});
        }
        for status in [400, 401, 403, 404, 409, 410, 413, 503] {
            op["responses"][status.to_string()] = json!({"$ref":"#/components/responses/Problem"});
        }
        if let Some(body) = route.body {
            op["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if route.id == "putResourceFile" {
            op["requestBody"] = json!({"required":true,"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}});
        }
        if document["paths"][route.path].is_null() {
            document["paths"][route.path] = json!({});
        }
        document["paths"][route.path][route.method] = op;
    }
    Ok(())
}
fn query(name: &str, schema: Value) -> Value {
    let mut parameter = json!({"name":name,"in":"query","required":false});
    parameter["schema"] = schema;
    parameter
}
