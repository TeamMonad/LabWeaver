//! Official rmcp Streamable HTTP transport over the same authenticated REST application.
use crate::{Error, api::ApiState};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request},
    middleware::{self, Next},
    response::{IntoResponse, Response},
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
    "workspace_list",
    "workspace_get",
    "workspace_create",
    "workspace_start",
    "workspace_stop",
    "workspace_delete",
    "template_list",
    "template_get",
];
#[derive(Clone)]
struct WorkspaceMcp {
    application: Router,
}
pub fn service(application: Router, state: Arc<ApiState>, base: &url::Url) -> Router {
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = false;
    config.json_response = true;
    config.allowed_hosts = vec![base.authority().to_owned()];
    config.allowed_origins = vec![base.origin().ascii_serialization()];
    let service = StreamableHttpService::new(
        move || {
            Ok(WorkspaceMcp {
                application: application.clone(),
            })
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new()
        .fallback_service(service)
        .layer(middleware::from_fn_with_state(state, authorize))
}
async fn authorize(
    State(state): State<Arc<ApiState>>,
    request: Request<Body>,
    next: Next,
) -> Result<Response, Error> {
    let caller = if request.headers().contains_key(auth::caller::CALLER_TOKEN) {
        state
            .callers
            .authenticate_forwarded(&state.services, request.headers())
            .await
            .map(|(_, caller)| caller)
    } else {
        state.callers.authenticate(request.headers()).await
    };
    match caller {
        Ok(caller) => {
            state.supervisor.verify_account(&caller).await?;
            Ok(next.run(request).await)
        }
        Err(_) => {
            let mut response = Error::new(
                http::StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "A valid OAuth access token is required",
            )
            .into_response();
            let value = format!(
                "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp/workspaces\"",
                state.public_base.as_str().trim_end_matches('/')
            );
            response.headers_mut().insert(
                http::header::WWW_AUTHENTICATE,
                http::HeaderValue::from_str(&value)
                    .map_err(|_| Error::invalid("Invalid MCP metadata URL"))?,
            );
            Ok(response)
        }
    }
}
fn schema(name: &str) -> Result<Value, serde_json::Error> {
    let mut schema = if name == "workspace_create" {
        serde_json::to_value(schemars::schema_for!(contracts::workspace::CreateWorkspace))?
    } else {
        json!({"type":"object","properties":{},"required":[]})
    };
    let mut required = schema["required"].as_array().cloned().unwrap_or_default();
    if matches!(
        name,
        "workspace_get"
            | "workspace_start"
            | "workspace_stop"
            | "workspace_delete"
            | "template_get"
    ) {
        schema["properties"]["id"] = json!({"type":"string","format":"uuid"});
        required.push(json!("id"));
    }
    if name == "template_get" {
        schema["properties"]["version"] = json!({"type":"string"});
        required.push(json!("version"));
    }
    if matches!(
        name,
        "workspace_create" | "workspace_start" | "workspace_stop" | "workspace_delete"
    ) {
        schema["properties"]["idempotencyKey"] =
            json!({"type":"string","minLength":1,"maxLength":128});
        required.push(json!("idempotencyKey"));
    }
    if matches!(name, "workspace_list" | "template_list") {
        schema["properties"]["cursor"] = json!({"type":"string"});
        schema["properties"]["limit"] = json!({"type":"integer","minimum":1,"maximum":200});
    }
    schema["required"] = json!(required);
    schema["additionalProperties"] = json!(false);
    Ok(schema)
}
impl WorkspaceMcp {
    async fn dispatch(
        &self,
        name: &str,
        mut args: Value,
        headers: &HeaderMap,
    ) -> Result<Value, Error> {
        if !TOOLS.contains(&name) {
            return Err(Error::invalid("Unknown Workspace tool"));
        }
        let id = if matches!(
            name,
            "workspace_get"
                | "workspace_start"
                | "workspace_stop"
                | "workspace_delete"
                | "template_get"
        ) {
            Some(serde_json::from_value::<Uuid>(args["id"].clone())?)
        } else {
            None
        };
        let key = args["idempotencyKey"].as_str().map(str::to_owned);
        let (method, mut path) = match name {
            "workspace_list" => (Method::GET, "/api/v1/workspaces".into()),
            "workspace_create" => (Method::POST, "/api/v1/workspaces".into()),
            "template_list" => (Method::GET, "/api/v1/templates".into()),
            "template_get" => {
                let id = id.ok_or_else(|| Error::invalid("Template id is required"))?;
                let version = args["version"]
                    .as_str()
                    .ok_or_else(|| Error::invalid("Template version is required"))?;
                let mut url = url::Url::parse("https://path.invalid")
                    .map_err(|_| Error::invalid("Invalid template path"))?;
                url.path_segments_mut()
                    .map_err(|_| Error::invalid("Invalid template path"))?
                    .extend([
                        "api",
                        "v1",
                        "templates",
                        &id.to_string(),
                        "versions",
                        version,
                    ]);
                (Method::GET, url.path().to_owned())
            }
            name => {
                let id = id.ok_or_else(|| Error::invalid("Workspace id is required"))?;
                let base = format!("/api/v1/workspaces/{id}");
                match name {
                    "workspace_get" => (Method::GET, base),
                    "workspace_delete" => (Method::DELETE, base),
                    "workspace_start" => (Method::POST, format!("{base}/start")),
                    "workspace_stop" => (Method::POST, format!("{base}/stop")),
                    _ => return Err(Error::invalid("Unknown tool")),
                }
            }
        };
        if matches!(name, "workspace_list" | "template_list") {
            let mut url = url::Url::parse("https://query.invalid")
                .map_err(|_| Error::invalid("Invalid query"))?;
            url.set_path(&path);
            for name in ["cursor", "limit"] {
                if let Some(value) = args.get(name) {
                    url.query_pairs_mut().append_pair(
                        name,
                        &value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned),
                    );
                }
            }
            path = format!("{}?{}", url.path(), url.query().unwrap_or(""));
        }
        if let Some(object) = args.as_object_mut() {
            object.remove("idempotencyKey");
        }
        let body = if name == "workspace_create" {
            Body::from(serde_json::to_vec(&args)?)
        } else {
            Body::empty()
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Content-Type", "application/json")
            .body(body)
            .map_err(|_| Error::invalid("Invalid tool request"))?;
        for name in ["authorization", auth::caller::CALLER_TOKEN] {
            if let Some(value) = headers.get(name) {
                request.headers_mut().insert(name, value.clone());
            }
        }
        if let Some(key) = key {
            request.headers_mut().insert(
                "Idempotency-Key",
                http::HeaderValue::from_str(&key)
                    .map_err(|_| Error::invalid("Invalid idempotencyKey"))?,
            );
        }
        let response = match self.application.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 65536)
            .await
            .map_err(|_| Error::invalid("MCP result exceeds 64 KiB; use REST for full content"))?;
        let value: Value = serde_json::from_slice(&bytes)?;
        if !status.is_success() {
            return Err(Error::new(
                status,
                value["diagnosticCode"]
                    .as_str()
                    .unwrap_or("invalid_argument"),
                value["detail"]
                    .as_str()
                    .unwrap_or("Workspace action failed"),
            ));
        }
        Ok(value)
    }
}
impl ServerHandler for WorkspaceMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions("Workspace tools use the same DTOs, project authorization, durable operations and Resource implementation as REST. Save and reuse idempotencyKey when retrying a mutation. Follow statusUrl; disconnection does not cancel accepted work.")
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = TOOLS
            .iter()
            .map(|name| {
                Ok(Tool::new(
                    *name,
                    "Authoritative Workspace application action",
                    schema(name)?.as_object().cloned().ok_or_else(|| {
                        serde_json::Error::io(std::io::Error::other("Tool schema is not an object"))
                    })?,
                ))
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()
            .map_err(|_| ErrorData::internal_error("Tool schemas unavailable", None))?;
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
        let (value, failed) = match result {
            Ok(value) => (value, false),
            Err(error) => (
                json!({"status":error.status.as_u16(),"diagnosticCode":error.code,"detail":error.detail,"violations":error.violations}),
                true,
            ),
        };
        let mut text = value.to_string();
        if text.len() > 65536 {
            text=json!({"diagnosticCode":"output_limit_exceeded","detail":"Use REST for complete results"}).to_string();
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
