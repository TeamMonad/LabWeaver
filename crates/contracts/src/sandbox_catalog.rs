//! Sandbox REST catalog, reusing Resource data-plane DTOs and operations.
use crate::{
    platform::{AcceptedOperation, Page},
    platform_catalog::register,
    sandbox::{
        CreateSandbox, RenewSandbox, Sandbox, SandboxExecution, SandboxOperation, SandboxProfile,
        SandboxUsageGroup, SandboxUsageReport, UsageFormat,
    },
};
use serde_json::{Value, json};

pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    register::<Sandbox>(document, "Sandbox")?;
    register::<CreateSandbox>(document, "CreateSandbox")?;
    register::<SandboxProfile>(document, "SandboxProfile")?;
    register::<Page<SandboxProfile>>(document, "SandboxProfilePage")?;
    register::<Page<Sandbox>>(document, "SandboxPage")?;
    register::<RenewSandbox>(document, "RenewSandbox")?;
    register::<SandboxOperation>(document, "SandboxOperation")?;
    register::<AcceptedOperation>(document, "AcceptedOperation")?;
    register::<SandboxExecution>(document, "SandboxExecution")?;
    register::<Page<SandboxExecution>>(document, "SandboxExecutionPage")?;
    register::<SandboxUsageReport>(document, "SandboxUsageReport")?;
    register::<SandboxUsageGroup>(document, "SandboxUsageGroup")?;
    register::<UsageFormat>(document, "UsageFormat")?;
    if internal {
        return Ok(());
    }
    for (id, method, path, body, result, status, list, revision) in [
        (
            "createSandbox",
            "post",
            "/api/v1/sandboxes",
            Some("CreateSandbox"),
            "Sandbox",
            202,
            false,
            false,
        ),
        (
            "listSandboxes",
            "get",
            "/api/v1/sandboxes",
            None,
            "SandboxPage",
            200,
            true,
            false,
        ),
        (
            "getSandbox",
            "get",
            "/api/v1/sandboxes/{id}",
            None,
            "Sandbox",
            200,
            false,
            false,
        ),
        (
            "deleteSandbox",
            "delete",
            "/api/v1/sandboxes/{id}",
            None,
            "AcceptedOperation",
            202,
            false,
            false,
        ),
        (
            "renewSandbox",
            "post",
            "/api/v1/sandboxes/{id}/renew",
            Some("RenewSandbox"),
            "Sandbox",
            200,
            false,
            false,
        ),
        (
            "getSandboxOperation",
            "get",
            "/api/v1/sandboxes/operations/{id}",
            None,
            "SandboxOperation",
            200,
            false,
            false,
        ),
        (
            "listSandboxProfiles",
            "get",
            "/api/v1/sandbox-profiles",
            None,
            "SandboxProfilePage",
            200,
            true,
            false,
        ),
        (
            "createSandboxProfile",
            "post",
            "/api/v1/sandbox-profiles",
            Some("SandboxProfile"),
            "SandboxProfile",
            201,
            false,
            false,
        ),
        (
            "getSandboxProfile",
            "get",
            "/api/v1/sandbox-profiles/{name}",
            None,
            "SandboxProfile",
            200,
            false,
            false,
        ),
        (
            "updateSandboxProfile",
            "patch",
            "/api/v1/sandbox-profiles/{name}",
            Some("SandboxProfile"),
            "SandboxProfile",
            200,
            false,
            true,
        ),
    ] {
        let mut parameters = Vec::new();
        for name in ["id", "name"] {
            if path.contains(&format!("{{{name}}}")) {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":if name=="id"{json!({"type":"string","format":"uuid"})}else{json!({"type":"string"})}}));
            }
        }
        if list {
            parameters.push(
                json!({"name":"cursor","in":"query","required":false,"schema":{"type":"string"}}),
            );
            parameters.push(json!({"name":"limit","in":"query","required":false,"schema":{"type":"integer","minimum":1,"maximum":200,"default":50}}));
        }
        if id == "listSandboxes" {
            parameters.push(
                json!({"name":"projectId","in":"query","required":false,"schema":{"type":"string","format":"uuid"}}),
            );
            parameters.push(json!({"name":"status","in":"query","required":false,"schema":{"$ref":"#/components/schemas/SandboxStatus"}}));
            parameters.push(json!({"name":"subjectId","in":"query","required":false,"schema":{"type":"string"},"description":"Only platform administrators may filter another subject; otherwise must equal the verified subject."}));
        }
        if method != "get" {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if revision {
            parameters.push(
                json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"}}),
            );
        }
        if id == "createSandbox" {
            parameters.push(json!({"name":"waitSeconds","in":"query","required":false,"schema":{"type":"integer","minimum":0,"maximum":60,"default":0}}));
        }
        let mut operation = json!({"operationId":id,"tags":["Sandbox"],"security":[{"bffSession":[]},{"bearerJwt":[]}],"parameters":parameters,"responses":{status.to_string():{"description":"Authoritative Sandbox state","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{result}")}}}},"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"422":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
        if let Some(body) = body {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if document["paths"][path].is_null() {
            document["paths"][path] = json!({});
        }
        document["paths"][path][method] = operation;
    }
    // Soft delete: no body; 409 `profile_in_use` lists live sessions as `sandboxId`
    // violations, 409 `conflict` when If-Match is stale, 404 once deleted.
    document["paths"]["/api/v1/sandbox-profiles/{name}"]["delete"] = json!({"operationId":"deleteSandboxProfile","tags":["Sandbox"],"security":[{"bffSession":[]},{"bearerJwt":[]}],"parameters":[
        {"name":"name","in":"path","required":true,"schema":{"type":"string"}},
        {"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}},
        {"name":"If-Match","in":"header","required":true,"schema":{"type":"string"}}
    ],"responses":{"204":{"description":"Profile deleted; existing sessions keep their snapshot"},"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
    for (id, path, admin) in [
        ("getAdminSandboxUsage", "/api/v1/admin/sandbox-usage", true),
        ("getSandboxUsage", "/api/v1/sandbox-usage", false),
    ] {
        let mut parameters = vec![
            json!({"name":"from","in":"query","required":true,"schema":{"type":"string","format":"date-time"}}),
            json!({"name":"to","in":"query","required":true,"schema":{"type":"string","format":"date-time"},"description":"Exclusive; window at most 366 days."}),
            json!({"name":"groupBy","in":"query","required":true,"schema":{"$ref":"#/components/schemas/SandboxUsageGroup"},"description":if admin {"consumer, project, subject or profile."} else {"subject or project; only the calling consumer's sessions are counted."}}),
        ];
        let mut content = json!({"application/json":{"schema":{"$ref":"#/components/schemas/SandboxUsageReport"}}});
        if admin {
            parameters.push(json!({"name":"format","in":"query","required":false,"schema":{"$ref":"#/components/schemas/UsageFormat"}}));
            content["text/csv"] = json!({"schema":{"type":"string"}});
        }
        document["paths"][path] = json!({"get":{"operationId":id,"tags":["Sandbox"],"security":[{"bffSession":[]},{"bearerJwt":[]}],"parameters":parameters,"description":"sessionSeconds counts only each session's overlap with [from, to); executions are those created in the window.","responses":{"200":{"description":"Sandbox usage","content":content},"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}}});
    }
    for (suffix, method, id) in [
        ("executions", "get", "listSandboxExecutions"),
        ("executions", "post", "executeSandbox"),
        ("executions/{executionId}", "get", "getSandboxExecution"),
        (
            "executions/{executionId}/events",
            "get",
            "sandboxExecutionEvents",
        ),
        (
            "executions/{executionId}/cancel",
            "post",
            "cancelSandboxExecution",
        ),
        ("files", "get", "getSandboxFiles"),
        ("files", "put", "putSandboxFile"),
        ("artifacts", "get", "listSandboxArtifacts"),
        ("artifacts", "post", "publishSandboxArtifacts"),
        ("terminals", "post", "createSandboxTerminal"),
    ] {
        let source = format!("/api/v1/resources/{{id}}/{suffix}");
        let target = format!("/api/v1/sandboxes/{{id}}/{suffix}");
        let mut operation = document["paths"][&source][method].clone();
        operation["operationId"] = json!(id);
        operation["tags"] = json!(["Sandbox"]);
        if let Some(responses) = operation["responses"].as_object_mut() {
            for response in responses.values_mut() {
                if let Some(schema) = response.pointer_mut("/content/application~1json/schema") {
                    if schema["$ref"] == "#/components/schemas/Execution" {
                        schema["$ref"] = json!("#/components/schemas/SandboxExecution");
                    } else if schema["$ref"] == "#/components/schemas/ExecutionPage" {
                        schema["$ref"] = json!("#/components/schemas/SandboxExecutionPage");
                    }
                }
            }
        }
        if suffix == "files" && method == "get" {
            operation["responses"]["200"]["content"]["application/octet-stream"] =
                json!({"schema":{"type":"string","format":"binary"}});
            operation["responses"]["200"]["description"] =
                json!("Directory/text JSON, or raw bytes when view=content");
        }
        if document["paths"][&target].is_null() {
            document["paths"][&target] = json!({});
        }
        document["paths"][&target][method] = operation;
    }
    Ok(())
}
