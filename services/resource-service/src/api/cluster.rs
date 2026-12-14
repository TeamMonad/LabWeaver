use super::{Actor, ApiState, Cluster, ClusterStatus, Error, MutationJson, cluster_row};
use crate::{clusters, gpu::GpuAuthorization};
use axum::{Extension, Json, extract::{Path, State}, http::{HeaderMap, StatusCode}};
use contracts::resource::{ClusterCapabilities, RegisterCluster, UpdateCluster};
use persistence::{Domain, mutation::{self, MutationDecision, MutationRequest, MutationResponse}};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use sqlx::Row;
use uuid::Uuid;

pub(super) fn lease_status(
    status: &str,
    last_seen: Option<time::OffsetDateTime>,
    now: time::OffsetDateTime,
) -> ClusterStatus {
    let lease = time::Duration::seconds(i64::from(crate::worker::LEASE_SECONDS));
    if status == "ready" && last_seen.is_some_and(|at| at > now - lease) {
        ClusterStatus::Ready
    } else {
        ClusterStatus::Unknown
    }
}

type Labels = BTreeMap<String, String>;
// Keep the metadata generation in the same JSONB value as the labels. A row
// version (xmin) would invalidate every editor on each worker heartbeat.
const GENERATION: &str = "labweaver.io/catalog-revision";

pub(super) fn decode_labels(value: Value) -> Result<(Labels, u64), Error> {
    let mut labels: Labels = serde_json::from_value(value)?;
    let revision = match labels.remove(GENERATION) {
        None => 1,
        Some(v) => v.parse().ok().filter(|n| *n > 0)
            .ok_or_else(|| Error::unavailable("Cluster revision unavailable"))?,
    };
    Ok((labels, revision))
}

fn replace_labels(mut labels: Labels, current: u64, expected: u64) -> Result<Labels, Error> {
    if current != expected {
        return Err(Error::conflict("Cluster revision is stale"));
    }
    if labels.len() > 64 || labels.iter().any(|(k, v)| {
        !contracts::names::dns_label(k) || v.len() > 63 || !v.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
        })
    }) {
        return Err(Error::invalid("Expected up to 64 DNS label keys and short label values"));
    }
    let next = current.checked_add(1).ok_or_else(|| Error::conflict("Cluster revision exhausted"))?;
    labels.insert(GENERATION.into(), next.to_string());
    Ok(labels)
}

pub(super) async fn register(
    State(s): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    MutationJson { raw, .. }: MutationJson<RegisterCluster>,
) -> Result<Json<Cluster>, Error> {
    if !actor.admin {
        return Err(Error::forbidden());
    }
    mutate(&s, &actor, &headers, &raw, None).await
}

pub(super) async fn update(
    State(s): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson { typed, raw }: MutationJson<UpdateCluster>,
) -> Result<Json<Cluster>, Error> {
    if !actor.admin {
        return Err(Error::forbidden());
    }
    if id != s.worker.cluster_id {
        return Err(Error::not_found());
    }
    if headers.get_all("If-Match").iter().count() != 1 {
        return Err(Error::invalid("Exactly one If-Match revision is required"));
    }
    let expected = super::revision(&headers)?;
    mutate(&s, &actor, &headers, &raw, Some((expected, typed.labels))).await
}

async fn mutate(
    s: &ApiState, actor: &Actor, headers: &HeaderMap, raw: &Value, update: Option<(u64, Labels)>,
) -> Result<Json<Cluster>, Error> {
    let id = s.worker.cluster_id;
    let key = super::key(headers)?;
    let (action, method, route_template) = if update.is_some() {
        ("cluster.update", "PATCH", "/api/v1/clusters/{id}")
    } else {
        ("cluster.register", "POST", "/api/v1/clusters")
    };
    let digest = MutationRequest {
        method, route_template,
        path_parameters: &json!({"id":id,"revision":update.as_ref().map(|u|u.0)}),
        body: raw, byte_sha256: None,
    }.digest()?;
    let mut tx = s.store.pool.begin().await?;
    match mutation::reserve_mutation(&mut tx, Domain::Resource, &actor.scope, action, key, digest).await? {
        MutationDecision::Replay(response) => {
            tx.commit().await?;
            return Ok(Json(serde_json::from_value(response.body)?));
        }
        MutationDecision::Conflict => return Err(Error::new(StatusCode::CONFLICT,
            "idempotency_conflict", "Key was used for another cluster mutation")),
        MutationDecision::Reserved => {}
    }
    let uid = clusters::physical_uid(s.worker.kube.clone()).await
        .map_err(|_| Error::unavailable("Cluster identity unavailable"))?;
    if update.is_none() {
        s.primary.register(&mut tx, id, &uid).await?;
    }
    let row = sqlx::query("SELECT id,name,labels,status,last_observed_at,kube_system_uid,created_at,clock_timestamp() AS observed_now FROM resource.clusters WHERE id=$1 FOR UPDATE")
        .bind(id).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
    let mut cluster = cluster_row(&row, s)?;
    clusters::check_identity(&cluster.kube_system_uid, &uid)
        .map_err(|_| Error::conflict("Physical cluster registration mismatch"))?;
    if let Some((expected, labels)) = update {
        let mut labels = replace_labels(labels, cluster.revision, expected)?;
        sqlx::query("UPDATE resource.clusters SET labels=$2 WHERE id=$1")
            .bind(id).bind(sqlx::types::Json(&labels)).execute(&mut *tx).await?;
        labels.remove(GENERATION);
        cluster.labels = labels;
        cluster.revision += 1;
    }
    let operation = Uuid::now_v7();
    sqlx::query("INSERT INTO resource.operations(operation_id,actor,client_id,object_id,action,status,actor_issuer) VALUES($1,$2,$3,$4,$5,'succeeded',$6)")
        .bind(operation).bind(&actor.subject).bind(&actor.client_id).bind(id).bind(action)
        .bind(&actor.issuer).execute(&mut *tx).await?;
    mutation::complete_mutation(&mut tx, Domain::Resource, &actor.scope, action, key, id, operation,
        &MutationResponse { status: 200, body: serde_json::to_value(&cluster)? }).await?;
    tx.commit().await?;
    Ok(Json(cluster))
}

