//! Per-resource restic backup CronJobs.
//!
//! Every `backing: local` Volume (including the Workspace shared directories,
//! which the Workspace service creates as Volume resources) gets one CronJob in
//! its project namespace. The CronJob is pinned to the node that bound the
//! volume's PV, mounts the claim read-only at `/data` and writes into the stage
//! object store at `backups/projects/<project>/<resource>`. The restic image
//! and the bucket come from the platform settings; the password and S3
//! credentials are copied from the service configuration into a project
//! Secret, never inlined into the container spec.
//!
//! Sandbox scratch volumes are not Volume resources, and `backing: network`
//! volumes live on the NFS data share that the platform backup CronJob covers,
//! so the worker only reconciles local claims.
use crate::{
    Error,
    container::{ResourceRef, Stage},
    network,
    settings::{BackupS3, Platform},
    worker::Worker,
};
use k8s_openapi::{
    ByteString,
    api::core::v1::{ConfigMap, Secret},
    apimachinery::pkg::apis::meta::v1::ObjectMeta,
};
use kube::{
    Api, Client,
    api::{DeleteParams, Patch, PatchParams, PropagationPolicy},
    core::DynamicObject,
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::BTreeMap,
    time::Duration,
};
use uuid::Uuid;
pub const INTERVAL: Duration = Duration::from_secs(300);
const FIELD_MANAGER: &str = "labweaver-resource-backup";
const SECRET_NAME: &str = "lw-backup-restic";
const CA_CONFIG_MAP: &str = "lw-backup-ca";
const CA_MOUNT_PATH: &str = "/etc/labweaver/ca.crt";
const SCHEDULE: &str = "23 4 * * *";
/// The restic image and S3 destination every project backup writes to, plus
/// the credentials lifted from the Resource service configuration.
#[derive(Clone)]
pub struct Backup {
    restic_image: String,
    endpoint: url::Url,
    bucket: String,
    password: String,
    access_key: String,
    secret_key: String,
    ca_pem: Option<Vec<u8>>,
}
/// One claim that must be backed up. The namespace comes from the observed PVC
/// reference so a stale project label can never point the CronJob elsewhere.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeTarget {
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub namespace: String,
    pub claim: String,
}
/// Builds the backup settings from the rendered service configuration. All of
/// `resticImage`, `backupS3` and the password file must be present together;
/// when none is configured backups are disabled and the worker creates no
/// CronJob (it reports the state once instead of skipping silently).
pub fn from_config(
    config: &crate::settings::Config,
    platform: &Platform,
    access_key: String,
    secret_key: String,
) -> Result<Option<Backup>, String> {
    if platform.restic_image.is_empty()
        && platform.backup_s3.is_none()
        && config.restic_password_secret_ref.is_none()
    {
        return Ok(None);
    }
    let password = config
        .restic_password_secret_ref
        .as_ref()
        .map(|path| crate::settings::read_secret(path))
        .transpose()?;
    let ca_pem = platform
        .transfer_ca_file
        .as_ref()
        .map(|path| std::fs::read(path).map_err(|_| "backup CA bundle unreadable".to_owned()))
        .transpose()?;
    settings(
        &platform.restic_image,
        platform.backup_s3.as_ref(),
        password.as_deref(),
        access_key,
        secret_key,
        ca_pem,
    )
}
#[allow(clippy::too_many_arguments)]
fn settings(
    restic_image: &str,
    backup_s3: Option<&BackupS3>,
    password: Option<&str>,
    access_key: String,
    secret_key: String,
    ca_pem: Option<Vec<u8>>,
) -> Result<Option<Backup>, String> {
    match (restic_image.is_empty(), backup_s3, password) {
        (true, None, None) => Ok(None),
        (false, Some(s3), Some(password)) => Ok(Some(Backup {
            restic_image: restic_image.to_owned(),
            endpoint: s3.endpoint.clone(),
            bucket: s3.bucket.clone(),
            password: password.to_owned(),
            access_key,
            secret_key,
            ca_pem,
        })),
        _ => Err(
            "resticImage, backupS3 and resticPasswordSecretRef must be configured together".into(),
        ),
    }
}
pub fn name(resource_id: Uuid) -> String {
    format!("backup-{}", &resource_id.simple().to_string()[..8])
}
pub fn repository(backup: &Backup, project_id: Uuid, resource_id: Uuid) -> String {
    format!(
        "s3:{}/{}/projects/{}/{}",
        backup.endpoint.as_str().trim_end_matches('/'),
        backup.bucket,
        project_id.simple(),
        resource_id.simple()
    )
}
/// Local Volume claims of this cluster whose PVC reference is already known.
pub async fn claims(
    pool: &sqlx::PgPool,
    cluster_id: Uuid,
    project_scope: Option<Uuid>,
) -> Result<Vec<VolumeTarget>, Error> {
    let rows = sqlx::query(
        "SELECT resource_id,project_id,refs FROM resource.resource_locations \
         WHERE cluster_id=$1 AND kind='volume' AND lifecycle IN ('creating','ready','stopped') \
           AND COALESCE(spec->>'backing','local')='local' \
           AND ($2::uuid IS NULL OR project_id=$2) ORDER BY resource_id",
    )
    .bind(cluster_id)
    .bind(project_scope)
    .fetch_all(pool)
    .await?;
    let mut targets = Vec::with_capacity(rows.len());
    for row in rows {
        let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        let Some(claim) = refs
            .iter()
            .find(|reference| reference.kind == "PersistentVolumeClaim")
        else {
            continue;
        };
        targets.push(VolumeTarget {
            resource_id: row.try_get("resource_id")?,
            project_id: row.try_get("project_id")?,
            namespace: claim.namespace.clone(),
            claim: claim.name.clone(),
        });
    }
    Ok(targets)
}
pub async fn tick(worker: &Worker) -> Result<(), Error> {
    let Some(backup) = worker.backup.as_ref() else {
        return Ok(());
    };
    for target in claims(&worker.store.pool, worker.cluster_id, worker.project_scope).await? {
        if let Err(error) = ensure(worker, backup, &target).await {
            tracing::warn!(
                event = "resource.backup.reconcile_failed",
                resource_id = %target.resource_id,
                diagnostic_code = error.code,
                detail = %error.detail
            );
        }
    }
    Ok(())
}
async fn ensure(worker: &Worker, backup: &Backup, target: &VolumeTarget) -> Result<(), Error> {
    let claim: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &target.namespace,
        &network::api_resource("v1", "PersistentVolumeClaim"),
    );
    let pvc = match claim.get_opt(&target.claim).await {
        Ok(Some(pvc)) => pvc,
        // The namespace may have been reclaimed; the next tick drops the target.
        Ok(None) => return Ok(()),
        Err(kube::Error::Api(error)) if error.code == 404 => return Ok(()),
        Err(error) => return Err(crate::container::CoreError::from(error).into()),
    };
    let Some(node) = volume_node(worker.kube.clone(), &pvc).await? else {
        // WaitForFirstConsumer volumes have no node until their first consumer
        // is scheduled; the CronJob appears once the PV is placed.
        tracing::debug!(
            event = "resource.backup.waiting_for_placement",
            resource_id = %target.resource_id
        );
        return Ok(());
    };
    apply_secret(worker, backup, &target.namespace).await?;
    if backup.ca_pem.is_some() {
        apply_ca(worker, backup, &target.namespace).await?;
    }
    apply_policy(worker, target).await?;
    apply_cronjob(worker, backup, target, &node).await?;
    Ok(())
}
async fn volume_node(kube: Client, pvc: &DynamicObject) -> Result<Option<String>, Error> {
    if let Some(node) = selected_node(pvc) {
        return Ok(Some(node));
    }
    let Some(volume) = pvc.data["spec"]["volumeName"].as_str() else {
        return Ok(None);
    };
    let api: Api<DynamicObject> =
        Api::all_with(kube, &network::api_resource("v1", "PersistentVolume"));
    match api.get_opt(volume).await {
        Ok(Some(pv)) => Ok(node_from_affinity(&pv.data["spec"]["nodeAffinity"])),
        Ok(None) => Ok(None),
        Err(error) => Err(crate::container::CoreError::from(error).into()),
    }
}
fn selected_node(pvc: &DynamicObject) -> Option<String> {
    pvc.metadata
        .annotations
        .as_ref()?
        .get("volume.kubernetes.io/selected-node")
        .filter(|node| !node.is_empty())
        .cloned()
}
/// Reads the hostname from a PV's required node affinity. Local PVs express
/// their placement either as a `kubernetes.io/hostname` match expression or as
/// a `metadata.name` match field.
pub fn node_from_affinity(affinity: &Value) -> Option<String> {
    for term in affinity["required"]["nodeSelectorTerms"].as_array()? {
        for expression in term["matchExpressions"].as_array().into_iter().flatten() {
            if expression["key"] == "kubernetes.io/hostname"
                && expression["operator"] == "In"
                && let Some(node) = expression["values"]
                    .as_array()
                    .and_then(|values| values.first())
                    .and_then(Value::as_str)
            {
                return Some(node.to_owned());
            }
        }
        for field in term["matchFields"].as_array().into_iter().flatten() {
            if field["key"] == "metadata.name"
                && let Some(node) = field["values"]
                    .as_array()
                    .and_then(|values| values.first())
                    .and_then(Value::as_str)
            {
                return Some(node.to_owned());
            }
        }
    }
    None
}
async fn apply_secret(worker: &Worker, backup: &Backup, namespace: &str) -> Result<(), Error> {
    let api: Api<Secret> = Api::namespaced(worker.kube.clone(), namespace);
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some(SECRET_NAME.into()),
            namespace: Some(namespace.into()),
            labels: Some(BTreeMap::from([(
                "labweaver.io/backup".into(),
                "restic".into(),
            )])),
            ..ObjectMeta::default()
        },
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([
            (
                "password".to_owned(),
                ByteString(backup.password.as_bytes().to_vec()),
            ),
            (
                "access-key".to_owned(),
                ByteString(backup.access_key.as_bytes().to_vec()),
            ),
            (
                "secret-key".to_owned(),
                ByteString(backup.secret_key.as_bytes().to_vec()),
            ),
        ])),
        ..Secret::default()
    };
    api.patch(
        SECRET_NAME,
        &PatchParams::apply(FIELD_MANAGER).force(),
        &Patch::Apply(secret),
    )
    .await
    .map(|_| ())
    .map_err(|error| crate::container::CoreError::from(error).into())
}
async fn apply_ca(worker: &Worker, backup: &Backup, namespace: &str) -> Result<(), Error> {
    let api: Api<ConfigMap> = Api::namespaced(worker.kube.clone(), namespace);
    let pem = backup
        .ca_pem
        .as_ref()
        .and_then(|pem| String::from_utf8(pem.clone()).ok())
        .ok_or_else(|| Error::invalid("backup CA bundle is not UTF-8 PEM"))?;
    let config = ConfigMap {
        metadata: ObjectMeta {
            name: Some(CA_CONFIG_MAP.into()),
            namespace: Some(namespace.into()),
            labels: Some(BTreeMap::from([(
                "labweaver.io/backup".into(),
                "restic".into(),
            )])),
            ..ObjectMeta::default()
        },
        data: Some(BTreeMap::from([("ca.crt".to_owned(), pem)])),
        ..ConfigMap::default()
    };
    api.patch(
        CA_CONFIG_MAP,
        &PatchParams::apply(FIELD_MANAGER).force(),
        &Patch::Apply(config),
    )
    .await
    .map(|_| ())
    .map_err(|error| crate::container::CoreError::from(error).into())
}
async fn apply_policy(worker: &Worker, target: &VolumeTarget) -> Result<(), Error> {
    let api: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &target.namespace,
        &network::api_resource("cilium.io/v2", "CiliumNetworkPolicy"),
    );
    let policy = policy(&worker.namespace, worker.stage, target)?;
    api.patch(
        &name(target.resource_id),
        &PatchParams::apply(FIELD_MANAGER).force(),
        &Patch::Apply(policy),
    )
    .await
    .map(|_| ())
    .map_err(|error| crate::container::CoreError::from(error).into())
}
/// The backup Pod is not selected by the resource CNP, so it needs its own
/// egress allowance: cluster DNS and the stage object store only. Ingress stays
/// empty because restic only writes.
pub fn policy(
    platform_namespace: &str,
    stage: Stage,
    target: &VolumeTarget,
) -> Result<DynamicObject, Error> {
    network::dynamic(
        "cilium.io/v2",
        "CiliumNetworkPolicy",
        json!({
            "metadata": {
                "name": name(target.resource_id),
                "namespace": target.namespace,
                "labels": {
                    "labweaver.io/stage": stage.as_str(),
                    "labweaver.io/project-id": target.project_id,
                    "labweaver.io/resource-id": target.resource_id,
                    "labweaver.io/backup": "true",
                },
            },
            "spec": {
                "endpointSelector": {"matchLabels": {"labweaver.io/resource-id": target.resource_id.to_string(), "labweaver.io/backup": "true"}},
                "ingress": [],
                "egress": [
                    {
                        "toEndpoints": [{"matchLabels": {"k8s:io.kubernetes.pod.namespace": "kube-system", "k8s-app": "kube-dns"}}],
                        "toPorts": [{"ports": [{"port": "53", "protocol": "UDP"}, {"port": "53", "protocol": "TCP"}]}],
                    },
                    {
                        "toServices": [{"k8sService": {"namespace": platform_namespace, "serviceName": "minio"}}],
                        "toPorts": [{"ports": [{"port": "9000", "protocol": "TCP"}]}],
                    },
                ],
            },
        }),
    )
    .map_err(Into::into)
}
async fn apply_cronjob(
    worker: &Worker,
    backup: &Backup,
    target: &VolumeTarget,
    node: &str,
) -> Result<(), Error> {
    let api = cronjob_api(worker.kube.clone(), &target.namespace);
    let object = cronjob(backup, target, node, worker.stage)?;
    api.patch(
        &name(target.resource_id),
        &PatchParams::apply(FIELD_MANAGER).force(),
        &Patch::Apply(object),
    )
    .await
    .map(|_| ())
    .map_err(|error| crate::container::CoreError::from(error).into())
}
fn cronjob_api(kube: Client, namespace: &str) -> Api<DynamicObject> {
    Api::namespaced_with(
        kube,
        namespace,
        &kube::core::ApiResource::from_gvk_with_plural(
            &kube::core::GroupVersionKind::gvk("batch", "v1", "CronJob"),
            "cronjobs",
        ),
    )
}
/// Pure CronJob renderer: one daily backup of the claim at `/data`, pinned to
/// the volume's node, sized for the project ResourceQuota, and shaped to pass
/// the project-pods VAP (`labweaver-user`, `hostUsers: false`).
pub fn cronjob(
    backup: &Backup,
    target: &VolumeTarget,
    node: &str,
    stage: Stage,
) -> Result<DynamicObject, Error> {
    let repository = repository(backup, target.project_id, target.resource_id);
    let script = format!(
        "set -eu\nrestic snapshots --no-lock >/dev/null 2>&1 || restic init\nrestic backup /data --tag resource={} --host {}\nrestic forget --keep-daily 7 --prune",
        target.resource_id, target.project_id
    );
    let mut env = vec![
        json!({"name": "RESTIC_REPOSITORY", "value": repository}),
        json!({"name": "RESTIC_PASSWORD", "valueFrom": {"secretKeyRef": {"name": SECRET_NAME, "key": "password"}}}),
        json!({"name": "AWS_ACCESS_KEY_ID", "valueFrom": {"secretKeyRef": {"name": SECRET_NAME, "key": "access-key"}}}),
        json!({"name": "AWS_SECRET_ACCESS_KEY", "valueFrom": {"secretKeyRef": {"name": SECRET_NAME, "key": "secret-key"}}}),
        json!({"name": "AWS_DEFAULT_REGION", "value": "us-east-1"}),
        json!({"name": "RESTIC_CACHE_DIR", "value": "/tmp/restic-cache"}),
    ];
    let mut mounts = vec![
        json!({"name": "data", "mountPath": "/data", "readOnly": true}),
        json!({"name": "tmp", "mountPath": "/tmp"}),
    ];
    let mut volumes = vec![
        json!({"name": "data", "persistentVolumeClaim": {"claimName": target.claim, "readOnly": true}}),
        json!({"name": "tmp", "emptyDir": {}}),
    ];
    if backup.ca_pem.is_some() {
        env.push(json!({"name": "SSL_CERT_FILE", "value": CA_MOUNT_PATH}));
        mounts.push(json!({"name": "ca", "mountPath": CA_MOUNT_PATH, "subPath": "ca.crt", "readOnly": true}));
        volumes.push(json!({"name": "ca", "configMap": {"name": CA_CONFIG_MAP, "items": [{"key": "ca.crt", "path": "ca.crt"}]}}));
    }
    network::dynamic(
        "batch/v1",
        "CronJob",
        json!({
            "metadata": {
                "name": name(target.resource_id),
                "namespace": target.namespace,
                "labels": {
                    "labweaver.io/stage": stage.as_str(),
                    "labweaver.io/project-id": target.project_id,
                    "labweaver.io/resource-id": target.resource_id,
                    "labweaver.io/backup": "true",
                    "app": "lw-backup",
                },
            },
            "spec": {
                "schedule": SCHEDULE,
                "concurrencyPolicy": "Forbid",
                "successfulJobsHistoryLimit": 1,
                "failedJobsHistoryLimit": 1,
                "jobTemplate": {
                    "metadata": {"labels": {
                        "labweaver.io/stage": stage.as_str(),
                        "labweaver.io/project-id": target.project_id,
                        "labweaver.io/resource-id": target.resource_id,
                        "labweaver.io/backup": "true",
                    }},
                    "spec": {
                        "backoffLimit": 2,
                        "activeDeadlineSeconds": 10800,
                        "ttlSecondsAfterFinished": 86400,
                        "template": {
                            "metadata": {"labels": {
                                "labweaver.io/stage": stage.as_str(),
                                "labweaver.io/project-id": target.project_id,
                                "labweaver.io/resource-id": target.resource_id,
                                "labweaver.io/backup": "true",
                            }},
                            "spec": {
                                "restartPolicy": "OnFailure",
                                "runtimeClassName": "labweaver-user",
                                "hostUsers": false,
                                "automountServiceAccountToken": false,
                                "enableServiceLinks": false,
                                "priorityClassName": "lw-user",
                                "nodeSelector": {"kubernetes.io/hostname": node},
                                "securityContext": {
                                    "runAsUser": 0,
                                    "runAsGroup": 0,
                                    "runAsNonRoot": false,
                                    "seccompProfile": {"type": "RuntimeDefault"},
                                },
                                "containers": [{
                                    "name": "restic",
                                    "image": backup.restic_image,
                                    "command": ["sh", "-c", script],
                                    "env": env,
                                    "resources": {
                                        "requests": {"cpu": "50m", "memory": "128Mi", "ephemeral-storage": "256Mi"},
                                        "limits": {"cpu": "1", "memory": "1Gi", "ephemeral-storage": "1Gi"},
                                    },
                                    "securityContext": {
                                        "allowPrivilegeEscalation": false,
                                        "readOnlyRootFilesystem": true,
                                        // The workspace files belong to uid 1000
                                        // inside the node-wide user namespace;
                                        // root without DAC_OVERRIDE cannot read
                                        // e.g. 0600 files. The capability is
                                        // namespaced and in the baseline allowlist.
                                        "capabilities": {"drop": ["ALL"], "add": ["DAC_OVERRIDE"]},
                                    },
                                    "volumeMounts": mounts,
                                }],
                                "volumes": volumes,
                            },
                        },
                    },
                },
            },
        }),
    )
    .map_err(Into::into)
}
/// Removes the CronJob (and through its owner references the Job history) plus
/// the per-volume network policy when a Volume is deleted.
pub async fn remove(worker: &Worker, resource_id: Uuid, project_id: Uuid) -> Result<(), Error> {
    let namespace = network::namespace_name(worker.stage, project_id);
    let name = name(resource_id);
    let cronjob = cronjob_api(worker.kube.clone(), &namespace);
    let params = DeleteParams {
        propagation_policy: Some(PropagationPolicy::Background),
        ..DeleteParams::default()
    };
    match cronjob.delete(&name, &params).await {
        Ok(_) => {}
        Err(kube::Error::Api(error)) if error.code == 404 => {}
        Err(error) => return Err(crate::container::CoreError::from(error).into()),
    }
    let policy: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(),
        &namespace,
        &network::api_resource("cilium.io/v2", "CiliumNetworkPolicy"),
    );
    match policy.delete(&name, &DeleteParams::default()).await {
        Ok(_) => {}
        Err(kube::Error::Api(error)) if error.code == 404 => {}
        Err(error) => return Err(crate::container::CoreError::from(error).into()),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn backup() -> Backup {
        Backup {
            restic_image: "docker.io/restic/restic:0.19.1@sha256:136600b6ff6843d61d355f7f71f460a166429f35de6fd11b568fece3c9a4d510".into(),
            endpoint: url::Url::parse("https://minio.lw-test.svc:9000").unwrap(),
            bucket: "backups".into(),
            password: "secret".into(),
            access_key: "access".into(),
            secret_key: "key".into(),
            ca_pem: None,
        }
    }
    fn target() -> VolumeTarget {
        VolumeTarget {
            resource_id: Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap(),
            project_id: Uuid::parse_str("aaaabbbb-cccc-dddd-eeee-ffff00001111").unwrap(),
            namespace: "lw-test-p-aaaabbbbccccddddeeeeffff00001111".into(),
            claim: "r-00112233445566778899aabbccddeeff".into(),
        }
    }
    #[test]
    fn missing_settings_disable_backups() {
        assert!(settings("", None, None, "a".into(), "b".into(), None).unwrap().is_none());
        assert!(
            settings("", Some(&BackupS3 { endpoint: url::Url::parse("https://minio.lw-test.svc:9000").unwrap(), bucket: "backups".into() }), None, "a".into(), "b".into(), None).is_err()
        );
    }
    #[test]
    fn repository_is_scoped_to_project_and_resource() {
        let repository = repository(&backup(), target().project_id, target().resource_id);
        assert_eq!(
            repository,
            "s3:https://minio.lw-test.svc:9000/backups/projects/aaaabbbbccccddddeeeeffff00001111/00112233445566778899aabbccddeeff"
        );
    }
    #[test]
    fn cronjob_pins_node_and_mounts_claim_read_only() {
        let object = cronjob(&backup(), &target(), "v1-worker-97", Stage::Test).unwrap();
        assert_eq!(object.metadata.name.as_deref(), Some("backup-00112233"));
        assert_eq!(object.metadata.namespace.as_deref(), Some("lw-test-p-aaaabbbbccccddddeeeeffff00001111"));
        let labels = object.metadata.labels.as_ref().unwrap();
        assert_eq!(labels.get("labweaver.io/backup").map(String::as_str), Some("true"));
        assert_eq!(labels.get("labweaver.io/resource-id"), Some(&target().resource_id.to_string()));
        assert_eq!(labels.get("labweaver.io/stage").map(String::as_str), Some("test"));
        let pod = &object.data["spec"]["jobTemplate"]["spec"]["template"]["spec"];
        assert_eq!(pod["nodeSelector"]["kubernetes.io/hostname"], "v1-worker-97");
        assert_eq!(pod["hostUsers"], false);
        assert_eq!(pod["runtimeClassName"], "labweaver-user");
        assert_eq!(pod["priorityClassName"], "lw-user");
        assert_eq!(object.data["spec"]["schedule"], "23 4 * * *");
        assert_eq!(object.data["spec"]["concurrencyPolicy"], "Forbid");
        let mount = &pod["containers"][0]["volumeMounts"][0];
        assert_eq!(mount["mountPath"], "/data");
        assert_eq!(mount["readOnly"], true);
        assert_eq!(pod["volumes"][0]["persistentVolumeClaim"]["claimName"], target().claim);
        assert_eq!(pod["volumes"][0]["persistentVolumeClaim"]["readOnly"], true);
        let env = pod["containers"][0]["env"].as_array().unwrap();
        assert!(env.iter().any(|entry| entry["name"] == "RESTIC_REPOSITORY" && entry["value"].as_str().unwrap().starts_with("s3:https://minio.lw-test.svc:9000/backups/projects/")));
        assert!(env.iter().any(|entry| entry["name"] == "RESTIC_PASSWORD" && entry["valueFrom"]["secretKeyRef"]["key"] == "password"));
        assert!(env.iter().any(|entry| entry["name"] == "SSL_CERT_FILE") == false);
    }
    #[test]
    fn cronjob_mounts_the_stage_ca_when_configured() {
        let mut backup = backup();
        backup.ca_pem = Some(b"-----BEGIN CERTIFICATE-----\n".to_vec());
        let object = cronjob(&backup, &target(), "v1-worker-158", Stage::Prod).unwrap();
        let pod = &object.data["spec"]["jobTemplate"]["spec"]["template"]["spec"];
        let env = pod["containers"][0]["env"].as_array().unwrap();
        assert!(env.iter().any(|entry| entry["name"] == "SSL_CERT_FILE" && entry["value"] == CA_MOUNT_PATH));
        assert!(pod["volumes"].as_array().unwrap().iter().any(|volume| volume["configMap"]["name"] == CA_CONFIG_MAP));
    }
    #[test]
    fn node_affinity_reads_hostname_expressions_and_match_fields() {
        let expression = json!({"required": {"nodeSelectorTerms": [{"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["v1-worker-97"]}]}]}});
        assert_eq!(node_from_affinity(&expression).as_deref(), Some("v1-worker-97"));
        let field = json!({"required": {"nodeSelectorTerms": [{"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["v1-worker-158"]}]}]}});
        assert_eq!(node_from_affinity(&field).as_deref(), Some("v1-worker-158"));
        assert_eq!(node_from_affinity(&json!({})), None);
    }
    #[test]
    fn selected_node_annotation_is_used() {
        let pvc: DynamicObject = serde_json::from_value(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "r-x", "namespace": "lw-test-p-x", "annotations": {"volume.kubernetes.io/selected-node": "v1-worker-97"}}})).unwrap();
        assert_eq!(selected_node(&pvc).as_deref(), Some("v1-worker-97"));
    }
    #[test]
    fn policy_selects_the_backup_pod_and_allows_only_dns_and_object_store() {
        let policy = policy("lw-test", Stage::Test, &target()).unwrap();
        assert_eq!(policy.data["spec"]["endpointSelector"]["matchLabels"]["labweaver.io/backup"], "true");
        let egress = policy.data["spec"]["egress"].as_array().unwrap();
        assert_eq!(egress.len(), 2);
        assert_eq!(egress[1]["toServices"][0]["k8sService"]["namespace"], "lw-test");
    }
}
