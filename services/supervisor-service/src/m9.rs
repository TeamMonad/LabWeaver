//! M9 Supervisor side: the organization pool lifecycle, the organization
//! administrators Resource consults when approving a request, organization-scoped
//! and platform-wide usage, and the balance notifications.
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
    AlertmanagerAlert, AlertmanagerWebhook, OrganizationSubject, PlatformAlertsAccepted,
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
            .get_json("api/v1/pools", "organization pool lookup")
            .await?;
        Ok(page["items"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|pool| pool["ownerId"].as_str() == Some(&organization.to_string()))
            })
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
        if !response.status().is_success() {
            return Err(unavailable(format!(
                "Resource {what} returned HTTP {}",
                response.status().as_u16()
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

fn csv(rows: &[Value], header: &[&str]) -> String {
    // UTF-8 with BOM so spreadsheet software reads the Chinese headers.
    let mut out = String::from("\u{feff}");
    out.push_str(&header.join(","));
    out.push('\n');
    for row in rows {
        let line = header
            .iter()
            .map(|field| {
                let value = row
                    .get(*field)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .replace('"', "\"\"");
                format!("\"{value}\"")
            })
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// `GET /api/v1/admin/usage` — platform administrators, grouped by organization,
/// project, course or user, optionally as CSV.
pub async fn admin_usage(
    State(state): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Result<Response, Error> {
    if !actor.admin {
        return Err(Error::forbidden());
    }
    let group_by = query.get("groupBy").map(String::as_str).unwrap_or("project");
    if !["organization", "project", "course", "user"].contains(&group_by) {
        return Err(Error::invalid(
            "groupBy must be organization, project, course or user",
        ));
    }
    // Supervisor has already checked that the caller is a platform administrator;
    // Resource trusts a service token for the platform-wide export.
    let mut path = format!("groupBy={group_by}");
    for field in ["from", "to"] {
        if let Some(value) = query.get(field) {
            path.push_str(&format!("&{field}={value}"));
        }
    }
    let usage = state.resource.usage(&path).await?;
    if query.get("format").map(String::as_str) == Some("csv") {
        let rows = usage["items"].as_array().cloned().unwrap_or_default();
        let body = csv(
            &rows,
            &[
                "group",
                "groupId",
                "vcpuHours",
                "gibMemoryHours",
                "gibStorageHours",
                "gpuHours",
                "credits",
            ],
        );
        return Ok((
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                "text/csv; charset=utf-8",
            )],
            body,
        )
            .into_response());
    }
    Ok(Json(usage).into_response())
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
