use crate::Error;
use auth::{EncryptedValue, KeyRing};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::{collections::BTreeMap, fmt::Write};
use uuid::Uuid;
#[derive(Clone)]
pub struct SecretKeys {
    ring: KeyRing,
    hmac: [u8; 32],
}
impl SecretKeys {
    #[must_use]
    pub fn new(ring: KeyRing, hmac: [u8; 32]) -> Self {
        Self { ring, hmac }
    }
    pub fn load(keyring: &str, active_key_id: String, hmac: &str) -> Result<Self, String> {
        let ring = KeyRing::parse(active_key_id, keyring)
            .map_err(|_| "secret keyring is invalid".to_owned())?;
        let key = URL_SAFE_NO_PAD
            .decode(hmac.trim())
            .map_err(|_| "idempotency HMAC key is not base64url".to_owned())?;
        let hmac = key
            .try_into()
            .map_err(|_| "idempotency HMAC key must be 32 bytes".to_owned())?;
        Ok(Self { ring, hmac })
    }
    #[must_use]
    pub fn mac(&self, value: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.hmac)
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
        mac.update(value.as_bytes());
        let mut out = String::from("hmac-sha256:");
        for byte in mac.finalize().into_bytes() {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
    #[must_use]
    pub fn macs(&self, values: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        values
            .iter()
            .map(|(name, value)| (name.clone(), self.mac(value)))
            .collect()
    }
    #[must_use]
    pub fn redact(&self, body: &Value) -> Value {
        let mut body = body.clone();
        if let Some(secret) = body.get_mut("secretEnv").and_then(Value::as_object_mut) {
            for value in secret.values_mut() {
                *value = Value::String(
                    value
                        .as_str()
                        .map_or_else(|| "invalid".to_owned(), |clear| self.mac(clear)),
                );
            }
        }
        body
    }
    pub fn seal(
        &self,
        sandbox: Uuid,
        values: &BTreeMap<String, String>,
    ) -> Result<EncryptedValue, Error> {
        self.ring
            .encrypt(&serde_json::to_vec(values)?, sandbox.as_bytes())
            .map_err(|_| unavailable("Secret encryption failed"))
    }
    pub fn open(
        &self,
        sandbox: Uuid,
        value: &EncryptedValue,
    ) -> Result<BTreeMap<String, String>, Error> {
        let clear = self
            .ring
            .decrypt(value, sandbox.as_bytes())
            .map_err(|_| unavailable("Secret decryption failed"))?;
        Ok(serde_json::from_slice(&clear)?)
    }
}
fn unavailable(detail: &str) -> Error {
    Error::new(
        http::StatusCode::SERVICE_UNAVAILABLE,
        "cluster_unavailable",
        detail,
    )
}
pub fn restore(
    create: &Value,
    clear: &BTreeMap<String, String>,
    keys: &SecretKeys,
) -> Result<Value, Error> {
    let mut create = create.clone();
    let secret = create
        .pointer_mut("/spec/secretEnv")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| unavailable("Create intent lacks secretEnv"))?;
    if secret.len() != clear.len() {
        return Err(unavailable(
            "Sealed secretEnv does not match the create intent",
        ));
    }
    for (name, placeholder) in secret.iter_mut() {
        let value = clear
            .get(name)
            .filter(|value| placeholder.as_str() == Some(keys.mac(value).as_str()))
            .ok_or_else(|| unavailable("Sealed secretEnv does not match the create intent"))?;
        *placeholder = Value::String(value.clone());
    }
    Ok(create)
}
