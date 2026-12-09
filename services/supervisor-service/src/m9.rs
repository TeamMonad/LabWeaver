//! M9 Supervisor side: the organization pool lifecycle, the organization
//! administrators Resource consults when approving a request, organization-scoped
//! usage, and the balance notifications.
//!
//! Supervisor owns `platform`; every Resource call here goes out with Supervisor's
//! own service token through the existing `accounts::ResourceClient`.
use crate::{
    Error,
    accounts::ResourceClient,
    api::ApiState,
    identity::Actor,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use contracts::platform::{
    CallerAuthorization, EffectiveProjectRole, OrganizationSubject, ProjectAuthorization,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

impl ResourceClient {
    /// Ask Resource for a pool with a zero ceiling. Called when an organization is
    /// created; the ceiling stays zero until an administrator or an approved
    /// request raises it.
    pub async fn create_organization_pool(
        &self,
        organization: Uuid,
        parent_pool: Option<Uuid>,
        credits_account: Option<Uuid>,
    ) -> Result<Value, Error> {
        self.post_json(
            &format!("internal/v1/pools"),
            Some(&json!({
                "kind": "organization",
                "ownerId": organization,
                "parentPoolId": parent_pool,
                "creditsAccountProjectId": credits_account,
            })),
            "organization pool",
        )
        .await
    }

    /// The pool that belongs to an organization.
    pub async fn organization_pool(&self, organization: Uuid) -> Result<Option<Uuid>, Error> {
        let page: Value = self
            .get_json(
                &format!("internal/v1/pools?ownerId={organization}&kind=organization"),
                "organization pool lookup",
            )
            .await?;
        Ok(page["items"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|pool| pool["id"].as_str())
            .and_then(|id| id.parse::<Uuid>().ok()))
    }

    pub async fn pool_allocation(&self, pool: Uuid) -> Result<Value, Error> {
        self.get_json(
            &format!("internal/v1/pools/{pool}/allocation"),
            "pool allocation",
        )
        .await
    }

    pub async fn delete_pool(&self, pool: Uuid) -> Result<Value, Error> {
        self.delete_json(&format!("internal/v1/pools/{pool}"), "pool delete")
            .await
    }

    pub async fn usage(&self, query: &str) -> Result<Value, Error> {
        self.get_json(&format!("internal/v1/usage?{query}"), "usage export")
            .await
    }

    /// Reserve a new project's default ceiling inside its organization pool and the
    /// platform root pool. A pool refusal (`pool_unconfigured` /
    /// `organization_pool_exhausted`) reaches the caller unchanged through `request`.
    pub async fn reserve_project_quota(
        &self,
        project: Uuid,
        organization: Option<Uuid>,
    ) -> Result<Value, Error> {
        self.post_json(
            "internal/v1/pools/reserve-project",
            Some(&json!({"projectId": project, "organizationId": organization})),
            "project quota reservation",
        )
        .await
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        what: &str,
    ) -> Result<Value, Error> {
        let unavailable = |detail: String| {
            Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                detail,
            )
        };
        let url = self
            .base
            .join(path)
            .map_err(|_| Error::invalid("Invalid Resource base URL"))?;
        let mut headers = http::HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut headers,
                "labweaver-resource",
                &std::collections::BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| unavailable(format!("Resource {what} authentication unavailable")))?;
        let request = self
            .http
            .request(method, url)
            .headers(headers)
            .timeout(std::time::Duration::from_mins(1));
        let response = match body {
            Some(body) => request.json(body),
            None => request,
        }
        .send()
        .await
        .map_err(|_| unavailable(format!("Resource {what} unreachable")))?;
        let status = response.status();
        if !status.is_success() {
            if status.is_client_error() {
                let problem: Value = response.json().await.unwrap_or(Value::Null);
                let code = problem["title"]
                    .as_str()
                    .or_else(|| problem["diagnosticCode"].as_str())
                    .unwrap_or("conflict");
                let detail = problem["detail"]
                    .as_str()
                    .unwrap_or("Resource refused the request");
                return Err(Error::new(status, code, detail));
            }
            return Err(unavailable(format!(
                "Resource {what} returned HTTP {}",
                status.as_u16()
            )));
        }
        response
            .json::<Value>()
            .await
            .map_err(|_| unavailable(format!("Resource {what} answered an invalid body")))
    }

    async fn post_json(&self, path: &str, body: Option<&Value>, what: &str) -> Result<Value, Error> {
        self.request(reqwest::Method::POST, path, body, what).await
    }

    async fn get_json(&self, path: &str, what: &str) -> Result<Value, Error> {
        self.request(reqwest::Method::GET, path, None, what).await
    }

    async fn delete_json(&self, path: &str, what: &str) -> Result<Value, Error> {
        self.request(reqwest::Method::DELETE, path, None, what).await
    }
}

