//! Transactional scoped HTTP mutation receipts for the general platform.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use contracts::platform::PagePosition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Domain, PersistenceError, Sha256Digest};

/// Identity comes exclusively from verified JWTs and authorized consumer mapping.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum MutationScope {
    /// Ordinary caller, bound to the signed client ID as well as subject.
    User {
        /// Exact verified issuer.
        issuer: String,
        /// Signed OAuth client ID.
        client_id: String,
        /// Issuer-local signed subject.
        subject: String,
    },
    /// Explicitly authorized external delegation.
    Delegated {
        /// Exact verified issuer.
        issuer: String,
        /// Supervisor-authorized consumer binding.
        consumer_id: Uuid,
        /// Authorized tenant within that consumer.
        tenant_id: String,
        /// Authorized subject within that tenant.
        subject_id: String,
    },
}

/// Canonical HTTP request identity. Observation-only waitSeconds is not included.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationRequest<'a> {
    /// Uppercase HTTP method.
    pub method: &'a str,
    /// Catalog route template, never an untrusted raw path.
    pub route_template: &'a str,
    /// Path parameters keyed by their catalog names.
    pub path_parameters: &'a Value,
    /// JCS-compatible request JSON.
    pub body: &'a Value,
    /// Hash of streamed bytes for file writes.
    pub byte_sha256: Option<Sha256Digest>,
}
impl MutationRequest<'_> {
    /// Computes RFC 8785 JCS JSON identity with SHA-256.
    pub fn digest(&self) -> Result<Sha256Digest, PersistenceError> {
        Sha256Digest::of_canonical(self)
            .map_err(|error| PersistenceError::Configuration(error.to_string()))
    }
}

/// Original status and body, including an accepted 202 while work is running.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MutationResponse {
    /// HTTP response status.
    pub status: u16,
    /// Original response JSON.
    pub body: Value,
}

/// Reservation result; callers must commit only after storing the response.
#[derive(Debug)]
pub enum MutationDecision {
    /// New request in this transaction.
    Reserved,
    /// Exact replay, not a fresh operation.
    Replay(MutationResponse),
    /// Same scope/key, different request.
    Conflict,
}

/// Reserves a scope/operation/key, waiting only for a conflicting short transaction.
pub async fn reserve_mutation(
    tx: &mut Transaction<'_, Postgres>,
    domain: Domain,
    scope: &MutationScope,
    operation: &str,
    key: &str,
    digest: Sha256Digest,
) -> Result<MutationDecision, PersistenceError> {
    if key.is_empty()
        || key.len() > 128
        || key.chars().any(char::is_control)
        || operation.is_empty()
    {
        return Err(PersistenceError::Configuration(
            "invalid idempotency key or operation".into(),
        ));
    }
    let scope = Sha256Digest::of_canonical(scope)
        .map_err(|e| PersistenceError::Configuration(e.to_string()))?
        .to_string();
    let insert = format!(
        "INSERT INTO {}.mutation_receipts(scope,operation,idempotency_key,request_sha256) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        domain.schema()
    );
    if sqlx::query(sqlx::AssertSqlSafe(&*insert))
        .bind(&scope)
        .bind(operation)
        .bind(key)
        .bind(digest.to_string())
        .execute(&mut **tx)
        .await?
        .rows_affected()
        == 1
    {
        return Ok(MutationDecision::Reserved);
    }
    let select = format!(
        "SELECT request_sha256,response FROM {}.mutation_receipts WHERE scope=$1 AND operation=$2 AND idempotency_key=$3 FOR UPDATE",
        domain.schema()
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(&*select))
        .bind(&scope)
        .bind(operation)
        .bind(key)
        .fetch_one(&mut **tx)
        .await?;
    if row.try_get::<String, _>("request_sha256")? != digest.to_string() {
        return Ok(MutationDecision::Conflict);
    }
    let response: Option<Value> = row.try_get("response")?;
    let response = response.ok_or_else(|| {
        PersistenceError::IdentityMismatch("committed mutation lacks its response".into())
    })?;
    Ok(MutationDecision::Replay(
        serde_json::from_value(response)
            .map_err(|e| PersistenceError::IdentityMismatch(e.to_string()))?,
    ))
}

/// Stores response in the same transaction as business rows and the operation.
#[allow(clippy::too_many_arguments)]
pub async fn complete_mutation(
    tx: &mut Transaction<'_, Postgres>,
    domain: Domain,
    scope: &MutationScope,
    operation: &str,
    key: &str,
    object_id: Uuid,
    operation_id: Uuid,
    response: &MutationResponse,
) -> Result<(), PersistenceError> {
    let scope = Sha256Digest::of_canonical(scope)
        .map_err(|e| PersistenceError::Configuration(e.to_string()))?
        .to_string();
    let update = format!(
        "UPDATE {}.mutation_receipts SET response=$4,object_id=$5,operation_id=$6 WHERE scope=$1 AND operation=$2 AND idempotency_key=$3 AND response IS NULL",
        domain.schema()
    );
    let count = sqlx::query(sqlx::AssertSqlSafe(&*update))
        .bind(scope)
        .bind(operation)
        .bind(key)
        .bind(
            serde_json::to_value(response)
                .map_err(|e| PersistenceError::Configuration(e.to_string()))?,
        )
        .bind(object_id)
        .bind(operation_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if count != 1 {
        return Err(PersistenceError::IdentityMismatch(
            "mutation reservation missing".into(),
        ));
    }
    Ok(())
}

/// Encodes only the descending createdAt/id keyset position.
pub fn encode_position(position: &PagePosition) -> Result<String, PersistenceError> {
    Ok(URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(position).map_err(|e| PersistenceError::Configuration(e.to_string()))?,
    ))
}
/// Rejects malformed or noncanonical cursor data. Map to HTTP 400.
pub fn decode_position(value: &str) -> Result<PagePosition, PersistenceError> {
    let invalid = || PersistenceError::Configuration("invalid pagination cursor".into());
    if value.len() > 512 || value.is_empty() {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())?;
    let position: PagePosition = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if position.id.get_version_num() != 7 || encode_position(&position)? != value {
        return Err(invalid());
    }
    Ok(position)
}
