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
    api::core::v1::{Namespace, Secret},
    apimachinery::pkg::apis::meta::v1::ObjectMeta,
};
use kube::{
    Client, ResourceExt,
    api::{Api, ListParams, PostParams},
};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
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
/// Identity is the OpenSSH algorithm and decoded key, never its free-form comment.
pub(crate) fn canonical_public_key(line: &str) -> Option<String> {
    let line = line.trim();
    if line.len() > 16 * 1024 || line.chars().any(char::is_control) {
        return None;
    }
    let mut key = ssh_key::PublicKey::from_openssh(line).ok()?;
    match key.key_data() {
        ssh_key::public::KeyData::Ed25519(_)
        | ssh_key::public::KeyData::Rsa(_)
        | ssh_key::public::KeyData::Ecdsa(_)
        | ssh_key::public::KeyData::SkEd25519(_)
        | ssh_key::public::KeyData::SkEcdsaSha2NistP256(_) => {}
        _ => return None,
    }
    key.set_comment("");
    key.to_openssh().ok()
}

// Bulk reconciliation only exposes keys to projects that already own an eligible
// machine, never idle or sandbox-only namespaces. An explicit single-project
// read must work before the project's first machine row is inserted.
async fn key_sets(
    pool: &PgPool,
    project: Option<Uuid>,
) -> Result<BTreeMap<Uuid, BTreeSet<String>>, Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT m.project_id,k.public_key FROM resource.access_members m \
         JOIN resource.access_subjects s USING (issuer,subject_id) \
         JOIN resource.access_ssh_keys k USING (issuer,subject_id) \
         WHERE m.role IN ('owner','editor') AND (s.account_status IS NULL OR s.account_status='active') \
         AND ($1::uuid IS NULL OR m.project_id=$1) AND ($1::uuid IS NOT NULL OR EXISTS (\
             SELECT 1 FROM resource.resource_locations l WHERE l.project_id=m.project_id \
             AND l.kind IN ('container','vm') AND l.owner_service IN ('project','workspace','experiment') \
             AND l.lifecycle IN ('creating','ready','stopped')))",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut sets = BTreeMap::<Uuid, BTreeSet<String>>::new();
    for (project, line) in rows {
        if let Some(key) = canonical_public_key(&line) {
            sets.entry(project).or_default().insert(key);
        }
    }
    Ok(sets)
}

pub(crate) async fn project_keys(pool: &PgPool, project: Uuid) -> Result<BTreeSet<String>, Error> {
    Ok(key_sets(pool, Some(project)).await?.remove(&project).unwrap_or_default())
}

/// A non-optional KubeVirt access credential must exist before virt-launcher
/// starts, even in a brand new namespace and even when nobody has a key yet.
pub(crate) async fn ensure_vm_keys(
    pool: &PgPool,
    kube: &Client,
    namespace: &str,
    project: Uuid,
) -> Result<(), Error> {
    let keys = project_keys(pool, project).await?;
    publish(kube, namespace, &keys).await
}

pub async fn sync_project_secrets(
    pool: &PgPool,
    kube: &Client,
    stage: Stage,
) -> Result<(), Error> {
    // Include idle namespaces: a newly created machine must not be able to
    // mount stale keys left by a previous one. A removed project also needs
    // an empty projection until the namespace is actually reclaimed.
    let selector = format!("labweaver.io/stage={},labweaver.io/project-id", stage.as_str());
    let namespaces = Api::<Namespace>::all(kube.clone())
        .list_metadata(&ListParams::default().labels(&selector))
        .await
        .map_err(kubernetes)?;
    let authorized = key_sets(pool, None).await?;
    let empty = BTreeSet::new();
    for ns in namespaces {
        let Some(project) = ns.labels().get("labweaver.io/project-id")
            .and_then(|id| id.parse::<Uuid>().ok()) else {
            continue;
        };
        let namespace = network::namespace_name(stage, project);
        if ns.metadata.name.as_deref() != Some(&namespace) || ns.metadata.deletion_timestamp.is_some() {
            continue;
        }
        if let Err(error) = publish(kube, &namespace, authorized.get(&project).unwrap_or(&empty)).await {
            tracing::warn!(
                event = "resource.ssh_keys.failed",
                %namespace,
                diagnostic_code = %error.code
            );
        }
    }
    Ok(())
}

fn authorized_keys(keys: &BTreeSet<String>) -> ByteString {
    let mut text = Vec::with_capacity(keys.iter().map(|key| key.len() + 1).sum());
    for key in keys {
        text.extend_from_slice(key.as_bytes());
        text.push(b'\n');
    }
    ByteString(text)
}

async fn publish(kube: &Client, namespace: &str, keys: &BTreeSet<String>) -> Result<(), Error> {
    let api: Api<Secret> = Api::namespaced(kube.clone(), namespace);
    let current = api.get_opt(SECRET_NAME).await.map_err(kubernetes)?;
    // KubeVirt reads every file in the Secret. Replace the entire data map,
    // including a zero-length file on last-key removal: deleting the Secret
    // would leave the previous projection mounted and block subsequent boots.
    let desired = authorized_keys(keys);
    let params = PostParams {
        field_manager: Some(FIELD_MANAGER.into()),
        ..PostParams::default()
    };
    if let Some(mut secret) = current {
        if secret.metadata.labels.as_ref().and_then(|l| l.get("labweaver.io/ssh-keys"))
            .is_none_or(|label| label != "project")
        {
            return Err(crate::container::CoreError::IdentityChanged.into());
        }
        if secret.data.as_ref().is_some_and(|data| {
            data.len() == 1 && data.get(SECRET_KEY) == Some(&desired)
        }) {
            return Ok(());
        }
        secret.data = Some(BTreeMap::from([(SECRET_KEY.into(), desired)]));
        api.replace(SECRET_NAME, &params, &secret).await.map_err(kubernetes)?;
    } else {
        let secret = Secret {
            metadata: ObjectMeta {
                name: Some(SECRET_NAME.into()),
                namespace: Some(namespace.into()),
                labels: Some(BTreeMap::from([("labweaver.io/ssh-keys".into(), "project".into())])),
                ..ObjectMeta::default()
            },
            type_: Some("Opaque".into()),
            data: Some(BTreeMap::from([(SECRET_KEY.into(), desired)])),
            ..Secret::default()
        };
        api.create(&params, &secret).await.map_err(kubernetes)?;
    }
    Ok(())
}
fn kubernetes(error: kube::Error) -> Error {
    Error::from(crate::container::CoreError::from(error))
}

