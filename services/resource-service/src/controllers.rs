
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
    // Keep only the timing/allocation evidence, never a Pod spec, credentials,
    // termination message or environment, even for a last DELETE event.
    #[serde(skip)]
    pub meter: Option<Arc<crate::billing::Sample>>,
    // Fresh non-Pod manifest from the watch stream to avoid an extra K8s GET
    // during projection; stripped before caching in WatchState.
    #[serde(skip)]
    pub object: Option<Arc<DynamicObject>>,
}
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
                update.object = None;
                update.clone()
            })
            .collect()
    }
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
                // Absence on relist is not a fresh observation of the old object.
                deleted.meter = None;
                deleted.object = None;
                deleted.disconnect_reason = None;
                deleted.resource_version.clone_from(&resource_version);
                deleted.last_observed_at = OffsetDateTime::now_utc();
                output.push(deleted);
                false
            }
        });
        for update in updates {
            let mut cached = update.clone();
            cached.object = None;
            self.objects.insert(cached.resource.uid.clone(), cached);
            output.push(update);
        }
        self.resource_version = Some(resource_version);
        self.needs_relist = false;
        output
    }
    pub fn applied(&mut self, mut update: ProjectionUpdate) {
        self.resource_version = Some(update.resource_version.clone());
        if update.status == ObservedStatus::Deleted {
            self.objects.remove(&update.resource.uid);
        } else {
            update.object = None;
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
        meter: crate::billing::Sample::capture(kind, object, deleted).map(Arc::new),
        object: (!deleted
            && matches!(
                kind,
                "StatefulSet" | "PersistentVolumeClaim" | "VirtualMachine" | "Job"
            ))
        .then(|| Arc::new(object.clone())),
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
        "PersistentVolumeClaim" => {
            let phase = data["status"]["phase"].as_str();
            let deleting = object.metadata.deletion_timestamp.is_some();
            match phase {
                Some("Bound") if !deleting => ObservedStatus::Ready,
                Some("Lost") => ObservedStatus::Failed,
                // Managed local claims use WaitForFirstConsumer storage; the first
                // mounting consumer places them, so waiting for Bound would deadlock.
                None | Some("Pending")
                    if !deleting
                        && object
                            .labels()
                            .get("labweaver.io/volume-backing")
                            .is_some_and(|backing| backing == "local") =>
                {
                    ObservedStatus::Ready
                }
                _ => ObservedStatus::Pending,
            }
        }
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
        _ => ObservedStatus::Pending,
    }
}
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
    // ClusterRole/lw-<stage>-worker-bootstrap grants cluster-wide Pod list/watch,
    // so watch stage-labeled Pods once globally instead of once per project namespace.
    let watch_pods_per_namespace = project_scope.is_some();
    if !watch_pods_per_namespace {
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
                version: "v1",
                kind: "Pod",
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
                    run_namespace(
                        client,
                        cluster_id,
                        &name,
                        &selector,
                        watch_pods_per_namespace,
                        sender,
                        stop,
                    )
                    .await;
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
    include_pods: bool,
    sender: mpsc::Sender<ProjectionUpdate>,
    stop: watch::Receiver<bool>,
) {
    let mut kinds: Vec<(&'static str, &'static str)> = vec![
        ("apps/v1", "StatefulSet"),
        ("v1", "PersistentVolumeClaim"),
        ("kubevirt.io/v1", "VirtualMachine"),
        ("kubevirt.io/v1", "VirtualMachineInstance"),
        ("cdi.kubevirt.io/v1beta1", "DataVolume"),
        ("batch/v1", "Job"),
        ("kueue.x-k8s.io/v1beta2", "Workload"),
    ];
    if include_pods {
        kinds.push(("v1", "Pod"));
    }
    futures_util::future::join_all(kinds.into_iter().map(|(version, kind)| {
        run_kind(
            client.clone(),
            cluster_id,
            WatchTarget {
                namespace: Some(namespace),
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
    }))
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
    let mut current_rv = rv;
    loop {
        let params = WatchParams::default()
            .labels(selector)
            .timeout(290);
        let stream = api.watch(&params, &current_rv).await?;
        futures_util::pin_mut!(stream);
        while let Some(event) = stream.try_next().await? {
            match event {
                WatchEvent::Added(object) | WatchEvent::Modified(object) => {
                    if let Some(next_rv) = object.metadata.resource_version.clone() {
                        current_rv = next_rv;
                    }
                    let update = projection(cluster_id, version, kind, &object, false)?;
                    state.applied(update.clone());
                    publish(sender, vec![update]).await?;
                }
                WatchEvent::Deleted(object) => {
                    if let Some(next_rv) = object.metadata.resource_version.clone() {
                        current_rv = next_rv;
                    }
                    let update = projection(cluster_id, version, kind, &object, true)?;
                    state.applied(update.clone());
                    publish(sender, vec![update]).await?;
                }
                WatchEvent::Bookmark(bookmark) => {
                    current_rv = bookmark.metadata.resource_version.clone();
                    state.resource_version = Some(bookmark.metadata.resource_version);
                }
                WatchEvent::Error(error) => return Err(kube::Error::Api(error).into()),
            }
        }
        // Normal watch timeout EOF: keep the watch state connected and resume from the
        // latest observed resourceVersion instead of marking all resources unknown and relisting.
        state.resource_version = Some(current_rv.clone());
    }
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
    use serde_json::json;

    fn pvc(backing: Option<&str>, phase: Option<&str>, deleting: bool) -> DynamicObject {
        let mut labels = json!({
            "labweaver.io/stage": "dev",
            "labweaver.io/resource-id": "00000000-0000-0000-0000-000000000001"
        });
        if let Some(backing) = backing {
            labels["labweaver.io/volume-backing"] = json!(backing);
        }
        let mut metadata = json!({
            "name": "r-test",
            "namespace": "lw-dev-p",
            "uid": "pvc-1",
            "resourceVersion": "7",
            "labels": labels
        });
        if deleting {
            metadata["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
        }
        let mut status = json!({});
        if let Some(phase) = phase {
            status["phase"] = json!(phase);
        }
        serde_json::from_value(json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": metadata,
            "status": status
        }))
        .expect("pvc fixture")
    }

    #[test]
    fn local_claim_is_ready_while_waiting_for_first_consumer() {
        let pending = pvc(Some("local"), Some("Pending"), false);
        assert_eq!(
            status_of("PersistentVolumeClaim", &pending),
            ObservedStatus::Ready
        );
        let created = pvc(Some("local"), None, false);
        assert_eq!(
            status_of("PersistentVolumeClaim", &created),
            ObservedStatus::Ready
        );
        let update = projection(
            Uuid::nil(),
            "v1",
            "PersistentVolumeClaim",
            &pending,
            false,
        )
        .unwrap();
        assert_eq!(update.status, ObservedStatus::Ready);
    }

    #[test]
    fn unbound_network_and_unmanaged_claims_stay_pending() {
        for object in [
            pvc(Some("network"), Some("Pending"), false),
            pvc(Some("network"), None, false),
            pvc(None, Some("Pending"), false),
        ] {
            assert_eq!(
                status_of("PersistentVolumeClaim", &object),
                ObservedStatus::Pending
            );
        }
        assert_eq!(
            status_of(
                "PersistentVolumeClaim",
                &pvc(Some("network"), Some("Bound"), false)
            ),
            ObservedStatus::Ready
        );
    }

    #[test]
    fn local_claim_lost_unknown_or_deleting_is_never_ready() {
        assert_eq!(
            status_of(
                "PersistentVolumeClaim",
                &pvc(Some("local"), Some("Lost"), false)
            ),
            ObservedStatus::Failed
        );
        for phase in [Some("Unknown"), Some("Pending"), None] {
            assert_eq!(
                status_of(
                    "PersistentVolumeClaim",
                    &pvc(Some("local"), phase, true)
                ),
                ObservedStatus::Pending,
                "{phase:?}"
            );
        }
        assert_eq!(
            status_of(
                "PersistentVolumeClaim",
                &pvc(Some("local"), Some("Bound"), true)
            ),
            ObservedStatus::Pending
        );
        let deleted = projection(
            Uuid::nil(),
            "v1",
            "PersistentVolumeClaim",
            &pvc(Some("local"), Some("Pending"), false),
            true,
        )
        .unwrap();
        assert_eq!(deleted.status, ObservedStatus::Deleted);
    }
}
