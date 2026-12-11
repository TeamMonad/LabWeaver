//! Stateless MCP transport. Resource calls go through the authenticated REST router, not the worker.
mod tools;

use super::{ApiState, authorized};
use crate::{
    Error,
    identity::{Access, Actor},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use contracts::{
    platform::{Page, Project},
    resource::ResourceKind,
};
use http::{HeaderValue, StatusCode, header};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const ENDPOINT: &str = "/mcp/resources";
const METADATA: &str = "/.well-known/oauth-protected-resource/mcp/resources";
const TEXT_LIMIT: usize = 64 * 1024;

#[derive(Clone)]
struct ResourceMcp {
    rest: Router,
    state: Arc<ApiState>,
}

pub(super) fn mount(rest: Router, state: Arc<ApiState>, public: &url::Url, issuer: &str) -> Router {
    let origin = public.origin().ascii_serialization();
    let metadata = json!({
        "resource": format!("{origin}{ENDPOINT}"),
        "authorization_servers": [issuer],
        "bearer_methods_supported": ["header"],
        "resource_name": "LabWeaver Resources"
    });
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = false;
    config.json_response = true;
    config.max_request_body_bytes = 2 * 1024 * 1024;
    // The gateway replaces Host with the service authority. Sandbox-only stages
    // have the same Service DNS name but no tailnet AccessSettings.
    let internal = state
        .platform
        .access
        .as_ref()
        .and_then(|a| a.internal_base.as_ref());
    config.allowed_hosts = vec![
        public.authority().to_owned(),
        internal.map_or_else(
            || format!("resource-service.{}.svc", state.worker.namespace),
            |base| base.authority().to_owned(),
        ),
    ];
    config.allowed_origins = vec![if public.port().is_some() {
        origin.clone()
    } else {
        format!("{origin}:443")
    }];
    let server = ResourceMcp {
        rest: rest.clone(),
        state: Arc::clone(&state),
    };
    let transport = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let challenge = format!("Bearer resource_metadata=\"{origin}{METADATA}\"");
    let mcp = Router::new()
        .route_service(ENDPOINT, transport)
        .route_layer(middleware::from_fn_with_state(
            (state, Arc::<str>::from(challenge)),
            authenticate,
        ))
        .route(METADATA, get(move || async move { Json(metadata) }));
    rest.merge(mcp)
}

async fn authenticate(
    State((state, challenge)): State<(Arc<ApiState>, Arc<str>)>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    // A durable scenario operation is never an interactive MCP credential.
    let identity = if request
        .headers()
        .contains_key("x-labweaver-on-behalf-of-operation")
    {
        Err(Error::unauthenticated())
    } else {
        state.identity.authenticate(request.headers()).await
    };
    match identity {
        Ok(actor) => {
            if actor.caller.is_none()
                || actor
                    .service
                    .as_ref()
                    .is_some_and(|service| !state.gateway_clients.contains(service))
            {
                return Err(Error::forbidden());
            }
            request.extensions_mut().insert(actor);
            Ok(next.run(request).await)
        }
        Err(error) if error.status == StatusCode::UNAUTHORIZED => {
            let mut response = error.into_response();
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_str(&challenge)
                    .map_err(|_| Error::invalid("Invalid MCP metadata URL"))?,
            );
            Ok(response)
        }
        Err(error) => Err(error),
    }
}

fn mutable_kind(kind: ResourceKind) -> Result<(), Error> {
    match kind {
        ResourceKind::Container | ResourceKind::Task => Ok(()),
        ResourceKind::Vm => Err(Error::new(
            StatusCode::FORBIDDEN,
            "vm_not_available_via_mcp",
            "VMs are read-only over MCP; use the portal or REST for changes",
        )),
        _ => Err(Error::capability("Only containers and tasks can be changed over MCP")),
    }
}

