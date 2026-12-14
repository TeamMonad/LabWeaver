use super::*;
use contracts::platform::{NodeOperation, NodeStepStatus, OpNodeResult};
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::{DeleteParams, EvictParams, Preconditions};

fn worker(node: &Node, allowed: &str) -> bool {
    let Some(name) = node.metadata.name.as_deref() else { return false };
    let protected = |key: &str| matches!(key, "node-role.kubernetes.io/control-plane" | "node-role.kubernetes.io/master" | "node-role.kubernetes.io/etcd");
    !name.is_empty() && allowed.split(',').any(|item| item.trim() == name)
        && node.metadata.deletion_timestamp.is_none()
        && node.metadata.labels.as_ref().is_some_and(|labels| {
            !labels.keys().any(|key| protected(key))
                && !labels.get("kubernetes.io/role").is_some_and(|role| matches!(role.as_str(), "master" | "control-plane"))
        })
        && node.spec.as_ref().is_some_and(|spec| !spec.taints.iter().flatten().any(|taint| protected(&taint.key)))
}

pub(super) fn managed(node: &Node) -> bool {
    std::env::var("LABWEAVER_MANAGED_WORKERS").is_ok_and(|allowed| worker(node, &allowed))
}

fn authorize(s: &ApiState, actor: &Actor, name: &str) -> Result<(), Error> {
    require_node_admin(&s.platform)?;
    admin(actor)?;
    if s.worker.project_scope.is_some() || s.platform.node_admin_stage != Some(s.worker.stage)
        || actor.service.as_deref() != Some("labweaver-supervisor") || actor.caller.is_none()
        || !s.identity.interactive.contains(&actor.client_id) || actor.continuation.is_some()
        || !std::env::var("LABWEAVER_MANAGED_WORKERS").is_ok_and(|workers| workers.split(',').any(|w| w.trim() == name))
        || name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b,b'.'|b'-'))
        || name.split('.').any(str::is_empty)
    { return Err(Error::forbidden()); }
    Ok(())
}

async fn read_node(s: &ApiState, name: &str) -> Result<Node, Error> {
    let node = Api::<Node>::all(s.worker.kube.clone()).get_opt(name).await
        .map_err(CoreError::from)?.ok_or_else(Error::not_found)?;
    if !managed(&node) || node.metadata.name.as_deref() != Some(name) || node.metadata.uid.is_none()
        || node.metadata.resource_version.is_none() { return Err(Error::forbidden()); }
    Ok(node)
}

fn cordoned(node: &Node) -> bool {
    node.spec.as_ref().and_then(|spec| spec.unschedulable) == Some(true)
}

