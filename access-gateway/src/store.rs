//! Access-owned encrypted session, personal token and one-use handoff persistence.
use crate::Error;
use auth::{EncryptedValue, KeyRing, OidcTransaction, provider::BrowserTokens};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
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
        .map_err(|_| crate::unavailable())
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
        &serde_json::to_vec(value).map_err(|_| crate::unavailable())?,
        id.as_bytes(),
    )
    .map_err(|_| crate::unavailable())
}
fn decrypt<T: serde::de::DeserializeOwned>(
    keys: &KeyRing,
    id: Uuid,
    payload: Vec<u8>,
    key_id: String,
) -> Result<T, Error> {
    let bytes = keys
        .decrypt(&EncryptedValue { payload, key_id }, id.as_bytes())
        .map_err(|_| crate::unavailable())?;
    serde_json::from_slice(&bytes).map_err(|_| crate::unavailable())
}
/// Field-bound associated data: a ciphertext cannot be moved to another row or column.
fn field(id: Uuid, name: &str) -> Vec<u8> {
    [id.as_bytes(), name.as_bytes()].concat()
}
fn seal(keys: &KeyRing, id: Uuid, name: &str, secret: &str) -> Result<EncryptedValue, Error> {
    keys.encrypt(secret.as_bytes(), &field(id, name))
        .map_err(|_| crate::unavailable())
}
fn open(
    keys: &KeyRing,
    id: Uuid,
    name: &str,
    payload: Vec<u8>,
    key_id: String,
) -> Result<String, Error> {
    String::from_utf8(
        keys.decrypt(&EncryptedValue { payload, key_id }, &field(id, name))
            .map_err(|_| crate::unavailable())?,
    )
    .map_err(|_| crate::unavailable())
}
/// Payload of one persisted OIDC authorization-code transaction. `PURPOSE` keeps a
/// browser login and a personal-token grant from completing each other.
pub trait Transaction: Serialize + DeserializeOwned {
    const PURPOSE: &'static str;
    fn oidc(&self) -> &OidcTransaction;
}
impl Transaction for OidcTransaction {
    const PURPOSE: &'static str = "login";
    fn oidc(&self) -> &OidcTransaction {
        self
    }
}
pub async fn save_transaction<T: Transaction>(
    pool: &PgPool,
    keys: &KeyRing,
    transaction: &T,
) -> Result<(), Error> {
    let id = Uuid::now_v7();
    let encrypted = encrypt(keys, id, transaction)?;
    let oidc = transaction.oidc();
    sqlx::query("INSERT INTO access.oidc_transactions(id,state_sha256,browser_sha256,encrypted_payload,encryption_key_id,expires_at,purpose) VALUES($1,$2,$3,$4,$5,now()+interval '5 minutes',$6)")
        .bind(id).bind(digest(&oidc.state)).bind(digest(&oidc.browser_binding)).bind(encrypted.payload).bind(encrypted.key_id).bind(T::PURPOSE).execute(pool).await?;
    Ok(())
}
pub async fn consume_transaction<T: Transaction>(
    pool: &PgPool,
    keys: &KeyRing,
    state: &str,
    browser: &str,
) -> Result<T, Error> {
    let row = sqlx::query("DELETE FROM access.oidc_transactions WHERE state_sha256=$1 AND browser_sha256=$2 AND purpose=$3 AND expires_at>now() RETURNING id,encrypted_payload,encryption_key_id")
        .bind(digest(state)).bind(digest(browser)).bind(T::PURPOSE).fetch_optional(pool).await?.ok_or_else(Error::unauthenticated)?;
    let transaction: T = decrypt(
        keys,
        row.get("id"),
        row.get("encrypted_payload"),
        row.get("encryption_key_id"),
    )?;
    transaction
        .oidc()
        .verify_state(Some(state))
        .map_err(|_| Error::unauthenticated())?;
    transaction
        .oidc()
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
/// Issuer, subject and client of a browser session row that is no longer live, looked up
/// by the presented secret. Revoking a session ends its credentials but keeps this
/// association, so the gateway can still name the account behind an ended session and
/// keep answering `account_disabled` while that account stays disabled. A secret that
/// never had a row answers `None`.
pub async fn ended_session(
    pool: &PgPool,
    secret: &str,
) -> Result<Option<(String, String, String)>, Error> {
    Ok(sqlx::query(
        "SELECT issuer,subject_id,client_id FROM access.browser_sessions WHERE session_sha256=$1",
    )
    .bind(digest(secret))
    .fetch_optional(pool)
    .await?
    .map(|row| {
        (
            row.get("issuer"),
            row.get("subject_id"),
            row.get("client_id"),
        )
    }))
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
/// Whether Supervisor has disabled the account, read from its `platform.disabled_accounts`
/// view on every check: the disable commits there before the command is accepted, so
/// every replica refuses the account at once. Fails closed: a database error is 503.
pub async fn account_disabled(pool: &PgPool, issuer: &str, subject: &str) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM platform.disabled_accounts WHERE issuer=$1 AND subject=$2)",
    )
    .bind(issuer)
    .bind(subject)
    .fetch_one(pool)
    .await
    .map_err(|_| {
        tracing::warn!(event = "gateway.account_status.check_failed");
        crate::unavailable()
    })
}
/// A personal access token row found by the SHA-256 of a presented `lwpat_` secret.
pub struct PersonalTokenUse {
    pub id: Uuid,
    pub issuer: String,
    pub subject: String,
    pub revoked: bool,
    pub expired: bool,
    /// Offline refresh credential; `None` once revoked at the provider.
    pub refresh: Option<String>,
}
pub struct NewPersonalToken<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub name: &'a str,
    pub days: u32,
    pub refresh: &'a str,
    /// The `lwpat_` secret: stored as SHA-256 plus a 10 minute one-time reveal ciphertext.
    pub secret: &'a str,
}
pub async fn create_personal_token(
    pool: &PgPool,
    keys: &KeyRing,
    input: NewPersonalToken<'_>,
) -> Result<Uuid, Error> {
    let id = Uuid::now_v7();
    let refresh = seal(keys, id, "refresh", input.refresh)?;
    let reveal = seal(keys, id, "reveal", input.secret)?;
    if refresh.key_id != reveal.key_id {
        return Err(crate::unavailable());
    }
    sqlx::query("INSERT INTO access.personal_tokens(id,issuer,subject,name,token_sha256,encrypted_refresh,key_id,encrypted_reveal,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,now()+make_interval(days=>$9))")
        .bind(id).bind(input.issuer).bind(input.subject).bind(input.name).bind(digest(input.secret)).bind(refresh.payload).bind(refresh.key_id).bind(reveal.payload)
        .bind(i32::try_from(input.days).map_err(|_| crate::invalid())?).execute(pool).await?;
    Ok(id)
}
pub async fn active_personal_tokens(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
) -> Result<i64, Error> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM access.personal_tokens WHERE issuer=$1 AND subject=$2 AND revoked_at IS NULL AND expires_at>now()")
        .bind(issuer).bind(subject).fetch_one(pool).await?)
}
/// Returns the secret once, within 10 minutes of creation, to its owner only.
pub async fn reveal_personal_token(
    pool: &PgPool,
    keys: &KeyRing,
    id: Uuid,
    issuer: &str,
    subject: &str,
) -> Result<String, Error> {
    let row = sqlx::query("WITH t AS (SELECT id,encrypted_reveal,key_id FROM access.personal_tokens WHERE id=$1 AND issuer=$2 AND subject=$3 AND encrypted_reveal IS NOT NULL AND revoked_at IS NULL AND created_at>now()-interval '10 minutes' FOR UPDATE) UPDATE access.personal_tokens p SET encrypted_reveal=NULL FROM t WHERE p.id=t.id RETURNING t.encrypted_reveal,t.key_id")
        .bind(id).bind(issuer).bind(subject).fetch_optional(pool).await?
        .ok_or_else(Error::not_found)?;
    open(
        keys,
        id,
        "reveal",
        row.get("encrypted_reveal"),
        row.get("key_id"),
    )
}
/// Looks a presented secret up by digest; a usable token's `last_used_at` advances at most once a minute.
pub async fn personal_token(
    pool: &PgPool,
    keys: &KeyRing,
    secret: &str,
) -> Result<Option<PersonalTokenUse>, Error> {
    let Some(row) = sqlx::query("WITH t AS (SELECT id,issuer,subject,encrypted_refresh,key_id,revoked_at IS NOT NULL AS revoked,expires_at<=now() AS expired FROM access.personal_tokens WHERE token_sha256=$1), u AS (UPDATE access.personal_tokens p SET last_used_at=now() FROM t WHERE p.id=t.id AND NOT t.revoked AND NOT t.expired AND (p.last_used_at IS NULL OR p.last_used_at<now()-interval '1 minute')) SELECT * FROM t")
        .bind(digest(secret)).fetch_optional(pool).await? else {
        return Ok(None);
    };
    let id: Uuid = row.get("id");
    let refresh = match (
        row.get::<Option<Vec<u8>>, _>("encrypted_refresh"),
        row.get::<Option<String>, _>("key_id"),
    ) {
        (Some(payload), Some(key_id)) => Some(open(keys, id, "refresh", payload, key_id)?),
        _ => None,
    };
    Ok(Some(PersonalTokenUse {
        id,
        issuer: row.get("issuer"),
        subject: row.get("subject"),
        revoked: row.get("revoked"),
        expired: row.get("expired"),
        refresh,
    }))
}
/// Stores a rotated refresh credential of a live token.
pub async fn save_personal_refresh(
    pool: &PgPool,
    keys: &KeyRing,
    id: Uuid,
    refresh: &str,
) -> Result<(), Error> {
    let sealed = seal(keys, id, "refresh", refresh)?;
    sqlx::query("UPDATE access.personal_tokens SET encrypted_refresh=$2,key_id=$3,encrypted_reveal=NULL WHERE id=$1 AND encrypted_refresh IS NOT NULL AND revoked_at IS NULL")
        .bind(id).bind(sealed.payload).bind(sealed.key_id).execute(pool).await?;
    Ok(())
}
/// Refuses the token from now on; the provider credential stays until it is revoked there.
pub async fn revoke_personal_token(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE access.personal_tokens SET revoked_at=COALESCE(revoked_at,now()),encrypted_reveal=NULL WHERE id=$1")
        .bind(id).execute(pool).await?;
    Ok(())
}
/// Owner revocation: `None` if the caller owns no such token, else its pending refresh credential.
pub async fn revoke_owned_personal_token(
    pool: &PgPool,
    keys: &KeyRing,
    id: Uuid,
    issuer: &str,
    subject: &str,
) -> Result<Option<Option<String>>, Error> {
    let Some(row) = sqlx::query("UPDATE access.personal_tokens SET revoked_at=COALESCE(revoked_at,now()),encrypted_reveal=NULL WHERE id=$1 AND issuer=$2 AND subject=$3 RETURNING encrypted_refresh,key_id")
        .bind(id).bind(issuer).bind(subject).fetch_optional(pool).await? else {
        return Ok(None);
    };
    Ok(Some(
        match (
            row.get::<Option<Vec<u8>>, _>("encrypted_refresh"),
            row.get::<Option<String>, _>("key_id"),
        ) {
            (Some(payload), Some(key_id)) => Some(open(keys, id, "refresh", payload, key_id)?),
            _ => None,
        },
    ))
}
/// The provider revoked the credential: drop every remaining ciphertext of the token.
pub async fn forget_personal_refresh(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE access.personal_tokens SET revoked_at=COALESCE(revoked_at,now()),encrypted_refresh=NULL,key_id=NULL,encrypted_reveal=NULL WHERE id=$1")
        .bind(id).execute(pool).await?;
    Ok(())
}
/// Revoked or expired tokens whose provider credential still has to be revoked.
pub async fn pending_provider_revocations(
    pool: &PgPool,
    keys: &KeyRing,
) -> Result<Vec<(Uuid, String)>, Error> {
    sqlx::query("SELECT id,encrypted_refresh,key_id FROM access.personal_tokens WHERE encrypted_refresh IS NOT NULL AND (revoked_at IS NOT NULL OR expires_at<=now()) ORDER BY expires_at LIMIT 50")
        .fetch_all(pool).await?
        .into_iter()
        .map(|row| {
            let id: Uuid = row.get("id");
            Ok((id, open(keys, id, "refresh", row.get("encrypted_refresh"), row.get("key_id"))?))
        })
        .collect()
}
pub async fn list_personal_tokens(
    pool: &PgPool,
    issuer: &str,
    subject: &str,
) -> Result<Vec<contracts::auth::PersonalToken>, Error> {
    use contracts::{
        UtcTimestamp,
        auth::{PersonalToken, PersonalTokenStatus},
    };
    let at =
        |value: OffsetDateTime| UtcTimestamp::from_utc(value).map_err(|_| crate::unavailable());
    sqlx::query("SELECT id,name,created_at,expires_at,last_used_at,revoked_at,expires_at<=now() AS expired FROM access.personal_tokens WHERE issuer=$1 AND subject=$2 ORDER BY created_at DESC LIMIT 200")
        .bind(issuer).bind(subject).fetch_all(pool).await?
        .into_iter()
        .map(|row| {
            let revoked_at: Option<OffsetDateTime> = row.get("revoked_at");
            Ok(PersonalToken {
                id: row.get("id"),
                name: row.get("name"),
                status: if revoked_at.is_some() {
                    PersonalTokenStatus::Revoked
                } else if row.get("expired") {
                    PersonalTokenStatus::Expired
                } else {
                    PersonalTokenStatus::Active
                },
                created_at: at(row.get("created_at"))?,
                expires_at: at(row.get("expires_at"))?,
                last_used_at: row.get::<Option<OffsetDateTime>, _>("last_used_at").map(at).transpose()?,
                revoked_at: revoked_at.map(at).transpose()?,
            })
        })
        .collect()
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
                return Err(crate::invalid());
            }
            headers
                .get(name)
                .map(|v| v.to_str().map(str::to_owned).map_err(|_| crate::invalid()))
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
                headers.insert(name, value.parse().map_err(|_| crate::invalid())?);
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
    sqlx::query("UPDATE access.personal_tokens SET encrypted_reveal=NULL WHERE encrypted_reveal IS NOT NULL AND created_at<now()-interval '10 minutes'")
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM access.personal_tokens WHERE encrypted_refresh IS NULL AND COALESCE(revoked_at,expires_at)<now()-interval '30 days'")
        .execute(pool)
        .await?;
    Ok(())
}
