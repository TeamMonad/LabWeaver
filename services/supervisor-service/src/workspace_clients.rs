//! Restricted Workspace service identities; secrets are only delivered over TLS.
use crate::{Error, keycloak::KeycloakAdmin};
use auth::ServiceTokenVerifier;
use axum::{Json, Router, extract::State, routing::post};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use contracts::platform::{
    WorkspaceClientAction, WorkspaceClientCredential, WorkspaceClientRequest,
};
use http::{HeaderMap, StatusCode};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{collections::BTreeSet, sync::Arc};
#[derive(Clone)]
pub struct ClientState {
    pub pool: PgPool,
    pub services: ServiceTokenVerifier,
    pub allowed_clients: BTreeSet<String>,
    pub admin: KeycloakAdmin,
}
pub fn router(state: Arc<ClientState>) -> Router {
    Router::new()
        .route("/internal/v1/workspace-clients", post(change))
        .layer(axum::middleware::from_fn(no_store))
        .with_state(state)
}
async fn no_store(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        http::header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    response
}
async fn change(
    State(state): State<Arc<ClientState>>,
    headers: HeaderMap,
    Json(body): Json<WorkspaceClientRequest>,
) -> Result<Json<WorkspaceClientCredential>, Error> {
    let identity = state
        .services
        .authenticate_with_permission(&headers, "invoke")
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Workspace service authentication is required",
            )
        })?;
    if !state.allowed_clients.contains(&identity.client_id)
        || headers.contains_key(auth::caller::CALLER_TOKEN)
        || headers.contains_key("x-labweaver-on-behalf-of-operation")
    {
        return Err(Error::forbidden());
    }
    let action = match body.action {
        WorkspaceClientAction::Create => "create",
        WorkspaceClientAction::Rotate => "rotate",
        WorkspaceClientAction::Disable => "disable",
    };
    let client_id = format!("lw-workspace-{}", body.workspace_id.simple());
    let mut tx = state.pool.begin().await?;
    if let Some(delivery)=sqlx::query("SELECT d.workspace_id,d.action,d.credential_revision,d.enabled,c.project_id FROM platform.workspace_client_deliveries d JOIN platform.workspace_clients c USING(workspace_id) WHERE d.operation_id=$1").bind(body.operation_id).fetch_optional(&mut *tx).await? {
        if delivery.try_get::<uuid::Uuid,_>("project_id")?!=body.project_id{return Err(Error::conflict("Operation ID belongs to a different project binding"));}
        if body.action==WorkspaceClientAction::Disable && delivery.try_get::<uuid::Uuid,_>("workspace_id")?==body.workspace_id && delivery.try_get::<String,_>("action")?==action{return Ok(Json(WorkspaceClientCredential{client_id,client_secret:None,project_id:body.project_id,workspace_id:body.workspace_id,revision:u64::try_from(delivery.try_get::<i64,_>("credential_revision")?).map_err(|_|Error::invalid("Invalid stored revision"))?,enabled:delivery.try_get("enabled")?}));}
        return Err(Error::conflict("Credential already delivered; rotate using a new operation ID if delivery was lost"));
    }
    let project = sqlx::query("SELECT id FROM platform.projects WHERE id=$1 AND (deleted_at IS NULL OR $2)")
        .bind(body.project_id)
        .bind(body.action == WorkspaceClientAction::Disable)
        .fetch_optional(&mut *tx)
        .await?;
    if project.is_none() {
        return Err(Error::not_found());
    }
    sqlx::query("INSERT INTO platform.workspace_clients(workspace_id,project_id,client_id,operation_id,action,state) VALUES($1,$2,$3,$4,$5,'pending') ON CONFLICT(workspace_id) DO NOTHING").bind(body.workspace_id).bind(body.project_id).bind(&client_id).bind(body.operation_id).bind(action).execute(&mut *tx).await?;
    let existing =
        sqlx::query("SELECT * FROM platform.workspace_clients WHERE workspace_id=$1 FOR UPDATE")
            .bind(body.workspace_id)
            .fetch_one(&mut *tx)
            .await?;
    if existing.try_get::<uuid::Uuid, _>("project_id")? != body.project_id {
        return Err(Error::conflict(
            "Workspace service identity cannot change project",
        ));
    }
    let lease: Option<time::OffsetDateTime> = existing.try_get("lease_until")?;
    if lease.is_some_and(|expiry| expiry > time::OffsetDateTime::now_utc()) {
        return Err(Error::conflict(
            "Workspace credential change is already running",
        ));
    }
    if body.action != WorkspaceClientAction::Disable
        && existing.try_get::<String, _>("action")? == "disable"
    {
        return Err(Error::conflict("A revoked Workspace client cannot be reactivated"));
    }
    if body.action == WorkspaceClientAction::Create
        && existing.try_get::<String, _>("state")? == "ready"
    {
        return Err(Error::conflict(
            "Workspace client exists; explicitly rotate it",
        ));
    }
    sqlx::query("UPDATE platform.workspace_clients SET operation_id=$2,action=$3,state='pending',lease_until=now()+interval '120 seconds',enabled=CASE WHEN $3='disable' THEN false ELSE enabled END WHERE workspace_id=$1").bind(body.workspace_id).bind(body.operation_id).bind(action).execute(&mut *tx).await?;
    tx.commit().await?;
    let result = apply(&state.admin, &body, &client_id).await;
    let mut tx = state.pool.begin().await?;
    let owned=sqlx::query("SELECT workspace_id FROM platform.workspace_clients WHERE workspace_id=$1 AND operation_id=$2 FOR UPDATE").bind(body.workspace_id).bind(body.operation_id).fetch_optional(&mut *tx).await?;
    if owned.is_none() {
        return Err(Error::conflict("Workspace credential lease changed"));
    }
    match result {
        Ok((keycloak_id, secret)) => {
            let revision:i64=sqlx::query_scalar("UPDATE platform.workspace_clients SET keycloak_id=$2,state='ready',enabled=$3,revision=revision+1,lease_until=NULL WHERE workspace_id=$1 RETURNING revision").bind(body.workspace_id).bind(keycloak_id).bind(body.action!=WorkspaceClientAction::Disable).fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO platform.workspace_client_deliveries(operation_id,workspace_id,action,credential_revision,enabled) VALUES($1,$2,$3,$4,$5)").bind(body.operation_id).bind(body.workspace_id).bind(action).bind(revision).bind(body.action!=WorkspaceClientAction::Disable).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(Json(WorkspaceClientCredential {
                client_id,
                client_secret: secret,
                project_id: body.project_id,
                workspace_id: body.workspace_id,
                revision: u64::try_from(revision)
                    .map_err(|_| Error::invalid("Invalid stored revision"))?,
                enabled: body.action != WorkspaceClientAction::Disable,
            }))
        }
        Err(error) => {
            sqlx::query("UPDATE platform.workspace_clients SET state='failed',lease_until=NULL WHERE workspace_id=$1").bind(body.workspace_id).execute(&mut *tx).await?;
            tx.commit().await?;
            Err(error)
        }
    }
}
async fn apply(
    admin: &KeycloakAdmin,
    body: &WorkspaceClientRequest,
    client_id: &str,
) -> Result<(Option<String>, Option<String>), Error> {
    let path = format!("clients?clientId={client_id}&search=false");
    let clients: Vec<Value> = admin
        .request(reqwest::Method::GET, &path, None)
        .await?
        .json()
        .await
        .map_err(|_| Error::invalid("Invalid Keycloak client lookup response"))?;
    let mut matched = clients
        .into_iter()
        .filter(|client| client["clientId"].as_str() == Some(client_id));
    let existing = matched.next();
    if matched.next().is_some()
        || existing.as_ref().is_some_and(|client| {
            client["attributes"]["labweaver.workspaceId"] != json!(body.workspace_id)
                || client["attributes"]["labweaver.projectId"] != json!(body.project_id)
        })
    {
        return Err(Error::conflict("OAuth client belongs to another owner"));
    }
    if body.action == WorkspaceClientAction::Disable && existing.is_none() {
        return Ok((None, None));
    }
    let secret = if body.action == WorkspaceClientAction::Disable {
        None
    } else {
        let mut bytes = [0u8; 48];
        rand::rng().fill_bytes(&mut bytes);
        Some(URL_SAFE_NO_PAD.encode(bytes))
    };
    let mapper = |name: &str, value: String| json!({"name":name,"protocol":"openid-connect","protocolMapper":"oidc-hardcoded-claim-mapper","config":{"claim.name":name,"claim.value":value,"jsonType.label":"String","id.token.claim":"false","access.token.claim":"true"}});
    let mut representation = json!({"clientId":client_id,"enabled":body.action!=WorkspaceClientAction::Disable,"publicClient":false,"protocol":"openid-connect","serviceAccountsEnabled":true,"standardFlowEnabled":false,"directAccessGrantsEnabled":false,"fullScopeAllowed":false,"attributes":{"labweaver.workspaceId":body.workspace_id,"labweaver.projectId":body.project_id,"labweaver.canDelegateSubject":"false","labweaver.actions":"editor"},"protocolMappers":[mapper("labweaver_workspace_id",body.workspace_id.to_string()),mapper("labweaver_project_id",body.project_id.to_string()),mapper("labweaver_workspace_role","editor".into()),{"name":"labweaver-api-audience","protocol":"openid-connect","protocolMapper":"oidc-audience-mapper","config":{"included.client.audience":"labweaver-api","id.token.claim":"false","access.token.claim":"true"}}]});
    if let Some(secret) = &secret {
        representation["secret"] = json!(secret);
    }
    let id = if let Some(existing) = existing {
        let id = existing["id"]
            .as_str()
            .filter(|id| {
                id.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            .ok_or_else(|| Error::invalid("Invalid Keycloak ID"))?
            .to_owned();
        admin
            .request(
                reqwest::Method::PUT,
                &format!("clients/{id}"),
                Some(&representation),
            )
            .await?;
        id
    } else {
        admin
            .request(reqwest::Method::POST, "clients", Some(&representation))
            .await?;
        let clients: Vec<Value> = admin
            .request(reqwest::Method::GET, &path, None)
            .await?
            .json()
            .await
            .map_err(|_| Error::invalid("Invalid Keycloak client response"))?;
        clients
            .iter()
            .find(|client| client["clientId"].as_str() == Some(client_id))
            .and_then(|client| client["id"].as_str())
            .ok_or_else(|| Error::invalid("Keycloak client creation was not observed"))?
            .to_owned()
    };
    Ok((Some(id), secret))
}
