use crate::{Error, gpu::{self, GpuAuthorization, GpuMode}, network::api_resource};
use contracts::resource::{ClusterCapabilities, ClusterGpuCapability, ClusterStatus};
use k8s_openapi::api::core::v1::{Namespace, Node};
use kube::{Api, Client, api::ListParams, core::DynamicObject};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

// Only deployment configuration can construct this. Never serialize or log locators.
#[derive(Clone)]
pub struct Primary {
    pub(crate) api_server: String,
    credential: String,
    ca: String,
    pub(crate) access: String,
}

impl Primary {
    pub fn new(api_server: String, credential: &str, ca: &str, access: String) -> Result<Self, ClusterError> {
        for endpoint in [&api_server, &access] {
            let url = url::Url::parse(endpoint).map_err(|_| ClusterError::Invalid("Invalid cluster URL"))?;
            if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
                || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
            {
                return Err(ClusterError::Invalid("Expected credential-free HTTPS cluster URL"));
            }
        }
        Ok(Self { api_server, credential: credential.into(), ca: ca.into(), access })
    }

    pub(crate) async fn register(
        &self, tx: &mut Transaction<'_, Postgres>, id: Uuid, uid: &str,
    ) -> Result<(), Error> {
        // The worker and an administrator may race on first registration. Only
        // an exact identity match counts as success; never refresh the Lease here.
        sqlx::query("INSERT INTO resource.clusters(id,name,kube_system_uid,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,'primary',$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
            .bind(id).bind(uid).bind(&self.api_server).bind(&self.credential).bind(&self.ca)
            .bind(&self.access).execute(&mut **tx).await?;
        let found: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM resource.clusters WHERE id=$1 AND name='primary' AND kube_system_uid=$2 FOR UPDATE"
        ).bind(id).bind(uid).fetch_optional(&mut **tx).await?;
        if found.is_none() {
            return Err(Error::conflict("Physical cluster registration mismatch"));
        }
        Ok(())
    }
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
}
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
pub(crate) fn unknown_capabilities(cluster_id: Uuid) -> ClusterCapabilities {
    ClusterCapabilities {
        cluster_id,
        status: ClusterStatus::Unknown,
        reason: Some("selected cluster discovery unavailable".into()),
        attached_networks: None,
        kubevirt: None,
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
    // Read the four named registrations, not every CRD and its full schema.
    let (vm, vpcs, subnets, attachments) = tokio::try_join!(
        crds.get_metadata_opt("kubevirts.kubevirt.io"),
        crds.get_metadata_opt("vpcs.kubeovn.io"),
        crds.get_metadata_opt("subnets.kubeovn.io"),
        crds.get_metadata_opt("network-attachment-definitions.k8s.cni.cncf.io"),
    )
    .map_err(|_| ClusterError::Unavailable)?;
    let kv = if vm.is_some() {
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
    let mut attached_networks = vpcs.is_some() && subnets.is_some() && attachments.is_some();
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
        attached_networks: Some(attached_networks),
        kubevirt: Some(vm_ready),
        gpu: gpu::catalog(cluster_id, &nodes.items, &kv, authorization)
            .into_iter()
            .map(|entry| {
                let requires_vm = matches!(entry.mode, GpuMode::VmPassthrough | GpuMode::VmVgpu);
                ClusterGpuCapability {
                    id: entry.id,
                    mode: match entry.mode {
                        GpuMode::Exclusive => "exclusive",
                        GpuMode::Mig => "mig",
                        GpuMode::TimeSlice => "time_slice",
                        GpuMode::VmPassthrough => "vm_passthrough",
                        GpuMode::VmVgpu => "vm_vgpu",
                    }.into(),
                    resource_name: entry.resource_name,
                    device_model: entry.device_model,
                    profile: entry.profile,
                    memory_mib: entry.memory_mib,
                    sharing_replicas: entry.sharing_replicas,
                    available: entry.available && (!requires_vm || vm_ready),
                    reason: if requires_vm && !vm_ready {
                        Some("KubeVirt unavailable".into())
                    } else {
                        entry.reason
                    },
                }
            }).collect(),
    })
}
