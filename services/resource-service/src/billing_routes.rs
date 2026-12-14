//! HTTP surface of the already-implemented billing store (M9.3). The store owns the
//! ledger, the rate versions and the enable prerequisites; this module only maps the
//! routes onto it and applies the platform's authorization rules.
//!
//! Project-side reads live under `/api/v1/billing/projects/{projectId}` rather than
//! `/api/v1/projects`, because the Gateway routes the latter prefix to Supervisor.
use crate::{Error, api::ApiState, identity::Actor, requests::billing_error};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use contracts::platform::{ListQuery, Page, PagePosition};
use persistence::mutation;
use contracts::resource::{
    BalanceAlert, BillingSettings, CreditAccount, PublishRateVersion, RateVersion,
    UpdateBalanceAlertThreshold, UpdateBillingSettings,
};
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

fn actor_of(a: &Actor) -> crate::billing::BillingActor {
    crate::billing::BillingActor {
        scope: a.scope.clone(),
        actor: a.subject.clone(),
        client_id: a.client_id.clone(),
        platform_admin: a.admin,
    }
}

fn store(s: &ApiState) -> crate::billing::BillingStore {
    crate::billing::BillingStore::new(s.store.pool.clone())
}

fn account_json(account: crate::billing::Account) -> CreditAccount {
    CreditAccount {
        project_id: account.project_id,
        balance: account.balance,
        spent: account.spent,
        revision: account.revision,
    }
}

/// The project whose Credits a caller may read: the project itself for a member, and
/// the organization account for an organization administrator.
async fn readable_project(s: &ApiState, a: &Actor, project: Uuid) -> Result<(), Error> {
    // `authorize` checks Supervisor for the caller's effective role on the project;
    // a viewer may read its own usage and balance.
    s.identity
        .authorize(&a, project, crate::identity::Access::View)
        .await
        .map(drop)
}

