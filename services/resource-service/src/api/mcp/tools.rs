use super::{TEXT_LIMIT, mutable_kind};
use crate::{Error, api::key};
use axum::{body::Body, extract::Request};
use contracts::resource::{
    CancelExecution, ContainerResourceSpec, CreateExecution, ImageKind, PublishArtifacts,
    ResourceKind, TaskResourceSpec,
};
use http::{HeaderMap, HeaderValue, Method, header};
use rmcp::model::Tool;
use schemars::{JsonSchema, SchemaGenerator, schema_for};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

type Arguments = Map<String, Value>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Empty,
    Page,
    Resources,
    Images,
    Logs,
    Create,
    Execute,
    Cancel,
    Files,
    Read,
    Write,
    Publish,
}

pub(super) struct Endpoint {
    tool: Tool,
    method: Method,
    route: &'static str,
    input: Input,
}

// The catalog is also the dispatch allowlist. Only UUIDs can fill a route segment.
static TOOLS: LazyLock<Vec<Endpoint>> = LazyLock::new(|| {
    use Input::*;
    vec![
        endpoint("project_list", Method::GET, "/api/v1/projects", Page,
            "List visible projects and your access role in each."),
        endpoint("project_limits_get", Method::GET, "/api/v1/project-limits/{projectId}", Empty,
            "Read the project's effective resource limits."),
        endpoint("cluster_list", Method::GET, "/api/v1/clusters", Page,
            "List clusters and status; use a ready cluster's id as clusterId."),
        endpoint("image_list", Method::GET, "/api/v1/images", Images,
            "Find ready images visible to a project. Use kind=container for containers and tasks."),
        endpoint("egress_policy_list", Method::GET, "/api/v1/egress-policies", Empty,
            "List available network egress policies."),
        endpoint("node_group_list", Method::GET, "/api/v1/node-groups", Empty,
            "List node groups and available GPU modes."),
        endpoint("resource_list", Method::GET, "/api/v1/resources", Resources,
            "List visible resource status summaries, optionally filtered by project, cluster, owner or kind."),
        endpoint("resource_get", Method::GET, "/api/v1/resources/{resourceId}", Empty,
            "Read resource status, conditions and latest observation, including task phase."),
        endpoint("resource_operation_get", Method::GET, "/api/v1/resources/operations/{operationId}", Empty,
            "Look up an accepted operation's resourceId, status and failure diagnostics."),
        endpoint("resource_metrics", Method::GET, "/api/v1/resources/{resourceId}/metrics", Empty,
            "Read available CPU and memory measurements."),
        endpoint("resource_logs", Method::GET, "/api/v1/resources/{resourceId}/logs", Logs,
            "Read a task's latest log lines."),
        endpoint("resource_create", Method::POST, "/api/v1/resources", Create,
            "Create a project-owned container (spec.profile) or submit a one-shot task. Batch tasks need imageId and argv; outputPaths are published as artifacts. Returns an operationId."),
        endpoint("resource_start", Method::POST, "/api/v1/resources/{resourceId}/start", Empty,
            "Start a stopped project container; tasks start automatically on creation."),
        endpoint("resource_stop", Method::POST, "/api/v1/resources/{resourceId}/stop", Empty,
            "Stop a project container or cancel a running task."),
        endpoint("resource_delete", Method::DELETE, "/api/v1/resources/{resourceId}", Empty,
            "Delete a project container or task. Wait for task outputs to settle first."),
        endpoint("resource_execute", Method::POST, "/api/v1/resources/{resourceId}/executions", Execute,
            "Run either argv or shell in a project container, with cwd under /workspace."),
        endpoint("resource_execution_list", Method::GET, "/api/v1/resources/{resourceId}/executions", Page,
            "List container executions and output previews."),
        endpoint("resource_execution_get", Method::GET, "/api/v1/resources/{resourceId}/executions/{executionId}", Empty,
            "Read execution status, exit code, stdout and stderr previews."),
        endpoint("resource_execution_cancel", Method::POST, "/api/v1/resources/{resourceId}/executions/{executionId}/cancel", Cancel,
            "Cancel a queued or running container execution."),
        endpoint("resource_file_list", Method::GET, "/api/v1/resources/{resourceId}/files", Files,
            "List a directory relative to /workspace. Omit path for the root."),
        endpoint("resource_file_read", Method::GET, "/api/v1/resources/{resourceId}/files", Read,
            "Read a small text file relative to /workspace."),
        endpoint("resource_file_write", Method::PUT, "/api/v1/resources/{resourceId}/files", Write,
            "Write up to 64 KiB of UTF-8 relative to /workspace. Use ifMatch for a conditional write."),
        endpoint("resource_artifact_publish", Method::POST, "/api/v1/resources/{resourceId}/artifacts", Publish,
            "Publish files from a container's /workspace as immutable project artifacts."),
        endpoint("resource_artifact_list", Method::GET, "/api/v1/resources/{resourceId}/artifacts", Page,
            "List published artifacts, including automatically collected task outputs."),
        endpoint("resource_artifact_get", Method::GET, "/api/v1/artifacts/{artifactId}", Empty,
            "Read artifact metadata, SHA-256 and the authenticated REST download path."),
        endpoint("resource_artifact_delete", Method::DELETE, "/api/v1/artifacts/{artifactId}", Empty,
            "Delete a published artifact."),
    ]
});

