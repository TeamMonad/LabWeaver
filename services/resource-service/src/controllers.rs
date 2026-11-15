//! Project-namespace list/watch projection transport using namespace-scoped RBAC.
//! Raw watch EOF/failure marks cached observations unknown without losing their
//! last observation time, then performs a complete list before watching again.
//! A bounded channel carries observations; no desired spec is periodically applied.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::TryStreamExt;
use kube::api::{ListParams, WatchEvent, WatchParams};
use kube::core::DynamicObject;
use kube::{Api, Client, ResourceExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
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

/// Namespace ownership is derived from live locations and immediate provisioning.
#[derive(Clone)]
pub struct NamespaceSet {
    stage: Stage,
    project_scope: Option<Uuid>,
    namespaces: BTreeSet<String>,
    revision: u64,
}
impl NamespaceSet {
    #[must_use]
    pub fn new(stage: Stage, project_scope: Option<Uuid>) -> Self {
        Self {
            stage,
            project_scope,
            namespaces: BTreeSet::new(),
            revision: 0,
        }
    }
    #[must_use]
    pub fn namespaces(&self) -> &BTreeSet<String> {
        &self.namespaces
    }
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }
    pub fn provisioned(&mut self, project: Uuid) -> bool {
        if self.project_scope.is_some_and(|scope| scope != project) {
            return false;
        }
        let changed = self
            .namespaces
            .insert(super::network::namespace_name(self.stage, project));
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }
    pub fn reconcile(&mut self, projects: impl IntoIterator<Item = Uuid>) -> bool {
        let next = projects
            .into_iter()
            .filter(|project| self.project_scope.is_none_or(|scope| scope == *project))
            .map(|project| super::network::namespace_name(self.stage, project))
            .collect();
        if self.namespaces == next {
            return false;
        }
        self.namespaces = next;
        self.revision = self.revision.wrapping_add(1);
        true
    }
    /// Ignore a DB snapshot that began before an immediate provisioning update.
    pub fn reconcile_snapshot(
        &mut self,
        revision: u64,
        projects: impl IntoIterator<Item = Uuid>,
    ) -> bool {
        if revision != self.revision {
            return false;
        }
        self.reconcile(projects)
    }
}

struct WatchBackoff {
    next: Duration,
}
impl Default for WatchBackoff {
    fn default() -> Self {
        Self {
            next: Duration::from_millis(100),
        }
    }
}
impl WatchBackoff {
    fn reset(&mut self) {
        self.next = Duration::from_millis(100);
    }
    fn failure_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(Duration::from_secs(30));
        delay
    }
}

#[derive(Default)]
pub struct WatchState {
    pub resource_version: Option<String>,
    backoff: WatchBackoff,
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
        self.backoff.reset();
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
    // Kueue does not copy Job labels to Workloads; derive the id from the owning
    // Resource Job `r-<simple uuid>` in this (Resource-owned) project namespace.
    let owner_job = || {
        object
            .metadata
            .owner_references
            .as_ref()?
            .iter()
            .find(|owner| owner.kind == "Job" && owner.api_version == "batch/v1")
            .and_then(|owner| owner.name.strip_prefix("r-"))
            .and_then(|simple| Uuid::try_parse(simple).ok())
            .map(|id| id.to_string())
    };
    let label = object.labels().get("labweaver.io/resource-id").cloned();
    let resource_id = label
        .or_else(|| (kind == "Workload").then(owner_job).flatten())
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
            namespace: match object.namespace() {
                Some(namespace) => namespace,
                // Kube-OVN Subnets are cluster-scoped.
                None if kind == "Subnet" => String::new(),
                None => return Err(CoreError::Invalid("namespace missing")),
            },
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
        "Subnet"
            if data["status"]["conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions
                        .iter()
                        .any(|c| c["type"] == "Ready" && c["status"] == "True")
                }) =>
        {
            ObservedStatus::Ready
        }
        // Policy creation does not establish that every node enforces it.
        _ => ObservedStatus::Pending,
    }
}

