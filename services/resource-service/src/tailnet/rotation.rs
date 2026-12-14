//! The named Secret is the only authority. Never infer ownership of an API key
//! from its age, from other entries in the key list, or from a display name.
use super::{AccessSettings, ApiKey, Headscale, Worker};
use crate::Error;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, api::{Patch, PatchParams}};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

const PREVIOUS: &str = "previous-api-key";
const RETIREMENT: &str = "resource-headscale-retirement-v1";

pub(super) struct Keys {
    uid: String,
    revision: String,
    pub(super) current: String,
    previous: Option<String>,
}

fn invalid() -> Error {
    Error::unavailable("Headscale API key binding is invalid")
}

fn prefix(key: &str) -> Result<&str, Error> {
    // 0.29.7 generates base64url, so '-' can be *part* of the 12-byte prefix.
    let (id, secret) = if let Some(rest) = key.strip_prefix("hskey-api-") {
        let (id, tail) = rest.split_at_checked(12).ok_or_else(invalid)?;
        let value = tail.strip_prefix('-').filter(|s| s.len() == 64).ok_or_else(invalid)?;
        (id, value)
    } else {
        key.split_once('.')
            .filter(|(id, value)| id.len() == 7 && value.len() == 32)
            .ok_or_else(invalid)?
    };
    if !id.bytes().chain(secret.bytes()).all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
        return Err(invalid());
    }
    Ok(id)
}

fn listed<'a>(keys: &'a [ApiKey], id: &str) -> Option<&'a ApiKey> {
    let display = if id.len() == 12 {
        format!("hskey-api-{id}-***")
    } else {
        format!("{id}***")
    };
    keys.iter().find(|row| row.prefix == display)
}

impl Keys {
    fn from_secret(secret: Secret, field: &str) -> Result<Self, Error> {
        if secret.metadata.deletion_timestamp.is_some() {
            return Err(invalid());
        }
        let mut data = secret.data.ok_or_else(invalid)?;
        let mut take = |name: &str| data.remove(name)
            .map(|value| String::from_utf8(value.0).map_err(|_| invalid()))
            .transpose();
        let current = take(field)?.ok_or_else(invalid)?;
        prefix(&current)?;
        Ok(Self {
            uid: secret.metadata.uid.filter(|s| !s.is_empty()).ok_or_else(invalid)?,
            revision: secret.metadata.resource_version.filter(|s| !s.is_empty()).ok_or_else(invalid)?,
            current,
            previous: take(PREVIOUS)?,
        })
    }

    fn patch(&self, data: Value) -> Patch<Value> {
        Patch::Merge(json!({
            "metadata":{"uid": self.uid, "resourceVersion": self.revision},
            "data": data
        }))
    }
}

fn api(worker: &Worker, access: &AccessSettings) -> Api<Secret> {
    Api::namespaced(worker.kube.clone(), &access.api_key_secret_namespace)
}