pub(super) fn lookup(name: &str) -> Result<&'static Endpoint, Error> {
    TOOLS.iter().find(|entry| entry.tool.name == name)
        .ok_or_else(|| Error::invalid("Unknown Resource tool"))
}

pub(super) fn list() -> Vec<Tool> {
    TOOLS.iter().map(|entry| entry.tool.clone()).collect()
}

fn path_fields(route: &str) -> impl Iterator<Item = (&str, &str)> {
    route.split('/').filter_map(|segment| {
        Some((segment, segment.strip_prefix('{')?.strip_suffix('}')?))
    })
}

fn uuid_schema() -> Value {
    json!({"type":"string", "format":"uuid"})
}

fn create_schema() -> Value {
    // One generator keeps nested $refs rooted in this tool's input schema.
    let mut generator = SchemaGenerator::default();
    let mut container = ContainerResourceSpec::json_schema(&mut generator).to_value();
    if let Some(properties) = container["properties"].as_object_mut() {
        properties.remove("secretEnvNames");
        properties.remove("secretEnv");
    }
    let task = TaskResourceSpec::json_schema(&mut generator);
    json!({
        "type":"object", "properties":{
            "projectId":uuid_schema(), "clusterId":uuid_schema(),
            "kind":{"type":"string","enum":["container","task"]},
            "spec":{"oneOf":[container,task]}
        },
        "required":["projectId","clusterId","kind","spec"],
        "$defs":generator.take_definitions(true)
    })
}

impl Input {
    fn query(self) -> &'static [&'static str] {
        match self {
            Self::Resources => &["projectId", "clusterId", "ownerId", "kind", "cursor", "limit"],
            Self::Images => &["projectId", "kind"],
            Self::Page => &["cursor", "limit"],
            Self::Logs => &["tailLines"],
            Self::Execute => &["waitSeconds"],
            Self::Files => &["path", "cursor", "limit"],
            Self::Read | Self::Write => &["path"],
            _ => &[],
        }
    }

    fn schema(self) -> Value {
        match self {
            Self::Create => create_schema(),
            Self::Execute => schema_for!(CreateExecution).to_value(),
            Self::Cancel => schema_for!(CancelExecution).to_value(),
            Self::Publish => schema_for!(PublishArtifacts).to_value(),
            _ => json!({"type":"object", "properties":{}}),
        }
    }
}

fn endpoint(
    name: &'static str,
    method: Method,
    route: &'static str,
    input: Input,
    description: &'static str,
) -> Endpoint {
    let mut schema = input.schema();
    let mut required = schema["required"].as_array().cloned().unwrap_or_default();
    let fields = &mut schema["properties"];
    for (_, field) in path_fields(route) {
        fields[field] = uuid_schema();
        required.push(json!(field));
    }
    for &field in input.query() {
        fields[field] = match field {
            "cursor" | "path" => json!({"type":"string"}),
            "limit" => json!({"type":"integer","minimum":1,"maximum":200}),
            "waitSeconds" => json!({"type":"integer","minimum":0,"maximum":60}),
            "tailLines" => json!({"type":"integer","minimum":1,"maximum":5000}),
            "kind" if input == Input::Images => schema_for!(ImageKind).to_value(),
            "kind" => schema_for!(ResourceKind).to_value(),
            _ => uuid_schema(),
        };
    }
    if matches!(input, Input::Read | Input::Write) {
        required.push(json!("path"));
    }
    if input == Input::Write {
        fields["text"] = json!({"type":"string","maxLength":TEXT_LIMIT});
        fields["ifMatch"] = json!({"type":"string"});
        required.push(json!("text"));
    }
    if method != Method::GET {
        fields["idempotencyKey"] = json!({"type":"string","minLength":1,"maxLength":128});
        required.push(json!("idempotencyKey"));
    }
    schema["required"] = Value::Array(required);
    schema["additionalProperties"] = Value::Bool(false);
    let Value::Object(schema) = schema else { unreachable!("tool inputs are objects") };
    Endpoint { tool: Tool::new(name, description, schema), method, route, input }
}

