//! Safe browser identity responses exposed by the Gateway BFF.
use crate::{ActorId, Revision, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformRole {
    PlatformAdmin,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthenticatedActor {
    pub actor_id: ActorId,
    pub roles: Vec<PlatformRole>,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthorizationScope {
    Global,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthSession {
    pub actor: AuthenticatedActor,
    pub authorization_revision: Revision,
    pub scopes: Vec<AuthorizationScope>,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsrfTokenResponse {
    pub actor_id: ActorId,
    pub csrf_token: String,
    pub expires_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogoutBrowserSessionResponse {
    pub logout_url: String,
}

/// `POST /api/v1/me/tokens`: starts the offline grant for one personal access token.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalTokenCreate {
    /// 1..=120 characters, no control characters.
    pub name: String,
    /// 1..=90.
    pub expires_in_days: u32,
}
/// Keycloak authorization URL the browser navigates to; the grant returns to
/// `/auth/tokens/callback`, which redirects to `/account/tokens?created=<id>`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalTokenAuthorization {
    pub authorization_url: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalTokenStatus {
    Active,
    Expired,
    Revoked,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalToken {
    pub id: uuid::Uuid,
    pub name: String,
    pub status: PersonalTokenStatus,
    pub created_at: UtcTimestamp,
    pub expires_at: UtcTimestamp,
    pub last_used_at: Option<UtcTimestamp>,
    pub revoked_at: Option<UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalTokenList {
    pub items: Vec<PersonalToken>,
}
/// The `lwpat_` secret, returned once by `POST /api/v1/me/tokens/{tokenId}/reveal`
/// within 10 minutes of creation; never stored in clear.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalTokenSecret {
    pub id: uuid::Uuid,
    pub token: String,
}

/// Gateway-served personal access token paths of the public document.
pub(crate) fn apply_personal_tokens(
    document: &mut serde_json::Value,
) -> Result<(), serde_json::Error> {
    use crate::platform_catalog::register;
    use serde_json::json;
    register::<PersonalTokenCreate>(document, "PersonalTokenCreate")?;
    register::<PersonalTokenAuthorization>(document, "PersonalTokenAuthorization")?;
    register::<PersonalTokenList>(document, "PersonalTokenList")?;
    register::<PersonalTokenSecret>(document, "PersonalTokenSecret")?;
    let problem = json!({"$ref":"#/components/responses/Problem"});
    let ok = |name: &str| json!({"description":"OK","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{name}")}}}});
    // Required for browser sessions only; Bearer callers send neither.
    let origin = json!({"name":"Origin","in":"header","required":false,"schema":{"type":"string","format":"uri"}});
    let csrf =
        json!({"name":"X-CSRF-Token","in":"header","required":false,"schema":{"type":"string"}});
    let token_id = json!({"name":"tokenId","in":"path","required":true,"schema":{"type":"string","format":"uuid"}});
    let user = json!([{"bffSession":[]},{"bearerJwt":[]}]);
    document["paths"]["/api/v1/me/tokens"] = json!({
        "get":{"operationId":"listPersonalTokens","tags":["Gateway"],"security":user,
            "responses":{"200":ok("PersonalTokenList"),"401":problem,"403":problem,"503":problem}},
        "post":{"operationId":"createPersonalToken","tags":["Gateway"],"security":[{"bffSession":[]}],"parameters":[origin,csrf],
            "requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/PersonalTokenCreate"}}}},
            "responses":{"200":ok("PersonalTokenAuthorization"),"400":problem,"401":problem,"403":problem,"409":problem,"503":problem}}
    });
    document["paths"]["/api/v1/me/tokens/{tokenId}"] = json!({
        "delete":{"operationId":"revokePersonalToken","tags":["Gateway"],"security":user,"parameters":[token_id,origin,csrf],
            "responses":{"204":{"description":"Revoked"},"401":problem,"403":problem,"404":problem,"503":problem}}
    });
    document["paths"]["/api/v1/me/tokens/{tokenId}/reveal"] = json!({
        "post":{"operationId":"revealPersonalToken","tags":["Gateway"],"security":[{"bffSession":[]}],"parameters":[token_id,origin,csrf],
            "responses":{"200":ok("PersonalTokenSecret"),"401":problem,"403":problem,"404":problem,"503":problem}}
    });
    document["paths"]["/auth/tokens/callback"] = json!({"get":{"operationId":"completePersonalTokenGrant","tags":["Gateway"],"security":[],
        "parameters":[
            {"name":"state","in":"query","required":true,"schema":{"type":"string"}},
            {"name":"code","in":"query","required":false,"schema":{"type":"string"}},
            {"name":"error","in":"query","required":false,"schema":{"type":"string"}}
        ],
        "responses":{"303":{"description":"Redirect to /account/tokens?created=<id>, or ?error=<diagnosticCode>",
            "headers":{"Location":{"schema":{"type":"string","format":"uri"}}}}}}});
    Ok(())
}
