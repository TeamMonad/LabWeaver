//! Project SSH key distribution.
//!
//! Supervisor publishes every subject's public keys in the access snapshot and
//! [`crate::access_sync`] stores them next to the project memberships. Machines
//! consume them through one Secret per project namespace: containers mount it
//! read-only and lw-runtime copies the file for sshd, VMs reference it from
//! KubeVirt `accessCredentials`. The Secret therefore only holds keys of the
//! project's owners and editors.
use crate::{Error, container::Stage, network};
use k8s_openapi::{
    ByteString,
    api::core::v1::Secret,
    apimachinery::pkg::apis::meta::v1::ObjectMeta,
};
use kube::{
    Client,
    api::{Api, DeleteParams, Patch, PatchParams},
};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, sync::OnceLock};
use uuid::Uuid;
pub const SECRET_NAME: &str = "lw-ssh-keys";
pub const SECRET_KEY: &str = "authorized_keys";
const FIELD_MANAGER: &str = "labweaver-resource-keys";
/// The stage worker's cluster client. The access feed is only synced by the
/// worker process, which builds its client from the kubeconfig Secret, so the
/// publisher reuses exactly that identity instead of inferring its own.
static CLUSTER: OnceLock<(Client, Stage)> = OnceLock::new();
pub fn bind_cluster(kube: Client, stage: Stage) {
    let _ = CLUSTER.set((kube, stage));
}
/// Publishes project SSH keys with the client bound by [`bind_cluster`].
pub async fn sync_bound_project_secrets(pool: &PgPool) -> Result<(), Error> {
    let Some((kube, stage)) = CLUSTER.get() else {
        return Err(Error::unavailable(
            "SSH key publisher is not bound to a cluster",
        ));
    };
    sync_project_secrets(pool, kube, *stage).await
}
/// Reconciles one `lw-ssh-keys` Secret per project namespace with the keys of
/// the project's owners and editors. Projects without keys lose the Secret, so
/// a removed key stops authenticating instead of lingering in a mounted volume.
pub async fn sync_project_secrets(
    pool: &PgPool,
    kube: &Client,
    stage: Stage,
) -> Result<(), Error> {
    let rows = sqlx::query(
        "SELECT m.project_id,k.public_key FROM resource.access_members m \
         JOIN resource.access_ssh_keys k ON k.issuer=m.issuer AND k.subject_id=m.subject_id \
         WHERE m.role IN ('owner','editor') AND EXISTS (\
           SELECT 1 FROM resource.resource_locations l WHERE l.project_id=m.project_id \
           AND l.kind IN ('container','vm') AND l.owner_service IN ('project','workspace','experiment') \
           AND l.lifecycle IN ('creating','ready','stopped')) ORDER BY m.project_id,k.id",
    )
    .fetch_all(pool)
    .await?;
    let mut authorized: BTreeMap<Uuid, String> = BTreeMap::new();
    for row in rows {
        let project: Uuid = row.try_get("project_id")?;
        let public_key: String = row.try_get("public_key")?;
        if public_key.contains(['\n', '\r']) {
            continue;
        }
        let keys = authorized.entry(project).or_default();
        keys.push_str(&public_key);
        keys.push('\n');
    }
    let projects: Vec<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM resource.access_projects ORDER BY project_id")
            .fetch_all(pool)
            .await?;
    for project in projects {
        let namespace = network::namespace_name(stage, project);
        match publish(kube, &namespace, authorized.get(&project)).await {
            Ok(()) => {}
            Err(error) => tracing::warn!(
                event = "resource.ssh_keys.failed",
                %namespace,
                diagnostic_code = %error.code
            ),
        }
    }
    Ok(())
}
async fn publish(
    kube: &Client,
    namespace: &str,
    authorized: Option<&String>,
) -> Result<(), Error> {
    let api: Api<Secret> = Api::namespaced(kube.clone(), namespace);
    let current = api.get_opt(SECRET_NAME).await.map_err(kubernetes)?;
    let desired = match authorized {
        Some(text) => text,
        None => {
            if current.is_some() {
                match api.delete(SECRET_NAME, &DeleteParams::default()).await {
                    Ok(_) => {}
                    Err(kube::Error::Api(error)) if error.code == 404 => {}
                    Err(error) => return Err(kubernetes(error)),
                }
            }
            return Ok(());
        }
    };
    let unchanged = current
        .as_ref()
        .and_then(|secret| secret.data.as_ref())
        .and_then(|data| data.get(SECRET_KEY))
        .is_some_and(|value| value.0 == desired.as_bytes());
    if unchanged {
        return Ok(());
    }
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some(SECRET_NAME.into()),
            namespace: Some(namespace.into()),
            labels: Some(BTreeMap::from([(
                "labweaver.io/ssh-keys".into(),
                "project".into(),
            )])),
            ..ObjectMeta::default()
        },
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([(
            SECRET_KEY.to_owned(),
            ByteString(desired.as_bytes().to_vec()),
        )])),
        ..Secret::default()
    };
    match api
        .patch(
            SECRET_NAME,
            &PatchParams::apply(FIELD_MANAGER).force(),
            &Patch::Apply(secret),
        )
        .await
    {
        Ok(_) => Ok(()),
        // The project namespace appears with its first resource; the next
        // access tick publishes the keys again once it exists.
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(()),
        Err(error) => Err(kubernetes(error)),
    }
}
fn kubernetes(error: kube::Error) -> Error {
    Error::from(crate::container::CoreError::from(error))
}
