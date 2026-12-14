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
    // Flow row IDs are private database UUIDs, not public UUIDv7 resource IDs.
    // Keep them inside a signed, purpose-bound cursor.
    pub(crate) fn flow_cursor(
        &self,
        position: contracts::platform::PagePosition,
    ) -> Result<String, Error> {
        persistence::encode_cursor("resource", &self.hmac, &"adminDeviceFlows", position)
            .map_err(|_| Error::unavailable("Could not encode flow cursor"))
    }
    pub(crate) fn flow_position(
        &self,
        cursor: &str,
    ) -> Result<contracts::platform::PagePosition, Error> {
        persistence::decode_cursor("resource", &self.hmac, None, &"adminDeviceFlows", cursor)
            .map_err(|_| Error::invalid("Invalid flow cursor"))
    }
    pub(crate) fn artifact_cursor(&self, prefix: &str, next: Uuid) -> Result<String, Error> {
        persistence::encode_cursor("resource", &self.hmac, &("artifactBackup", prefix), next)
            .map_err(|_| Error::unavailable("Could not encode artifact inventory cursor"))
    }
    pub(crate) fn artifact_position(&self, prefix: &str, cursor: &str) -> Result<Uuid, Error> {
        persistence::decode_cursor("resource", &self.hmac, None, &("artifactBackup", prefix), cursor)
            .map_err(|_| Error::invalid("Invalid artifact inventory cursor"))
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
    use contracts::platform::PagePosition;

    #[test]
    fn artifact_backup_cursor_rejects_an_edited_id_and_other_scopes() {
        let material = format!("test:{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let ring = KeyRing::parse("test".into(), &material).unwrap();
        let keys = SecretKeys::new(ring, rand::random());
        let id = Uuid::now_v7();
        let cursor = keys.artifact_cursor("resources/", id).unwrap();
        assert_eq!(keys.artifact_position("resources/", &cursor).unwrap(), id);
        assert!(keys.artifact_position("another/", &cursor).is_err());
        assert!(keys.flow_position(&cursor).is_err());
        let bytes = URL_SAFE_NO_PAD.decode(cursor).unwrap();
        let mut token: Value = serde_json::from_slice(&bytes).unwrap();
        token["cursor"]["position"] = Value::String(Uuid::now_v7().to_string());
        let tampered = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&token).unwrap());
        assert_eq!(
            keys.artifact_position("resources/", &tampered).unwrap_err().status,
            http::StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn tailnet_flow_cursor_preserves_database_uuid_and_rejects_another_signer() {
        let material = format!("test:{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let ring = KeyRing::parse("test".into(), &material).unwrap();
        let keys = SecretKeys::new(ring.clone(), rand::random());
        let position = PagePosition {
            created_at: crate::parse_time("2026-01-01T00:00:00.123Z").unwrap(),
            id: Uuid::from_u128(0xb85981dd_e95e_4045_8793_02ff56b847ce),
        };
        let cursor = keys.flow_cursor(position.clone()).unwrap();
        assert_eq!(keys.flow_position(&cursor).unwrap(), position);
        assert!(SecretKeys::new(ring, rand::random()).flow_position(&cursor).is_err());
        assert!(keys.flow_position(&persistence::mutation::encode_position(&position).unwrap()).is_err());
    }
}