/// Delete an organization's pool once nothing is allocated inside it. The check
/// runs before the organization row is removed, so a pool that still holds an
/// allocation keeps its organization.
pub async fn delete_organization_pool(
    client: &ResourceClient,
    organization: Uuid,
) -> Result<(), Error> {
    let Some(pool) = client.organization_pool(organization).await? else {
        return Ok(());
    };
    let allocation = client.pool_allocation(pool).await?;
    let allocated = &allocation["allocated"];
    // RequestedResources carries CPU and memory as Kubernetes quantities ("0m", "0"),
    // storage and counts as JSON integers; a field that is missing or unparsable
    // counts as allocated so an unknown answer never deletes a pool.
    let empty = quantity_is_zero(allocated.get("cpu"))
        && quantity_is_zero(allocated.get("memory"))
        && quantity_is_zero(allocated.get("storageGib"))
        && quantity_is_zero(allocated.get("gpu"))
        && quantity_is_zero(allocated.get("vmCount"));
    if !empty {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "organization_not_empty",
            "The organization pool still has allocated capacity",
        ));
    }
    client.delete_pool(pool).await?;
    Ok(())
}

/// A `RequestedResources` field is zero when it is an integer zero or a quantity
/// string whose numeric part is zero. Anything else — missing, null, unparsable —
/// is treated as non-zero.
fn quantity_is_zero(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(text)) => {
            let digits: String = text
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            digits.parse::<f64>().is_ok_and(|n| n == 0.0)
        }
        _ => false,
    }
}

