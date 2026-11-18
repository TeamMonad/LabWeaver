//! Access-owned encrypted session and one-use handoff persistence.
use crate::Error;
use auth::{EncryptedValue, KeyRing, OidcTransaction, provider::BrowserTokens};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

#[must_use]
pub fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
pub fn random() -> Result<String, Error> {
    auth::CsrfToken::generate()
        .map(|v| v.expose().to_owned())
        .map_err(|_| Error::unavailable())
}
#[must_use]
pub fn actor_id(issuer: &str, subject: &str) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(issuer);
    hash.update([0]);
    hash.update(subject);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    bytes[6] = (bytes[6] & 15) | 0x80;
    bytes[8] = (bytes[8] & 63) | 0x80;
    Uuid::from_bytes(bytes)
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Secrets {
    pub tokens: BrowserTokens,
    pub csrf: String,
    pub logout_hint: String,
}
#[derive(Clone)]
pub struct Session {
    pub id: Uuid,
    pub actor_id: Uuid,
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub expires_at: OffsetDateTime,
    pub secrets: Secrets,
    ciphertext: Vec<u8>,
}
fn encrypt<T: Serialize>(keys: &KeyRing, id: Uuid, value: &T) -> Result<EncryptedValue, Error> {
    keys.encrypt(
        &serde_json::to_vec(value).map_err(|_| Error::unavailable())?,
        id.as_bytes(),
    )
    .map_err(|_| Error::unavailable())
}
fn decrypt<T: serde::de::DeserializeOwned>(
    keys: &KeyRing,
    id: Uuid,
    payload: Vec<u8>,
    key_id: String,
) -> Result<T, Error> {
    let bytes = keys
        .decrypt(&EncryptedValue { payload, key_id }, id.as_bytes())
        .map_err(|_| Error::unavailable())?;
    serde_json::from_slice(&bytes).map_err(|_| Error::unavailable())
}
pub async fn save_transaction(
    pool: &PgPool,
    keys: &KeyRing,
    transaction: &OidcTransaction,
) -> Result<(), Error> {
    let id = Uuid::now_v7();
    let encrypted = encrypt(keys, id, transaction)?;
    sqlx::query("INSERT INTO access.oidc_transactions(id,state_sha256,browser_sha256,encrypted_payload,encryption_key_id,expires_at) VALUES($1,$2,$3,$4,$5,now()+interval '5 minutes')")
        .bind(id).bind(digest(&transaction.state)).bind(digest(&transaction.browser_binding)).bind(encrypted.payload).bind(encrypted.key_id).execute(pool).await?;
    Ok(())
}
pub async fn consume_transaction(
    pool: &PgPool,
    keys: &KeyRing,
    state: &str,
    browser: &str,
) -> Result<OidcTransaction, Error> {
    let row = sqlx::query("DELETE FROM access.oidc_transactions WHERE state_sha256=$1 AND browser_sha256=$2 AND expires_at>now() RETURNING id,encrypted_payload,encryption_key_id")
        .bind(digest(state)).bind(digest(browser)).fetch_optional(pool).await?.ok_or_else(Error::unauthenticated)?;
    let transaction: OidcTransaction = decrypt(
        keys,
        row.get("id"),
        row.get("encrypted_payload"),
        row.get("encryption_key_id"),
    )?;
    transaction
        .verify_state(Some(state))
        .map_err(|_| Error::unauthenticated())?;
    transaction
        .verify_browser_binding(browser)
        .map_err(|_| Error::unauthenticated())?;
    Ok(transaction)
}
pub struct NewSession<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub client: &'a str,
    pub sid: Option<&'a str>,
    pub ttl: u32,
    pub idle: u32,
    pub secrets: Secrets,
}
pub async fn create_session(
    pool: &PgPool,
    keys: &KeyRing,
    input: NewSession<'_>,
) -> Result<String, Error> {
    let id = Uuid::now_v7();
    let secret = random()?;
    let encrypted = encrypt(keys, id, &input.secrets)?;
    sqlx::query("INSERT INTO access.browser_sessions(id,session_sha256,issuer,subject_id,client_id,actor_id,provider_session_id,encrypted_tokens,encryption_key_id,csrf_sha256,expires_at,idle_expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now()+make_interval(secs=>$11),now()+make_interval(secs=>$12))")
        .bind(id).bind(digest(&secret)).bind(input.issuer).bind(input.subject).bind(input.client).bind(actor_id(input.issuer,input.subject)).bind(input.sid.map(digest)).bind(encrypted.payload).bind(encrypted.key_id).bind(digest(&input.secrets.csrf)).bind(f64::from(input.ttl)).bind(f64::from(input.idle)).execute(pool).await?;
    Ok(secret)
}
pub async fn load_session(
    pool: &PgPool,
    keys: &KeyRing,
    secret: &str,
    idle: u32,
) -> Result<Session, Error> {
    let row = sqlx::query("UPDATE access.browser_sessions SET idle_expires_at=LEAST(expires_at,now()+make_interval(secs=>$2)) WHERE session_sha256=$1 AND revoked_at IS NULL AND expires_at>now() AND idle_expires_at>now() RETURNING *")
        .bind(digest(secret)).bind(f64::from(idle)).fetch_optional(pool).await?.ok_or_else(Error::unauthenticated)?;
    Ok(Session {
        id: row.get("id"),
        actor_id: row.get("actor_id"),
        issuer: row.get("issuer"),
        subject: row.get("subject_id"),
        client_id: row.get("client_id"),
        expires_at: row.get("expires_at"),
        secrets: decrypt(
            keys,
            row.get("id"),
            row.get("encrypted_tokens"),
            row.get("encryption_key_id"),
        )?,
        ciphertext: row.get("encrypted_tokens"),
    })
}
pub async fn revoke(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE access.browser_sessions SET revoked_at=now() WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}
pub async fn save_tokens(pool: &PgPool, keys: &KeyRing, session: &Session) -> Result<(), Error> {
    let encrypted = encrypt(keys, session.id, &session.secrets)?;
    sqlx::query("UPDATE access.browser_sessions SET encrypted_tokens=$2,encryption_key_id=$3,refresh_until=NULL WHERE id=$1 AND revoked_at IS NULL")
        .bind(session.id).bind(encrypted.payload).bind(encrypted.key_id).execute(pool).await?;
    Ok(())
}
pub async fn claim_refresh(pool: &PgPool, session: &Session) -> Result<bool, Error> {
    Ok(sqlx::query("UPDATE access.browser_sessions SET refresh_until=now()+interval '20 seconds' WHERE id=$1 AND encrypted_tokens=$2 AND revoked_at IS NULL AND (refresh_until IS NULL OR refresh_until<now())").bind(session.id).bind(&session.ciphertext).execute(pool).await?.rows_affected()==1)
}
/// Drops a refresh claim after a transient provider failure so the next request may retry.
pub async fn release_refresh(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE access.browser_sessions SET refresh_until=NULL WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}
#[derive(Serialize, Deserialize)]
pub struct TicketCredentials {
    pub token: String,
    pub tenant: Option<String>,
    pub delegated_subject: Option<String>,
}
impl TicketCredentials {
    pub fn new(token: String, headers: &http::HeaderMap) -> Result<Self, Error> {
        let value = |name| -> Result<Option<String>, Error> {
            if headers.get_all(name).iter().count() > 1 {
                return Err(Error::invalid());
            }
            headers
                .get(name)
                .map(|v| v.to_str().map(str::to_owned).map_err(|_| Error::invalid()))
                .transpose()
        };
        Ok(Self {
            token,
            tenant: value(auth::caller::TENANT)?,
            delegated_subject: value(auth::caller::SUBJECT)?,
        })
    }
    pub fn headers(&self) -> Result<http::HeaderMap, Error> {
        let mut headers = http::HeaderMap::new();
        for (name, value) in [
            (auth::caller::TENANT, &self.tenant),
            (auth::caller::SUBJECT, &self.delegated_subject),
        ] {
            if let Some(value) = value {
                headers.insert(name, value.parse().map_err(|_| Error::invalid())?);
            }
        }
        Ok(headers)
    }
}
#[allow(
    clippy::too_many_arguments,
    reason = "one persisted endpoint fact with verified caller binding"
)]
pub async fn issue_ticket(
    pool: &PgPool,
    keys: &KeyRing,
    endpoint: Uuid,
    session: Option<Uuid>,
    issuer: &str,
    subject: &str,
    client: &str,
    credentials: &TicketCredentials,
) -> Result<String, Error> {
    let id = Uuid::now_v7();
    let secret = random()?;
    let encrypted = encrypt(keys, id, credentials)?;
    sqlx::query("INSERT INTO access.endpoint_handoffs(id,session_id,endpoint_id,secret_sha256,expires_at,issuer,subject_id,client_id,encrypted_caller,encryption_key_id) VALUES($1,$2,$3,$4,now()+interval '30 seconds',$5,$6,$7,$8,$9)")
        .bind(id).bind(session).bind(endpoint).bind(digest(&secret)).bind(issuer).bind(subject).bind(client).bind(encrypted.payload).bind(encrypted.key_id).execute(pool).await?;
    Ok(secret)
}
pub struct Ticket {
    pub credentials: TicketCredentials,
    pub session_id: Option<Uuid>,
    pub issuer: String,
    pub subject: String,
    pub client: String,
}
pub async fn consume_ticket(
    pool: &PgPool,
    keys: &KeyRing,
    endpoint: Uuid,
    secret: &str,
) -> Result<Ticket, Error> {
    let row=sqlx::query("UPDATE access.endpoint_handoffs SET consumed_at=now() WHERE endpoint_id=$1 AND secret_sha256=$2 AND expires_at>now() AND consumed_at IS NULL RETURNING id,encrypted_caller,encryption_key_id,session_id,issuer,subject_id,client_id")
        .bind(endpoint).bind(digest(secret)).fetch_optional(pool).await?.ok_or_else(Error::unauthenticated)?;
    Ok(Ticket {
        credentials: decrypt(
            keys,
            row.get("id"),
            row.get("encrypted_caller"),
            row.get("encryption_key_id"),
        )?,
        session_id: row.get("session_id"),
        issuer: row.get("issuer"),
        subject: row.get("subject_id"),
        client: row.get("client_id"),
    })
}

pub async fn cleanup(pool: &PgPool) -> Result<(), Error> {
    sqlx::query("DELETE FROM access.oidc_transactions WHERE expires_at<now()")
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM access.endpoint_handoffs WHERE expires_at<now()-interval '5 minutes'")
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM access.connection_sessions WHERE closed_at<now()-interval '7 days'")
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM access.browser_sessions b WHERE COALESCE(b.revoked_at,b.expires_at)<now()-interval '7 days' AND NOT EXISTS(SELECT 1 FROM access.endpoint_handoffs h WHERE h.session_id=b.id) AND NOT EXISTS(SELECT 1 FROM access.connection_sessions c WHERE c.session_id=b.id)").execute(pool).await?;
    Ok(())
}