pub async fn project_account(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Json<CreditAccount>, Error> {
    readable_project(&s, &a, project).await?;
    let account = store(&s).account(project).await.map_err(billing_error)?;
    Ok(Json(account_json(account)))
}

async fn history(
    s: &ApiState,
    a: &Actor,
    project: Uuid,
    kind: crate::billing::ProjectHistory,
    query: &ListQuery,
) -> Result<Json<Page<Value>>, Error> {
    readable_project(s, a, project).await?;
    let page = store(s)
        .project_history(project, kind, query)
        .await
        .map_err(billing_error)?;
    Ok(Json(page))
}

pub async fn project_entries(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Value>>, Error> {
    history(&s, &a, project, crate::billing::ProjectHistory::Entries, &query).await
}

pub async fn project_usage(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Value>>, Error> {
    history(&s, &a, project, crate::billing::ProjectHistory::Usage, &query).await
}

pub async fn project_charges(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Value>>, Error> {
    history(&s, &a, project, crate::billing::ProjectHistory::Charges, &query).await
}

pub async fn list_operations(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Value>>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let limit = query.limit().map_err(|_| Error::invalid("Invalid limit"))?;
    let position = query.cursor.as_deref().map(mutation::decode_position)
        .transpose().map_err(|_| Error::invalid("Invalid cursor"))?;
    let mut rows = sqlx::query(
        "SELECT jsonb_build_object('id',id,'projectId',project_id,'sourceProjectId',source_project_id,\
         'operationId',operation_id,'chargeId',charge_id,'kind',kind,'amount',amount::text,'reason',reason,\
         'reversesEntryId',reverses_entry_id,'createdAt',created_at) AS body,created_at,id \
         FROM resource.credit_entries WHERE $1::timestamptz IS NULL OR (created_at,id)<($1,$2) \
         ORDER BY created_at DESC,id DESC LIMIT $3",
    )
    .bind(position.as_ref().map(|p| p.created_at.get()))
    .bind(position.as_ref().map(|p| p.id))
    .bind(i64::from(limit) + 1)
    .fetch_all(&s.store.pool)
    .await?;
    let mut next_cursor = None;
    if rows.len() > usize::from(limit) {
        rows.pop();
        if let Some(last) = rows.last() {
            next_cursor = Some(mutation::encode_position(&PagePosition {
                created_at: crate::timestamp(last.try_get("created_at")?)?,
                id: last.try_get("id")?,
            }).map_err(|_| Error::unavailable("Cannot encode Credits cursor"))?);
        }
    }
    let items = rows
        .iter()
        .map(|row| row.try_get::<Value, _>("body"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(Page { items, next_cursor }))
}

pub async fn create_operation(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    headers: HeaderMap,
    Json(body): Json<contracts::resource::CreditOperationRequest>,
) -> Result<Json<Value>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let key = crate::api::key(&headers)?;
    let operation = match body.kind {
        contracts::resource::CreditOperationKind::Grant => crate::billing::CreditOperation::Grant {
            project_id: body.project_id.ok_or_else(|| Error::invalid("projectId is required"))?,
            amount: body.amount.clone().ok_or_else(|| Error::invalid("amount is required"))?,
            reason: body.reason.clone(),
        },
        contracts::resource::CreditOperationKind::Adjust => crate::billing::CreditOperation::Adjust {
            project_id: body.project_id.ok_or_else(|| Error::invalid("projectId is required"))?,
            amount: body.amount.clone().ok_or_else(|| Error::invalid("amount is required"))?,
            reason: body.reason.clone(),
        },
        contracts::resource::CreditOperationKind::Transfer => {
            crate::billing::CreditOperation::Transfer {
                project_id: body.project_id.ok_or_else(|| Error::invalid("projectId is required"))?,
                destination_project_id: body
                    .destination_project_id
                    .ok_or_else(|| Error::invalid("destinationProjectId is required"))?,
                amount: body.amount.clone().ok_or_else(|| Error::invalid("amount is required"))?,
                reason: body.reason.clone(),
            }
        }
        contracts::resource::CreditOperationKind::Reverse => crate::billing::CreditOperation::Reverse {
            entry_id: body.entry_id.ok_or_else(|| Error::invalid("entryId is required"))?,
            reason: body.reason.clone(),
        },
    };
    let receipt = store(&s)
        .admin_operation(&actor_of(&a), &key, &operation)
        .await
        .map_err(billing_error)?;
    Ok(Json(receipt))
}

/// Batch grants (M9.3): every row derives its idempotency key from the batch id and
/// its row number, so resubmitting the same batch never credits a project twice.
pub async fn batch(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Json(body): Json<contracts::resource::CreditsBatchRequest>,
) -> Result<Json<contracts::resource::CreditsBatchResult>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    if body.rows.is_empty() || body.rows.len() > 2000 {
        return Err(Error::invalid("A batch carries 1 to 2000 rows"));
    }
    let actor = actor_of(&a);
    let store = store(&s);
    let mut results = Vec::with_capacity(body.rows.len());
    for (index, row) in body.rows.iter().enumerate() {
        let key = format!("batch:{}:{}", body.batch_id, index);
        let outcome = store
            .admin_operation(
                &actor,
                &key,
                &crate::billing::CreditOperation::Grant {
                    project_id: row.project_id,
                    amount: row.amount.clone(),
                    reason: row.reason.clone(),
                },
            )
            .await;
        results.push(contracts::resource::CreditsBatchRowResult {
            row: index,
            project_id: row.project_id,
            status: if outcome.is_ok() { "granted" } else { "failed" }.to_owned(),
            diagnostic_code: outcome.as_ref().err().map(|error| {
                billing_error_ref(error)
            }),
        });
    }
    Ok(Json(contracts::resource::CreditsBatchResult {
        batch_id: body.batch_id,
        rows: results,
    }))
}

/// The diagnostic code a ledger refusal maps to, without building a full error.
fn billing_error_ref(error: &crate::billing::BillingError) -> String {
    use crate::billing::BillingError;
    match error {
        BillingError::Forbidden => "forbidden",
        BillingError::NotFound => "not_found",
        BillingError::InsufficientCredits => "insufficient_credits",
        BillingError::RateMissing | BillingError::MissingMeter { .. } => "rate_missing",
        BillingError::IdempotencyConflict => "idempotency_conflict",
        BillingError::Conflict => "conflict",
        BillingError::Invalid | BillingError::Json(_) => "invalid_argument",
        BillingError::EnablePrerequisites(_) => "conflict",
        BillingError::BindingServiceUnavailable
        | BillingError::Database(_)
        | BillingError::Persistence(_) => "cluster_unavailable",
    }
    .to_owned()
}

pub async fn list_rates(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<RateVersion>>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let page = store(&s).rates(&query).await.map_err(billing_error)?;
    // The store owns the rate shape; the contract carries the same fields with the
    // platform timestamp type.
    let items = page
        .items
        .into_iter()
        .map(|rate| {
            Ok(RateVersion {
                id: rate.id,
                meter: rate.meter,
                resource_class: rate.resource_class,
                credits_per_unit: rate.credits_per_unit,
                unit: rate.unit,
                effective_from: crate::timestamp(rate.effective_from)?,
                effective_until: rate.effective_until.map(crate::timestamp).transpose()?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Json(Page {
        items,
        next_cursor: page.next_cursor,
    }))
}

pub async fn publish_rate(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    headers: HeaderMap,
    Json(body): Json<PublishRateVersion>,
) -> Result<(StatusCode, Json<Value>), Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let key = crate::api::key(&headers)?;
    let receipt = store(&s)
        .publish_rate(&actor_of(&a), &key, &serde_json::to_value(&body)?)
        .await
        .map_err(billing_error)?;
    Ok((StatusCode::CREATED, Json(receipt)))
}

pub async fn get_settings(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
) -> Result<Json<BillingSettings>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let settings = store(&s).settings().await.map_err(billing_error)?;
    // Before an administrator configures billing there is no row; report the
    // current disabled state rather than 404 so the wizard can render.
    let Some(settings) = settings else {
        return Ok(Json(BillingSettings {
            version: 0,
            billing_enabled: false,
            effective_from: crate::now()?,
        }));
    };
    Ok(Json(BillingSettings {
        version: settings.version,
        billing_enabled: settings.billing_enabled,
        effective_from: crate::timestamp(settings.effective_from)?,
    }))
}

pub async fn put_settings(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    headers: HeaderMap,
    Json(body): Json<UpdateBillingSettings>,
) -> Result<Json<Value>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let key = crate::api::key(&headers)?;
    let clients = crate::billing::BindingClients::new(
        &s.ca_pem,
        s.identity.tokens.clone(),
        s.identity.supervisor.clone(),
        s.experiment_base.clone(),
    )
    .map_err(billing_error)?;
    let receipt = store(&s)
        .configure(
            &actor_of(&a),
            &key,
            &json!({
                "version": body.version,
                "billingEnabled": body.billing_enabled,
                "effectiveFrom": body.effective_from,
            }),
            &clients,
        )
        .await
        .map_err(billing_error)?;
    Ok(Json(receipt))
}

pub async fn get_alert(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
) -> Result<Json<BalanceAlert>, Error> {
    // Only a project owner may read or set the threshold.
    s.identity
        .authorize(&a, project, crate::identity::Access::Mutate)
        .await?;
    let row = sqlx::query(
        "SELECT threshold::text,below_notified_at,zero_notified_at FROM resource.balance_alerts WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(&s.store.pool)
    .await?;
    let Some(row) = row else {
        return Err(Error::not_found());
    };
    let below: Option<time::OffsetDateTime> = row.try_get("below_notified_at")?;
    let zero: Option<time::OffsetDateTime> = row.try_get("zero_notified_at")?;
    Ok(Json(BalanceAlert {
        project_id: project,
        threshold: row.try_get("threshold")?,
        below_notified_at: below.map(crate::timestamp).transpose()?,
        zero_notified_at: zero.map(crate::timestamp).transpose()?,
    }))
}

pub async fn put_alert(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(project): Path<Uuid>,
    Json(body): Json<UpdateBalanceAlertThreshold>,
) -> Result<Json<BalanceAlert>, Error> {
    s.identity
        .authorize(&a, project, crate::identity::Access::Mutate)
        .await?;
    let threshold: String = sqlx::query_scalar(
        "INSERT INTO resource.balance_alerts(project_id,threshold) VALUES($1,$2::text::numeric) \
         ON CONFLICT (project_id) DO UPDATE SET threshold=EXCLUDED.threshold,below_notified_at=NULL,\
         zero_notified_at=NULL,updated_at=now() RETURNING threshold::text",
    )
    .bind(project)
    .bind(&body.threshold)
    .fetch_one(&s.store.pool)
    .await
    .map_err(|_| Error::invalid("The threshold must be a positive Credits amount"))?;
    Ok(Json(BalanceAlert {
        project_id: project,
        threshold,
        below_notified_at: None,
        zero_notified_at: None,
    }))
}

/// Usage export grouped by organization, project, course or user (M9.6).
pub async fn admin_usage(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
) -> Result<Json<Value>, Error> {
    // Supervisor calls this with its service token, naming the organization whose rows
    // it wants or asking for every row; it has already authorized the person. A direct
    // person caller must be a platform administrator.
    let organization: Option<Uuid> = query
        .get("organizationId")
        .map(|value| {
            value
                .parse::<Uuid>()
                .map_err(|_| Error::invalid("organizationId must be a UUID"))
        })
        .transpose()?;
    if !a.admin && (a.service.is_none() || a.caller.is_some() || a.continuation.is_some()) {
        return Err(Error::forbidden());
    }
    let group_by = query.get("groupBy").map(String::as_str).unwrap_or("project");
    let group_column = match group_by {
        "organization" => "COALESCE(p.organization_id::text,'-')",
        "project" => "u.project_id::text",
        "course" => "COALESCE(l.course_id::text,'-')",
        "user" => "COALESCE(l.actor->>'subject','-')",
        _ => return Err(Error::invalid("groupBy must be organization, project, course or user")),
    };
    let sql = format!(
        "SELECT {group_column} AS group_id, \
                COALESCE(sum(u.quantity) FILTER (WHERE u.meter='vcpu_hour'),0)::text AS vcpu_hours, \
                COALESCE(sum(u.quantity) FILTER (WHERE u.meter='gib_memory_hour'),0)::text AS gib_memory_hours, \
                COALESCE(sum(u.quantity) FILTER (WHERE u.meter='gib_storage_hour'),0)::text AS gib_storage_hours, \
                COALESCE(sum(u.quantity) FILTER (WHERE u.meter='gpu_hour'),0)::text AS gpu_hours, \
                COALESCE(sum(c.amount),0)::text AS credits \
         FROM resource.usage_intervals u \
         LEFT JOIN LATERAL (SELECT sum(amount) AS amount FROM resource.charges WHERE interval_id=u.id) c ON true \
         LEFT JOIN resource.access_projects p ON p.project_id=u.project_id \
         LEFT JOIN resource.resource_locations l ON l.resource_id=u.resource_id \
         WHERE ($1::timestamptz IS NULL OR u.starts_at>=$1) AND ($2::timestamptz IS NULL OR u.ends_at<=$2) \
         AND ($3::uuid IS NULL OR p.organization_id=$3) \
         GROUP BY 1 ORDER BY 1 LIMIT 5000"
    );
    let from = query
        .get("from")
        .map(|value| crate::parse_time(value))
        .transpose()?;
    let to = query
        .get("to")
        .map(|value| crate::parse_time(value))
        .transpose()?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(&*sql))
        .bind(from.map(|value| value.get()))
        .bind(to.map(|value| value.get()))
        .bind(organization)
        .fetch_all(&s.store.pool)
        .await?;
    let mut items = Vec::new();
    for row in &rows {
        let group_id: String = row.try_get("group_id")?;
        items.push(json!({
            "group": group_by,
            "groupId": group_id,
            "vcpuHours": row.try_get::<String, _>("vcpu_hours")?,
            "gibMemoryHours": row.try_get::<String, _>("gib_memory_hours")?,
            "gibStorageHours": row.try_get::<String, _>("gib_storage_hours")?,
            "gpuHours": row.try_get::<String, _>("gpu_hours")?,
            "credits": row.try_get::<String, _>("credits")?,
        }));
    }
    Ok(Json(json!({"items": items, "nextCursor": Value::Null})))
}