/// `GET /internal/v1/organizations/{id}/admins` — Resource re-checks the approver's
/// authority on every decision, so this answer is never cached.
pub async fn organization_admins(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<OrganizationSubject>>, Error> {
    let rows = sqlx::query(
        "SELECT a.issuer,a.subject_id,s.username,s.display_name,a.created_at \
         FROM platform.organization_admins a \
         LEFT JOIN platform.accounts s ON s.issuer=a.issuer AND s.subject=a.subject_id \
         WHERE a.org_id=$1 ORDER BY a.subject_id",
    )
    .bind(id)
    .fetch_all(&state.store.pool)
    .await?;
    let mut admins = Vec::new();
    for row in &rows {
        let created_at: time::OffsetDateTime = row.try_get("created_at")?;
        admins.push(OrganizationSubject {
            organization_id: id,
            issuer: row.try_get("issuer")?,
            subject_id: row.try_get("subject_id")?,
            username: row.try_get("username")?,
            display_name: row.try_get("display_name")?,
            created_at: crate::store::timestamp(created_at)?,
        });
    }
    Ok(Json(admins))
}

/// Notify the project owner once when the balance falls below the threshold and
/// once more when it reaches zero; the course teacher is told as well. The dedupe
/// key carries the alert generation so a later threshold change notifies again.
pub async fn balance_notifications(
    pool: &PgPool,
    project: Uuid,
    balance: &str,
    threshold: &str,
    below: bool,
    zero: bool,
) -> Result<(), Error> {
    let (kind, title, body) = if zero {
        (
            "credits_exhausted",
            "Credits 已用尽",
            format!("项目 {project} 的 Credits 余额已降到 0，新建和重启资源会被拒绝。"),
        )
    } else if below {
        (
            "credits_low",
            "Credits 余额低于阈值",
            format!("项目 {project} 的 Credits 余额 {balance} 低于设定的阈值 {threshold}。"),
        )
    } else {
        return Ok(());
    };
    // Owners of the project itself plus the owners of the project that pays for it
    // (the course's billing project), so a teacher sees a student's exhaustion.
    let recipients: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT m.issuer,m.subject_id FROM platform.memberships m \
         JOIN platform.projects p ON p.id=m.project_id \
         WHERE m.role='owner' AND (p.id=$1 OR p.id=(SELECT billing_project_id FROM platform.projects WHERE id=$1))",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut tx = pool.begin().await?;
    for (issuer, subject) in &recipients {
        crate::notify::insert(
            &mut tx,
            &crate::notify::NewNotification {
                issuer,
                subject,
                kind,
                title,
                body: &body,
                link: Some("/account/projects"),
                dedupe_key: &format!("{kind}:{project}:{issuer}:{subject}"),
                email: false,
            },
            false,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Marks `platform.site_settings.root_pool_configured` once an administrator has
/// filled in the platform root pool ceiling.
pub async fn mark_root_pool_configured(pool: &PgPool) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO platform.site_settings(key,value) VALUES('root_pool_configured','true'::jsonb) \
         ON CONFLICT (key) DO UPDATE SET value=EXCLUDED.value,revision=platform.site_settings.revision+1,updated_at=now()",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// `POST /internal/v1/site-settings/root-pool-configured` — Resource calls this once
/// an administrator gives the platform root pool a ceiling. Only a service caller
/// may record it.
pub async fn root_pool_configured(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
) -> Result<StatusCode, Error> {
    if actor.service.is_none() {
        return Err(Error::forbidden());
    }
    mark_root_pool_configured(&state.store.pool).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/organizations/{id}/usage` — an organization administrator sees the
/// usage of their own organization only; a platform administrator sees any. Resource
/// owns the usage rows and enforces the same scope, so no filtering happens here.
pub async fn organization_usage(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Result<Response, Error> {
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT $2 OR EXISTS(SELECT 1 FROM platform.organization_admins a \
         WHERE a.org_id IN (o.id,o.parent_id) AND a.issuer=$3 AND a.subject_id=$4) \
         FROM platform.organizations o WHERE o.id=$1",
    )
    .bind(id)
    .bind(actor.admin)
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .fetch_optional(&state.store.pool)
    .await?;
    if allowed != Some(true) {
        return Err(Error::forbidden());
    }
    let group_by = query.get("groupBy").map(String::as_str).unwrap_or("project");
    if !["project", "course", "user"].contains(&group_by) {
        return Err(Error::invalid("groupBy must be project, course or user"));
    }
    let mut path = format!("organizationId={id}&groupBy={group_by}");
    for field in ["from", "to"] {
        if let Some(value) = query.get(field) {
            path.push_str(&format!("&{field}={value}"));
        }
    }
    Ok(Json(state.resource.usage(&path).await?).into_response())
}

/// The Workspace identity that a ready service client is bound to, if any.
/// workspace-service and the Agent inside a Workspace present such a client;
/// an ordinary interactive user presents none.
async fn workspace_of(pool: &PgPool, client_id: &str) -> Result<Option<Uuid>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT workspace_id FROM platform.workspace_clients \
         WHERE client_id=$1 AND enabled AND state='ready'",
    )
    .bind(client_id)
    .fetch_optional(pool)
    .await?)
}

/// `GET /internal/v1/authorization` — workspace-service resolves the local policy of
/// the caller whose token it forwards. Only a service may ask, and the verdict is
/// whatever `identity::resolve` already decided: no extra authorization runs here.
pub async fn caller_authorization(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<CallerAuthorization>, Error> {
    if actor.service.is_none() {
        return Err(Error::forbidden());
    }
    Ok(Json(CallerAuthorization {
        platform_admin: actor.admin,
        project_id: actor.mapped_project,
        workspace_id: workspace_of(&state.store.pool, &actor.client_id).await?,
    }))
}

/// `GET /internal/v1/projects/{id}/authorization` — the forwarded caller's role on
/// one project, the payer bound to it, and the Workspace identity the calling
/// client owns. workspace-service calls this before every workspace read, list,
/// billing resolution and create, so the verdict must match `store::authorize`:
/// `get_project` already resolves a platform administrator to `platform_admin`, a
/// mapped consumer to `editor`, and an organization administrator (direct or
/// through a parent organization) to `org_admin`, which this maps to `editor` so
/// that an organization administrator may operate a Workspace but is not its owner.
pub async fn project_authorization(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ProjectAuthorization>, Error> {
    if actor.service.is_none() {
        return Err(Error::forbidden());
    }
    let project = state.store.get_project(&actor, id).await?;
    let role = match project.access.role {
        EffectiveProjectRole::Owner | EffectiveProjectRole::PlatformAdmin => "owner",
        EffectiveProjectRole::Editor | EffectiveProjectRole::OrgAdmin => "editor",
        EffectiveProjectRole::Viewer => "viewer",
    };
    Ok(Json(ProjectAuthorization {
        project_id: project.id,
        role: role.to_owned(),
        workspace_id: workspace_of(&state.store.pool, &actor.client_id).await?,
        billing_project_id: project.billing_project_id,
    }))
}
