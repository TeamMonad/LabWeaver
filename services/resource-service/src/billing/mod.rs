//! Resource-owned Credits ledger and allocation metering.
//! HTTP authorization and projection normalization are supplied by Resource's API/worker.
#![allow(missing_docs, clippy::missing_errors_doc, clippy::too_many_lines)]

mod bindings;
mod ledger;
mod metering;
mod settings;
pub use bindings::BindingClients;
pub use metering::ProjectionObservation;
pub use settings::{BillingSettings, RateVersion};
mod queries;
pub use queries::ProjectHistory;

use persistence::{
    Domain, PersistenceError,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse, MutationScope},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

pub type Tx<'a> = Transaction<'a, Postgres>;
pub const SAMPLE_SECONDS: u64 = 30;

#[derive(Clone)]
pub struct BillingStore {
    pool: PgPool,
}
impl BillingStore {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

/// Construct only after verifying the caller JWT and current platform role.
pub struct BillingActor {
    pub scope: MutationScope,
    pub actor: String,
    pub client_id: String,
    pub platform_admin: bool,
}
impl BillingActor {
    fn admin(&self) -> Result<(), BillingError> {
        if self.platform_admin {
            Ok(())
        } else {
            Err(BillingError::Forbidden)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BillingError {
    #[error("invalid_argument")]
    Invalid,
    #[error("forbidden")]
    Forbidden,
    #[error("not_found")]
    NotFound,
    #[error("conflict")]
    Conflict,
    #[error("idempotency_conflict")]
    IdempotencyConflict,
    #[error("insufficient_credits")]
    InsufficientCredits,
    #[error("rate_missing")]
    RateMissing,
    #[error("billing_enable_prerequisites: {0:?}")]
    EnablePrerequisites(Vec<String>),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("cluster_unavailable: billing binding service unavailable")]
    BindingServiceUnavailable,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub project_id: Uuid,
    pub balance: String,
    pub spent: String,
    pub revision: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum CreditOperation {
    Grant {
        project_id: Uuid,
        amount: String,
        reason: String,
    },
    Transfer {
        project_id: Uuid,
        destination_project_id: Uuid,
        amount: String,
        reason: String,
    },
    Adjust {
        project_id: Uuid,
        amount: String,
        reason: String,
    },
    Reverse {
        entry_id: Uuid,
        reason: String,
    },
}

/// Decimal input is syntax-checked without a floating-point or 96-bit intermediate.
fn decimal(value: &str) -> Result<(), BillingError> {
    let value = value.strip_prefix('-').unwrap_or(value);
    let mut parts = value.split('.');
    let whole = parts.next().ok_or(BillingError::Invalid)?;
    let fraction = parts.next();
    if whole.is_empty()
        || whole.len() > 32
        || !whole.bytes().all(|c| c.is_ascii_digit())
        || fraction
            .is_some_and(|v| v.is_empty() || v.len() > 6 || !v.bytes().all(|c| c.is_ascii_digit()))
        || parts.next().is_some()
    {
        return Err(BillingError::Invalid);
    }
    Ok(())
}

async fn lock_account(tx: &mut Tx<'_>, project: Uuid) -> Result<(), BillingError> {
    sqlx::query(
        "INSERT INTO resource.credit_accounts(project_id) VALUES($1) ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(&mut **tx)
    .await?;
    sqlx::query("SELECT project_id FROM resource.credit_accounts WHERE project_id=$1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

async fn reserve(
    tx: &mut Tx<'_>,
    actor: &BillingActor,
    key: &str,
    route: &str,
    body: &Value,
) -> Result<Option<Value>, BillingError> {
    let request = MutationRequest {
        method: "POST",
        route_template: route,
        path_parameters: &Value::Null,
        body,
        byte_sha256: None,
    };
    match mutation::reserve_mutation(
        tx,
        Domain::Resource,
        &actor.scope,
        route,
        key,
        request.digest()?,
    )
    .await?
    {
        MutationDecision::Reserved => Ok(None),
        MutationDecision::Replay(response) => Ok(Some(response.body)),
        MutationDecision::Conflict => Err(BillingError::IdempotencyConflict),
    }
}

async fn complete(
    tx: &mut Tx<'_>,
    actor: &BillingActor,
    key: &str,
    route: &str,
    id: Uuid,
    body: &Value,
) -> Result<(), BillingError> {
    sqlx::query("INSERT INTO resource.operations(operation_id,actor,client_id,object_id,action,status,result,actor_issuer) VALUES($1,$2,$3,$1,$4,'succeeded',$5,$6)")
        .bind(id).bind(&actor.actor).bind(&actor.client_id).bind(route).bind(body).bind(match &actor.scope { MutationScope::User {issuer,..}|MutationScope::Delegated {issuer,..}=>issuer }).execute(&mut **tx).await?;
    mutation::complete_mutation(
        tx,
        Domain::Resource,
        &actor.scope,
        route,
        key,
        id,
        id,
        &MutationResponse {
            status: 200,
            body: body.clone(),
        },
    )
    .await?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterAllocation {
    pub meter: String,
    pub resource_class: String,
    pub allocated: String,
}
impl MeterAllocation {
    fn validate(&self) -> Result<(), BillingError> {
        decimal(&self.allocated)?;
        if self.allocated.starts_with('-') {
            return Err(BillingError::Invalid);
        }
        let gpu = self
            .resource_class
            .strip_prefix("gpu:")
            .and_then(|s| s.split_once(':'));
        let valid = if self.meter == "gpu_hour" {
            gpu.is_some_and(|(mode, model)| {
                matches!(
                    mode,
                    "exclusive" | "mig" | "time_slice" | "vm_passthrough" | "vm_vgpu"
                ) && !model.is_empty()
                    && !model.contains(':')
            })
        } else {
            matches!(
                self.meter.as_str(),
                "vcpu_hour" | "gib_memory_hour" | "gib_storage_hour"
            ) && matches!(
                self.resource_class.as_str(),
                "container" | "vm" | "task" | "volume"
            )
        };
        if valid {
            Ok(())
        } else {
            Err(BillingError::Invalid)
        }
    }
}

/// Invoked in the SAME transaction as create/start acceptance and payer snapshot.
/// Never invoke on stop/delete/read. No holds: existing allocations may incur debt.
pub async fn admit(
    tx: &mut Tx<'_>,
    payer: Uuid,
    meters: &[MeterAllocation],
    at: OffsetDateTime,
) -> Result<(), BillingError> {
    sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR SHARE")
        .fetch_one(&mut **tx)
        .await?;
    let enabled: bool=sqlx::query_scalar("SELECT COALESCE((SELECT billing_enabled FROM resource.billing_settings WHERE effective_from<=$1 ORDER BY effective_from DESC,version DESC LIMIT 1),false)").bind(at).fetch_one(&mut **tx).await?;
    if !enabled {
        return Ok(());
    }
    lock_account(tx, payer).await?;
    let funded: bool =
        sqlx::query_scalar("SELECT balance>0 FROM resource.credit_accounts WHERE project_id=$1")
            .bind(payer)
            .fetch_one(&mut **tx)
            .await?;
    if !funded {
        return Err(BillingError::InsufficientCredits);
    }
    for meter in meters {
        meter.validate()?;
        let valid: bool =
            sqlx::query_scalar("SELECT resource.billing_rate_id($1,$2,$3) IS NOT NULL")
                .bind(&meter.meter)
                .bind(&meter.resource_class)
                .bind(at)
                .fetch_one(&mut **tx)
                .await?;
        if !valid {
            return Err(BillingError::RateMissing);
        }
    }
    Ok(())
}
