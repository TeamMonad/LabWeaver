
mod bindings;
pub(crate) mod gpu;
mod ledger;
mod metering;
mod runtime;
mod sample;
pub(crate) use runtime::{before_release, project, run};
pub use sample::Sample;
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
    #[error("rate_missing: {meter} / {class}")]
    MissingMeter { meter: String, class: String },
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
/// Apply one idempotent grant inside the caller's transaction, so a request approval
/// and its Credits entry commit together. `key` is the caller's idempotency key for
/// this row; a replay returns the recorded receipt without granting twice.
pub async fn grant_in_tx(
    tx: &mut Tx<'_>,
    actor: &BillingActor,
    key: &str,
    project: Uuid,
    amount: &str,
    reason: &str,
) -> Result<Value, BillingError> {
    actor.admin()?;
    decimal(amount)?;
    let positive: bool = sqlx::query_scalar("SELECT $1::text::numeric>0")
        .bind(amount)
        .fetch_one(&mut **tx)
        .await?;
    if !positive || reason.trim().is_empty() || reason.len() > 2000 {
        return Err(BillingError::Invalid);
    }
    let body = serde_json::json!({"kind":"grant","projectId":project,"amount":amount,"reason":reason});
    let route = "/api/v1/admin/credits/operations";
    if let Some(replay) = reserve(tx, actor, key, route, &body).await? {
        return Ok(replay);
    }
    lock_account(tx, project).await?;
    let op = Uuid::now_v7();
    let entry = Uuid::now_v7();
    let response = serde_json::json!({"operationId":op,"entryIds":[entry]});
    complete(tx, actor, key, route, op, &response).await?;
    let balance: String = sqlx::query_scalar(
        "UPDATE resource.credit_accounts SET balance=balance+$2::text::numeric,revision=revision+1          WHERE project_id=$1 RETURNING balance::text",
    )
    .bind(project)
    .bind(amount)
    .fetch_one(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO resource.credit_entries(id,project_id,source_project_id,operation_id,kind,amount,balance_after,reason,actor,client_id,spent_delta)          VALUES($1,$2,$2,$3,'grant',$4::text::numeric,$5::text::numeric,$6,$7,$8,0)",
    )
    .bind(entry)
    .bind(project)
    .bind(op)
    .bind(amount)
    .bind(balance)
    .bind(reason)
    .bind(&actor.actor)
    .bind(&actor.client_id)
    .execute(&mut **tx)
    .await?;
    Ok(response)
}
pub async fn enabled(tx: &mut Tx<'_>, at: OffsetDateTime) -> Result<bool, BillingError> {
    sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR SHARE")
        .fetch_one(&mut **tx)
        .await?;
    Ok(sqlx::query_scalar("SELECT COALESCE((SELECT billing_enabled FROM resource.billing_settings WHERE effective_from<=$1 ORDER BY effective_from DESC,version DESC LIMIT 1),false)").bind(at).fetch_one(&mut **tx).await?)
}
pub async fn admit(
    tx: &mut Tx<'_>,
    payer: Uuid,
    meters: &[MeterAllocation],
    at: OffsetDateTime,
) -> Result<(), BillingError> {
    if !enabled(tx, at).await? {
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
            return Err(BillingError::MissingMeter {
                meter: meter.meter.clone(),
                class: meter.resource_class.clone(),
            });
        }
    }
    Ok(())
}

// Round once at the NUMERIC(38,6) boundary. Do not perform billing arithmetic
// with floats or confuse Kubernetes millicores / binary units with whole units.
fn allocation(meter: &str, class: &str, amount: u64, unit: u64) -> MeterAllocation {
    let millionths = (u128::from(amount) * 1_000_000 + u128::from(unit / 2)) / u128::from(unit);
    MeterAllocation {
        meter: meter.into(),
        resource_class: class.into(),
        allocated: format!("{}.{:06}", millionths / 1_000_000, millionths % 1_000_000),
    }
}

fn compute_meters(class: &str, resources: &Value) -> Vec<MeterAllocation> {
    let mut meters = Vec::with_capacity(2);
    let cpu = &resources["cpu"];
    if let Some(millis) = cpu.as_str().and_then(crate::profile::cpu_millis)
        .or_else(|| cpu.as_u64()?.checked_mul(1000))
        .filter(|v| *v > 0)
    {
        meters.push(allocation("vcpu_hour", class, millis, 1000));
    }
    if let Some(bytes) = resources["memory"].as_str()
        .and_then(crate::profile::memory_bytes).filter(|v| *v > 0)
    {
        meters.push(allocation("gib_memory_hour", class, bytes, 1 << 30));
    }
    meters
}

fn gpu_meter(mode: &str, model: &str, count: u64) -> MeterAllocation {
    allocation("gpu_hour", &format!("gpu:{mode}:{model}"), count, 1)
}

/// Admission uses the authorized request shape; runtime metering reads the
/// corresponding native requests, not the desired lifecycle or profile.
#[must_use]
pub fn meters_for(kind: &str, spec: &Value) -> Vec<MeterAllocation> {
    let resources = match kind {
        "container" => &spec["profile"],
        "task" => spec.get("resources").unwrap_or(spec),
        "vm" | "volume" => spec,
        _ => return Vec::new(),
    };
    let mut meters = if kind == "volume" {
        Vec::new()
    } else {
        compute_meters(kind, resources)
    };
    // A profile supplies GPU mode/count, never a trustworthy model. The
    // admission path resolves those meters from the permitted placement.
    let disk = if kind == "vm" { "systemDiskGiB" } else { "diskGiB" };
    if let Some(gib) = resources[disk].as_u64().filter(|v| *v > 0) {
        meters.push(allocation("gib_storage_hour", "volume", gib, 1));
    }
    meters
}
