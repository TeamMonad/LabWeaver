//! Terms of use and personal-information notices; consent is per published version.
use crate::{
    Error, foundation::object_result, identity::Actor, mutations::ChangeResult, store,
    store::timestamp,
};
use contracts::{
    OperationId,
    platform::{
        AcceptPolicies, ConsentAccountStatus, ConsentState, CurrentPolicies, PolicyDocument,
        PolicyKind, PublishPolicy,
    },
};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};

fn kind(kind: PolicyKind) -> &'static str {
    match kind {
        PolicyKind::Terms => "terms",
        PolicyKind::Privacy => "privacy",
    }
}
fn document(row: &PgRow) -> Result<PolicyDocument, Error> {
    Ok(PolicyDocument {
        kind: serde_json::from_value(json!(row.try_get::<String, _>("kind")?))?,
        version: u32::try_from(row.try_get::<i32, _>("version")?)
            .map_err(|_| Error::invalid("Invalid stored policy version"))?,
        body: row.try_get("body")?,
        published_at: timestamp(row.try_get("published_at")?)?,
        published_by: row.try_get("published_by")?,
    })
}

pub(crate) async fn publish(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: PublishPolicy,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    store::require_admin(actor)?;
    if body.body.trim().is_empty() || body.body.chars().count() > 200_000 {
        return Err(Error::invalid(
            "Policy text must contain 1–200000 characters",
        ));
    }
    // Serialize publishers of the same kind so versions stay dense.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('platform.policy_documents:'||$1))")
        .bind(kind(body.kind))
        .execute(&mut **tx)
        .await?;
    let row = sqlx::query("INSERT INTO platform.policy_documents(kind,version,body,published_by) SELECT $1,COALESCE(max(version),0)+1,$2,$3 FROM platform.policy_documents WHERE kind=$1 RETURNING *")
        .bind(kind(body.kind)).bind(&body.body).bind(&actor.subject)
        .fetch_one(&mut **tx).await?;
    Ok(object_result(
        operation.as_uuid(),
        json!(document(&row)?),
        201,
    ))
}

async fn latest(pool: &PgPool) -> Result<(Option<PolicyDocument>, Option<PolicyDocument>), Error> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (kind) * FROM platform.policy_documents ORDER BY kind,version DESC",
    )
    .fetch_all(pool)
    .await?;
    let mut terms = None;
    let mut privacy = None;
    for row in &rows {
        let doc = document(row)?;
        match doc.kind {
            PolicyKind::Terms => terms = Some(doc),
            PolicyKind::Privacy => privacy = Some(doc),
        }
    }
    Ok((terms, privacy))
}

/// Consent of one subject to every currently published kind (true when none is
/// published) and its account standing (a subject without an account is active).
pub async fn consent(pool: &PgPool, issuer: &str, subject: &str) -> Result<ConsentState, Error> {
    let row = sqlx::query("WITH current AS (SELECT DISTINCT ON (kind) kind,version FROM platform.policy_documents ORDER BY kind,version DESC) SELECT (SELECT version FROM current WHERE kind='terms') AS terms,(SELECT version FROM current WHERE kind='privacy') AS privacy,NOT EXISTS(SELECT 1 FROM current c WHERE NOT EXISTS(SELECT 1 FROM platform.policy_acceptances a WHERE a.issuer=$1 AND a.subject=$2 AND a.kind=c.kind AND a.version=c.version)) AS accepted,EXISTS(SELECT 1 FROM platform.accounts a WHERE a.issuer=$1 AND a.subject=$2 AND a.status='disabled') AS disabled")
        .bind(issuer).bind(subject).fetch_one(pool).await?;
    let version = |name: &str| -> Result<Option<u32>, Error> {
        row.try_get::<Option<i32>, _>(name)?
            .map(|v| u32::try_from(v).map_err(|_| Error::invalid("Invalid stored policy version")))
            .transpose()
    };
    Ok(ConsentState {
        accepted: row.try_get("accepted")?,
        terms: version("terms")?,
        privacy: version("privacy")?,
        account_status: if row.try_get("disabled")? {
            ConsentAccountStatus::Disabled
        } else {
            ConsentAccountStatus::Active
        },
    })
}

pub async fn current(pool: &PgPool, actor: &Actor) -> Result<CurrentPolicies, Error> {
    let (terms, privacy) = latest(pool).await?;
    let consent = if actor.consumer_id.is_some() {
        // Applications accept the policies on behalf of their end users.
        ConsentState {
            accepted: true,
            terms: terms.as_ref().map(|d| d.version),
            privacy: privacy.as_ref().map(|d| d.version),
            account_status: ConsentAccountStatus::Active,
        }
    } else {
        consent(pool, &actor.issuer, &actor.subject).await?
    };
    Ok(CurrentPolicies {
        terms,
        privacy,
        consent,
    })
}

/// Accepting is naturally idempotent; every given version must be the current one.
pub async fn accept(
    pool: &PgPool,
    actor: &Actor,
    body: &AcceptPolicies,
) -> Result<ConsentState, Error> {
    actor.require_person()?;
    let state = consent(pool, &actor.issuer, &actor.subject).await?;
    let mut tx = pool.begin().await?;
    for (name, given, current) in [
        ("terms", body.terms, state.terms),
        ("privacy", body.privacy, state.privacy),
    ] {
        match (given, current) {
            (None, _) => {}
            (Some(given), Some(current)) if given == current => {
                sqlx::query("INSERT INTO platform.policy_acceptances(issuer,subject,kind,version) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
                    .bind(&actor.issuer).bind(&actor.subject).bind(name)
                    .bind(i32::try_from(given).map_err(|_| Error::invalid("Invalid version"))?)
                    .execute(&mut *tx).await?;
            }
            (Some(_), _) => {
                return Err(Error::conflict(format!(
                    "The {name} version is not the currently published one; reload and review it"
                )));
            }
        }
    }
    tx.commit().await?;
    consent(pool, &actor.issuer, &actor.subject).await
}

pub async fn list(pool: &PgPool, actor: &Actor) -> Result<Vec<PolicyDocument>, Error> {
    store::require_admin(actor)?;
    sqlx::query("SELECT * FROM platform.policy_documents ORDER BY kind,version DESC")
        .fetch_all(pool)
        .await?
        .iter()
        .map(document)
        .collect()
}
