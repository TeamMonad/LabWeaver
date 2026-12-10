use crate::{Error, container::CoreError, container::Stage, network, worker::Worker};
use k8s_openapi::api::core::v1::Namespace;
use kube::{
    Api, ResourceExt,
    api::{DeleteParams, ListParams, Preconditions},
};
use std::collections::BTreeSet;
use uuid::Uuid;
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
            Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => {}
            Err(e) => return Err(CoreError::from(e).into()),
        }
    }
    if !reclaimed.is_empty() {
        let namespaces: Vec<String> = reclaimed
            .iter()
            .map(|project| network::namespace_name(worker.stage, *project))
            .collect();
        crate::attached_network::unbind_access_vpc(worker.kube.clone(), worker.stage, &namespaces)
            .await?;
    }
    Ok(reclaimed)
}
