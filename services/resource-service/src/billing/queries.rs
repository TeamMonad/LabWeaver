use super::{BillingError, BillingSettings, BillingStore, RateVersion};
use contracts::platform::{ListQuery, Page, PagePosition};
use persistence::mutation;
use serde_json::Value;
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum ProjectHistory {
    Entries,
    Usage,
    Charges,
}
impl BillingStore {
    /// Caller authorizes `project` on every request. Even an authorized pooled payer
    /// does not broaden a student's source-project slice through this function.
    pub async fn project_history(
        &self,
        project: Uuid,
        kind: ProjectHistory,
        query: &ListQuery,
    ) -> Result<Page<Value>, BillingError> {
        let limit = query.limit().map_err(|_| BillingError::Invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()
            .map_err(|_| BillingError::Invalid)?;
        let (table, filter, body) = match kind {
            ProjectHistory::Entries => (
                "resource.credit_entries",
                "source_project_id",
                "jsonb_build_object('id',id,'projectId',source_project_id,'billingProjectId',project_id,'operationId',operation_id,'chargeId',charge_id,'kind',kind,'amount',amount::text,'reason',reason,'reversesEntryId',reverses_entry_id,'createdAt',created_at)",
            ),
            ProjectHistory::Usage => (
                "resource.usage_intervals",
                "project_id",
                "jsonb_build_object('id',id,'resourceId',resource_id,'projectId',project_id,'billingProjectId',billing_project_id,'resourceUid',resource_uid,'incarnation',incarnation,'sequence',sequence::text,'meter',meter,'resourceClass',resource_class,'allocated',allocated::text,'quantity',quantity::text,'startsAt',starts_at,'endsAt',ends_at,'measurementStatus',measurement_status,'settled',settled,'createdAt',created_at)",
            ),
            ProjectHistory::Charges => (
                "resource.charges",
                "project_id",
                "jsonb_build_object('id',id,'intervalId',interval_id,'projectId',project_id,'billingProjectId',billing_project_id,'rateVersionId',rate_version_id,'amount',amount::text,'allocated',allocated::text,'startsAt',starts_at,'endsAt',ends_at,'createdAt',created_at)",
            ),
        };
        let sql = format!(
            "SELECT {body} AS body,created_at,id FROM {table} WHERE {filter}=$1 AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) ORDER BY created_at DESC,id DESC LIMIT $4"
        );
        let mut rows = sqlx::query(sqlx::AssertSqlSafe(&*sql))
            .bind(project)
            .bind(position.as_ref().map(|p| p.created_at.get()))
            .bind(position.as_ref().map(|p| p.id))
            .bind(i64::from(limit) + 1)
            .fetch_all(&self.pool)
            .await?;
        let more = rows.len() > usize::from(limit);
        if more {
            rows.pop();
        }
        let next_cursor = if more {
            rows.last()
                .map(|row| {
                    let at: OffsetDateTime = row.try_get("created_at")?;
                    let created_at =
                        contracts::UtcTimestamp::from_utc(at).map_err(|_| BillingError::Invalid)?;
                    mutation::encode_position(&PagePosition {
                        created_at,
                        id: row.try_get("id")?,
                    })
                    .map_err(BillingError::from)
                })
                .transpose()?
        } else {
            None
        };
        let items = rows
            .into_iter()
            .map(|row| row.try_get("body"))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(Page { items, next_cursor })
    }
    pub async fn rates(&self, query: &ListQuery) -> Result<Page<RateVersion>, BillingError> {
        let limit = query.limit().map_err(|_| BillingError::Invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()
            .map_err(|_| BillingError::Invalid)?;
        let mut rows=sqlx::query("SELECT *,credits_per_unit::text AS price FROM resource.rate_versions WHERE ($1::timestamptz IS NULL OR (created_at,id)<($1,$2)) ORDER BY created_at DESC,id DESC LIMIT $3").bind(position.as_ref().map(|p|p.created_at.get())).bind(position.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&self.pool).await?;
        let more = rows.len() > usize::from(limit);
        if more {
            rows.pop();
        }
        let next_cursor = if more {
            rows.last()
                .map(|row| {
                    let at: OffsetDateTime = row.try_get("created_at")?;
                    mutation::encode_position(&PagePosition {
                        created_at: contracts::UtcTimestamp::from_utc(at)
                            .map_err(|_| BillingError::Invalid)?,
                        id: row.try_get("id")?,
                    })
                    .map_err(BillingError::from)
                })
                .transpose()?
        } else {
            None
        };
        let items = rows
            .into_iter()
            .map(|r| {
                Ok(RateVersion {
                    id: r.try_get("id")?,
                    meter: r.try_get("meter")?,
                    resource_class: r.try_get("resource_class")?,
                    credits_per_unit: r.try_get("price")?,
                    unit: r.try_get("unit")?,
                    effective_from: r.try_get("effective_from")?,
                    effective_until: r.try_get("effective_until")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(Page { items, next_cursor })
    }
    pub async fn settings(&self) -> Result<Option<BillingSettings>, BillingError> {
        let row=sqlx::query("SELECT * FROM resource.billing_settings WHERE effective_from<=clock_timestamp() ORDER BY effective_from DESC,version DESC LIMIT 1").fetch_optional(&self.pool).await?;
        row.map(|r| {
            Ok(BillingSettings {
                version: r.try_get("version")?,
                billing_enabled: r.try_get("billing_enabled")?,
                effective_from: r.try_get("effective_from")?,
            })
        })
        .transpose()
    }
}
