//! Per-cluster list/watch projection transport. Like capacity.rs, raw `Api::watch`
//! exposes EOF instead of silently reconnecting: any loss marks cached objects
//! unknown, preserving their last observation time, followed by a complete list.
//! A bounded channel transfers observations to the DB worker; no trait or second
//! desired-state store is involved. Only explicitly labelled stage objects match.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures_util::TryStreamExt;
use kube::api::{ListParams, WatchEvent, WatchParams};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use super::container::{CoreError, ResourceRef, Stage};
use super::network::api_resource;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedStatus {
    Pending,
    Ready,
    Stopped,
    Failed,
    Deleted,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedCondition {
    #[serde(rename = "type")]
    pub type_: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectionUpdate {
    pub resource: ResourceRef,
    pub status: ObservedStatus,
    pub conditions: Vec<ObservedCondition>,
    pub last_observed_at: OffsetDateTime,
    pub resource_version: String,
    pub disconnect_reason: Option<String>,
}

#[derive(Default)]
pub struct WatchState {
    pub resource_version: Option<String>,
    pub needs_relist: bool,
    objects: BTreeMap<String, ProjectionUpdate>,
}

impl WatchState {
    pub fn disconnected(&mut self, reason: &str) -> Vec<ProjectionUpdate> {
        self.needs_relist = true;
        self.objects
            .values_mut()
            .map(|update| {
                update.status = ObservedStatus::Unknown;
                update.disconnect_reason = Some(reason.into());
                update.clone()
            })
            .collect()
    }
    /// Called only after every page completed at the same list snapshot RV.
    pub fn listed(
        &mut self,
        updates: Vec<ProjectionUpdate>,
        resource_version: String,
    ) -> Vec<ProjectionUpdate> {
        let names: BTreeSet<_> = updates
            .iter()
            .map(|update| update.resource.uid.clone())
            .collect();
        let mut output = Vec::new();
        self.objects.retain(|uid, previous| {
            if names.contains(uid) {
                true
            } else {
                let mut deleted = previous.clone();
                deleted.status = ObservedStatus::Deleted;
                deleted.disconnect_reason = None;
                deleted.resource_version.clone_from(&resource_version);
                deleted.last_observed_at = OffsetDateTime::now_utc();
                output.push(deleted);
                false
            }
        });
        for update in updates {
            self.objects
                .insert(update.resource.uid.clone(), update.clone());
            output.push(update);
        }
        self.resource_version = Some(resource_version);
        self.needs_relist = false;
        output
    }
    pub fn applied(&mut self, update: ProjectionUpdate) {
        self.resource_version = Some(update.resource_version.clone());
        if update.status == ObservedStatus::Deleted {
            self.objects.remove(&update.resource.uid);
        } else {
            self.objects.insert(update.resource.uid.clone(), update);
        }
    }
}

fn projection(
    cluster_id: Uuid,
    api_version: &str,
    kind: &str,
    object: &DynamicObject,
    deleted: bool,
) -> Result<ProjectionUpdate, CoreError> {
    let resource_id = object
        .labels()
        .get("labweaver.io/resource-id")
        .ok_or(CoreError::Invalid("resource label missing"))?
        .parse()
        .map_err(|_| CoreError::Invalid("invalid resource label"))?;
    let status = if deleted {
        ObservedStatus::Deleted
    } else {
        status_of(kind, object)
    };
    let conditions = object
        .data
        .get("status")
        .and_then(|status| status.get("conditions"))
        .map(|conditions| serde_json::from_value(conditions.clone()))
        .transpose()?
        .unwrap_or_default();
    Ok(ProjectionUpdate {
        resource: ResourceRef {
            resource_id,
            cluster_id,
            api_version: api_version.into(),
            kind: kind.into(),
            namespace: object
                .namespace()
                .ok_or(CoreError::Invalid("namespace missing"))?,
            name: object.name_any(),
            uid: object.uid().ok_or(CoreError::IdentityChanged)?,
        },
        status,
        conditions,
        last_observed_at: OffsetDateTime::now_utc(),
        resource_version: object
            .resource_version()
            .ok_or(CoreError::Invalid("resourceVersion missing"))?,
        disconnect_reason: None,
    })
}

fn status_of(kind: &str, object: &DynamicObject) -> ObservedStatus {
    let data = &object.data;
    match kind {
        "StatefulSet"
            if data["spec"]["replicas"].as_i64() == Some(0)
                && data["status"]["replicas"].as_i64().unwrap_or(0) == 0 =>
        {
            ObservedStatus::Stopped
        }
        "StatefulSet" if data["status"]["readyReplicas"].as_i64().unwrap_or(0) > 0 => {
            ObservedStatus::Ready
        }
        "Pod" => match data["status"]["phase"].as_str() {
            Some("Failed") => ObservedStatus::Failed,
            Some("Running")
                if data["status"]["conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition["type"] == "Ready" && condition["status"] == "True"
                        })
                    }) =>
            {
                ObservedStatus::Ready
            }
            _ => ObservedStatus::Pending,
        },
        "PersistentVolumeClaim" => match data["status"]["phase"].as_str() {
            Some("Bound") => ObservedStatus::Ready,
            Some("Lost") => ObservedStatus::Failed,
            _ => ObservedStatus::Pending,
        },
        "Service" => ObservedStatus::Ready,
        // Policy creation does not establish that every node enforces it.
        _ => ObservedStatus::Pending,
    }
}