fn string(value: Value, field: &str) -> Result<String, Error> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(Error::invalid(format!("{field} must be a string"))),
    }
}

fn uuid(value: &Value, field: &str) -> Result<Uuid, Error> {
    value.as_str().and_then(|s| s.parse().ok())
        .ok_or_else(|| Error::invalid(format!("{field} must be a UUID")))
}

impl Endpoint {
    pub(super) fn prepare(
        &self,
        mut args: Arguments,
        headers: &HeaderMap,
    ) -> Result<(Request, Option<Uuid>), Error> {
        if self.input == Input::Create {
            let kind = args.get("kind").ok_or_else(|| Error::invalid("kind is required"))?;
            mutable_kind(serde::Deserialize::deserialize(kind)
                .map_err(|_| Error::invalid("Invalid resource kind"))?)?;
        }
        let schema = &self.tool.input_schema;
        if args.keys().any(|key| schema["properties"].get(key).is_none()) {
            return Err(Error::invalid("Unexpected tool argument"));
        }
        for field in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !args.contains_key(field) {
                return Err(Error::invalid(format!("{field} is required")));
            }
        }
        let mut path = self.route.to_owned();
        let mut target = None;
        for (placeholder, field) in path_fields(self.route) {
            let id = uuid(&args[field], field)?;
            if field == "resourceId" && self.method != Method::GET {
                target = Some(id);
            }
            args.remove(field);
            path = path.replace(placeholder, &id.to_string());
        }
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for &field in self.input.query() {
            if let Some(value) = args.remove(field) {
                if matches!(field, "waitSeconds" | "tailLines" | "limit") {
                    let bounds = &schema["properties"][field];
                    let number = value
                        .as_u64()
                        .filter(|&n| {
                            bounds["minimum"].as_u64().is_some_and(|min| n >= min)
                                && bounds["maximum"].as_u64().is_some_and(|max| n <= max)
                        })
                        .ok_or_else(|| Error::invalid(format!("Invalid {field}")))?;
                    query.append_pair(field, &number.to_string());
                } else {
                    query.append_pair(field, &string(value, field)?);
                }
            }
        }
        match self.input {
            Input::Read => { query.append_pair("view", "text"); }
            Input::Files => { query.append_pair("view", "list"); }
            _ => {}
        }
        let query = query.finish();
        if !query.is_empty() {
            path.push('?');
            path.push_str(&query);
        }
        let mut builder = Request::builder().method(&self.method).uri(path);
        // No caller-supplied headers, principal fields, cookies or scenario continuations.
        for name in ["authorization", auth::caller::CALLER_TOKEN, auth::caller::TENANT, auth::caller::SUBJECT] {
            if let Some(value) = headers.get(name) {
                builder = builder.header(name, value);
            }
        }
        if self.method != Method::GET {
            let idempotency = string(args.remove("idempotencyKey").unwrap_or_default(), "idempotencyKey")?;
            let value = HeaderValue::from_str(&idempotency).map_err(|_| Error::invalid("Invalid idempotencyKey"))?;
            builder = builder.header("Idempotency-Key", value);
        }
        if self.input == Input::Create {
            let project = uuid(&args["projectId"], "projectId")?;
            if args["spec"].get("secretEnv").is_some() || args["spec"].get("secretEnvNames").is_some() {
                return Err(Error::invalid("Use REST to supply secrets; secretEnvNames is server-managed"));
            }
            args.insert("owner".into(), json!({
                "projectId":project,"ownerService":"project","ownerId":project
            }));
        }
        let body = match self.input {
            Input::Write => {
                if let Some(value) = args.remove("ifMatch") {
                    let etag = string(value, "ifMatch")?;
                    let value = HeaderValue::from_str(&etag).map_err(|_| Error::invalid("Invalid ifMatch"))?;
                    value.to_str().map_err(|_| Error::invalid("Invalid ifMatch"))?;
                    builder = builder.header(header::IF_MATCH, value);
                }
                let text = string(args.remove("text").unwrap_or_default(), "text")?;
                if text.len() > TEXT_LIMIT {
                    return Err(Error::invalid("MCP text writes are limited to 64 KiB"));
                }
                builder = builder.header(header::CONTENT_TYPE, "application/octet-stream");
                Body::from(text)
            }
            Input::Create | Input::Execute | Input::Cancel | Input::Publish => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&args)?)
            }
            _ => Body::empty(),
        };
        let request = builder.body(body).map_err(|_| Error::invalid("Invalid tool request"))?;
        if self.method != Method::GET {
            key(request.headers())?;
        }
        Ok((request, target))
    }
}