impl ResourceMcp {
    async fn dispatch(
        &self,
        call: CallToolRequestParams,
        parts: &http::request::Parts,
    ) -> Result<CallToolResult, Error> {
        let actor = parts
            .extensions
            .get::<Actor>()
            .ok_or_else(Error::unauthenticated)?;
        let endpoint = tools::lookup(&call.name)?;
        let (request, target) = endpoint.prepare(call.arguments.unwrap_or_default(), &parts.headers)?;
        if let Some(id) = target {
            // Check the stored, immutable kind only after authorizing visibility. The
            // actual REST handler still enforces action, owner, quota and receipt checks.
            let resource = authorized(&self.state, actor, id, Access::View, false).await?;
            mutable_kind(resource.kind)?;
            self.state
                .identity
                .owner_allowed(actor, resource.owner.owner_service)?;
            if resource.kind == ResourceKind::Task
                && !matches!(call.name.as_ref(), "resource_stop" | "resource_delete")
            {
                return Err(Error::capability(
                    "Tasks run once on creation; stop cancels a task",
                ));
            }
        }
        if call.name == "project_list" {
            let path = request
                .uri()
                .path_and_query()
                .ok_or_else(|| Error::invalid("Missing project path"))?;
            let page: Page<Project> = self
                .state
                .identity
                .supervisor_get(actor, path.as_str())
                .await?;
            return result(serde_json::to_value(page)?, false);
        }
        let response = match self.rest.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        tool_response(&call.name, response).await
    }
}

fn output_limit() -> Error {
    Error::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "output_limit_exceeded",
        "MCP text is limited to 64 KiB. Request fewer items or lines, or use REST for full content.",
    )
}

fn result(value: Value, failed: bool) -> Result<CallToolResult, Error> {
    let text = value.to_string();
    if text.len() > TEXT_LIMIT {
        return Err(output_limit());
    }
    let content = vec![ContentBlock::text(text)];
    Ok(if failed {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    })
}

fn resource_summary(item: &mut Value) {
    if let Some(fields) = item.as_object_mut() {
        fields.retain(|key, _| matches!(key.as_str(),
            "resourceId" | "projectId" | "clusterId" | "owner" | "kind" | "status" | "observation"
            | "conditions" | "diagnosticCode" | "lastObservedAt" | "createdAt" | "revision"
        ));
    }
}

async fn tool_response(name: &str, response: Response) -> Result<CallToolResult, Error> {
    let status = response.status();
    if status == StatusCode::NO_CONTENT {
        return result(json!({"status":status.as_u16()}), false);
    }
    // Bound the REST input as well as the model-facing representation. In
    // particular, resource projections and operation results include native objects.
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| output_limit())?;
    if status.is_success() && name == "resource_logs" {
        let text = std::str::from_utf8(&bytes).map_err(|_| Error::invalid("Logs are not UTF-8"))?;
        return result(json!({"text":text}), false);
    }
    let mut value: Value = serde_json::from_slice(&bytes)?;
    if !status.is_success() {
        return result(value, true);
    }
    match name {
        "resource_get" => resource_summary(&mut value),
        "resource_list" => {
            if let Some(items) = value["items"].as_array_mut() {
                items.iter_mut().for_each(resource_summary);
            }
        }
        "resource_operation_get" => {
            if let Some(fields) = value.as_object_mut() {
                fields.remove("result");
            }
        }
        "cluster_list" => {
            if let Some(items) = value["items"].as_array_mut() {
                for item in items.iter_mut().filter_map(Value::as_object_mut) {
                    item.retain(|key, _| matches!(key.as_str(), "id" | "name" | "status"));
                }
            }
        }
        _ => {}
    }
    result(value, false)
}

impl ServerHandler for ResourceMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Use project_list, cluster_list, image_list and egress_policy_list before resource_create. \
             Save and reuse idempotencyKey only for retries of the same mutation. Accepted operations \
             survive disconnects; poll resource_operation_get for resourceId and resource_get for state. \
             Tasks run once at creation. VMs are read-only. Use REST for binary or large files.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools::list()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let parts = context.extensions.get::<http::request::Parts>().ok_or_else(|| {
            ErrorData::invalid_request("HTTP authorization context missing", None)
        })?;
        let reply = match self.dispatch(request, parts).await {
            Ok(reply) => reply,
            Err(error) => CallToolResult::error(vec![ContentBlock::text(json!({
                "status":error.status.as_u16(), "diagnosticCode":error.code,
                "detail":error.detail, "violations":error.violations
            }).to_string())]),
        };
        Ok(reply.into())
    }
}

#[cfg(test)]
mod tests;
