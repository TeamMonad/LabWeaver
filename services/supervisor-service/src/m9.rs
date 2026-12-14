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
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::platform::{
    AlertmanagerAlert, AlertmanagerWebhook, CallerAuthorization, EffectiveProjectRole,
    OrganizationSubject, PlatformAlertsAccepted, ProjectAuthorization,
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

    /// The platform root pool, creating the singleton with a zero ceiling when a
    /// fresh installation does not have one yet. A top-level organization's pool
    /// hangs from it and the first-run wizard fills in the ceiling; a missing row
    /// would otherwise make every organization impossible to create.
    pub async fn platform_pool(&self) -> Result<Uuid, Error> {
        if let Some(id) = self.lookup_platform_pool().await? {
            return Ok(id);
        }
        match self
            .post_json(
                "internal/v1/pools",
                Some(&json!({"kind": "platform"})),
                "platform pool create",
            )
            .await
        {
            Ok(pool) => pool["id"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
                .ok_or_else(|| {
                    Error::unavailable("Platform pool creation lost its identifier")
                }),
            // Two concurrent first creates race on the singleton index; the loser
            // finds the winner's row.
            Err(error) if error.status == StatusCode::CONFLICT => {
                self.lookup_platform_pool().await?.ok_or(error)
            }
            Err(error) => Err(error),
        }
    }

    async fn lookup_platform_pool(&self) -> Result<Option<Uuid>, Error> {
        let page: Value = self
            .get_json("internal/v1/pools?kind=platform", "platform pool lookup")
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

    pub(crate) async fn get_json(&self, path: &str, what: &str) -> Result<Value, Error> {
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
        concat!("SELECT DISTINCT m.issuer,m.subject_id FROM ", crate::store::effective_memberships!(), " m \
         JOIN platform.projects p ON p.id=m.project_id \
         WHERE m.role='owner' AND (p.id=$1 OR p.id=(SELECT billing_project_id FROM platform.projects WHERE id=$1))"),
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
    if !client_id.starts_with("lw-workspace-") {
        return Ok(None);
    }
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

/// `POST /internal/v1/alerts` — Alertmanager webhook v4 delivery (M12 4.2).
/// The caller must be a service client holding the invoke permission on this
/// audience; the deployment grants it to `labweaver-alertmanager`. Every
/// firing alert writes one in-app notification per active platform
/// administrator. The dedupe key carries the Alertmanager fingerprint plus
/// the episode start, so a redelivery of the same episode does not repeat
/// and a later refire of the same alert notifies again. Resolved alerts are
/// only logged. Answers 202 with the number of notifications created.
pub async fn platform_alerts(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    Json(body): Json<AlertmanagerWebhook>,
) -> Result<Response, Error> {
    let service = s
        .services
        .authenticate_with_permission(&h, "invoke")
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Verified service token required",
            )
        })?;
    let is_firing = |alert: &AlertmanagerAlert| {
        alert.status == "firing" || (alert.status.is_empty() && body.status == "firing")
    };
    let firing: Vec<&AlertmanagerAlert> =
        body.alerts.iter().filter(|alert| is_firing(alert)).collect();
    for alert in body.alerts.iter().filter(|alert| !is_firing(alert)) {
        tracing::info!(
            alertname = alert.labels.get("alertname").map(String::as_str).unwrap_or("unknown"),
            status = %alert.status,
            fingerprint = %alert.fingerprint,
            "platform alert resolved or silent; no notification written"
        );
    }
    let mut accepted = 0u32;
    if !firing.is_empty() {
        let admins: Vec<(String, String)> = sqlx::query_as(
            "SELECT issuer,subject FROM platform.accounts WHERE platform_admin AND status='active' AND subject IS NOT NULL",
        )
        .fetch_all(&s.store.pool)
        .await?;
        let mut tx = s.store.pool.begin().await?;
        for alert in &firing {
            let alertname = alert
                .labels
                .get("alertname")
                .map_or("unknown alert", |name| name.as_str());
            let alertname: String = alertname.chars().take(100).collect();
            let severity = alert
                .labels
                .get("severity")
                .map_or("warning", |level| level.as_str());
            let title = format!("平台告警：{alertname}（{severity}）");
            let summary = alert
                .annotations
                .get("summary")
                .or_else(|| alert.annotations.get("description"))
                .map_or("", |text| text.as_str());
            let summary: String = summary.chars().take(2000).collect();
            let mut body_text =
                format!("告警 {alertname} 处于 firing 状态（severity={severity}）。");
            if !summary.is_empty() {
                body_text.push_str(" 摘要：");
                body_text.push_str(&summary);
            }
            if !alert.starts_at.is_empty() {
                body_text.push_str(" 起始时间：");
                body_text.push_str(&alert.starts_at);
                body_text.push('。');
            }
            for (issuer, subject) in &admins {
                let receipt = crate::notify::insert(
                    &mut tx,
                    &crate::notify::NewNotification {
                        issuer,
                        subject,
                        kind: "platform_alert",
                        title: &title,
                        body: &body_text,
                        link: Some("/account/notifications"),
                        dedupe_key: &format!(
                            "platform_alert:{}:{}:{}:{}",
                            alert.fingerprint, alert.starts_at, issuer, subject
                        ),
                        email: false,
                    },
                    false,
                )
                .await?;
                if receipt.created {
                    accepted += 1;
                }
            }
        }
        tx.commit().await?;
    }
    tracing::info!(
        caller = %service.client_id,
        firing_alerts = firing.len(),
        accepted,
        "platform alert webhook processed"
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(PlatformAlertsAccepted { accepted }),
    )
        .into_response())
}
