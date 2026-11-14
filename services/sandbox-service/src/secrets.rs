//! Write-only `secretEnv` for Sandbox creation.
//!
//! Idempotency digests, the operation intent and the session row carry only names and
//! `HMAC-SHA256(key, value)`. The clear values are sealed (associated data = sandbox ID)
//! in `sandbox.secret_env` only until Resource accepts the create, because the durable
//! worker must be able to retry it; Resource then owns the values.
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
    /// Reads the keyring (`key-id:base64url` lines) and the base64url 32-byte HMAC key.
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
    /// Name → HMAC of value.
    #[must_use]
    pub fn macs(&self, values: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        values
            .iter()
            .map(|(name, value)| (name.clone(), self.mac(value)))
            .collect()
    }
    /// Copy of a `CreateSandbox` body whose `secretEnv` values are replaced by HMACs.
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

/// The Resource create body as the worker sends it: the intent's HMAC placeholders in
/// `spec.secretEnv` replaced by the sealed clear values. Names must match exactly, so a
/// tampered or stale payload fails closed instead of creating a container without secrets.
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn keys() -> SecretKeys {
        let ring = KeyRing::parse(
            "v1".into(),
            &format!("v1:{}", URL_SAFE_NO_PAD.encode([7u8; 32])),
        )
        .unwrap_or_else(|_| unreachable!("valid test keyring"));
        SecretKeys::new(ring, [9u8; 32])
    }
    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn redaction_hides_values_and_tracks_changes() {
        let keys = keys();
        let body = json!({"externalSessionId":"x","env":{"A":"1"},"secretEnv":{"TOKEN":"s3cr3t"}});
        let first = keys.redact(&body);
        assert!(!first.to_string().contains("s3cr3t"));
        assert_eq!(first["env"]["A"], "1");
        assert_eq!(first, keys.redact(&body), "same value, same digest input");
        let changed = keys.redact(&json!({"secretEnv":{"TOKEN":"other"}}));
        assert_ne!(first["secretEnv"]["TOKEN"], changed["secretEnv"]["TOKEN"]);
    }

    #[test]
    fn sealed_values_are_bound_to_the_sandbox() -> Result<(), Error> {
        let keys = keys();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let sealed = keys.seal(a, &map(&[("TOKEN", "s3cr3t")]))?;
        assert!(!String::from_utf8_lossy(&sealed.payload).contains("s3cr3t"));
        assert_eq!(keys.open(a, &sealed)?, map(&[("TOKEN", "s3cr3t")]));
        assert!(keys.open(b, &sealed).is_err());
        Ok(())
    }

    #[test]
    fn restore_requires_exact_names_and_matching_hmacs() -> Result<(), Error> {
        let keys = keys();
        let clear = map(&[("TOKEN", "s3cr3t")]);
        let intent = json!({"spec":{"env":{"A":"1"},"secretEnv":keys.macs(&clear)}});
        let sent = restore(&intent, &clear, &keys)?;
        assert_eq!(sent["spec"]["secretEnv"]["TOKEN"], "s3cr3t");
        assert_eq!(sent["spec"]["env"], intent["spec"]["env"]);
        assert!(restore(&intent, &map(&[("TOKEN", "other")]), &keys).is_err());
        assert!(restore(&intent, &map(&[("TOKEN", "s3cr3t"), ("B", "x")]), &keys).is_err());
        assert!(restore(&json!({"spec":{}}), &clear, &keys).is_err());
        Ok(())
    }
}