/// One invocation per cluster worker leader. The supplied client belongs only
/// to that cluster: failure never falls back to local administrator credentials.
pub async fn run_cluster(
    client: Client,
    cluster_id: Uuid,
    stage: Stage,
    sender: mpsc::Sender<ProjectionUpdate>,
    stop: watch::Receiver<bool>,
    project_scope: Option<Uuid>,
) {
    let mut selector = format!(
        "labweaver.io/stage={},labweaver.io/resource-id",
        stage.as_str()
    );
    if let Some(project) = project_scope {
        selector.push_str(",labweaver.io/project-id=");
        let mut buffer = Uuid::encode_buffer();
        selector.push_str(project.as_hyphenated().encode_lower(&mut buffer));
    }
    futures_util::future::join_all(
        [
            ("apps/v1", "StatefulSet"),
            ("v1", "Pod"),
            ("v1", "Service"),
            ("v1", "PersistentVolumeClaim"),
            ("cilium.io/v2", "CiliumNetworkPolicy"),
        ]
        .into_iter()
        .map(|(version, kind)| {
            run_kind(
                client.clone(),
                cluster_id,
                &selector,
                version,
                kind,
                sender.clone(),
                stop.clone(),
            )
        }),
    )
    .await;
}

async fn publish(
    sender: &mpsc::Sender<ProjectionUpdate>,
    updates: Vec<ProjectionUpdate>,
) -> Result<(), CoreError> {
    for update in updates {
        sender
            .send(update)
            .await
            .map_err(|_| CoreError::Invalid("projection receiver closed"))?;
    }
    Ok(())
}

async fn watch_session(
    api: &Api<DynamicObject>,
    cluster_id: Uuid,
    version: &str,
    kind: &str,
    selector: &str,
    state: &mut WatchState,
    sender: &mpsc::Sender<ProjectionUpdate>,
) -> Result<(), CoreError> {
    let mut params = ListParams::default().labels(selector).limit(500);
    let mut updates = Vec::new();
    let mut snapshot_rv: Option<String> = None;
    let rv = loop {
        let page = api.list(&params).await?;
        let rv = page
            .metadata
            .resource_version
            .ok_or(CoreError::Invalid("list RV missing"))?;
        if snapshot_rv.as_ref().is_some_and(|previous| previous != &rv) {
            return Err(CoreError::Invalid("list snapshot changed"));
        }
        snapshot_rv = Some(rv.clone());
        for object in page.items {
            updates.push(projection(cluster_id, version, kind, &object, false)?);
        }
        if let Some(token) = page.metadata.continue_.filter(|token| !token.is_empty()) {
            params = params.continue_token(&token);
        } else {
            break rv;
        }
    };
    publish(sender, state.listed(updates, rv.clone())).await?;
    let stream = api
        .watch(&WatchParams::default().labels(selector).timeout(290), &rv)
        .await?;
    futures_util::pin_mut!(stream);
    while let Some(event) = stream.try_next().await? {
        match event {
            WatchEvent::Added(object) | WatchEvent::Modified(object) => {
                let update = projection(cluster_id, version, kind, &object, false)?;
                state.applied(update.clone());
                publish(sender, vec![update]).await?;
            }
            WatchEvent::Deleted(object) => {
                let update = projection(cluster_id, version, kind, &object, true)?;
                state.applied(update.clone());
                publish(sender, vec![update]).await?;
            }
            WatchEvent::Bookmark(bookmark) => {
                state.resource_version = Some(bookmark.metadata.resource_version);
            }
            WatchEvent::Error(error) => return Err(kube::Error::Api(error).into()),
        }
    }
    Err(CoreError::Invalid("watch EOF"))
}

async fn run_kind(
    client: Client,
    cluster_id: Uuid,
    selector: &str,
    version: &str,
    kind: &str,
    sender: mpsc::Sender<ProjectionUpdate>,
    mut stop: watch::Receiver<bool>,
) {
    let api = Api::all_with(client, &api_resource(version, kind));
    let mut cache = WatchState::default();
    loop {
        if *stop.borrow() || sender.is_closed() {
            return;
        }
        let result = tokio::select! {
            _ = stop.changed() => {
                let _ = publish(&sender,cache.disconnected("observer stopped")).await;
                return;
            },
            result = watch_session(&api,cluster_id,version,kind,selector,&mut cache,&sender) => result,
        };
        let reason = match result {
            Ok(()) => "watch disconnected".into(),
            Err(error) => error.to_string(),
        };
        if publish(&sender, cache.disconnected(&reason)).await.is_err() {
            return;
        }
        tokio::select! {
            _ = stop.changed() => return,
            () = tokio::time::sleep(Duration::from_millis(100)) => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watch_disconnect_preserves_time_and_relist_removes_absent_objects() {
        let observed = OffsetDateTime::UNIX_EPOCH;
        let update = ProjectionUpdate {
            resource: ResourceRef {
                resource_id: Uuid::nil(),
                cluster_id: Uuid::nil(),
                api_version: "apps/v1".into(),
                kind: "StatefulSet".into(),
                namespace: "ns".into(),
                name: "r-1".into(),
                uid: "uid-1".into(),
            },
            status: ObservedStatus::Ready,
            conditions: vec![],
            last_observed_at: observed,
            resource_version: "7".into(),
            disconnect_reason: None,
        };
        let mut state = WatchState::default();
        state.listed(vec![update], "7".into());
        let disconnected = state.disconnected("410 expired");
        assert_eq!(disconnected[0].status, ObservedStatus::Unknown);
        assert_eq!(disconnected[0].last_observed_at, observed);
        assert!(state.needs_relist);
        let relisted = state.listed(vec![], "9".into());
        assert_eq!(relisted[0].status, ObservedStatus::Deleted);
        assert!(!state.needs_relist);
        assert_eq!(state.resource_version.as_deref(), Some("9"));
    }
}