/// One namespace-scoped watcher group per live project, owned by the cluster leader.
/// Dropping the manager on Lease loss aborts every child watch task.
pub async fn run_cluster(
    client: Client,
    cluster_id: Uuid,
    stage: Stage,
    sender: mpsc::Sender<ProjectionUpdate>,
    mut stop: watch::Receiver<bool>,
    project_scope: Option<Uuid>,
    mut namespaces: watch::Receiver<NamespaceSet>,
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
    let selector: Arc<str> = selector.into();
    let mut tasks = JoinSet::new();
    // Attached-network Subnets are cluster-scoped: one stage-wide watch; the
    // set aborts it when this manager returns.
    let mut cluster_wide = JoinSet::new();
    {
        let (client, sender, stop, selector) = (
            client.clone(),
            sender.clone(),
            stop.clone(),
            Arc::clone(&selector),
        );
        cluster_wide.spawn(async move {
            let target = WatchTarget {
                namespace: None,
                selector: &selector,
                version: "kubeovn.io/v1",
                kind: "Subnet",
            };
            run_kind(client, cluster_id, target, sender, stop).await;
        });
    }
    let mut active: BTreeMap<String, AbortHandle> = BTreeMap::new();
    loop {
        if *stop.borrow() || sender.is_closed() {
            return;
        }
        {
            let desired = namespaces.borrow();
            active.retain(|namespace, handle| {
                if desired.namespaces().contains(namespace) {
                    true
                } else {
                    handle.abort();
                    false
                }
            });
            for namespace in desired.namespaces() {
                if active.contains_key(namespace) {
                    continue;
                }
                let name = namespace.clone();
                let selector = Arc::clone(&selector);
                let client = client.clone();
                let sender = sender.clone();
                let stop = stop.clone();
                let handle = tasks.spawn(async move {
                    run_namespace(client, cluster_id, &name, &selector, sender, stop).await;
                    name
                });
                active.insert(namespace.clone(), handle);
            }
        }
        tokio::select! {
            _=stop.changed()=>return,
            changed=namespaces.changed()=>{if changed.is_err(){return;}},
            ()=sender.closed()=>return,
            result=tasks.join_next_with_id(),if !tasks.is_empty()=>{
                match result {
                    Some(Ok((id,namespace)))=>{
                        if active.get(&namespace).is_some_and(|handle|handle.id()==id){active.remove(&namespace);}
                    },
                    Some(Err(error))=>{
                        if let Some(namespace)=active.iter().find(|(_,handle)|handle.id()==error.id()).map(|(namespace,_)|namespace.clone()){
                            active.remove(&namespace);
                            tracing::warn!(kind="namespace",namespace,reason="namespace watch task ended unexpectedly");
                        }
                    },None=>{},
                }
            }
        }
    }
}

struct WatchTarget<'a> {
    namespace: Option<&'a str>,
    selector: &'a str,
    version: &'static str,
    kind: &'static str,
}
async fn run_namespace(
    client: Client,
    cluster_id: Uuid,
    namespace: &str,
    selector: &str,
    sender: mpsc::Sender<ProjectionUpdate>,
    stop: watch::Receiver<bool>,
) {
    futures_util::future::join_all(
        [
            ("apps/v1", "StatefulSet"),
            ("v1", "Pod"),
            ("v1", "Service"),
            ("v1", "PersistentVolumeClaim"),
            ("cilium.io/v2", "CiliumNetworkPolicy"),
            ("kubevirt.io/v1", "VirtualMachine"),
            ("kubevirt.io/v1", "VirtualMachineInstance"),
            ("cdi.kubevirt.io/v1beta1", "DataVolume"),
            ("batch/v1", "Job"),
            ("kueue.x-k8s.io/v1beta2", "Workload"),
        ]
        .into_iter()
        .map(|(version, kind)| {
            run_kind(
                client.clone(),
                cluster_id,
                WatchTarget {
                    namespace: Some(namespace),
                    // Kueue labels Workloads only with its own keys.
                    selector: if kind == "Workload" {
                        "kueue.x-k8s.io/job-uid"
                    } else {
                        selector
                    },
                    version,
                    kind,
                },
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
    target: WatchTarget<'_>,
    sender: mpsc::Sender<ProjectionUpdate>,
    mut stop: watch::Receiver<bool>,
) {
    let resource = api_resource(target.version, target.kind);
    let api = match target.namespace {
        Some(namespace) => Api::namespaced_with(client, namespace, &resource),
        None => Api::all_with(client, &resource),
    };
    let mut cache = WatchState::default();
    loop {
        if *stop.borrow() || sender.is_closed() {
            return;
        }
        let result = tokio::select! {
            _=stop.changed()=>{
                let _=publish(&sender,cache.disconnected("observer stopped")).await;return;
            },
            result=watch_session(&api,cluster_id,target.version,target.kind,target.selector,&mut cache,&sender)=>result,
        };
        let reason = match result {
            Ok(()) => "watch disconnected".into(),
            Err(error) => error.to_string(),
        };
        tracing::warn!(kind=target.kind,namespace=target.namespace.unwrap_or("*"),reason=%reason,"Resource projection watch session failed");
        if publish(&sender, cache.disconnected(&reason)).await.is_err() {
            return;
        }
        let delay = cache.backoff.failure_delay();
        tokio::select! {_=stop.changed()=>return,()=tokio::time::sleep(delay)=>{}}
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