// Only the platform's persistent single-container StatefulSet is restartable.
// A name or label alone never establishes ownership. Local PVCs pin a replacement
// to the cordoned node; arbitrary emptyDir/writable layers cannot be discarded.
async fn blocker(s: &ApiState, pod: &Pod, facts: &PodFacts) -> Result<Option<&'static str>,Error> {
    if pod.metadata.deletion_timestamp.is_some() { return Ok(Some("terminating")); }
    let Some(id) = facts.resource_id else { return Ok(Some("unmanaged workload")) };
    let Some(owner) = pod.metadata.owner_references.iter().flatten().find(|r| r.controller == Some(true)) else {
        return Ok(Some("standalone pod"));
    };
    if owner.kind != "StatefulSet" || owner.api_version != "apps/v1" || owner.uid.is_empty()
        || owner.name != format!("r-{}",id.simple()) || facts.name != format!("{}-0",owner.name) {
        return Ok(Some("not a restartable managed container"));
    }
    let projection: Option<(Uuid,String)> = sqlx::query_as(
        "SELECT project_id,owner_service FROM resource.resource_locations l WHERE l.resource_id=$1 \
         AND cluster_id=$2 AND namespace=$3 AND kind='container' AND lifecycle='ready' AND uid=$4 AND name=$5 \
         AND EXISTS (SELECT 1 FROM jsonb_array_elements(l.refs) r WHERE r->>'kind'='StatefulSet' \
         AND r->>'uid'=$4 AND r->>'name'=$5 AND r->>'namespace'=$3 AND r->>'apiVersion'='apps/v1' \
         AND r->>'resourceId'=$1::uuid::text AND r->>'clusterId'=$2::uuid::text)")
        .bind(id).bind(s.worker.cluster_id).bind(&facts.namespace).bind(&owner.uid).bind(&owner.name)
        .fetch_optional(&s.store.pool).await?;
    let Some((project,service)) = projection else { return Ok(Some("owner projection mismatch")) };
    let Some(labels) = &pod.metadata.labels else { return Ok(Some("missing managed labels")) };
    if facts.namespace != crate::network::namespace_name(s.worker.stage,project)
        || crate::network::project_labels(s.worker.stage,project).iter().any(|(k,v)| labels.get(k)!=Some(v))
        || labels.get("labweaver.io/owner-service") != Some(&service) {
        return Ok(Some("project or owner mismatch"));
    }
    let Some(spec) = &pod.spec else { return Ok(Some("missing spec")) };
    if spec.host_network == Some(true) || spec.host_pid == Some(true) || spec.host_ipc == Some(true)
        || spec.priority_class_name.as_deref().is_some_and(|p| p.starts_with("system-"))
        || spec.termination_grace_period_seconds == Some(0) || spec.containers.len()!=1
        || spec.containers[0].name != "runtime" || spec.ephemeral_containers.is_some()
        || pod.metadata.annotations.as_ref().is_some_and(|a| a.contains_key("kubernetes.io/config.mirror")) {
        return Ok(Some("protected pod"));
    }
    let mut data = false;
    for volume in spec.volumes.iter().flatten() {
        if volume.name == "toolbox" && volume.empty_dir.is_some()
            && spec.containers[0].volume_mounts.iter().flatten().all(|m| m.name != "toolbox" || m.read_only == Some(true)) { continue; }
        if volume.secret.is_some() || volume.config_map.is_some() || volume.projected.is_some() { continue; }
        let Some(claim) = &volume.persistent_volume_claim else { return Ok(Some("local or unknown pod storage")) };
        if volume.name == "data" && claim.claim_name == owner.name { data = true; }
        let pvc = Api::<PersistentVolumeClaim>::namespaced(s.worker.kube.clone(), &facts.namespace)
            .get_opt(&claim.claim_name).await.map_err(CoreError::from)?;
        if !pvc.is_some_and(|p| p.metadata.deletion_timestamp.is_none()
            && p.status.as_ref().and_then(|st| st.phase.as_deref()) == Some("Bound")
            && p.spec.as_ref().and_then(|v| v.storage_class_name.as_ref()) == Some(&s.platform.network_volume_storage_class)) {
            return Ok(Some("local, missing or unbound PVC"));
        }
    }
    Ok((!data).then_some("no persistent workspace"))
}

struct Snapshot {
    impact: NodeImpact,
    candidate: Option<Pod>,
}

async fn active_pods(s: &ApiState, name: &str) -> Result<Vec<Pod>,Error> {
    let fields = format!("status.phase!=Succeeded,status.phase!=Failed,spec.nodeName={name}");
    Ok(Api::<Pod>::all(s.worker.kube.clone()).list(&ListParams::default().fields(&fields))
        .await.map_err(CoreError::from)?.items)
}

