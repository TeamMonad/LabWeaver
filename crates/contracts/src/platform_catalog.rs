//! Central catalog of the new Supervisor routes and their Rust DTOs.
use crate::platform::{
    AcceptedOperation, Consumer, ConsumerSettings, CreateConsumer, CreateProject, Page,
    PlatformOperation, Project, ProjectMember, ProjectReference, SetBillingProject,
    SetProjectMember, UpdateProject, UserOperationEvent,
};
use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};

pub struct PlatformRoute {
    pub id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub body: Option<&'static str>,
    pub response: &'static str,
    pub status: u16,
    pub if_match: bool,
    pub list: bool,
    pub internal: bool,
}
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
pub const PLATFORM_ROUTES: &[PlatformRoute] = &[
    route!(
        "billingBindingsReadiness",
        "get",
        "/internal/v1/billing-bindings/readiness",
        None,
        "BillingBindings",
        200,
        false,
        false,
        true
    ),
    route!(
        "searchDirectoryUsers",
        "get",
        "/api/v1/directory/users",
        None,
        "DirectoryUserList",
        200,
        false,
        false,
        false
    ),
    route!(
        "listPlatformProjects",
        "get",
        "/api/v1/projects",
        None,
        "PlatformProjectPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createPlatformProject",
        "post",
        "/api/v1/projects",
        Some("CreatePlatformProject"),
        "PlatformProject",
        201,
        false,
        false,
        false
    ),
    route!(
        "getPlatformProject",
        "get",
        "/api/v1/projects/{id}",
        None,
        "PlatformProject",
        200,
        false,
        false,
        false
    ),
    route!(
        "updatePlatformProject",
        "patch",
        "/api/v1/projects/{id}",
        Some("UpdatePlatformProject"),
        "PlatformProject",
        200,
        true,
        false,
        false
    ),
    route!(
        "deletePlatformProject",
        "delete",
        "/api/v1/projects/{id}",
        None,
        "DeletedObject",
        200,
        true,
        false,
        false
    ),
    route!(
        "listPlatformMembers",
        "get",
        "/api/v1/projects/{id}/members",
        None,
        "PlatformMemberPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "setPlatformMember",
        "post",
        "/api/v1/projects/{id}/members",
        Some("SetProjectMember"),
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "getPlatformMember",
        "get",
        "/api/v1/projects/{id}/members/{subjectId}",
        None,
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "updatePlatformMember",
        "patch",
        "/api/v1/projects/{id}/members/{subjectId}",
        Some("SetProjectMember"),
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "deletePlatformMember",
        "delete",
        "/api/v1/projects/{id}/members/{subjectId}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    route!(
        "setPlatformBilling",
        "put",
        "/api/v1/projects/{id}/billing",
        Some("SetBillingProject"),
        "PlatformProject",
        200,
        true,
        false,
        false
    ),
    route!(
        "getPlatformOperation",
        "get",
        "/api/v1/projects/operations/{id}",
        None,
        "PlatformOperation",
        200,
        false,
        false,
        false
    ),
    route!(
        "listUserOperations",
        "get",
        "/api/v1/user-operations",
        None,
        "UserOperationPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "listConsumers",
        "get",
        "/api/v1/admin/clients",
        None,
        "ConsumerPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createConsumer",
        "post",
        "/api/v1/admin/clients",
        Some("CreateConsumer"),
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getConsumer",
        "get",
        "/api/v1/admin/clients/{id}",
        None,
        "Consumer",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateConsumer",
        "patch",
        "/api/v1/admin/clients/{id}",
        Some("ConsumerSettings"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "disableConsumer",
        "delete",
        "/api/v1/admin/clients/{id}",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "rotateConsumer",
        "post",
        "/api/v1/admin/clients/{id}/rotate",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "resolveExternalSubject",
        "post",
        "/internal/v1/external-subjects/resolve",
        None,
        "PlatformProject",
        200,
        false,
        false,
        true
    ),
    route!(
        "getCurrentConsumer",
        "get",
        "/internal/v1/consumer",
        None,
        "Consumer",
        200,
        false,
        false,
        true
    ),
    route!(
        "projectUserOperation",
        "post",
        "/internal/v1/user-operations",
        Some("UserOperationEvent"),
        "NoContent",
        204,
        false,
        false,
        true
    ),
];

/// Registers Supervisor DTOs and routes on the requested security surface.
pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    macro_rules! register {
        ($name:literal,$type:ty) => {
            register::<$type>(document, $name)?;
        };
    }
    register!("PlatformProject", Project);
    register!("CreatePlatformProject", CreateProject);
    register!("UpdatePlatformProject", UpdateProject);
    register!("PlatformProjectPage", Page<Project>);
    register!("ProjectMember", ProjectMember);
    register!("SetProjectMember", SetProjectMember);
    register!("PlatformMemberPage", Page<ProjectMember>);
    register!("SetBillingProject", SetBillingProject);
    register!("Consumer", Consumer);
    register!("ConsumerSettings", ConsumerSettings);
    register!("CreateConsumer", CreateConsumer);
    register!("ConsumerPage", Page<Consumer>);
    register!("AcceptedOperation", AcceptedOperation);
    register!("PlatformOperation", PlatformOperation);
    register!("UserOperationEvent", UserOperationEvent);
    register!("UserOperationPage", Page<UserOperationEvent>);
    register!("BillingBindings", crate::platform::BillingBindings);
    register!("DirectoryUser", crate::platform::DirectoryUser);
    register!("DirectoryUserList", Vec<crate::platform::DirectoryUser>);
    document["components"]["schemas"]["DeletedObject"] = json!({"type":"object","required":["deleted"],"properties":{"id":{"type":"string","format":"uuid"},"deleted":{"type":"boolean","const":true}}});
    document["components"]["schemas"]["ProjectReference"] =
        serde_json::to_value(schema_for!(ProjectReference))?;
    document["components"]["schemas"]["ProblemDetails"]["properties"]["diagnosticCode"] = json!({"type":"string","description":"Stable platform diagnostic. Unknown values remain errors."});
    document["components"]["schemas"]["ProblemDetails"]["properties"]["violations"]["items"]["properties"]
        ["code"] = json!({"type":"string","description":"Stable platform field diagnostic"});
    document["components"]["schemas"]["ProblemDetails"]["properties"]["references"] =
        json!({"type":"array","items":{"$ref":"#/components/schemas/ProjectReference"}});
    for route in PLATFORM_ROUTES.iter().filter(|r| r.internal == internal) {
        let mut parameters = Vec::new();
        for segment in route.path.split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":if name=="subjectId"{json!({"type":"string"})}else{json!({"type":"string","format":"uuid"})}}));
            }
        }
        if route.path.ends_with("/{subjectId}") && route.method != "patch" {
            parameters.push(json!({"name":"issuer","in":"query","required":true,"schema":{"type":"string","format":"uri"}}));
        }
        if route.list {
            parameters.push(
                json!({"name":"cursor","in":"query","required":false,"schema":{"type":"string"}}),
            );
            parameters.push(json!({"name":"limit","in":"query","required":false,"schema":{"type":"integer","minimum":1,"maximum":200,"default":50}}));
        }
        if route.id == "searchDirectoryUsers" {
            parameters.push(json!({"name":"query","in":"query","required":true,"schema":{"type":"string","minLength":1,"maxLength":200},"description":"Realm user search; platform administrators or owners of a current project only. At most 50 results."}));
        }
        if route.method != "get" && route.id != "projectUserOperation" {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if route.if_match {
            parameters.push(json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"},"description":"Current business revision"}));
        }
        if route.internal
            && !matches!(
                route.id,
                "projectUserOperation" | "billingBindingsReadiness"
            )
        {
            parameters.push(json!({"name":"X-Labweaver-Caller-Token","in":"header","required":true,"schema":{"type":"string"}}));
        }
        let response = if route.status == 204 {
            json!({"description":"Projection acknowledged"})
        } else {
            json!({"description":"Authoritative result","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",route.response)}}}})
        };
        let mut operation = json!({"operationId":route.id,"tags":["Supervisor"],"description":"Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomically store attribution and replay receipts.","security":if internal{json!([{"serviceJwt":[]}])}else{json!([{"bffSession":[]},{"bearerJwt":[]}])},"parameters":parameters,"responses":{route.status.to_string():response,"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
        if let Some(body) = route.body {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if document["paths"][route.path].is_null() {
            document["paths"][route.path] = json!({});
        }
        document["paths"][route.path][route.method] = operation;
    }
    Ok(())
}
pub(crate) fn register<T: JsonSchema>(
    document: &mut Value,
    name: &str,
) -> Result<(), serde_json::Error> {
    let encoded =
        serde_json::to_string(&schema_for!(T))?.replace("#/$defs/", "#/components/schemas/");
    let mut schema: Value = serde_json::from_str(&encoded)?;
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        if let Some(Value::Object(defs)) = object.remove("$defs") {
            for (name, mut value) in defs {
                normalize_boolean_schemas(&mut value);
                document["components"]["schemas"][name] = value;
            }
        }
    }
    normalize_boolean_schemas(&mut schema);
    document["components"]["schemas"][name] = schema;
    Ok(())
}

// JSON Schema permits literal true/false schemas, while utoipa's RefOr parser
// requires object schemas. Preserve their full JSON value sets rather than
// changing unconstrained operation results into object-only responses.
fn normalize_boolean_schemas(schema: &mut Value) {
    match schema {
        Value::Bool(true) => {
            *schema =
                json!({"type":["array","boolean","integer","null","number","object","string"]});
        }
        Value::Bool(false) => *schema = json!({"allOf":[{"type":"string"},{"type":"number"}]}),
        Value::Object(object) => {
            // utoipa's schema model preserves enum but not JSON Schema const.
            // Lower singleton constraints before its typed deserialize/serialize pass.
            if let Some(constant) = object.remove("const") {
                object.insert("enum".into(), json!([constant]));
            }
            for (keyword, value) in object {
                match keyword.as_str() {
                    "properties" | "patternProperties" | "$defs" | "dependentSchemas" => {
                        if let Value::Object(properties) = value {
                            for property in properties.values_mut() {
                                normalize_boolean_schemas(property);
                            }
                        }
                    }
                    "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                        if let Value::Array(items) = value {
                            for item in items {
                                normalize_boolean_schemas(item);
                            }
                        }
                    }
                    "items" | "not" | "if" | "then" | "else" | "contains" | "propertyNames" => {
                        normalize_boolean_schemas(value);
                    }
                    "additionalProperties" | "unevaluatedProperties" if value.is_object() => {
                        normalize_boolean_schemas(value);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_boolean_schemas;
    use serde_json::{Value, json};

    #[test]
    fn arbitrary_json_results_survive_openapi_roundtrip() -> Result<(), Box<dyn std::error::Error>>
    {
        for allowed in [true, false] {
            let mut schema = Value::Bool(allowed);
            normalize_boolean_schemas(&mut schema);
            let parsed: utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> =
                serde_json::from_value(schema)?;
            let roundtrip = serde_json::to_value(parsed)?;
            let validator = jsonschema::validator_for(&roundtrip)?;
            for value in [
                Value::Null,
                json!(true),
                json!(1),
                json!(1.5),
                json!("text"),
                json!([]),
                json!({}),
            ] {
                assert_eq!(validator.is_valid(&value), allowed, "{roundtrip}: {value}");
            }
        }
        Ok(())
    }
}
