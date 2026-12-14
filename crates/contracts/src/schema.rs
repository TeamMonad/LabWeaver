use schemars::schema_for;
use serde_json::{Value, json};
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeneratedArtifact {
    pub relative_path: String,
    pub bytes: Vec<u8>,
}
pub fn generate_all() -> Result<Vec<GeneratedArtifact>, GenerationError> {
    let mut output = vec![artifact(
        "schemas/contracts/v1/experiment-result.schema.json",
        &serde_json::to_value(schema_for!(crate::experiment::EvaluationResult))?,
    )?];
    for (internal, path) in [
        (false, "schemas/openapi/labweaver-public.v1.json"),
        (true, "schemas/openapi/labweaver-gateway-internal.v1.json"),
    ] {
        output.push(artifact(path, &openapi(internal)?)?);
    }
    output.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(output)
}
fn artifact(path: &str, value: &Value) -> Result<GeneratedArtifact, GenerationError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(GeneratedArtifact {
        relative_path: path.into(),
        bytes,
    })
}
fn openapi(internal: bool) -> Result<Value, GenerationError> {
    let mut document = json!({
        "openapi":"3.1.0",
        "info":{"title":if internal {"LabWeaver Internal API"} else {"LabWeaver Public API"},"version":"1.0.0"},
        "servers":[{"url":"/"}],
        "paths":{},
        "components":{
            "schemas":{},
            "securitySchemes":{
                "bffSession":{"type":"apiKey","in":"cookie","name":"__Host-labweaver_session"},
                "bearerJwt":{"type":"http","scheme":"bearer","bearerFormat":"JWT"},
                "serviceJwt":{"type":"http","scheme":"bearer","bearerFormat":"JWT"}
            },
            "responses":{"Problem":{"description":"RFC 9457 problem detail","content":{"application/problem+json":{"schema":{"$ref":"#/components/schemas/ProblemDetails"}}}}}
        }
    });
    crate::platform_catalog::register::<crate::ProblemDetails>(&mut document, "ProblemDetails")?;
    crate::platform_catalog::apply(&mut document, internal)?;
    crate::resource_catalog::apply(&mut document, internal)?;
    crate::experiment_catalog::apply(&mut document, internal)?;
    crate::sandbox_catalog::apply(&mut document, internal)?;
    crate::workspace_catalog::apply(&mut document, internal)?;
    if !internal {
        crate::auth::apply_personal_tokens(&mut document)?;
        crate::platform_catalog::register::<crate::auth::AuthSession>(
            &mut document,
            "AuthSession",
        )?;
        crate::platform_catalog::register::<crate::auth::CsrfTokenResponse>(
            &mut document,
            "CsrfTokenResponseSchema",
        )?;
        crate::platform_catalog::register::<crate::auth::LogoutBrowserSessionResponse>(
            &mut document,
            "LogoutBrowserSessionResponse",
        )?;
        for (path, method, id, response) in [
            (
                "/api/v1/auth/session",
                "get",
                "getAuthSession",
                "AuthSession",
            ),
            (
                "/api/v1/auth/csrf",
                "get",
                "getCsrfToken",
                "CsrfTokenResponseSchema",
            ),
            (
                "/auth/logout",
                "post",
                "logoutBrowserSession",
                "LogoutBrowserSessionResponse",
            ),
        ] {
            document["paths"][path] = json!({method:{"operationId":id,"tags":["Gateway"],"security":[{"bffSession":[]}],"responses":{"200":{"description":"Current browser identity","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{response}")}}}},"401":{"$ref":"#/components/responses/Problem"}}}});
            if method == "post" {
                document["paths"][path][method]["parameters"] = json!([
                    {"name":"Origin","in":"header","required":true,"schema":{"type":"string","format":"uri"}},
                    {"name":"X-CSRF-Token","in":"header","required":true,"schema":{"type":"string"}}
                ]);
            }
        }
        for (path, id, parameters) in [
            (
                "/auth/login",
                "loginBrowserSession",
                json!([{"name":"return_to","in":"query","required":false,"schema":{"type":"string"}}]),
            ),
            (
                "/auth/callback",
                "completeBrowserLogin",
                json!([
                    {"name":"state","in":"query","required":true,"schema":{"type":"string"}},
                    {"name":"code","in":"query","required":false,"schema":{"type":"string"}},
                    {"name":"error","in":"query","required":false,"schema":{"type":"string"}}
                ]),
            ),
        ] {
            document["paths"][path] = json!({"get":{"operationId":id,"tags":["Gateway"],"security":[],"parameters":parameters,"responses":{"307":{"description":"OIDC browser redirect","headers":{"Location":{"schema":{"type":"string","format":"uri"}},"Set-Cookie":{"schema":{"type":"string"}}}},"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"}}}});
        }
    }
    #[cfg(test)]
    {
        let typed: utoipa::openapi::OpenApi = serde_json::from_value(document)?;
        return Ok(serde_json::to_value(typed)?);
    }
    #[cfg(not(test))]
    Ok(document)
}
#[cfg(test)]
mod tests {
    use super::{GenerationError, json, openapi};
    use crate::experiment::VALIDATE_GRADER;

    #[test]
    fn grader_approval_requires_both_credentials_and_is_not_public() -> Result<(), GenerationError> {
        let public = openapi(false)?;
        assert!(public["paths"].get(VALIDATE_GRADER).is_none());
        assert!(public["components"]["schemas"].get("GraderCheck").is_none());
        let internal = openapi(true)?;
        let op = &internal["paths"][VALIDATE_GRADER]["post"];
        assert_eq!(op["security"], json!([{"serviceJwt":[], "forwardedCaller":[]}]));
        assert_eq!(
            internal["components"]["securitySchemes"]["forwardedCaller"]["name"],
            "x-labweaver-caller-token"
        );
        assert_eq!(op["requestBody"]["required"], true);
        assert_eq!(
            op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/GraderCheck"
        );
        let check = &internal["components"]["schemas"]["GraderCheck"];
        for key in ["projectId", "templateVersionId", "grader", "graderTemplate", "materials", "validThrough"] {
            assert!(check["required"].as_array().is_some_and(|fields| fields.iter().any(|v| v == key)));
        }
        assert!(op["responses"]["204"].is_object());
        assert!(op["responses"]["204"].get("content").is_none());
        for status in ["400", "401", "403", "404", "409", "422", "503"] {
            assert_eq!(op["responses"][status]["$ref"], "#/components/responses/Problem");
        }
        Ok(())
    }
}
#[derive(Debug, thiserror::Error)]
pub enum GenerationError {
    #[error("contract artifact serialization failed: {0}")]
    Json(#[from] serde_json::Error),
}
