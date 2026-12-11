use super::{
    BillingActor, BillingError, BillingStore, BindingClients, MeterAllocation, complete, reserve,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RateVersion {
    /// The HTTP body (`PublishRateVersion`) carries no id; the store owns the row
    /// identity so the published request shape deserializes unchanged.
    #[serde(default = "Uuid::now_v7")]
    pub id: Uuid,
    pub meter: String,
    pub resource_class: String,
    pub credits_per_unit: String,
    pub unit: String,
    #[serde(with = "time::serde::rfc3339")]
    pub effective_from: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub effective_until: Option<OffsetDateTime>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingSettings {
    pub version: i64,
    pub billing_enabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub effective_from: OffsetDateTime,
}
impl BillingStore {
    pub async fn seed_settings(
        &self,
        enabled: bool,
        at: OffsetDateTime,
    ) -> Result<(), BillingError> {
        if enabled {
            return Err(BillingError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resource.billing_settings(version,billing_enabled,effective_from) SELECT 1,false,$1 WHERE NOT EXISTS(SELECT 1 FROM resource.billing_settings)").bind(at).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn publish_rate(
        &self,
        actor: &BillingActor,
        key: &str,
        raw: &Value,
    ) -> Result<Value, BillingError> {
        actor.admin()?;
        let rate: RateVersion =
            serde_json::from_value(raw.clone()).map_err(|_| BillingError::Invalid)?;
        let meter = MeterAllocation {
            meter: rate.meter.clone(),
            resource_class: rate.resource_class.clone(),
            allocated: rate.credits_per_unit.clone(),
        };
        meter.validate()?;
        if rate.unit != rate.meter
            || rate
                .effective_until
                .is_some_and(|end| end <= rate.effective_from)
        {
            return Err(BillingError::Invalid);
        }
        let body = serde_json::to_value(&rate)?;
        let route = "/api/v1/admin/rates";
        let mut tx = self.pool.begin().await?;
        if let Some(replay) = reserve(&mut tx, actor, key, route, raw).await? {
            return Ok(replay);
        }
        sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        // A missing rate can be supplied, but a price which already applied
        // to measured usage cannot be changed, even during a settlement lag.
        // Usage while billing was off must not prevent the first publication.
        let invalid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM resource.rate_versions \
               WHERE meter=$1 AND resource_class=$2 AND effective_from>=$3) \
             OR EXISTS(SELECT 1 FROM resource.usage_intervals u \
               WHERE u.meter=$1 AND u.resource_class=$2 AND u.ends_at>$3 \
               AND u.measurement_status='known' AND EXISTS(SELECT 1 FROM resource.billing_slices(u.id) s \
                 WHERE s.enabled AND s.rate_id IS NOT NULL AND s.ends_at>$3))",
        )
        .bind(&rate.meter)
        .bind(&rate.resource_class)
        .bind(rate.effective_from)
        .fetch_one(&mut *tx)
        .await?;
        if invalid {
            return Err(BillingError::Conflict);
        }
        sqlx::query("INSERT INTO resource.rate_versions(id,meter,resource_class,credits_per_unit,unit,effective_from,effective_until) VALUES($1,$2,$3,$4::text::numeric,$5,$6,$7)").bind(rate.id).bind(&rate.meter).bind(&rate.resource_class).bind(&rate.credits_per_unit).bind(&rate.unit).bind(rate.effective_from).bind(rate.effective_until).execute(&mut *tx).await?;
        complete(&mut tx, actor, key, route, Uuid::now_v7(), &body).await?;
        tx.commit().await?;
        Ok(body)
    }
    pub async fn configure(
        &self,
        actor: &BillingActor,
        key: &str,
        raw: &Value,
        clients: &BindingClients,
    ) -> Result<Value, BillingError> {
        actor.admin()?;
        let mut setting: BillingSettings =
            serde_json::from_value(raw.clone()).map_err(|_| BillingError::Invalid)?;
        let route = "/api/v1/admin/billing-settings";
        let mut probe = self.pool.begin().await?;
        let replay = reserve(&mut probe, actor, key, route, raw).await?;
        probe.rollback().await?;
        if let Some(replay) = replay {
            return Ok(replay);
        }
        let bindings = if setting.billing_enabled {
            clients.bindings().await?
        } else {
            Vec::new()
        };
        let mut tx = self.pool.begin().await?;
        if let Some(replay) = reserve(&mut tx, actor, key, route, raw).await? {
            return Ok(replay);
        }
        sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        // The admin picker is minute-precision. "Now" takes effect no
        // earlier than publication, never at the beginning of that minute.
        let (next, effective): (i64, OffsetDateTime) = sqlx::query_as(
            "SELECT COALESCE(max(version),0)+1, \
             greatest($1::timestamptz,clock_timestamp())::timestamptz(3) FROM resource.billing_settings",
        )
        .bind(setting.effective_from)
        .fetch_one(&mut *tx)
        .await?;
        if setting.version != next {
            return Err(BillingError::Conflict);
        }
        setting.effective_from = effective;
        let body = serde_json::to_value(&setting)?;
        if setting.billing_enabled {
            let mut missing = Vec::new();
            // Match the administration checklist. Unrelated, unfunded or
            // disabled consumers must not veto billing for a funded pool.
            // Their own create/start requests still face the payer gate.
            let (root, bound, funded): (bool, bool, bool) = sqlx::query_as(
                "SELECT EXISTS(SELECT 1 FROM resource.pools WHERE kind='platform' \
                     AND (cpu<>'0' OR memory<>'0' OR storage_gib>0 OR gpu<>'0' OR vm_count>0)), \
                 EXISTS(SELECT 1 FROM resource.pools WHERE credits_account_project_id IS NOT NULL), \
                 EXISTS(SELECT 1 FROM resource.pools p JOIN resource.credit_accounts a \
                     ON a.project_id=p.credits_account_project_id WHERE a.balance>0)",
            )
            .fetch_one(&mut *tx)
            .await?;
            if !root {
                missing.push("root_pool".into());
            }
            if !funded {
                missing.push("funded_account".into());
            }
            let courses = bindings.iter().filter(|b| b.enabled && matches!(
                b.source_kind, contracts::platform::BillingBindingKind::Course
            )).map(|b| (b.source_id, b.billing_project_id)).collect::<std::collections::BTreeMap<_, _>>();
            let course_pools: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
                "SELECT owner_id,credits_account_project_id FROM resource.pools WHERE kind='course' AND owner_id IS NOT NULL",
            )
            .fetch_all(&mut *tx)
            .await?;
            if !bound || course_pools.iter().any(|(id, payer)| {
                courses.get(id).is_some_and(|expected| Some(expected) != payer.as_ref())
            }) {
                missing.push("payer_bindings".into());
            }
            let unpriced: Vec<String> = sqlx::query_scalar(
                "WITH required(meter,class) AS (VALUES \
                    ('vcpu_hour','container'),('gib_memory_hour','container'),('gib_storage_hour','volume'), \
                    ('vcpu_hour','vm'),('gib_memory_hour','vm'),('vcpu_hour','task'),('gib_memory_hour','task') \
                  UNION SELECT a->>'meter',a->>'resourceClass' FROM resource.billing_observations o \
                    CROSS JOIN LATERAL jsonb_array_elements(o.allocation) a \
                    WHERE o.allocation<>'[]'::jsonb AND a->>'meter'='gpu_hour') \
                 SELECT meter || '/' || class FROM required \
                 WHERE resource.billing_rate_id(meter,class,$1) IS NULL ORDER BY 1",
            )
            .bind(effective)
            .fetch_all(&mut *tx)
            .await?;
            if !unpriced.is_empty() {
                missing.push(format!("valid_rates: {}", unpriced.join(", ")));
            }
            if !missing.is_empty() {
                return Err(BillingError::EnablePrerequisites(missing));
            }
        }
        sqlx::query("INSERT INTO resource.billing_settings(version,billing_enabled,effective_from) VALUES($1,$2,$3)").bind(setting.version).bind(setting.billing_enabled).bind(setting.effective_from).execute(&mut *tx).await?;
        complete(&mut tx, actor, key, route, Uuid::now_v7(), &body).await?;
        tx.commit().await?;
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::RateVersion;

    /// `publish_rate` receives exactly what the HTTP handler serializes from
    /// `PublishRateVersion`: the same body without an id. Before the store gave the
    /// id a serde default this deserialization failed and every publish answered
    /// "The Credits operation is not valid".
    #[test]
    fn the_http_publish_body_deserializes_with_a_generated_id() {
        let body = contracts::resource::PublishRateVersion {
            meter: "vcpu_hour".into(),
            resource_class: "container".into(),
            credits_per_unit: "2.000000".into(),
            unit: "vcpu_hour".into(),
            effective_from: contracts::UtcTimestamp::from_utc(
                time::OffsetDateTime::UNIX_EPOCH,
            )
            .unwrap_or_else(|error| panic!("{error}")),
            effective_until: None,
        };
        let value = serde_json::to_value(&body).unwrap_or_else(|error| panic!("{error}"));
        let rate: RateVersion =
            serde_json::from_value(value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(rate.meter, "vcpu_hour");
        assert_eq!(rate.id.get_version_num(), 7);
    }
}
