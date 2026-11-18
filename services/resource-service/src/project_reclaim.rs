//! Project Namespace reclamation. After the Supervisor soft-deletes a project
//! (`platform.deleted_projects`), the stage worker deletes `lw-<stage>-p-<id>`
//! once Resource holds no live resource row for it. A live or unknown project's
//! Namespace is never touched.
use crate::{Error, container::CoreError, container::Stage, network, worker::Worker};
use k8s_openapi::api::core::v1::Namespace;
use kube::{
    Api, ResourceExt,
    api::{DeleteParams, ListParams, Preconditions},
};
use std::collections::BTreeSet;
use uuid::Uuid;

/// The project a reclaimable Namespace belongs to: a not-yet-terminating
/// Namespace of this stage whose name and labels agree on one project ID that
/// is deleted and has no live resource. Returns `(project, uid)`.
#[must_use]
pub fn reclaimable(
    namespace: &Namespace,
    stage: Stage,
    deleted: &BTreeSet<Uuid>,
    live: &BTreeSet<Uuid>,
) -> Option<(Uuid, String)> {
    let labels = namespace.metadata.labels.as_ref()?;
    if labels.get("labweaver.io/stage").map(String::as_str) != Some(stage.as_str())
        || namespace.metadata.deletion_timestamp.is_some()
    {
        return None;
    }
    let project: Uuid = labels.get("labweaver.io/project-id")?.parse().ok()?;
    (namespace.metadata.name.as_deref() == Some(network::namespace_name(stage, project).as_str())
        && deleted.contains(&project)
        && !live.contains(&project))
    .then(|| namespace.metadata.uid.clone())
    .flatten()
    .map(|uid| (project, uid))
}

/// One reclamation pass; returns the projects whose Namespace deletion was accepted.
pub async fn reconcile(worker: &Worker) -> Result<Vec<Uuid>, Error> {
    let api: Api<Namespace> = Api::all(worker.kube.clone());
    let selector = format!(
        "labweaver.io/stage={},labweaver.io/project-id",
        worker.stage.as_str()
    );
    let namespaces: Vec<Namespace> = api
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(CoreError::from)?
        .items
        .into_iter()
        .filter(|ns| {
            worker.project_scope.is_none_or(|scope| {
                ns.labels().get("labweaver.io/project-id") == Some(&scope.to_string())
            })
        })
        .collect();
    let projects: Vec<Uuid> = namespaces
        .iter()
        .filter_map(|ns| ns.labels().get("labweaver.io/project-id")?.parse().ok())
        .collect();
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let pool = &worker.store.pool;
    let deleted: BTreeSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM platform.deleted_projects WHERE id=ANY($1)")
            .bind(&projects)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    if deleted.is_empty() {
        return Ok(Vec::new());
    }
    let live: BTreeSet<Uuid> = sqlx::query_scalar("SELECT DISTINCT project_id FROM resource.resource_locations WHERE project_id=ANY($1) AND lifecycle<>'deleted'")
        .bind(&projects)
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let mut reclaimed = Vec::new();
    for namespace in &namespaces {
        let Some((project, uid)) = reclaimable(namespace, worker.stage, &deleted, &live) else {
            continue;
        };
        let params = DeleteParams {
            preconditions: Some(Preconditions {
                uid: Some(uid),
                resource_version: None,
            }),
            ..DeleteParams::default()
        };
        match api.delete(&namespace.name_any(), &params).await {
            Ok(_) => {
                tracing::info!(event = "resource.project_namespace.reclaimed", project_id = %project);
                reclaimed.push(project);
            }
            // Already gone, or replaced by a Namespace with another UID.
            Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => {}
            Err(e) => return Err(CoreError::from(e).into()),
        }
    }
    Ok(reclaimed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn namespace(name: &str, stage: &str, project: &str, terminating: bool) -> Namespace {
        let mut ns: Namespace = serde_json::from_value(json!({"metadata":{
            "name":name,"uid":"6f1c0e1e-0000-4000-8000-000000000001",
            "labels":{"labweaver.io/stage":stage,"labweaver.io/project-id":project}}}))
        .unwrap_or_default();
        if terminating {
            ns.metadata.deletion_timestamp =
                Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
                    k8s_openapi::chrono::DateTime::UNIX_EPOCH,
                ));
        }
        ns
    }

    #[test]
    fn only_deleted_projects_without_live_resources_are_reclaimed() {
        let project = Uuid::now_v7();
        let other = Uuid::now_v7();
        let name = network::namespace_name(Stage::Dev, project);
        let id = project.to_string();
        let deleted = BTreeSet::from([project]);
        let none = BTreeSet::new();
        let ns = namespace(&name, "dev", &id, false);
        assert_eq!(
            reclaimable(&ns, Stage::Dev, &deleted, &none),
            Some((project, "6f1c0e1e-0000-4000-8000-000000000001".into()))
        );
        // Live or unknown (not soft-deleted) project: never.
        assert_eq!(reclaimable(&ns, Stage::Dev, &none, &none), None);
        assert_eq!(
            reclaimable(&ns, Stage::Dev, &deleted, &BTreeSet::from([project])),
            None
        );
        // Another stage, mismatched name/label, bad label or already terminating: never.
        assert_eq!(reclaimable(&ns, Stage::Test, &deleted, &none), None);
        let other_name = namespace(
            &network::namespace_name(Stage::Dev, other),
            "dev",
            &id,
            false,
        );
        assert_eq!(reclaimable(&other_name, Stage::Dev, &deleted, &none), None);
        let bad = namespace(&name, "dev", "not-a-uuid", false);
        assert_eq!(reclaimable(&bad, Stage::Dev, &deleted, &none), None);
        let terminating = namespace(&name, "dev", &id, true);
        assert_eq!(reclaimable(&terminating, Stage::Dev, &deleted, &none), None);
        let mut no_uid = namespace(&name, "dev", &id, false);
        no_uid.metadata.uid = None;
        assert_eq!(reclaimable(&no_uid, Stage::Dev, &deleted, &none), None);
    }
}