pub(super) async fn read(worker: &Worker, access: &AccessSettings) -> Result<Keys, Error> {
    let secret = api(worker, access).get(&access.api_key_secret_name).await
        .map_err(|_| Error::unavailable("Headscale API key Secret is unreadable"))?;
    Keys::from_secret(secret, &access.api_key_secret_key)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retiring {
    id: String,
    prefix: String,
}

impl Retiring {
    // Keep only a signed reference to the verified predecessor, never a second
    // bearer credential. A copied marker cannot authorize deletion after an
    // unrelated Secret replacement or another rotation.
    fn seal(&self, uid: &str, replacement: &str) -> Result<String, Error> {
        persistence::encode_cursor(RETIREMENT, replacement.as_bytes(), &uid, self)
            .map_err(|_| invalid())
    }

    fn pending(keys: &Keys, entries: &[ApiKey], marker: &str) -> Result<Option<String>, Error> {
        let old: Self = persistence::decode_cursor(
            RETIREMENT, keys.current.as_bytes(), None, &keys.uid, marker,
        ).map_err(|_| invalid())?;
        let active = listed(entries, prefix(&keys.current)?).ok_or_else(invalid)?;
        if old.id == active.id || old.prefix == prefix(&keys.current)? {
            return Err(invalid());
        }
        match listed(entries, &old.prefix) {
            Some(row) if row.id == old.id => Ok(Some(old.prefix)),
            Some(_) => Err(invalid()),
            None => Ok(None), // already removed before a crash or lost response
        }
    }
}

async fn retire(
    worker: &Worker,
    access: &AccessSettings,
    headscale: &Headscale<'_>,
    keys: &Keys,
    entries: &[ApiKey],
    marker: &str,
) -> Result<(), Error> {
    if let Some(old) = Retiring::pending(keys, entries, marker)? {
        headscale.delete_api_key(&old).await?;
    }
    api(worker, access).patch(
        &access.api_key_secret_name,
        &PatchParams::default(),
        &keys.patch(json!({(PREVIOUS): null})),
    ).await.map_err(|_| Error::unavailable("Headscale key retirement acknowledgement failed"))?;
    tracing::info!(event = "resource.tailnet.api_key_rotated");
    Ok(())
}

fn due(current: &ApiKey, now: OffsetDateTime, days: i64) -> bool {
    now - current.created_at >= Duration::days(days)
        || current.expiration.is_some_and(|expires| expires - now <= Duration::days(7))
}

fn abandoned(before: &Keys, observed: &Keys, candidate: &str, rejected: bool) -> bool {
    observed.current != candidate
        && (rejected || observed.uid != before.uid || observed.revision != before.revision)
}

pub(super) async fn reconcile(
    worker: &Worker,
    access: &AccessSettings,
    headscale: &Headscale<'_>,
    keys: &Keys,
) -> Result<(), Error> {
    let entries = headscale.api_keys().await?;
    if let Some(marker) = &keys.previous {
        return retire(worker, access, headscale, keys, &entries, marker).await;
    }
    let old_prefix = prefix(&keys.current)?;
    let current = listed(&entries, old_prefix).ok_or_else(invalid)?;
    if !due(current, OffsetDateTime::now_utc(), access.api_key_rotation_days as i64) {
        return Ok(());
    }
    // The replacement must remain usable past the next scheduled rotation.
    let replacement = headscale.create_api_key(access.api_key_rotation_days + 30).await?;
    let new_prefix = prefix(&replacement)?;
    if listed(&entries, new_prefix).is_some() {
        return Err(invalid());
    }
    let new = Headscale::new(headscale.http, &access.headscale_api, &replacement)?;
    let verified = match new.api_keys().await {
        Ok(rows) if listed(&rows, new_prefix).is_some()
            && listed(&rows, old_prefix).is_some_and(|row| row.id == current.id) => rows,
        _ => {
            // This credential came directly from our create, was absent before,
            // and has never been submitted to Kubernetes.
            headscale.delete_api_key(new_prefix).await?;
            return Err(Error::unavailable("Headscale replacement verification failed"));
        }
    };
    let marker = Retiring { id: current.id.clone(), prefix: old_prefix.to_owned() }
        .seal(&keys.uid, &replacement)?;
    let patch = keys.patch(json!({
        (access.api_key_secret_key.as_str()): STANDARD.encode(&replacement),
        (PREVIOUS): STANDARD.encode(&marker),
    }));
    let saved = match api(worker, access).patch(
        &access.api_key_secret_name, &PatchParams::default(), &patch,
    ).await {
        Ok(secret) => Keys::from_secret(secret, &access.api_key_secret_key)?,
        Err(error) => {
            // A lost response is not a failed CAS. Re-read the authority before
            // compensating; never revoke a possibly installed replacement.
            let observed = read(worker, access).await?;
            let rejected = matches!(&error, kube::Error::Api(e) if matches!(e.code, 400 | 403 | 409 | 422));
            if abandoned(keys, &observed, &replacement, rejected) {
                new.delete_api_key(new_prefix).await?;
            }
            observed
        }
    };
    if saved.uid != keys.uid || saved.current != replacement || saved.previous.as_deref() != Some(&marker) {
        return Err(Error::unavailable("Headscale key Secret changed during rotation"));
    }
    retire(worker, access, &new, &saved, &verified, &marker).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(id: &str) -> String {
        format!("hskey-api-{id}-{}", "_".repeat(64))
    }

    fn state(id: &str) -> Keys {
        Keys {
            uid: "secret-uid".into(),
            revision: "7".into(),
            current: credential(id),
            previous: None,
        }
    }

    fn entry(id: &str, code: &str) -> ApiKey {
        ApiKey {
            id: id.into(),
            prefix: format!("hskey-api-{code}-***"),
            created_at: OffsetDateTime::UNIX_EPOCH,
            expiration: Some(OffsetDateTime::UNIX_EPOCH + Duration::days(90)),
        }
    }

    #[test]
    fn fixed_width_prefix_and_rotation_margin_match_headscale() {
        let code = "ab-c_def1234";
        let key = credential(code);
        assert!(prefix(&key).is_ok_and(|id| id == code));
        assert!(prefix(&key[..key.len() - 1]).is_err());
        assert!(prefix(&credential("ab/c_def1234")).is_err());
        assert!(prefix("pending-resource-tailnet-loop").is_err());
        let current = entry("42", code);
        assert!(!due(&current, current.created_at + Duration::days(59), 60));
        assert!(due(&current, current.created_at + Duration::days(60), 60));
        assert!(due(&current, current.created_at + Duration::days(84), 90));
    }

    #[test]
    fn retirement_is_bound_to_the_new_authority_and_exact_verified_predecessor() {
        let mut saved = state("installed_01");
        let previous = Retiring { id: "4".into(), prefix: "prior-key_01".into() };
        let marker = previous.seal(&saved.uid, &saved.current).unwrap();
        let mut entries = vec![
            entry("5", "installed_01"),
            entry("6", "unrelated_01"),
            entry("4", "prior-key_01"),
        ];
        let pending = |s: &Keys, rows: &[ApiKey]| Retiring::pending(s, rows, &marker);
        assert!(pending(&saved, &entries).unwrap().is_some_and(|id| id == previous.prefix));
        entries[2].id = "7".into();
        assert!(pending(&saved, &entries).is_err());
        entries.pop();
        assert!(pending(&saved, &entries).unwrap().is_none());
        assert!(pending(&state("unrelated_01"), &entries).is_err());
        saved.uid = "recreated".into();
        assert!(pending(&saved, &entries).is_err());
        assert!(Retiring::pending(&saved, &entries, "not-signed").is_err());
    }

    #[test]
    fn a_lost_cas_response_must_never_revoke_the_installed_or_in_flight_key() {
        let before = state("prior-key_01");
        let mut observed = state("installed_01");
        observed.revision = "8".into();
        let candidate = credential("installed_01");
        assert!(!abandoned(&before, &observed, &candidate, false));
        assert!(!abandoned(&before, &before, &candidate, false));
        assert!(abandoned(&before, &before, &candidate, true));
        assert!(abandoned(&before, &observed, &credential("loser-key_01"), false));
    }
}