pub async fn diagnostics(
    State(s): State<Arc<ApiState>>, Extension(actor): Extension<Actor>, Path(name): Path<String>,
) -> Result<Json<contracts::platform::NodeDiagnostics>,Error> {
    use contracts::platform::{NodeDiagnostics,NodeLogEntry};
    use k8s_openapi::api::core::v1::Event;
    authorize(&s,&actor,&name)?;
    read_node(&s,&name).await?;
    let mut event_counts = BTreeMap::new();
    for pod in active_pods(&s,&name).await? {
        let Some(facts) = pod_facts(&pod) else { continue };
        let (Some(resource),Some(uid),Some(labels)) = (facts.resource_id,pod.metadata.uid.as_deref(),pod.metadata.labels.as_ref()) else { continue };
        let Some(project) = labels.get("labweaver.io/project-id").and_then(|v| v.parse::<Uuid>().ok()) else { continue };
        if facts.node != name || facts.namespace != crate::network::namespace_name(s.worker.stage,project)
            || labels.get("labweaver.io/stage").map(String::as_str)!=Some(s.worker.stage.as_str()) { continue; }
        let Some(owner) = pod.metadata.owner_references.iter().flatten().find(|o| o.controller==Some(true)
            && matches!(o.kind.as_str(),"StatefulSet"|"Job")) else { continue };
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM resource.resource_locations l CROSS JOIN LATERAL jsonb_array_elements(l.refs) r \
             WHERE l.cluster_id=$1 AND l.project_id=$2 AND l.resource_id=$3 AND l.namespace=$4 AND l.lifecycle='ready' \
             AND r->>'kind'=$5 AND r->>'uid'=$6 AND r->>'name'=$7 AND r->>'namespace'=$4)")
            .bind(s.worker.cluster_id).bind(project).bind(resource).bind(&facts.namespace)
            .bind(&owner.kind).bind(&owner.uid).bind(&owner.name).fetch_one(&s.store.pool).await?;
        if !owned { continue; }
        let selector = format!("involvedObject.uid={uid},involvedObject.kind=Pod");
        let events = Api::<Event>::namespaced(s.worker.kube.clone(),&facts.namespace)
            .list(&ListParams::default().fields(&selector)).await.map_err(CoreError::from)?;
        for event in events.items {
            if event.involved_object.uid.as_deref()!=Some(uid) { continue; }
            if let Some(reason @ ("Scheduled"|"Pulled"|"Created"|"Started"|"Killing"|"Failed"|
                "FailedMount"|"FailedScheduling"|"BackOff"|"Unhealthy"|"Evicted")) = event.reason.as_deref() {
                *event_counts.entry(reason.to_owned()).or_insert(0u64) += u64::from(event.count.unwrap_or(1).max(1).unsigned_abs());
            }
        }
    }
    let records: Vec<sqlx::types::Json<NodeLogEntry>> = sqlx::query_scalar(
        "SELECT jsonb_build_object('previewId',body->'previewId','version',body->'version', \
         'operation',body->'operation','status',body->'status','at',created_at) \
         FROM resource.admin_operations WHERE kind='node.maintenance' AND target=$1 \
         AND actor->>'issuer'=$2 AND actor->>'subject'=$3 AND actor->>'clientId'=$4 \
         ORDER BY created_at DESC,id DESC LIMIT 20")
        .bind(&name).bind(&actor.issuer).bind(&actor.subject).bind(&actor.client_id)
        .fetch_all(&s.store.pool).await?;
    Ok(Json(NodeDiagnostics {event_counts,operations:records.into_iter().map(|r|r.0).collect()}))
}

