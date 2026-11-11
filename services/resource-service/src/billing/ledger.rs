use super::{
    Account, BillingActor, BillingError, BillingStore, CreditOperation, complete, decimal,
    lock_account, reserve,
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

impl BillingStore {
    /// Caller must authorize this exact project; never replace it with its payer.
    pub async fn account(&self, project: Uuid) -> Result<Account, BillingError> {
        let row=sqlx::query("SELECT COALESCE(balance,0)::text AS balance,COALESCE(spent,0)::text AS spent,COALESCE(revision,1) AS revision FROM (SELECT $1::uuid AS project_id) p LEFT JOIN resource.credit_accounts a USING(project_id)").bind(project).fetch_one(&self.pool).await?;
        Ok(Account {
            project_id: project,
            balance: row.try_get("balance")?,
            spent: row.try_get("spent")?,
            revision: row.try_get("revision")?,
        })
    }

    pub async fn admin_operation(
        &self,
        actor: &BillingActor,
        key: &str,
        input: &CreditOperation,
    ) -> Result<Value, BillingError> {
        actor.admin()?;
        let body = serde_json::to_value(input)?;
        let route = "/api/v1/admin/credits/operations";
        let mut tx = self.pool.begin().await?;
        if let Some(replay) = reserve(&mut tx, actor, key, route, &body).await? {
            return Ok(replay);
        }
        let op = Uuid::now_v7();
        let (reason, kind, mut changes) = match input {
            CreditOperation::Grant {
                project_id,
                amount,
                reason,
            }
            | CreditOperation::Adjust {
                project_id,
                amount,
                reason,
            } => {
                decimal(amount)?;
                let valid: bool = sqlx::query_scalar(
                    "SELECT $1::text::numeric<>0 AND ($2 OR $1::text::numeric>0)",
                )
                .bind(amount)
                .bind(matches!(input, CreditOperation::Adjust { .. }))
                .fetch_one(&mut *tx)
                .await?;
                if !valid {
                    return Err(BillingError::Invalid);
                }
                (
                    reason,
                    if matches!(input, CreditOperation::Grant { .. }) {
                        "grant"
                    } else {
                        "adjust"
                    },
                    vec![Change {
                        project: *project_id,
                        source: *project_id,
                        amount: amount.clone(),
                        spent: "0".into(),
                        reverses: None,
                    }],
                )
            }
            CreditOperation::Transfer {
                project_id,
                destination_project_id,
                amount,
                reason,
            } => {
                decimal(amount)?;
                let positive: bool = sqlx::query_scalar("SELECT $1::text::numeric>0")
                    .bind(amount)
                    .fetch_one(&mut *tx)
                    .await?;
                if !positive || project_id == destination_project_id {
                    return Err(BillingError::Invalid);
                }
                (
                    reason,
                    "transfer",
                    vec![
                        Change {
                            project: *project_id,
                            source: *project_id,
                            amount: format!("-{amount}"),
                            spent: "0".into(),
                            reverses: None,
                        },
                        Change {
                            project: *destination_project_id,
                            source: *project_id,
                            amount: amount.clone(),
                            spent: "0".into(),
                            reverses: None,
                        },
                    ],
                )
            }
            CreditOperation::Reverse { entry_id, reason } => {
                let original: Uuid = sqlx::query_scalar(
                    "SELECT operation_id FROM resource.credit_entries WHERE id=$1",
                )
                .bind(entry_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(BillingError::NotFound)?;
                // Lock the mutable operation rather than asking UPDATE privileges on immutable entries.
                sqlx::query(
                    "SELECT operation_id FROM resource.operations WHERE operation_id=$1 FOR UPDATE",
                )
                .bind(original)
                .fetch_one(&mut *tx)
                .await?;
                let rows=sqlx::query("SELECT id,project_id,source_project_id,(-amount)::text AS amount,(-spent_delta)::text AS spent,reverses_entry_id FROM resource.credit_entries WHERE operation_id=$1 ORDER BY project_id").bind(original).fetch_all(&mut *tx).await?;
                let mut changes = Vec::with_capacity(rows.len());
                for row in rows {
                    let id: Uuid = row.try_get("id")?;
                    let reversed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.credit_entries WHERE reverses_entry_id=$1)").bind(id).fetch_one(&mut *tx).await?;
                    if reversed
                        || row
                            .try_get::<Option<Uuid>, _>("reverses_entry_id")?
                            .is_some()
                    {
                        return Err(BillingError::Conflict);
                    }
                    let project: Uuid = row.try_get("project_id")?;
                    changes.push(Change {
                        project,
                        source: row
                            .try_get::<Option<Uuid>, _>("source_project_id")?
                            .unwrap_or(project),
                        amount: row.try_get("amount")?,
                        spent: row.try_get("spent")?,
                        reverses: Some(id),
                    });
                }
                (reason, "reverse", changes)
            }
        };
        if reason.trim().is_empty() || reason.len() > 2000 {
            return Err(BillingError::Invalid);
        }
        changes.sort_unstable_by_key(|c| c.project);
        for change in &changes {
            lock_account(&mut tx, change.project).await?;
        }
        if let CreditOperation::Transfer {
            project_id, amount, ..
        } = input
        {
            let enough:bool=sqlx::query_scalar("SELECT balance >= $2::text::numeric FROM resource.credit_accounts WHERE project_id=$1").bind(project_id).bind(amount).fetch_one(&mut *tx).await?;
            if !enough {
                return Err(BillingError::InsufficientCredits);
            }
        }
        // FK is immediate, so the operation is recorded before its entries, in this transaction.
        let response = serde_json::json!({"operationId":op,"entryIds":changes.iter().map(|_|Uuid::now_v7()).collect::<Vec<_>>()});
        complete(&mut tx, actor, key, route, op, &response).await?;
        let ids: Vec<Uuid> = serde_json::from_value(response["entryIds"].clone())?;
        for (change, id) in changes.iter().zip(ids) {
            let balance:String=sqlx::query_scalar("UPDATE resource.credit_accounts SET balance=balance+$2::text::numeric,spent=spent+$3::text::numeric,revision=revision+1 WHERE project_id=$1 RETURNING balance::text").bind(change.project).bind(&change.amount).bind(&change.spent).fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO resource.credit_entries(id,project_id,source_project_id,operation_id,kind,amount,balance_after,reason,reverses_entry_id,actor,client_id,spent_delta) VALUES($1,$2,$3,$4,$5,$6::text::numeric,$7::text::numeric,$8,$9,$10,$11,$12::text::numeric)").bind(id).bind(change.project).bind(change.source).bind(op).bind(kind).bind(&change.amount).bind(balance).bind(reason).bind(change.reverses).bind(&actor.actor).bind(&actor.client_id).bind(&change.spent).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(response)
    }
}

struct Change {
    project: Uuid,
    source: Uuid,
    amount: String,
    spent: String,
    reverses: Option<Uuid>,
}