#[cfg(test)]
mod guest_access {
    use super::*;

    #[test]
    fn last_revocation_replaces_the_authorized_keys_file_with_zero_bytes() {
        let mut keys = BTreeSet::from(["one".to_string(), "two".to_string()]);
        assert_eq!(authorized_keys(&keys).0, b"one\ntwo\n");
        keys.remove("one");
        assert_eq!(authorized_keys(&keys).0, b"two\n");
        keys.clear();
        assert!(authorized_keys(&keys).0.is_empty());
    }
}

#[cfg(test)]
mod postgres_keys {
    use super::*;
    use test_support::{TestResult, postgres};

    fn public_key(byte: u8) -> String {
        let key = ssh_key::public::Ed25519PublicKey([byte; 32]);
        ssh_key::PublicKey::from(key).to_openssh().unwrap()
    }

    async fn add_member(
        pool: &PgPool,
        project: Uuid,
        subject: &str,
        role: &str,
        status: &str,
        public_key: &str,
    ) -> TestResult {
        sqlx::query(
            "INSERT INTO resource.access_subjects(issuer,subject_id,account_status) VALUES('issuer',$1,$2)",
        )
        .bind(subject)
        .bind(status)
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO resource.access_ssh_keys(id,issuer,subject_id,public_key,fingerprint) VALUES($1,'issuer',$2,$3,$4)",
        )
        .bind(Uuid::now_v7())
        .bind(subject)
        .bind(public_key)
        .bind(format!("fp-{subject}"))
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO resource.access_members(project_id,issuer,subject_id,role) VALUES($1,'issuer',$2,$3)",
        )
        .bind(project)
        .bind(subject)
        .bind(role)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn add_machine(
        pool: &PgPool,
        project: Uuid,
        cluster: Uuid,
        owner_service: &str,
    ) -> TestResult {
        sqlx::query(
            "INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle) VALUES($1,$2,$2,$3,$4,$2,'container','ready')",
        )
        .bind(Uuid::now_v7())
        .bind(project)
        .bind(cluster)
        .bind(owner_service)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn first_project_read_is_explicit_and_bulk_never_exposes_sandbox() -> TestResult {
        postgres::run(|pool| async move {
            let project = Uuid::now_v7();
            let sandbox_project = Uuid::now_v7();
            let cluster = Uuid::now_v7();
            for id in [project, sandbox_project] {
                sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'key scope',$1)")
                    .bind(id)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resource.access_projects(project_id) VALUES($1)")
                    .bind(id)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,$2,'https://api.invalid','credential','ca','https://access.invalid')")
                .bind(cluster)
                .bind(cluster.to_string())
                .execute(&pool)
                .await?;

            let owner_key = public_key(1);
            let editor_key = public_key(2);
            let viewer_key = public_key(3);
            let disabled_key = public_key(4);
            let sandbox_key = public_key(5);
            add_member(&pool, project, "owner", "owner", "active", &owner_key).await?;
            add_member(&pool, project, "editor", "editor", "active", &editor_key).await?;
            add_member(&pool, project, "viewer", "viewer", "active", &viewer_key).await?;
            add_member(&pool, project, "disabled", "owner", "disabled", &disabled_key).await?;
            add_member(&pool, sandbox_project, "sandbox", "owner", "active", &sandbox_key).await?;

            let expected = BTreeSet::from([
                canonical_public_key(&owner_key).unwrap(),
                canonical_public_key(&editor_key).unwrap(),
            ]);
            assert_eq!(project_keys(&pool, project).await?, expected);
            assert!(
                key_sets(&pool, None).await?.is_empty(),
                "bulk sync must clear idle project namespaces"
            );

            add_machine(&pool, sandbox_project, cluster, "sandbox").await?;
            let bulk = key_sets(&pool, None).await?;
            assert!(
                !bulk.contains_key(&sandbox_project),
                "sandbox-only projects must never receive project SSH keys"
            );
            assert!(!bulk.contains_key(&project));

            add_machine(&pool, project, cluster, "project").await?;
            let bulk = key_sets(&pool, None).await?;
            assert_eq!(bulk.get(&project), Some(&expected));
            assert!(!bulk.contains_key(&sandbox_project));

            sqlx::query("UPDATE resource.access_subjects SET account_status='disabled' WHERE issuer='issuer' AND subject_id='editor'")
                .execute(&pool)
                .await?;
            assert_eq!(
                project_keys(&pool, project).await?,
                BTreeSet::from([canonical_public_key(&owner_key).unwrap()])
            );

            sqlx::query("DELETE FROM resource.access_projects WHERE project_id=$1")
                .bind(project)
                .execute(&pool)
                .await?;
            assert!(project_keys(&pool, project).await?.is_empty());
            assert!(key_sets(&pool, None).await?.get(&project).is_none());
            Ok(())
        })
        .await
    }
}
