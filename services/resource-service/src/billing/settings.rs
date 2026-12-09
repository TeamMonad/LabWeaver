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
        let invalid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.rate_versions WHERE meter=$1 AND resource_class=$2 AND effective_from>=$3) OR EXISTS(SELECT 1 FROM resource.usage_intervals WHERE meter=$1 AND resource_class=$2 AND settled AND ends_at>$3)").bind(&rate.meter).bind(&rate.resource_class).bind(rate.effective_from).fetch_one(&mut *tx).await?;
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
        let setting: BillingSettings =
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
        let body = serde_json::to_value(&setting)?;
        let mut tx = self.pool.begin().await?;
        if let Some(replay) = reserve(&mut tx, actor, key, route, raw).await? {
            return Ok(replay);
        }
        sqlx::query("SELECT id FROM resource.billing_configuration_lock FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        let valid:bool=sqlx::query_scalar("SELECT $1=COALESCE(max(version),0)+1 AND $2>=clock_timestamp() FROM resource.billing_settings").bind(setting.version).bind(setting.effective_from).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(BillingError::Conflict);
        }
        if setting.billing_enabled {
            let mut missing = Vec::new();
            let funded: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM resource.credit_accounts WHERE balance>0)",
            )
            .fetch_one(&mut *tx)
            .await?;
            if !funded {
                missing.push("funded_account".into());
            }
            let rates:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM (VALUES ('vcpu_hour','container'),('gib_memory_hour','container'),('gib_storage_hour','volume'),('vcpu_hour','vm'),('gib_memory_hour','vm'),('vcpu_hour','task'),('gib_memory_hour','task')) AS required(meter,class) WHERE resource.billing_rate_id(required.meter,required.class,$1) IS NULL) AND NOT EXISTS(SELECT 1 FROM resource.billing_observations o CROSS JOIN LATERAL jsonb_array_elements(o.allocation) a WHERE resource.billing_rate_id(a->>'meter',a->>'resourceClass',$1) IS NULL)").bind(setting.effective_from).fetch_one(&mut *tx).await?;
            if !rates {
                missing.push("valid_rates".into());
            }
            if bindings.is_empty() {
                missing.push("payer_bindings".into());
            }
            let payers = bindings
                .iter()
                .map(|b| b.billing_project_id)
                .collect::<std::collections::BTreeSet<_>>();
            for payer in payers {
                let funded:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.credit_accounts WHERE project_id=$1 AND balance>0)").bind(payer).fetch_one(&mut *tx).await?;
                if !funded {
                    missing.push(format!("funded_payer:{payer}"));
                }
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
