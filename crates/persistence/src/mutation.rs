use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use contracts::platform::PagePosition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;
use crate::{Domain, PersistenceError, Sha256Digest};
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum MutationScope {
    User {
        issuer: String,
        client_id: String,
        subject: String,
    },
    Delegated {
        issuer: String,
        consumer_id: Uuid,
        tenant_id: String,
        subject_id: String,
    },
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationRequest<'a> {
    pub method: &'a str,
    pub route_template: &'a str,
    pub path_parameters: &'a Value,
    pub body: &'a Value,
    pub byte_sha256: Option<Sha256Digest>,
}
impl MutationRequest<'_> {
    pub fn digest(&self) -> Result<Sha256Digest, PersistenceError> {
        Sha256Digest::of_canonical(self)
            .map_err(|error| PersistenceError::Configuration(error.to_string()))
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MutationResponse {
    pub status: u16,
    pub body: Value,
}
#[derive(Debug)]
pub enum MutationDecision {
    Reserved,
    Replay(MutationResponse),
    Conflict,
}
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
pub fn encode_position(position: &PagePosition) -> Result<String, PersistenceError> {
    Ok(URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(position).map_err(|e| PersistenceError::Configuration(e.to_string()))?,
    ))
}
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
