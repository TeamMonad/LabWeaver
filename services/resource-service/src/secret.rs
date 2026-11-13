//! Write-only container secret environment (`secretEnv`).
//!
//! Values are encrypted with the Resource keyring (associated data = resource ID) into
//! `resource.secret_env`. Idempotency digests, operation intents and the stored spec
//! carry only names and `HMAC-SHA256(key, value)`, so retries with the same values
//! replay while the clear value never reaches the database, logs or read APIs.
use crate::{Error, container};
use auth::{EncryptedValue, KeyRing};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::{collections::BTreeMap, fmt::Write, path::Path};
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
    pub fn load(keyring: &Path, active_key_id: String, hmac: &Path) -> Result<Self, String> {
        let material = std::fs::read_to_string(keyring)
            .map_err(|_| "secret keyring is unreadable".to_owned())?;
        let ring = KeyRing::parse(active_key_id, &material)
            .map_err(|_| "secret keyring is invalid".to_owned())?;
        let key = std::fs::read_to_string(hmac)
            .map_err(|_| "idempotency HMAC key is unreadable".to_owned())?;
        let key = URL_SAFE_NO_PAD
            .decode(key.trim())
            .map_err(|_| "idempotency HMAC key is not base64url".to_owned())?;
        let hmac = key
            .try_into()
            .map_err(|_| "idempotency HMAC key must be 32 bytes".to_owned())?;
        Ok(Self { ring, hmac })
    }
    fn mac(&self, value: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.hmac)
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
        mac.update(value.as_bytes());
        let mut out = String::from("hmac-sha256:");
        for byte in mac.finalize().into_bytes() {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
    /// Copy of a create/update body with every `spec.secretEnv` value replaced by its HMAC.
    #[must_use]
    pub fn redact(&self, body: &Value) -> Value {
        let mut body = body.clone();
        if let Some(secret) = body
            .get_mut("spec")
            .and_then(|spec| spec.get_mut("secretEnv"))
            .and_then(Value::as_object_mut)
        {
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
    pub fn encrypt(
        &self,
        resource: Uuid,
        values: &BTreeMap<String, String>,
    ) -> Result<EncryptedValue, Error> {
        self.ring
            .encrypt(&serde_json::to_vec(values)?, resource.as_bytes())
            .map_err(|_| Error::unavailable("Secret encryption failed"))
    }
    pub fn decrypt(
        &self,
        resource: Uuid,
        value: &EncryptedValue,
    ) -> Result<BTreeMap<String, String>, Error> {
        let clear = self
            .ring
            .decrypt(value, resource.as_bytes())
            .map_err(|_| Error::unavailable("Secret decryption failed"))?;
        Ok(serde_json::from_slice(&clear)?)
    }
}

/// M3.4 rules: valid names, no name in both maps, all values together at most 64 KiB.
pub fn validate(
    env: &BTreeMap<String, String>,
    secret: &BTreeMap<String, String>,
) -> Result<(), Error> {
    if !secret.keys().all(|name| container::valid_env_name(name)) {
        return Err(Error::invalid("reserved or invalid secretEnv name"));
    }
    if let Some(name) = secret.keys().find(|name| env.contains_key(*name)) {
        return Err(Error::unprocessable(
            "invalid_argument",
            format!("{name} appears in both env and secretEnv"),
        ));
    }
    if env
        .values()
        .chain(secret.values())
        .map(String::len)
        .sum::<usize>()
        > container::ENV_VALUE_BUDGET
    {
        return Err(Error::invalid("environment values exceed 64 KiB"));
    }
    Ok(())
}

/// Plain `env` merged with decrypted `secretEnv`; a name present in both fails closed.
pub fn merge(
    env: &BTreeMap<String, String>,
    secret: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Error> {
    let mut merged = env.clone();
    for (name, value) in secret {
        if merged.insert(name.clone(), value).is_some() {
            return Err(Error::unprocessable(
                "invalid_argument",
                format!("{name} appears in both env and secretEnv"),
            ));
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys() -> SecretKeys {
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
        let body = json!({"spec":{"env":{"A":"1"},"secretEnv":{"TOKEN":"s3cr3t"}}});
        let first = keys.redact(&body);
        let text = first.to_string();
        assert!(!text.contains("s3cr3t"), "{text}");
        assert_eq!(first["spec"]["env"]["A"], "1");
        assert_eq!(
            first,
            keys.redact(&body),
            "same value must give the same digest input"
        );
        let changed = keys.redact(&json!({"spec":{"secretEnv":{"TOKEN":"other"}}}));
        assert_ne!(
            first["spec"]["secretEnv"]["TOKEN"],
            changed["spec"]["secretEnv"]["TOKEN"]
        );
    }

    #[test]
    fn ciphertext_is_bound_to_the_resource() -> Result<(), Error> {
        let keys = keys();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let sealed = keys.encrypt(a, &map(&[("TOKEN", "s3cr3t")]))?;
        assert!(!String::from_utf8_lossy(&sealed.payload).contains("s3cr3t"));
        assert_eq!(keys.decrypt(a, &sealed)?, map(&[("TOKEN", "s3cr3t")]));
        assert!(keys.decrypt(b, &sealed).is_err());
        Ok(())
    }

    #[test]
    fn names_duplicates_and_budget() {
        assert!(validate(&map(&[("A", "1")]), &map(&[("TOKEN", "x")])).is_ok());
        for reserved in [
            "LW_SUDO",
            "LABWEAVER_X",
            "LD_PRELOAD",
            "PATH",
            "HOME",
            "USER",
            "1A",
        ] {
            assert_eq!(
                validate(&BTreeMap::new(), &map(&[(reserved, "x")])).map_err(|e| e.status),
                Err(http::StatusCode::BAD_REQUEST),
                "{reserved}"
            );
        }
        assert_eq!(
            validate(&map(&[("A", "1")]), &map(&[("A", "2")])).map_err(|e| e.status),
            Err(http::StatusCode::UNPROCESSABLE_ENTITY)
        );
        let half = "x".repeat(container::ENV_VALUE_BUDGET / 2 + 1);
        assert!(validate(&map(&[("A", &half)]), &map(&[("B", &half)])).is_err());
        assert!(merge(&map(&[("A", "1")]), map(&[("A", "2")])).is_err());
        assert_eq!(
            merge(&map(&[("A", "1")]), map(&[("B", "2")])).ok(),
            Some(map(&[("A", "1"), ("B", "2")]))
        );
    }
}
