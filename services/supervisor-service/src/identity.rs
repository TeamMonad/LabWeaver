use crate::Error;
use auth::ServiceTokenVerifier;
use auth::caller::{CallerTokenVerifier, VerifiedCaller, delegation_headers};
use http::{HeaderMap, StatusCode};
use persistence::mutation::MutationScope;
use sqlx::{PgPool, Row};
use uuid::Uuid;
#[derive(Clone)]
pub struct Actor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub admin: bool,
    pub teacher: bool,
    pub scope: MutationScope,
    pub consumer_id: Option<Uuid>,
    pub tenant: Option<String>,
    pub mapped_project: Option<Uuid>,
    /// The service client that presented a forwarded caller token; a call from a
    /// service through the internal API, not a direct interactive login.
    pub service: Option<String>,
}
impl Actor {
    pub fn require_person(&self) -> Result<(), Error> {
        if self.consumer_id.is_some() {
            Err(Error::forbidden())
        } else {
            Ok(())
        }
    }
}
pub async fn authenticate(
    pool: &PgPool,
    verifier: &CallerTokenVerifier,
    internal: &ServiceTokenVerifier,
    interactive_clients: &std::collections::BTreeSet<String>,
    headers: &HeaderMap,
) -> Result<Actor, Error> {
    let unauthorized = || {
        Error::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "A verified access token is required",
        )
    };
    let (caller, service) = if headers.contains_key(auth::caller::CALLER_TOKEN) {
        let (service, caller) = verifier
            .authenticate_forwarded(internal, headers)
            .await
            .map_err(|_| unauthorized())?;
        (caller, Some(service.client_id))
    } else {
        (
            verifier
                .authenticate(headers)
                .await
                .map_err(|_| unauthorized())?,
            None,
        )
    };
    resolve(pool, interactive_clients, headers, &caller, service).await
}
async fn resolve(
    pool: &PgPool,
    interactive: &std::collections::BTreeSet<String>,
    headers: &HeaderMap,
    caller: &VerifiedCaller,
    service: Option<String>,
) -> Result<Actor, Error> {
    let client_id = caller.client_id().to_owned();
    let is_workspace_client = client_id.starts_with("lw-workspace-");
    let consumer = if is_workspace_client {
        None
    } else {
        sqlx::query("SELECT consumer_id,allowed_tenants,can_delegate_subject,enabled,provisioning_state FROM platform.service_clients WHERE client_id=$1")
            .bind(&client_id)
            .fetch_optional(pool)
            .await?
    };
    let mut actor = Actor {
        issuer: caller.issuer.clone(),
        subject: caller.claims.sub.clone(),
        client_id: client_id.clone(),
        admin: false,
        teacher: false,
        scope: MutationScope::User {
            issuer: caller.issuer.clone(),
            client_id,
            subject: caller.claims.sub.clone(),
        },
        consumer_id: None,
        tenant: None,
        mapped_project: None,
        service,
    };
    if actor.client_id.starts_with("lw-workspace-") {
        delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
        let binding: (Uuid, Uuid) = sqlx::query_as(
            "SELECT c.workspace_id,c.project_id FROM platform.workspace_clients c \
             JOIN platform.projects p ON p.id=c.project_id \
             WHERE c.client_id=$1 AND c.enabled AND c.state='ready' AND p.deleted_at IS NULL",
        ).bind(&actor.client_id).fetch_optional(pool).await?.ok_or_else(Error::forbidden)?;
        let claims = &caller.claims.claims;
        if actor.service.is_none() || actor.client_id != format!("lw-workspace-{}", binding.0.simple())
            || claims.get("labweaver_workspace_id").and_then(|v| v.as_str()) != Some(&binding.0.to_string())
            || claims.get("labweaver_project_id").and_then(|v| v.as_str()) != Some(&binding.1.to_string())
            || claims.get("labweaver_workspace_role").and_then(|v| v.as_str()) != Some("editor")
        {
            return Err(Error::forbidden());
        }
        actor.mapped_project = Some(binding.1);
        return Ok(actor);
    }
    if let Some(consumer) = consumer {
        if !consumer.try_get::<bool, _>("enabled")?
            || consumer.try_get::<String, _>("provisioning_state")? != "ready"
        {
            return Err(Error::forbidden());
        }
        let may_delegate = consumer.try_get("can_delegate_subject")?;
        let delegated =
            delegation_headers(headers, may_delegate).map_err(|_| Error::forbidden())?;
        let (tenant, subject) =
            delegated.unwrap_or_else(|| (actor.client_id.clone(), actor.subject.clone()));
        if !consumer
            .try_get::<Vec<String>, _>("allowed_tenants")?
            .contains(&tenant)
        {
            return Err(Error::forbidden());
        }
        let consumer_id = consumer.try_get("consumer_id")?;
        actor.scope = MutationScope::Delegated {
            issuer: actor.issuer.clone(),
            consumer_id,
            tenant_id: tenant.clone(),
            subject_id: subject.clone(),
        };
        actor.mapped_project=sqlx::query_scalar("SELECT project_id FROM platform.external_subjects WHERE consumer_id=$1 AND tenant_id=$2 AND subject_id=$3").bind(consumer_id).bind(&tenant).bind(&subject).fetch_optional(pool).await?;
        actor.consumer_id = Some(consumer_id);
        actor.tenant = Some(tenant);
        actor.subject = subject;
    } else {
        if !interactive.contains(&actor.client_id) {
            return Err(Error::forbidden());
        }
        delegation_headers(headers, false).map_err(|_| Error::forbidden())?;
        actor.admin = caller.platform_admin();
        actor.teacher = realm_role(caller, "teacher");
        crate::accounts::ensure_account(pool, &actor, &caller.claims.claims).await?;
    }
    Ok(actor)
}
fn realm_role(caller: &VerifiedCaller, role: &str) -> bool {
    caller
        .claims
        .claims
        .get("realm_access")
        .and_then(|v| v.get("roles"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|roles| roles.iter().any(|v| v.as_str() == Some(role)))
}