async fn snapshot(s: &ApiState, name: &str) -> Result<Snapshot,Error> {
    let node = read_node(s,name).await?;
    let mut pods = active_pods(s,name).await?;
    pods.sort_by(|a,b| (&a.metadata.namespace,&a.metadata.name).cmp(&(&b.metadata.namespace,&b.metadata.name)));
    let mut facts = Vec::new();
    let mut remaining = Vec::new();
    let mut blockers = Vec::new();
    let mut versions = Vec::new();
    let mut candidate = None;
    let prefix = format!("lw-{}-p-",s.worker.stage.as_str());
    let mut protected = 0;
    for pod in pods {
        if pod.metadata.owner_references.iter().flatten().any(|r| r.controller==Some(true) && r.kind=="DaemonSet" && r.api_version=="apps/v1") { continue; }
        let Some(f) = pod_facts(&pod) else { return Err(Error::conflict("Pod placement unavailable")) };
        if f.node != name { return Err(Error::conflict("Pod placement changed")); }
        if !f.namespace.strip_prefix(&prefix).is_some_and(|suffix| suffix.len()==32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
            || f.stage.as_deref()!=Some(s.worker.stage.as_str()) {
            protected += 1;
            continue;
        }
        let label = format!("{}/{}",f.namespace,f.name);
        let uid = pod.metadata.uid.as_deref().ok_or_else(|| Error::conflict("Missing Pod UID"))?;
        let rv = pod.metadata.resource_version.as_deref().ok_or_else(|| Error::conflict("Missing Pod revision"))?;
        versions.push(format!("{uid}:{rv}"));
        if let Some(reason) = blocker(s,&pod,&f).await? {
            blockers.push(format!("{label}: {reason}"));
        } else if candidate.is_none() { candidate = Some(pod); }
        remaining.push(label);
        facts.push(f);
    }
    if protected > 0 {
        let summary = format!("{protected} protected system or out-of-scope pods");
        blockers.push(summary.clone());
        remaining.push(summary);
    }
    let mut impact = workload_impact(s,&node,name,&facts).await?;
    impact.cordoned = cordoned(&node);
    impact.node_uid = node.metadata.uid.ok_or_else(Error::forbidden)?;
    impact.remaining_pods = remaining;
    impact.blockers = blockers;
    impact.pod_versions = versions;
    Ok(Snapshot {impact,candidate})
}

pub async fn node_impact(State(s):State<Arc<ApiState>>,Extension(actor):Extension<Actor>,Path(name):Path<String>) -> Result<Json<NodeImpact>,Error> {
    authorize(&s,&actor,&name)?;
    Ok(Json(snapshot(&s,&name).await?.impact))
}

fn unchanged(before: &NodeImpact, now: &NodeImpact) -> bool {
    before.node == now.node && before.node_uid == now.node_uid && before.cordoned == now.cordoned
        && before.pod_versions == now.pod_versions && before.remaining_pods == now.remaining_pods
        && before.blockers == now.blockers && json!([before.vms,before.sandboxes,before.gpu_holders]) == json!([now.vms,now.sandboxes,now.gpu_holders])
}

async fn execute(s: &ApiState, name: &str, step: &mut OpNodeResult) -> Result<(),Error> {
    let current = snapshot(s,name).await?;
    if !unchanged(&step.impact,&current.impact) {
        // A previous eviction can finish after its response. Observe completion
        // without authorizing any new mutation from stale facts.
        if step.operation == NodeOperation::Drain && step.impact.cordoned && current.impact.cordoned
            && step.impact.node_uid == current.impact.node_uid && step.impact.node == name
            && current.impact.remaining_pods.is_empty() {
            step.impact = current.impact;
            step.accepted = true;
            step.status = NodeStepStatus::Succeeded;
            step.detail = None;
            return Ok(());
        }
        return Err(Error::conflict("Impact changed"));
    }
    let drain = step.operation == NodeOperation::Drain;
    let desired = step.operation != NodeOperation::Uncordon;
    if desired && !current.impact.remaining_pods.is_empty() && step.announcement_id.is_none() { return Err(Error::forbidden()); }
    step.detail = None;
    step.accepted = false;
    let node = read_node(s,name).await?;
    if node.metadata.uid.as_ref()!=Some(&step.impact.node_uid) || cordoned(&node)!=step.impact.cordoned { return Err(Error::conflict("Node changed")); }
    if desired != cordoned(&node) {
        let patch = json!({"metadata":{"resourceVersion":node.metadata.resource_version,"uid":node.metadata.uid},"spec":{"unschedulable":desired}});
        Api::<Node>::all(s.worker.kube.clone()).patch(name,&PatchParams::default(),&Patch::Merge(&patch)).await.map_err(CoreError::from)?;
        step.accepted = true;
    } else if drain && let Some(target) = current.candidate {
        let ns = target.metadata.namespace.as_deref().ok_or_else(Error::forbidden)?;
        let pod_name = target.metadata.name.as_deref().ok_or_else(Error::forbidden)?;
        let api = Api::<Pod>::namespaced(s.worker.kube.clone(),ns);
        let live = api.get(pod_name).await.map_err(CoreError::from)?;
        let facts = pod_facts(&live).ok_or_else(|| Error::conflict("Pod changed"))?;
        if live.metadata.uid != target.metadata.uid || live.metadata.resource_version != target.metadata.resource_version
            || facts.namespace != ns || facts.name != pod_name || facts.node != name || blocker(s,&live,&facts).await?.is_some() {
            return Err(Error::conflict("Eviction target changed"));
        }
        let owner = live.metadata.owner_references.iter().flatten()
            .find(|r| r.controller == Some(true)).ok_or_else(Error::forbidden)?;
        let controller = Api::<k8s_openapi::api::apps::v1::StatefulSet>::namespaced(s.worker.kube.clone(),ns)
            .get_opt(&owner.name).await.map_err(CoreError::from)?
            .ok_or_else(|| Error::conflict("Controller disappeared"))?;
        if controller.metadata.uid.as_ref()!=Some(&owner.uid) || controller.metadata.deletion_timestamp.is_some()
            || controller.spec.as_ref().and_then(|spec| spec.replicas)!=Some(1) {
            return Err(Error::conflict("Controller changed"));
        }
        let node = read_node(s,name).await?;
        if !cordoned(&node) || node.metadata.uid.as_ref()!=Some(&step.impact.node_uid) { return Err(Error::conflict("Node no longer cordoned")); }
        let params = EvictParams { delete_options: Some(DeleteParams {
            preconditions: Some(Preconditions { uid:live.metadata.uid, resource_version:live.metadata.resource_version }),
            ..Default::default()
        }), ..Default::default() };
        match api.evict(pod_name,&params).await {
            Ok(_) => { step.accepted = true; step.detail = Some(format!("Eviction accepted for {ns}/{pod_name}; verify removal")); }
            Err(kube::Error::Api(e)) if e.code==429 => {
                step.status = NodeStepStatus::Blocked;
                step.detail = Some(format!("{ns}/{pod_name}: eviction blocked by disruption budget or throttling (429)"));
                return Ok(());
            }
            Err(e) => return Err(CoreError::from(e).into()),
        }
    }
    step.impact = snapshot(s,name).await?.impact;
    if step.impact.node_uid != current.impact.node_uid || step.impact.cordoned != desired {
        step.status = NodeStepStatus::Failed;
        step.detail = Some("Worker state could not be confirmed".into());
    } else if !drain || step.impact.remaining_pods.is_empty() {
        step.status = NodeStepStatus::Succeeded;
        step.accepted = true;
        step.detail = None;
    } else if !step.accepted {
        step.status = NodeStepStatus::Blocked;
        step.detail = Some("No remaining pod can be safely evicted".into());
    } else { step.status = NodeStepStatus::InProgress; }
    Ok(())
}

pub async fn apply_step(State(s):State<Arc<ApiState>>, Extension(actor):Extension<Actor>, Path(name):Path<String>,
    Json(mut step):Json<OpNodeResult>) -> Result<Json<OpNodeResult>,Error> {
    authorize(&s,&actor,&name)?;
    if step.operation == NodeOperation::Drain && s.worker.stage.as_str()!="prod" { return Err(Error::forbidden()); }
    let result = tokio::time::timeout(std::time::Duration::from_secs(25),execute(&s,&name,&mut step))
        .await.unwrap_or_else(|_| Err(Error::new(StatusCode::SERVICE_UNAVAILABLE,"cluster_unavailable","Worker step timed out")));
    if result.is_err() {
        step.status = NodeStepStatus::Failed;
        step.detail = None;
    }
    let success = result.is_ok() && matches!(step.status,NodeStepStatus::Succeeded|NodeStepStatus::InProgress);
    let failure = (!success).then(|| json!({"code":result.as_ref().err().map(|e| &e.code),"detail":step.detail}));
    sqlx::query("INSERT INTO resource.admin_operations(id,kind,target,actor,body,status,failure) VALUES($1,'node.maintenance',$2,$3,$4,$5,$6)")
        .bind(Uuid::now_v7()).bind(&name).bind(json!({"issuer":actor.issuer,"subject":actor.subject,"clientId":actor.client_id}))
        .bind(json!({"previewId":step.preview_id,"version":step.version,"operation":step.operation,"status":step.status,"announcementId":step.announcement_id}))
        .bind(if success {"succeeded"} else {"failed"}).bind(failure).execute(&s.store.pool).await?;
    result?;
    Ok(Json(step))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_eviction_previews_cannot_authorize_a_replacement() {
        let mut before = aggregate_impact("n",&[],&[],None);
        before.node_uid = "first".into();
        before.remaining_pods.push("ns/pod-0".into());
        before.pod_versions.push("original:17".into());
        let mut after = before.clone();
        assert!(unchanged(&before,&after));
        for changed in ["original:18","replacement:17"] {
            after.pod_versions[0] = changed.into();
            assert!(!unchanged(&before,&after));
        }
        after = before.clone();
        after.node_uid = "second".into();
        assert!(!unchanged(&before,&after));
    }
    #[test]
    fn control_plane_never_becomes_a_worker_by_allowlisting() {
        let mut node: Node = serde_json::from_value(json!({"metadata":{"name":"a","labels":{}},"spec":{}})).unwrap();
        assert!(worker(&node,"a,b"));
        assert!(!worker(&node,"aa,b"));
        node.metadata.labels.as_mut().unwrap().insert("node-role.kubernetes.io/control-plane".into(),String::new());
        assert!(!worker(&node,"a,b"));
    }
}
