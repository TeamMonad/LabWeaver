use super::{BillingError, BillingStore, MeterAllocation};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

/// Native UID and incarnation must come from an observed Pod/VMI/Job/PVC, never a DB desired spec.
/// Include retained PVCs as separate observations even when their compute is stopped.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionObservation {
    pub resource_id: Uuid,
    pub resource_uid: String,
    pub incarnation: String,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub known: bool,
    /// Stable per-resource component: `compute` or `volume:<PVC stable ID>`.
    pub component: String,
    /// Empty only when actually observed stopped/deleted; a stop REQUEST is not an observation.
    pub allocation: Vec<MeterAllocation>,
}

impl BillingStore {
    /// Called by the active per-cluster worker every 30 seconds, and on native stop/change.
    /// Stale projections submit known=false; wall-clock gaps >45 seconds remain unknown.
    pub async fn observe(&self, observation: &ProjectionObservation) -> Result<(), BillingError> {
        if observation.resource_uid.is_empty()
            || observation.incarnation.is_empty()
            || observation.component.is_empty()
        {
            return Err(BillingError::Invalid);
        }
        for allocation in &observation.allocation {
            allocation.validate()?;
        }
        let mut keys = observation
            .allocation
            .iter()
            .map(|a| (&a.meter, &a.resource_class))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        if keys.windows(2).any(|w| w[0] == w[1]) {
            return Err(BillingError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        // Cursors, interval ends and rate boundaries are all timestamptz(3), which
        // PostgreSQL *rounds*. Use that exact stored value for comparison and for both
        // interval ends: a repeat within one stored millisecond is a no-op (never a
        // zero-length interval), and slices split at a stored rate boundary keep their
        // exact durations (a client-side truncation shifted them by up to 1 ms).
        let observed_at: OffsetDateTime = sqlx::query_scalar("SELECT $1::timestamptz(3)")
            .bind(observation.observed_at)
            .fetch_one(&mut *tx)
            .await?;
        let location=sqlx::query("SELECT project_id,billing_project_id FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE").bind(observation.resource_id).fetch_optional(&mut *tx).await?.ok_or(BillingError::NotFound)?;
        let project: Uuid = location.try_get("project_id")?;
        let payer: Uuid = location.try_get("billing_project_id")?;
        if let Some(previous) = sqlx::query(
            "SELECT * FROM resource.billing_observations WHERE resource_id=$1 AND component=$2",
        )
        .bind(observation.resource_id)
        .bind(&observation.component)
        .fetch_optional(&mut *tx)
        .await?
        {
            let at: OffsetDateTime = previous.try_get("observed_at")?;
            // Older native/watch events cannot rewind the durable sampling cursor.
            if observed_at <= at {
                return Ok(());
            }
            let uid: String = previous.try_get("resource_uid")?;
            let incarnation: String = previous.try_get("incarnation")?;
            let sequence: i64 = previous.try_get("sequence")?;
            let allocation: Vec<MeterAllocation> =
                serde_json::from_value(previous.try_get("allocation")?)?;
            let known = previous.try_get::<bool, _>("known")?
                && observation.known
                && uid == observation.resource_uid
                && incarnation == observation.incarnation
                && (observed_at - at) <= time::Duration::seconds(45);
            for meter in allocation {
                sqlx::query("INSERT INTO resource.usage_intervals(id,resource_id,project_id,billing_project_id,resource_uid,incarnation,sequence,meter,resource_class,allocated,starts_at,ends_at,measurement_status) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::numeric,$11,$12,$13) ON CONFLICT DO NOTHING")
                    .bind(Uuid::now_v7()).bind(observation.resource_id).bind(project).bind(payer).bind(&uid).bind(&incarnation).bind(sequence).bind(&meter.meter).bind(&meter.resource_class).bind(if known {Some(&meter.allocated)}else{None}).bind(at).bind(observed_at).bind(if known {"known"}else{"measurement_unknown"}).execute(&mut *tx).await?;
            }
            sqlx::query("UPDATE resource.billing_observations SET resource_uid=$2,incarnation=$3,observed_at=$4,sequence=sequence+1,allocation=$5,known=$6 WHERE resource_id=$1 AND component=$7").bind(observation.resource_id).bind(&observation.resource_uid).bind(&observation.incarnation).bind(observed_at).bind(serde_json::to_value(&observation.allocation)?).bind(observation.known).bind(&observation.component).execute(&mut *tx).await?;
        } else {
            sqlx::query("INSERT INTO resource.billing_observations(resource_id,resource_uid,incarnation,observed_at,sequence,allocation,known,component) VALUES($1,$2,$3,$4,0,$5,$6,$7)").bind(observation.resource_id).bind(&observation.resource_uid).bind(&observation.incarnation).bind(observed_at).bind(serde_json::to_value(&observation.allocation)?).bind(observation.known).bind(&observation.component).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Durable pending settlement; `rate_missing` stays pending, unknown never becomes a zero charge.
    /// Explicit interval ID also allows a missing-rate interval to be retried after configuration.
    pub async fn settle(&self, id: Uuid) -> Result<bool, BillingError> {
        let mut tx = self.pool.begin().await?;
        let outcome: String = sqlx::query_scalar("SELECT resource.settle_usage_interval($1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        match outcome.as_str() {
            "rate_missing" => Err(BillingError::RateMissing),
            "settled" => Ok(true),
            _ => Ok(false),
        }
    }

    /// Bound each worker pass; no polling HTTP request is needed to accrue usage.
    pub async fn settle_pending(&self, limit: i64) -> Result<(), BillingError> {
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM resource.usage_intervals WHERE NOT settled AND measurement_status='known' ORDER BY ends_at,id LIMIT $1").bind(limit.clamp(1,1000)).fetch_all(&self.pool).await?;
        for id in ids {
            match self.settle(id).await {
                Ok(_) | Err(BillingError::RateMissing) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