pub(super) async fn capabilities(
    State(s): State<Arc<ApiState>>,
    Extension(_actor): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ClusterCapabilities>, Error> {
    if id != s.worker.cluster_id {
        return Err(Error::not_found());
    }
    let row = sqlx::query("SELECT status,last_observed_at,kube_system_uid,now() AS observed_now FROM resource.clusters WHERE id=$1 AND name='primary'")
        .bind(id).fetch_optional(&s.store.pool).await?.ok_or_else(Error::not_found)?;
    let Some(expected) = row.try_get::<Option<&str>, _>("kube_system_uid")? else {
        return Ok(Json(clusters::unknown_capabilities(id)));
    };
    let client = s.worker.kube.clone();
    if super::cluster_status(&row)? != ClusterStatus::Ready || clusters::physical_uid(client.clone()).await
        .and_then(|uid| clusters::check_identity(expected, &uid)).is_err()
    {
        return Ok(Json(clusters::unknown_capabilities(id)));
    }
    Ok(Json(clusters::capabilities(id, client, &GpuAuthorization::default()).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fresh_ready_lease_allows_discovery() {
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let expiry = now - time::Duration::seconds(i64::from(crate::worker::LEASE_SECONDS));
        assert_eq!(lease_status("ready", Some(now), now), ClusterStatus::Ready);
        assert_eq!(lease_status("ready", Some(expiry), now), ClusterStatus::Unknown);
        assert_eq!(lease_status("ready", None, now), ClusterStatus::Unknown);
        assert_eq!(lease_status("unknown", Some(now), now), ClusterStatus::Unknown);
    }

    #[test]
    fn public_endpoints_reject_embedded_credentials() {
        let clean = "https://cluster.example";
        for endpoint in ["https://user@cluster.example", "https://cluster.example?token=x", "https://cluster.example#x"] {
            assert!(clusters::Primary::new(endpoint.into(), "locator", "ca", clean.into()).is_err());
            assert!(clusters::Primary::new(clean.into(), "locator", "ca", endpoint.into()).is_err());
        }
    }

    #[test]
    fn registration_and_patch_reject_connection_overrides() {
        for key in ["apiServer", "accessBaseUrl", "credentialSecretRef", "caSecretRef", "kubeSystemUid", "id"] {
            assert!(serde_json::from_value::<RegisterCluster>(json!({"name":"primary", (key):"other"})).is_err());
            assert!(serde_json::from_value::<UpdateCluster>(json!({"labels":{}, (key):"other"})).is_err());
        }
        assert!(serde_json::from_value::<RegisterCluster>(json!({"name":"secondary"})).is_err());
    }

    #[test]
    fn labels_cannot_forge_or_reset_revision() {
        let (labels, revision) = decode_labels(json!({"zone":"a"})).unwrap();
        let changed = replace_labels(labels, revision, 1).unwrap();
        let (public, next) = decode_labels(json!(changed)).unwrap();
        assert_eq!(next, 2);
        assert_eq!(json!(public), json!({"zone":"a"}));
        assert!(replace_labels(public, next, 1).is_err());
        assert!(replace_labels(changed, next, next).is_err());
    }

    #[test]
    fn unknown_identity_does_not_report_capabilities() {
        assert!(clusters::check_identity("a", "b").is_err());
        assert!(clusters::check_identity("", "").is_err());
        let result = clusters::unknown_capabilities(Uuid::nil());
        assert_eq!(result.status, ClusterStatus::Unknown);
        assert_eq!(result.kubevirt, None);
        assert_eq!(result.attached_networks, None);
        assert!(result.gpu.is_empty());
        assert_eq!(json!(result), json!({
            "clusterId": Uuid::nil(),
            "status": "unknown",
            "reason": "selected cluster discovery unavailable",
            "attachedNetworks": null,
            "kubevirt": null,
            "gpu": []
        }));
    }
}
