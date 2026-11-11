//! Explicit per-cluster credentials, physical identity and capability discovery.
//! No `Config::infer`, kubeconfig merge, ambient token or admin-client fallback.
use crate::gpu::{self, GpuAuthorization, GpuCapability};
use crate::network::api_resource;
use k8s_openapi::api::core::v1::{Namespace, Node, Secret};
use kube::api::ListParams;
use kube::config::AuthInfo;
use kube::core::DynamicObject;
use kube::{Api, Client, Config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClusterRegistration {
    pub name: String,
    pub api_server: String,
    pub credential_secret_ref: String,
    pub ca_secret_ref: String,
    pub access_base_url: String,
    pub labels: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredCluster {
    pub id: Uuid,
    #[serde(flatten)]
    pub registration: ClusterRegistration,
    pub kube_system_uid: String,
    pub status: ClusterStatus,
    pub reason: Option<String>,
    pub last_observed_at: Option<String>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ClusterStatus {
    Ready,
    Unknown,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterCapabilities {
    pub cluster_id: Uuid,
    pub status: ClusterStatus,
    pub reason: Option<String>,
    pub attached_networks: bool,
    pub kubevirt: bool,
    pub gpu: Vec<GpuCapability>,
}
#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error("not_found: cluster does not exist")]
    NotFound,
    #[error("conflict: physical cluster UID or name is already registered")]
    Duplicate,
    #[error("invalid_argument: {0}")]
    Invalid(&'static str),
    #[error("cluster_unavailable: selected cluster credentials or API are unavailable")]
    Unavailable,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
impl ClusterRegistration {
    pub fn validate(&self) -> Result<(), ClusterError> {
        for endpoint in [&self.api_server, &self.access_base_url] {
            let url = url::Url::parse(endpoint)
                .map_err(|_| ClusterError::Invalid("invalid endpoint URL"))?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(ClusterError::Invalid(
                    "HTTPS endpoints without embedded credentials required",
                ));
            }
        }
        if self.name.trim().is_empty() {
            return Err(ClusterError::Invalid("cluster name required"));
        }
        for reference in [&self.credential_secret_ref, &self.ca_secret_ref] {
            secret_ref(reference)?;
        }
        Ok(())
    }
}
fn secret_ref(reference: &str) -> Result<(&str, &str), ClusterError> {
    let (name, key) = reference.split_once('/').ok_or(ClusterError::Invalid(
        "Secret reference must be name/key in the Resource deployment namespace",
    ))?;
    if name.is_empty() || key.is_empty() || key.contains('/') {
        return Err(ClusterError::Invalid("invalid Secret reference"));
    }
    Ok((name, key))
}

/// `bootstrap_client` can only read the stage's Secret namespace. It is never
/// used to call a registered cluster's API. Tokens/CA are read afresh each time.
pub async fn client(
    bootstrap_client: Client,
    secret_namespace: &str,
    registration: &ClusterRegistration,
) -> Result<Client, ClusterError> {
    registration.validate()?;
    let secrets: Api<Secret> = Api::namespaced(bootstrap_client, secret_namespace);
    let (token_name, token_key) = secret_ref(&registration.credential_secret_ref)?;
    let (ca_name, ca_key) = secret_ref(&registration.ca_secret_ref)?;
    let token = secrets
        .get(token_name)
        .await
        .map_err(|_| ClusterError::Unavailable)?;
    let ca = secrets
        .get(ca_name)
        .await
        .map_err(|_| ClusterError::Unavailable)?;
    let token = token
        .data
        .as_ref()
        .and_then(|d| d.get(token_key))
        .ok_or(ClusterError::Unavailable)?;
    let token = String::from_utf8(token.0.clone()).map_err(|_| ClusterError::Unavailable)?;
    let ca = ca
        .data
        .as_ref()
        .and_then(|d| d.get(ca_key))
        .ok_or(ClusterError::Unavailable)?;
    explicit_client(registration, &token, &ca.0)
}
pub fn explicit_client(
    registration: &ClusterRegistration,
    token: &str,
    ca_pem: &[u8],
) -> Result<Client, ClusterError> {
    registration.validate()?;
    if token.trim().is_empty() {
        return Err(ClusterError::Unavailable);
    }
    let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::Cursor::new(ca_pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ClusterError::Unavailable)?;
    if certs.is_empty() {
        return Err(ClusterError::Unavailable);
    }
    let mut config = Config::new(
        registration
            .api_server
            .parse()
            .map_err(|_| ClusterError::Invalid("invalid API URI"))?,
    );
    config.root_cert = Some(certs.into_iter().map(|c| c.to_vec()).collect());
    config.accept_invalid_certs = false;
    config.connect_timeout = Some(std::time::Duration::from_secs(5));
    config.read_timeout = Some(std::time::Duration::from_secs(15));
    config.auth_info = AuthInfo {
        token: Some(token.to_owned().into()),
        ..AuthInfo::default()
    };
    Client::try_from(config).map_err(|_| ClusterError::Unavailable)
}
pub async fn physical_uid(client: Client) -> Result<String, ClusterError> {
    Api::<Namespace>::all(client)
        .get("kube-system")
        .await
        .map_err(|_| ClusterError::Unavailable)?
        .metadata
        .uid
        .filter(|s| !s.is_empty())
        .ok_or(ClusterError::Unavailable)
}
/// Pure guard also used on every reconnection: a repointed URL must not silently
/// replace the physical cluster underneath stable Resource IDs.
pub fn check_identity(expected: &str, observed: &str) -> Result<(), ClusterError> {
    if expected.is_empty() || observed.is_empty() {
        Err(ClusterError::Unavailable)
    } else if expected == observed {
        Ok(())
    } else {
        Err(ClusterError::Duplicate)
    }
}

#[derive(Clone)]
pub struct ClusterStore {
    pool: PgPool,
}
impl ClusterStore {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    /// Called inside the API's mutation/idempotency transaction after probing
    /// the candidate with its own credentials outside the transaction.
    pub async fn register(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        registration: &ClusterRegistration,
        observed_uid: &str,
    ) -> Result<(), ClusterError> {
        registration.validate()?;
        if observed_uid.is_empty() {
            return Err(ClusterError::Unavailable);
        }
        sqlx::query("INSERT INTO resource.clusters(id,name,kube_system_uid,api_server,credential_secret_ref,ca_secret_ref,access_base_url,labels,status,last_observed_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'ready',now())")
            .bind(id).bind(&registration.name).bind(observed_uid).bind(&registration.api_server).bind(&registration.credential_secret_ref).bind(&registration.ca_secret_ref).bind(&registration.access_base_url).bind(json!(registration.labels)).execute(&mut **tx).await.map_err(map_database)?;
        Ok(())
    }
    pub async fn get(&self, id: Uuid) -> Result<RegisteredCluster, ClusterError> {
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'name',name,'apiServer',api_server,'credentialSecretRef',credential_secret_ref,'caSecretRef',ca_secret_ref,'accessBaseUrl',access_base_url,'labels',labels,'kubeSystemUid',kube_system_uid,'status',status,'reason',status_reason,'lastObservedAt',to_char(last_observed_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')) FROM resource.clusters WHERE id=$1").bind(id).fetch_optional(&self.pool).await?;
        decode_cluster(row)
    }
    pub async fn mark_observation(
        &self,
        id: Uuid,
        result: Result<(), ClusterError>,
    ) -> Result<(), ClusterError> {
        let (status, reason) = match result {
            Ok(()) => ("ready", None),
            Err(_) => (
                "unknown",
                Some("selected cluster credentials, identity or API unavailable"),
            ),
        };
        let mut tx = self.pool.begin().await?;
        let updated=sqlx::query("UPDATE resource.clusters SET status=$2,status_reason=$3,last_observed_at=CASE WHEN $2='ready' THEN now() ELSE last_observed_at END WHERE id=$1").bind(id).bind(status).bind(reason).execute(&mut *tx).await?;
        if updated.rows_affected() == 0 {
            return Err(ClusterError::NotFound);
        }
        if status == "unknown" {
            sqlx::query("UPDATE resource.resource_projection SET status='unknown' WHERE resource_id IN (SELECT resource_id FROM resource.resource_locations WHERE cluster_id=$1)").bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    /// Re-probe a PATCH before entering this short transaction. UNIQUE UID and
    /// name constraints serialize duplicate registrations including races.
    pub async fn update(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        registration: &ClusterRegistration,
        observed_uid: &str,
    ) -> Result<(), ClusterError> {
        registration.validate()?;
        let uid: Option<Option<String>> = sqlx::query_scalar(
            "SELECT kube_system_uid FROM resource.clusters WHERE id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let uid = uid
            .ok_or(ClusterError::NotFound)?
            .ok_or(ClusterError::Unavailable)?;
        check_identity(&uid, observed_uid)?;
        sqlx::query("UPDATE resource.clusters SET name=$2,api_server=$3,credential_secret_ref=$4,ca_secret_ref=$5,access_base_url=$6,labels=$7,status='ready',status_reason=NULL,last_observed_at=now() WHERE id=$1").bind(id).bind(&registration.name).bind(&registration.api_server).bind(&registration.credential_secret_ref).bind(&registration.ca_secret_ref).bind(&registration.access_base_url).bind(json!(registration.labels)).execute(&mut **tx).await.map_err(map_database)?;
        Ok(())
    }
    /// Failure is persisted as unknown; this does not prevent another cluster's
    /// independent worker/client from remaining healthy.
    pub async fn connect(
        &self,
        id: Uuid,
        secrets_client: Client,
        namespace: &str,
    ) -> Result<Client, ClusterError> {
        let cluster = self.get(id).await?;
        let result = async {
            let client = client(secrets_client, namespace, &cluster.registration).await?;
            let uid = physical_uid(client.clone()).await?;
            check_identity(&cluster.kube_system_uid, &uid)?;
            Ok(client)
        }
        .await;
        self.mark_observation(
            id,
            result
                .as_ref()
                .map(|_| ())
                .map_err(|_| ClusterError::Unavailable),
        )
        .await?;
        result
    }

    pub async fn capabilities(
        &self,
        id: Uuid,
        secrets_client: Client,
        namespace: &str,
        authorization: &GpuAuthorization,
    ) -> Result<ClusterCapabilities, ClusterError> {
        // Missing IDs stay 404 rather than being disguised as unreachable APIs.
        self.get(id).await?;
        let result = match self.connect(id, secrets_client, namespace).await {
            Ok(client) => capabilities(id, client, authorization).await,
            Err(ClusterError::Unavailable | ClusterError::Duplicate) => unknown_capabilities(id),
            Err(error) => return Err(error),
        };
        if result.status == ClusterStatus::Unknown {
            self.mark_observation(id, Err(ClusterError::Unavailable))
                .await?;
        }
        Ok(result)
    }
}
fn decode_cluster(row: Option<Value>) -> Result<RegisteredCluster, ClusterError> {
    serde_json::from_value(row.ok_or(ClusterError::NotFound)?).map_err(Into::into)
}
fn map_database(error: sqlx::Error) -> ClusterError {
    if error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
    {
        ClusterError::Duplicate
    } else {
        ClusterError::Database(error)
    }
}

/// Discovery failures are unknown, not a negative capacity result. API callers
/// should persist that observation and invalidate only this cluster's projection.
pub async fn capabilities(
    cluster_id: Uuid,
    client: Client,
    authorization: &GpuAuthorization,
) -> ClusterCapabilities {
    match discover(cluster_id, client, authorization).await {
        Ok(capabilities) => capabilities,
        Err(_) => unknown_capabilities(cluster_id),
    }
}

fn unknown_capabilities(cluster_id: Uuid) -> ClusterCapabilities {
    ClusterCapabilities {
        cluster_id,
        status: ClusterStatus::Unknown,
        reason: Some("selected cluster discovery unavailable".into()),
        attached_networks: false,
        kubevirt: false,
        gpu: vec![],
    }
}
async fn discover(
    cluster_id: Uuid,
    client: Client,
    authorization: &GpuAuthorization,
) -> Result<ClusterCapabilities, ClusterError> {
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|_| ClusterError::Unavailable)?;
    let crds: Api<DynamicObject> = Api::all_with(
        client.clone(),
        &api_resource("apiextensions.k8s.io/v1", "CustomResourceDefinition"),
    );
    let crds = crds
        .list(&ListParams::default())
        .await
        .map_err(|_| ClusterError::Unavailable)?;
    let has = |name: &str| {
        crds.items
            .iter()
            .any(|c| c.metadata.name.as_deref() == Some(name))
    };
    let vm = has("kubevirts.kubevirt.io");
    let kv = if vm {
        let api: Api<DynamicObject> =
            Api::all_with(client.clone(), &api_resource("kubevirt.io/v1", "KubeVirt"));
        let objects = api
            .list(&ListParams::default())
            .await
            .map_err(|_| ClusterError::Unavailable)?;
        objects
            .items
            .first()
            .map(serde_json::to_value)
            .transpose()?
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let mut attached_networks = has("vpcs.kubeovn.io")
        && has("subnets.kubeovn.io")
        && has("network-attachment-definitions.k8s.cni.cncf.io");
    if attached_networks {
        let daemonsets: Api<k8s_openapi::api::apps::v1::DaemonSet> =
            Api::namespaced(client, "kube-system");
        for name in ["kube-multus-ds", "kube-ovn-cni", "ovs-ovn"] {
            let ready = daemonsets
                .get_opt(name)
                .await
                .map_err(|_| ClusterError::Unavailable)?
                .and_then(|ds| ds.status)
                .is_some_and(|s| {
                    s.desired_number_scheduled > 0 && s.number_ready == s.desired_number_scheduled
                });
            attached_networks &= ready;
        }
    }
    let vm_ready = kv["status"]["conditions"]
        .as_array()
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition["type"] == "Available" && condition["status"] == "True")
        });
    Ok(ClusterCapabilities {
        cluster_id,
        status: ClusterStatus::Ready,
        reason: None,
        attached_networks,
        kubevirt: vm_ready,
        gpu: gpu::catalog(cluster_id, &nodes.items, &kv, authorization),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_and_missing_cluster_are_not_aliases() {
        assert!(check_identity("uid-a", "uid-a").is_ok());
        assert!(matches!(
            check_identity("uid-a", "uid-b"),
            Err(ClusterError::Duplicate)
        ));
        assert!(matches!(decode_cluster(None), Err(ClusterError::NotFound)));
    }
    #[test]
    fn explicit_credentials_never_fall_back() {
        let registration = ClusterRegistration {
            name: "configured-name".into(),
            api_server: "https://127.0.0.1:1".into(),
            credential_secret_ref: "worker/token".into(),
            ca_secret_ref: "worker/ca.crt".into(),
            access_base_url: "https://runtime.example.test".into(),
            labels: BTreeMap::new(),
        };
        assert!(matches!(
            explicit_client(&registration, "", b""),
            Err(ClusterError::Unavailable)
        ));
        assert!(matches!(
            explicit_client(&registration, "invalid", b"not-a-ca"),
            Err(ClusterError::Unavailable)
        ));
        let unknown = unknown_capabilities(Uuid::now_v7());
        assert_eq!(unknown.status, ClusterStatus::Unknown);
        assert!(unknown.reason.is_some());
        assert!(unknown.gpu.is_empty());
        assert!(!unknown.attached_networks);
    }
    #[tokio::test]
    async fn unreachable_registered_api_is_unknown_without_local_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
        let registration = ClusterRegistration {
            name: "unreachable-secondary".into(),
            api_server: "https://127.0.0.1:1".into(),
            credential_secret_ref: "worker/token".into(),
            ca_secret_ref: "worker/ca.crt".into(),
            access_base_url: "https://runtime.example.test".into(),
            labels: BTreeMap::new(),
        };
        let client = explicit_client(
            &registration,
            "invalid-remote-credentials",
            certificate.cert.pem().as_bytes(),
        )?;
        let id = Uuid::now_v7();
        let observed = capabilities(id, client, &GpuAuthorization::default()).await;
        assert_eq!(observed.cluster_id, id);
        assert_eq!(observed.status, ClusterStatus::Unknown);
        assert!(observed.reason.is_some());
        assert!(observed.gpu.is_empty());
        Ok(())
    }
}
