use super::{BillingError, BillingStore, MeterAllocation};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub(super) const MAX_WINDOW: Duration = Duration::seconds(45);
pub(super) type Position = (OffsetDateTime, Uuid);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionObservation {
    pub resource_id: Uuid,
    pub resource_uid: String,
    pub incarnation: String,
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub known: bool,
    pub component: String,
    pub allocation: Vec<MeterAllocation>,
}

impl BillingStore {
    pub async fn observe(&self, observation: &ProjectionObservation) -> Result<(), BillingError> {
        self.record(observation, None, false).await
    }

    /// The kubelet can deliver both endpoints of a short run in a single
    /// event. Seed and close that cursor atomically; an intermediate sample
    /// or replay must never bill the same prefix twice.
    pub(super) async fn record(
        &self,
        observation: &ProjectionObservation,
        started: Option<OffsetDateTime>,
        finished: bool,
    ) -> Result<(), BillingError> {
        if observation.resource_uid.is_empty()
            || observation.incarnation.is_empty()
            || observation.component.is_empty()
        {
            return Err(BillingError::Invalid);
        }
        for (index, allocation) in observation.allocation.iter().enumerate() {
            allocation.validate()?;
            if observation.allocation[..index].iter().any(|other| {
                other.meter == allocation.meter && other.resource_class == allocation.resource_class
            }) {
                return Err(BillingError::Invalid);
            }
        }
        let mut tx = self.pool.begin().await?;
        // Lock before reading the cursor, including the first insert. Both
        // project identities are the persisted allocation-time snapshots.
        let (project, payer, observed_at, started): (Uuid, Uuid, OffsetDateTime, Option<OffsetDateTime>) =
            sqlx::query_as(
                "SELECT project_id,billing_project_id,$2::timestamptz(3),$3::timestamptz(3) \
                 FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE",
            )
            .bind(observation.resource_id)
            .bind(observation.observed_at)
            .bind(started)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(BillingError::NotFound)?;
        let previous = sqlx::query(
            "SELECT resource_uid,incarnation,observed_at,known,sequence,allocation \
             FROM resource.billing_observations WHERE resource_id=$1 AND component=$2",
        )
        .bind(observation.resource_id)
        .bind(&observation.component)
        .fetch_optional(&mut *tx)
        .await?;
        let mut sequence = 0_i64;
        let mut uid = observation.resource_uid.as_str();
        let mut incarnation = observation.incarnation.as_str();
        let mut known = observation.known;
        let mut at = started.unwrap_or(observed_at);
        let mut meters = observation.allocation.as_slice();
        let previous_meters: Vec<MeterAllocation>;
        if let Some(row) = &previous {
            at = row.try_get("observed_at")?;
            uid = row.try_get("resource_uid")?;
            incarnation = row.try_get("incarnation")?;
            sequence = row.try_get("sequence")?;
            let same = uid == observation.resource_uid && incarnation == observation.incarnation;
            let was_known: bool = row.try_get("known")?;
            previous_meters = serde_json::from_value(row.try_get("allocation")?)?;
            // A completed generation is a tombstone. A later relist of
            // lastState or an out-of-order Running event cannot reopen it.
            if (same && was_known && previous_meters.is_empty())
                || (observed_at <= at && !(finished && same))
            {
                return Ok(());
            }
            known &= was_known && same;
            meters = &previous_meters;
        } else if !finished && observed_at - at > MAX_WINDOW {
            // A long-lived resource first seen after rollout is not evidence
            // for any particular earlier sample. Begin measuring now.
            at = observed_at;
        }
        if observed_at > at {
            known &= observed_at - at <= MAX_WINDOW;
            for meter in meters {
                sqlx::query(
                    "INSERT INTO resource.usage_intervals(id,resource_id,project_id,billing_project_id,\
                     resource_uid,incarnation,sequence,meter,resource_class,allocated,starts_at,ends_at,measurement_status) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::numeric,$11,$12,$13) \
                     ON CONFLICT (resource_uid,incarnation,sequence,meter,resource_class) DO NOTHING",
                )
                .bind(Uuid::now_v7())
                .bind(observation.resource_id)
                .bind(project)
                .bind(payer)
                .bind(uid)
                .bind(incarnation)
                .bind(sequence)
                .bind(&meter.meter)
                .bind(&meter.resource_class)
                .bind(known.then_some(&meter.allocated))
                .bind(at)
                .bind(observed_at)
                .bind(if known { "known" } else { "measurement_unknown" })
                .execute(&mut *tx)
                .await?;
            }
            sequence += 1;
        }
        let next = if finished { &[][..] } else { observation.allocation.as_slice() };
        sqlx::query(
            "INSERT INTO resource.billing_observations(resource_id,component,resource_uid,incarnation,\
             observed_at,sequence,allocation,known) VALUES($1,$2,$3,$4,$5,$6,$7,$8) \
             ON CONFLICT(resource_id,component) DO UPDATE SET resource_uid=excluded.resource_uid,\
             incarnation=excluded.incarnation,observed_at=excluded.observed_at,sequence=excluded.sequence,\
             allocation=excluded.allocation,known=excluded.known",
        )
        .bind(observation.resource_id)
        .bind(&observation.component)
        .bind(&observation.resource_uid)
        .bind(&observation.incarnation)
        .bind(observed_at.max(at))
        .bind(sequence)
        .bind(serde_json::to_value(next)?)
        .bind(observation.known || finished)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn settle(&self, id: Uuid) -> Result<bool, BillingError> {
        // One statement = one transaction. The function locks the interval,
        // configuration, payer and rounding carry and appends the ledger facts.
        let outcome: String = sqlx::query_scalar("SELECT resource.settle_usage_interval($1)")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        match outcome.as_str() {
            "rate_missing" => Err(BillingError::RateMissing),
            "settled" => Ok(true),
            _ => Ok(false),
        }
    }

    pub async fn settle_pending(&self, limit: i64) -> Result<(), BillingError> {
        self.settle_batch(limit, None, None, None).await.map(drop)
    }

    /// Advance past unpriced or invalid rows so one payer cannot starve
    /// every other payer. Wrap at the end to pick up repairs and late rows.
    pub(super) async fn settle_batch(
        &self,
        limit: i64,
        cluster: Option<Uuid>,
        project: Option<Uuid>,
        after: Option<Position>,
    ) -> Result<Option<Position>, BillingError> {
        let limit = limit.clamp(1, 1000);
        let pending: Vec<Position> = sqlx::query_as(
            "SELECT u.ends_at,u.id FROM resource.usage_intervals u \
             JOIN resource.resource_locations l USING(resource_id) \
             WHERE NOT u.settled AND u.measurement_status='known' \
             AND ($1::uuid IS NULL OR l.cluster_id=$1) AND ($2::uuid IS NULL OR l.project_id=$2) \
             AND ($3::timestamptz IS NULL OR (u.ends_at,u.id)>($3,$4)) \
             ORDER BY u.ends_at,u.id LIMIT $5",
        )
        .bind(cluster)
        .bind(project)
        .bind(after.map(|v| v.0))
        .bind(after.map(|v| v.1))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut missed = 0;
        for &(_, id) in &pending {
            match self.settle(id).await {
                Ok(_) => {}
                Err(BillingError::RateMissing) => missed += 1,
                Err(error) if cluster.is_none() => return Err(error),
                Err(_) => tracing::error!(event = "resource.billing.settle.failed", interval_id = %id),
            }
        }
        if missed > 0 {
            tracing::warn!(event = "resource.billing.rate_missing", count = missed);
        }
        Ok(if pending.len() as i64 == limit { pending.last().copied() } else { None })
    }
}
