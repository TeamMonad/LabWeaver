//! Official rmcp Streamable HTTP transport; no separate business session/queue.
use crate::{
    Error,
    api::{ApiState, rest_router},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

pub const TOOLS: &[&str] = &[
    "sandbox_create",
    "sandbox_get",
    "sandbox_list",
    "sandbox_delete",
    "sandbox_execute",
    "sandbox_execution_get",
    "sandbox_execution_cancel",
    "sandbox_file_read",
    "sandbox_file_write",
    "sandbox_file_list",
    "sandbox_artifact_publish",
];
#[derive(Clone)]
struct SandboxMcp {
    application: Router,
}
pub fn service(state: &Arc<ApiState>) -> Router {
    let application = rest_router(state.clone());
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = false;
    config.json_response = true;
    config.allowed_hosts = vec![state.public_base.authority().to_owned()];
    config.allowed_origins = vec![state.public_base.origin().ascii_serialization()];
    let service = StreamableHttpService::new(
        move || {
            Ok(SandboxMcp {
                application: application.clone(),
            })
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new().fallback_service(service)
}
fn schema(name: &str) -> Value {
    let mut schema = match name {
        "sandbox_create" => schemars::schema_for!(contracts::sandbox::CreateSandbox).to_value(),
        "sandbox_execute" => schemars::schema_for!(contracts::resource::CreateExecution).to_value(),
        "sandbox_artifact_publish" => {
            schemars::schema_for!(contracts::resource::PublishArtifacts).to_value()
        }
        _ => json!({"type":"object","properties":{}}),
    };
    let mut required = schema["required"].as_array().cloned().unwrap_or_default();
    if !matches!(name, "sandbox_create" | "sandbox_list") {
        schema["properties"]["sandboxId"] = json!({"type":"string","format":"uuid"});
        required.push(json!("sandboxId"));
    }
    if matches!(name, "sandbox_execution_get" | "sandbox_execution_cancel") {
        schema["properties"]["executionId"] = json!({"type":"string","format":"uuid"});
        required.push(json!("executionId"));
    }
    if matches!(
        name,
        "sandbox_file_read" | "sandbox_file_write" | "sandbox_file_list"
    ) {
        schema["properties"]["path"] = json!({"type":"string"});
        required.push(json!("path"));
    }
    if name == "sandbox_file_write" {
        schema["properties"]["text"] = json!({"type":"string","maxLength":65536});
        schema["properties"]["ifMatch"] = json!({"type":"string"});
        required.push(json!("text"));
    }
    if name == "sandbox_list" {
        schema["properties"]["cursor"] = json!({"type":"string"});
        schema["properties"]["limit"] = json!({"type":"integer","minimum":1,"maximum":200});
    }
    if matches!(name, "sandbox_create" | "sandbox_execute") {
        schema["properties"]["waitSeconds"] =
            json!({"type":"integer","minimum":0,"maximum":60,"default":30});
    }
    if matches!(
        name,
        "sandbox_create"
            | "sandbox_delete"
            | "sandbox_execute"
            | "sandbox_execution_cancel"
            | "sandbox_file_write"
            | "sandbox_artifact_publish"
    ) {
        schema["properties"]["idempotencyKey"] = json!({"type":"string","minLength":1,"maxLength":128,"description":"Reuse this key for retries of the same action"});
    }
    schema["required"] = json!(required);
    schema["additionalProperties"] = json!(false);
    schema
}
impl SandboxMcp {
    async fn dispatch(
        &self,
        name: &str,
        mut args: Value,
        headers: &HeaderMap,
    ) -> Result<Value, Error> {
        let id = |key: &str| -> Result<Uuid, Error> {
            serde_json::from_value(args[key].clone()).map_err(Error::from)
        };
        let sandbox = if matches!(name, "sandbox_create" | "sandbox_list") {
            None
        } else {
            Some(id("sandboxId")?)
        };
        let execution = if matches!(name, "sandbox_execution_get" | "sandbox_execution_cancel") {
            Some(id("executionId")?)
        } else {
            None
        };
        let key = args["idempotencyKey"]
            .as_str()
            .map_or_else(|| Uuid::now_v7().to_string(), str::to_owned);
        let wait = args["waitSeconds"].as_u64().unwrap_or(30);
        if wait > 60 {
            return Err(Error::invalid("waitSeconds must be between 0 and 60"));
        }
        let text = args["text"].as_str().unwrap_or("").to_owned();
        let etag = args["ifMatch"].as_str().map(str::to_owned);
        if let Some(object) = args.as_object_mut() {
            for key in ["sandboxId", "idempotencyKey", "waitSeconds", "ifMatch"] {
                object.remove(key);
            }
        }
        let (method, path) = tool_target(name, sandbox, execution, wait)?;
        let path = tool_query(name, path, &args)?;
        if name == "sandbox_execution_cancel" {
            args = json!({});
        }
        let body = if name == "sandbox_file_write" {
            if text.len() > 65536 {
                return Err(Error::invalid(
                    "MCP text writes are limited to 64 KiB; use REST for large files",
                ));
            }
            Body::from(text)
        } else if method == Method::POST {
            Body::from(serde_json::to_vec(&args)?)
        } else {
            Body::empty()
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(body)
            .map_err(|_| Error::invalid("Invalid tool request"))?;
        for name in [
            "authorization",
            auth::caller::CALLER_TOKEN,
            auth::caller::TENANT,
            auth::caller::SUBJECT,
        ] {
            if let Some(value) = headers.get(name) {
                request.headers_mut().insert(name, value.clone());
            }
        }
        request.headers_mut().insert(
            "Idempotency-Key",
            http::HeaderValue::from_str(&key)
                .map_err(|_| Error::invalid("Invalid idempotencyKey"))?,
        );
        request.headers_mut().insert(
            "Content-Type",
            http::HeaderValue::from_static(if name == "sandbox_file_write" {
                "application/octet-stream"
            } else {
                "application/json"
            }),
        );
        if let Some(etag) = etag {
            request.headers_mut().insert(
                "If-Match",
                http::HeaderValue::from_str(&etag)
                    .map_err(|_| Error::invalid("Invalid ifMatch"))?,
            );
        }
        let response = match self.application.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024 + 4096)
            .await
            .map_err(|_| Error::invalid("MCP response exceeds text limit; use REST"))?;
        let value: Value = serde_json::from_slice(&bytes)?;
        if !status.is_success() {
            return Err(Error::new(
                status,
                crate::known_code(value["diagnosticCode"].as_str()),
                value["detail"].as_str().unwrap_or("Sandbox action failed"),
            ));
        }
        Ok(value)
    }
}

fn tool_target(
    name: &str,
    sandbox: Option<Uuid>,
    execution: Option<Uuid>,
    wait: u64,
) -> Result<(Method, String), Error> {
    let base = sandbox.map_or_else(String::new, |id| format!("/api/v1/sandboxes/{id}"));
    Ok(match name {
        "sandbox_create" => (
            Method::POST,
            format!("/api/v1/sandboxes?waitSeconds={wait}"),
        ),
        "sandbox_list" => (Method::GET, "/api/v1/sandboxes".into()),
        "sandbox_get" => (Method::GET, base),
        "sandbox_delete" => (Method::DELETE, base),
        "sandbox_execute" => (
            Method::POST,
            format!("{base}/executions?waitSeconds={wait}"),
        ),
        "sandbox_execution_get" => (
            Method::GET,
            format!(
                "{base}/executions/{}",
                execution.ok_or_else(|| Error::invalid("executionId required"))?
            ),
        ),
        "sandbox_execution_cancel" => (
            Method::POST,
            format!(
                "{base}/executions/{}/cancel",
                execution.ok_or_else(|| Error::invalid("executionId required"))?
            ),
        ),
        "sandbox_file_read" | "sandbox_file_list" => (Method::GET, format!("{base}/files")),
        "sandbox_file_write" => (Method::PUT, format!("{base}/files")),
        "sandbox_artifact_publish" => (Method::POST, format!("{base}/artifacts")),
        _ => return Err(Error::invalid("Unknown sandbox tool")),
    })
}
fn tool_query(name: &str, path: String, args: &Value) -> Result<String, Error> {
    if !matches!(
        name,
        "sandbox_file_read" | "sandbox_file_list" | "sandbox_file_write" | "sandbox_list"
    ) {
        return Ok(path);
    }
    let mut target =
        url::Url::parse("https://query.invalid").map_err(|_| Error::invalid("Invalid query"))?;
    target.set_path(&path);
    if name == "sandbox_list" {
        for name in ["cursor", "limit"] {
            if let Some(value) = args.get(name) {
                target.query_pairs_mut().append_pair(
                    name,
                    &value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned),
                );
            }
        }
    } else {
        target.query_pairs_mut().append_pair(
            "path",
            args["path"]
                .as_str()
                .ok_or_else(|| Error::invalid("path is required"))?,
        );
        if name != "sandbox_file_write" {
            target.query_pairs_mut().append_pair(
                "view",
                if name == "sandbox_file_read" {
                    "text"
                } else {
                    "list"
                },
            );
        }
    }
    Ok(format!(
        "{}?{}",
        target.path(),
        target.query().unwrap_or("")
    ))
}
impl ServerHandler for SandboxMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions("Sandbox tools share REST authorization and durable operations. Use REST for binary or large files. Commands and terminals share /workspace, not Python interpreter memory. Save and reuse idempotencyKey on retries.")
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = TOOLS
            .iter()
            .map(|&name| {
                let Value::Object(input) = schema(name) else {
                    return Err(ErrorData::internal_error(
                        "Tool input schema must be an object",
                        None,
                    ));
                };
                Ok(Tool::new(
                    name,
                    "Authenticated Sandbox action; same state and authorization as REST",
                    input,
                ))
            })
            .collect::<Result<Vec<_>, ErrorData>>()?;
        serde_json::from_value(json!({"tools":tools}))
            .map_err(|_| ErrorData::internal_error("Tool definitions unavailable", None))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let parts = context
            .extensions
            .get::<http::request::Parts>()
            .ok_or_else(|| {
                ErrorData::invalid_request("HTTP authorization context missing", None)
            })?;
        let result = self
            .dispatch(
                &request.name,
                json!(request.arguments.unwrap_or_default()),
                &parts.headers,
            )
            .await;
        let (mut text,failed)=match result{Ok(value)=>(serde_json::to_string(&value).map_err(|_|ErrorData::internal_error("Invalid result",None))?,false),Err(error)=>(json!({"status":error.status.as_u16(),"diagnosticCode":error.code,"detail":error.detail}).to_string(),true)};
        if text.len() > 65536 {
            let mut end = 65000;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text=json!({"truncated":true,"preview":text,"detail":"Text output capped at 64 KiB; use REST for complete content"}).to_string();
            // Escaping can expand JSON. The final content cap is byte based.
            if text.len() > 65536 {
                text="{\"truncated\":true,\"detail\":\"Text output exceeds 64 KiB; use REST for complete content\"}".into();
            }
        }
        let blocks = vec![ContentBlock::text(text)];
        Ok(if failed {
            CallToolResult::error(blocks)
        } else {
            CallToolResult::success(blocks)
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::schema;

    #[test]
    fn sandbox_create_accepts_env_and_write_only_secret_env() {
        let schema = schema("sandbox_create");
        for name in [
            "env",
            "secretEnv",
            "profile",
            "externalSessionId",
            "idempotencyKey",
        ] {
            assert!(
                schema["properties"].get(name).is_some(),
                "{name} missing: {schema}"
            );
        }
        assert_eq!(schema["additionalProperties"], false);
    }
}
