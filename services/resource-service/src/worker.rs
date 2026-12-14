use crate::{
    Error,
    container::{self, ContainerClient, ContainerPlan, ResourceRef},
    controllers,
    execution::{ExecutionTarget, ExecutionTransport},
    network,
    store::{Store, finish},
};
use contracts::resource::{CreateExecution, OwnerService, ResourceKind};
use futures_util::{StreamExt, stream::FuturesUnordered};
use k8s_openapi::{
    api::{
        apps::v1::Deployment,
        coordination::v1::{Lease, LeaseSpec},
        core::v1::{Event, Namespace, Pod, ResourceQuota},
    },
    apimachinery::pkg::apis::meta::v1::MicroTime,
};
use kube::{
    Api, Client, ResourceExt,
    api::{
        DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions,
        PropagationPolicy,
    },
};
use sandbox_runtime::protocol::{self, Request};
use serde_json::{Value, json};
use sqlx::Row;
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
pub const DATA_ACTIONS: [&str; 4] = ["fileWrite", "artifactPublish", "terminal", "pi"];
const DATA_OPERATION_DEADLINE: time::Duration = time::Duration::minutes(10);
pub(crate) const LEASE_SECONDS: i32 = 15;
/// The PriorityClass reservation holds run under: above ordinary users but below
/// a classroom window, and never preempting anything.
const RESERVATION_HOLD_PRIORITY_CLASS: &str = "lw-reservation-hold";
/// How long before a reservation window its holds must already be scheduled.
const RESERVATION_HOLD_LEAD_SECONDS: i64 = 600;

/// A label selector alone cannot establish ownership. Only reconcile the
/// deterministic Deployment and its corresponding hold template; a student
/// workload, wrong-stage object or replacement must never be adopted.
fn owned_hold(stage: container::Stage, deployment: &Deployment) -> Option<Uuid> {
    let meta = &deployment.metadata;
    if meta.deletion_timestamp.is_some()
        || meta.uid.as_deref().is_none_or(str::is_empty)
        || meta.resource_version.as_deref().is_none_or(str::is_empty)
        || meta.namespace.as_deref()? != format!("lw-{}-reservations", stage.as_str())
        || meta.owner_references.as_ref().is_some_and(|owners| !owners.is_empty())
    {
        return None;
    }
    let labels = meta.labels.as_ref()?;
    let id = labels.get("labweaver.io/reservation-id")?;
    let reservation: Uuid = id.parse().ok()?;
    let name = format!("hold-{}", reservation.simple());
    let spec = deployment.spec.as_ref()?;
    let template = spec.template.metadata.as_ref()?.labels.as_ref()?;
    let pod = spec.template.spec.as_ref()?;
    if meta.name.as_deref()? != name
        || id != &reservation.to_string()
        || spec.selector.match_labels.as_ref()?.get("labweaver.io/reservation-id")? != id
        || pod.priority_class_name.as_deref()? != RESERVATION_HOLD_PRIORITY_CLASS
        || !matches!(pod.containers.as_slice(), [container] if container.name == "hold")
    {
        return None;
    }
    for labels in [labels, template] {
        if labels.get("labweaver.io/stage")? != stage.as_str()
            || labels.get("labweaver.io/reservation-id")? != id
            || labels.get("app.kubernetes.io/name")? != RESERVATION_HOLD_PRIORITY_CLASS
            || labels.get("app.kubernetes.io/instance")? != &name
        {
            return None;
        }
    }
    Some(reservation)
}

pub struct ClusterClients {
    pub request: Client,
    pub watch: Client,
    pub stream: Client,
}
impl ClusterClients {
    pub fn new(mut connection: kube::Config) -> Result<Self, kube::Error> {
        connection.connect_timeout = Some(Duration::from_secs(10));
        connection.write_timeout = Some(Duration::from_secs(20));
        let mut watch = connection.clone();
        watch.read_timeout = Some(Duration::from_mins(5));
        let mut stream = connection.clone();
        stream.read_timeout = None;
        connection.read_timeout = Some(Duration::from_secs(20));
        Ok(Self {
            request: Client::try_from(connection)?,
            watch: Client::try_from(watch)?,
            stream: Client::try_from(stream)?,
        })
    }
}
#[derive(Clone)]
pub struct Worker {
    pub store: Store,
    pub kube: Client,
    pub watch_kube: Client,
    pub stream_kube: Client,
    pub cluster_id: Uuid,
    pub stage: container::Stage,
    pub namespace: String,
    pub holder: String,
    pub lease_name: String,
    pub worker_service_account: String,
    pub project_scope: Option<Uuid>,
    pub facts: network::ClusterNetworkFacts,
    pub endpoints: Vec<network::PlatformEndpoint>,
    pub platform: crate::settings::Platform,
    pub transport: ExecutionTransport,
    pub artifacts: Arc<artifact_store::S3ImmutableObjectStore>,
    pub staging: std::path::PathBuf,
    pub outbound_http: reqwest::Client,
    pub outbound_tokens: auth::ServiceTokenClient,
    pub supervisor_base: url::Url,
    pub secrets: crate::secret::SecretKeys,
    /// Restic destination for per-Volume backups; `None` means the deployment
    /// renders no backup settings and the worker creates no CronJob.
    pub backup: Option<crate::backup::Backup>,
    /// Prometheus base for the idle auto-stop CPU check.
    pub prometheus: url::Url,
}
impl Worker {
    async fn scoped_resource(&self, id: Uuid) -> Result<contracts::resource::Resource, Error> {
        let resource = self.store.resource(id).await?;
        if self
            .project_scope
            .is_some_and(|scope| scope != resource.project_id)
        {
            return Err(Error::not_found());
        }
        Ok(resource)
    }
    pub async fn native(&self, id: Uuid) -> Result<kube::core::DynamicObject, Error> {
        let resource = self.scoped_resource(id).await?;
        let kind = match resource.kind {
            ResourceKind::Network => return crate::networks::workspace_subnet(self, &resource).await,
            ResourceKind::Volume => "PersistentVolumeClaim",
            ResourceKind::Vm => "VirtualMachine",
            ResourceKind::Task => "Job",
            _ => "StatefulSet",
        };
        let target = resource
            .references
            .iter()
            .find(|r| r.kind == kind)
            .ok_or_else(Error::not_found)?;
        ContainerClient::new(self.kube.clone())
            .observe(target)
            .await?
            .ok_or_else(Error::not_found)
    }
    pub fn fingerprint(object: &kube::core::DynamicObject) -> Result<Value, Error> {
        Ok(
            json!({"generation":object.metadata.generation,"specSha256":persistence::Sha256Digest::of_canonical(&object.data["spec"]).map_err(|_|Error::invalid("Native spec cannot be canonicalized"))?.to_string()}),
        )
    }
    pub async fn validate_retry_native(&self, operation: Uuid) -> Result<(), Error> {
        let row=sqlx::query("SELECT object_id,action,request,progress FROM resource.operations WHERE operation_id=$1").bind(operation).fetch_one(&self.store.pool).await?;
        let action: String = row.try_get("action")?;
        if !["update", "manifest"].contains(&action.as_str()) {
            return Ok(());
        }
        let request: Value = row.try_get("request")?;
        let progress: Value = row.try_get("progress")?;
        let expected = progress
            .get("applied")
            .or_else(|| request.get("beforeFingerprint"))
            .ok_or_else(|| Error::conflict("Native retry has no saved spec identity"))?;
        if &Self::fingerprint(&self.native(row.try_get("object_id")?).await?)? != expected {
            return Err(Error::conflict(
                "Native spec changed outside this operation; preview again",
            ));
        }
        Ok(())
    }
    pub async fn register_primary(&self, primary: &crate::clusters::Primary) -> Result<(), Error> {
        let uid = crate::clusters::physical_uid(self.kube.clone()).await
            .map_err(|_| Error::unavailable("Cluster identity unavailable"))?;
        let mut tx = self.store.pool.begin().await?;
        primary.register(&mut tx, self.cluster_id, &uid).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn renew_inner(&self) -> Result<bool, Error> {
        let api: Api<Lease> = Api::namespaced(self.kube.clone(), &self.namespace);
        let name = &self.lease_name;
        let current = api
            .get_opt(name)
            .await
            .map_err(container::CoreError::from)?;
        let now = chrono_now()?;
        if let Some(lease) = &current {
            let spec = lease
                .spec
                .as_ref()
                .ok_or_else(|| Error::unavailable("Worker Lease missing spec"))?;
            let expired = spec.renew_time.as_ref().is_none_or(|t| {
                (now - t.0).num_seconds() > i64::from(spec.lease_duration_seconds.unwrap_or(LEASE_SECONDS))
            });
            if spec.holder_identity.as_deref() != Some(&self.holder) && !expired {
                return Ok(false);
            }
        }
        let mut lease = current.clone().unwrap_or_default();
        lease.metadata.name = Some(name.clone());
        lease.spec = Some(LeaseSpec {
            holder_identity: Some(self.holder.clone()),
            lease_duration_seconds: Some(LEASE_SECONDS),
            renew_time: Some(MicroTime(now)),
            ..LeaseSpec::default()
        });
        let result = if current.is_some() {
            api.replace(name, &PostParams::default(), &lease).await
        } else {
            api.create(&PostParams::default(), &lease).await
        };
        match result {
            Ok(_) => Ok(true),
            Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
            Err(e) => Err(container::CoreError::from(e).into()),
        }
    }
    async fn renew(&self) -> Result<bool, Error> {
        tokio::time::timeout(Duration::from_secs(3), self.renew_inner())
            .await
            .map_err(|_| Error::unavailable("Worker Lease renewal timed out"))?
    }
    pub async fn run(self) -> Result<(), Error> {
        loop {
            if !self.renew().await? {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            let (stop_tx, stop_rx) = watch::channel(false);
            let leadership = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    if !self.renew().await? {
                        return Ok::<(), Error>(());
                    }
                }
            };
            let work = self.lead(stop_rx);
            let result = tokio::select! {result=leadership=>result, result=work=>result};
            stop_tx.send_replace(true);
            sqlx::query("UPDATE resource.resource_projection p SET status='unknown' FROM resource.resource_locations l WHERE p.resource_id=l.resource_id AND l.cluster_id=$1").bind(self.cluster_id).execute(&self.store.pool).await?;
            result?;
        }
    }
    async fn access_tick(&self) {
        if self.project_scope.is_none()
            && let Err(e) = crate::access_sync::sync(
                &self.store.pool,
                &crate::access_sync::Feed {
                    http: &self.outbound_http,
                    tokens: &self.outbound_tokens,
                    supervisor: &self.supervisor_base,
                },
            )
            .await
        {
            tracing::warn!(
                event = "resource.access_sync.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::purge::reconcile(self).await {
            tracing::error!(
                event = "resource.project_purge.failed",
                diagnostic_code = e.code
            );
        }
        if self.project_scope.is_none()
            && let Err(e) = crate::networks::reconcile_access(self).await
        {
            tracing::warn!(
                event = %format!("resource.access_network.reconcile_failed {}", e),
                diagnostic_code = e.code
            );
        }
        if self.project_scope.is_none()
            && let Err(e) = crate::tailnet::tick(self).await
        {
            tracing::warn!(
                event = %format!("resource.tailnet.failed {}", e),
                diagnostic_code = e.code
            );
        }
    }
    async fn lead(&self, stop: watch::Receiver<bool>) -> Result<(), Error> {
        if self.backup.is_none() {
            tracing::warn!(event = "resource.backup.unconfigured");
        }
        let mut owned = controllers::NamespaceSet::new(self.stage, self.project_scope);
        owned.reconcile(self.live_projects().await?);
        let (namespaces, namespace_updates) = watch::channel(owned);
        let (sender, mut receiver) = mpsc::channel(256);
        let controllers = controllers::run_cluster(
            self.watch_kube.clone(),
            self.cluster_id,
            self.stage,
            sender,
            stop.clone(),
            self.project_scope,
            namespace_updates,
        );
        let projections = async {
            while let Some(update) = receiver.recv().await {
                self.project(update).await?;
            }
            Ok::<(), Error>(())
        };
        // Acquiring this Lease required a successful Kubernetes write after
        // register_primary verified kube-system's UID. Never let a test worker
        // or a standby advertise health, or block Lease renewal on the DB.
        let heartbeat = async {
            if self.project_scope.is_some() {
                return Ok::<(), Error>(());
            }
            let store = crate::clusters::ClusterStore::new(self.store.pool.clone());
            let mut tick = tokio::time::interval(Duration::from_secs(6));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if store.mark_observation(self.cluster_id, Ok(())).await.is_err() {
                    tracing::warn!(event = "resource.cluster.observation_failed", cluster_id = %self.cluster_id);
                }
            }
        };
        let namespace_tracking = async {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                self.refresh_namespaces(&namespaces).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), Error>(())
        };
        let operations = async {
            self.bind_existing_classrooms().await?;
            let mut wake = persistence::wake::PgWake::new(
                self.store.pool.clone(),
                "lw_resource",
                Duration::from_secs(2),
            );
            let mut next_housekeeping = tokio::time::Instant::now();
            let mut next_egress = tokio::time::Instant::now();
            let mut next_access = tokio::time::Instant::now();
            let mut next_grants = tokio::time::Instant::now();
            let mut next_idle = tokio::time::Instant::now();
            let mut next_course_queue = tokio::time::Instant::now();
            let mut next_backup = tokio::time::Instant::now();
            let mut vm_policies_converged = false;
            loop {
                wake.wait().await;
                if let Err(e) = self.operation_tick(&namespaces).await {
                    tracing::error!(
                        event = "resource.operation.tick.failed",
                        diagnostic_code = e.code
                    );
                }
                if let Err(e) = self.execution_tick().await {
                    tracing::error!(
                        event = "resource.execution.tick.failed",
                        diagnostic_code = e.code
                    );
                }
                if tokio::time::Instant::now() >= next_egress {
                    next_egress = tokio::time::Instant::now() + Duration::from_secs(5);
                    self.governance_tick(&mut vm_policies_converged).await;
                }
                if tokio::time::Instant::now() >= next_access {
                    next_access = tokio::time::Instant::now() + crate::access_sync::INTERVAL;
                    self.access_tick().await;
                }
                if tokio::time::Instant::now() >= next_grants {
                    next_grants = tokio::time::Instant::now() + Duration::from_secs(60);
                    if let Err(e) = crate::requests::revert_expired_grants(&self.store.pool).await {
                        tracing::error!(
                            event = "resource.grant.revert_failed",
                            diagnostic_code = e.code
                        );
                    }
                }
                if tokio::time::Instant::now() >= next_idle {
                    next_idle = tokio::time::Instant::now() + Duration::from_secs(60);
                    if let Err(e) = self.idle_stop_tick().await {
                        tracing::error!(
                            event = "resource.idle_stop.failed",
                            diagnostic_code = e.code
                        );
                    }
                }
                if tokio::time::Instant::now() >= next_course_queue {
                    next_course_queue = tokio::time::Instant::now() + Duration::from_secs(2);
                    if let Err(e) = self.course_queue_tick().await {
                        tracing::error!(
                            event = "resource.course_queue.failed",
                            diagnostic_code = e.code
                        );
                    }
                }
                if tokio::time::Instant::now() >= next_backup {
                    next_backup = tokio::time::Instant::now() + crate::backup::INTERVAL;
                    if let Err(e) = crate::backup::tick(self).await {
                        tracing::error!(
                            event = "resource.backup.tick.failed",
                            diagnostic_code = e.code
                        );
                    }
                }
                if tokio::time::Instant::now() >= next_housekeeping {
                    next_housekeeping = tokio::time::Instant::now() + Duration::from_secs(30);
                    if let Err(e) = tokio::try_join!(
                        self.expire_artifacts(),
                        crate::data::cleanup_failed_publications(self),
                        crate::data::clean_orphan_staging(self)
                    ) {
                        tracing::error!(
                            event = "resource.staging.cleanup.failed",
                            diagnostic_code = e.code
                        );
                    }
                    if let Err(e) = crate::project_reclaim::reconcile(self).await {
                        tracing::error!(
                            event = "resource.project_namespace.reclaim_failed",
                            diagnostic_code = e.code
                        );
                    }
                }
                if let Err(e) = self.sync_operations().await {
                    tracing::error!(
                        event = "resource.operation.projection.failed",
                        diagnostic_code = e.code
                    );
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), Error>(())
        };
        tokio::try_join!(
            async {
                controllers.await;
                Ok::<(), Error>(())
            },
            projections,
            operations,
            namespace_tracking,
            heartbeat,
            crate::billing::run(self),
            async {
                if self.project_scope.is_some() {
                    return Ok::<(), Error>(());
                }
                // The first interval tick runs on acquisition. A missed
                // NOTIFY, course archive or failover converges on the next
                // sweep, independently of long-running user operations.
                let mut wake = persistence::wake::PgWake::new(
                    self.store.pool.clone(), "lw_reservations", Duration::from_secs(10),
                );
                loop {
                    wake.wait().await;
                    if let Err(error) = self.reservations_tick().await {
                        tracing::error!(event = "resource.reservation.failed", diagnostic_code = error.code);
                    }
                }
            },
            async {
                if self.project_scope.is_none() {
                    crate::catalog::run(self, stop).await;
                }
                Ok::<(), Error>(())
            },
        )?;
        Ok(())
    }
    async fn project(&self, update: controllers::ProjectionUpdate) -> Result<(), Error> {
        crate::billing::project(self, &update).await;
        if crate::vm::PROJECTED_KINDS.contains(&update.resource.kind.as_str()) {
            return crate::vm::project(self, &update).await;
        }
        if crate::tasks::PROJECTED_KINDS.contains(&update.resource.kind.as_str()) {
            return crate::tasks::project(self, &update).await;
        }
        let expected = match update.resource.kind.as_str() {
            "StatefulSet" => "container",
            "PersistentVolumeClaim" => "volume",
            "Subnet" => "network",
            _ => return Ok(()),
        };
        let status = match update.status {
            controllers::ObservedStatus::Pending => "creating",
            controllers::ObservedStatus::Ready => "ready",
            controllers::ObservedStatus::Stopped => "stopped",
            controllers::ObservedStatus::Failed => "failed",
            controllers::ObservedStatus::Deleted => "deleted",
            controllers::ObservedStatus::Unknown => "unknown",
        };
        let native = if status != "unknown" && status != "deleted" && expected != "network" {
            ContainerClient::new(self.kube.clone())
                .observe(&update.resource)
                .await?
                .map(serde_json::to_value)
                .transpose()?
        } else {
            None
        };
        sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=CASE WHEN $2='unknown' THEN p.last_observed_at ELSE $4 END,resource_version=$5,native_config=COALESCE($6,p.native_config) FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind=$7 AND l.cluster_id=$8 AND (l.uid IS NULL OR l.uid=$9)").bind(update.resource.resource_id).bind(status).bind(serde_json::to_value(update.conditions)?).bind(update.last_observed_at).bind(update.resource_version).bind(native).bind(expected).bind(self.cluster_id).bind(update.resource.uid).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn operation_tick(
        &self,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let rows = self.store.claim_operations(self.cluster_id, self.project_scope, &self.holder).await?;
        let mut sessions = FuturesUnordered::new();
        let mut failure = None;
        for row in rows {
            let parallel = row.try_get::<bool, _>("session_work")?;
            let attempt = self.attempt(row, namespaces);
            let outcome = if parallel {
                sessions.push(attempt);
                if sessions.len() < 8 {
                    continue;
                }
                sessions.next().await
            } else {
                Some(attempt.await)
            };
            if let Some(Err(error)) = outcome {
                failure.get_or_insert(error);
            }
        }
        while let Some(result) = sessions.next().await {
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }
    async fn attempt(
        &self,
        row: sqlx::postgres::PgRow,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let operation: Uuid = row.try_get("operation_id")?;
        let id: Uuid = row.try_get("object_id")?;
        let action: String = row.try_get("action")?;
        let request: Value = row.try_get("request")?;
        let action = if action == "start" && request["resumeCreate"] == true { "create" } else { &action };
        if let Err(error) = self.advance(operation, id, action, &request, namespaces).await {
            let created: time::OffsetDateTime = row.try_get("created_at")?;
            let age = time::OffsetDateTime::now_utc() - created;
            let error = crate::for_operation(error, action, age);
            tracing::warn!(
                event = "resource.operation.attempt_failed",
                operation = %operation,
                action = %action,
                diagnostic_code = %error.code
            );
            let expired = DATA_ACTIONS.contains(&action) && age > DATA_OPERATION_DEADLINE;
            if error.status.is_server_error() && !expired {
                sqlx::query("UPDATE resource.operations SET diagnostic_code=$2,detail=$3,claim_until=NULL WHERE operation_id=$1 AND claim_owner=$4 AND status='running'").bind(operation).bind(error.code).bind(&error.detail).bind(&self.holder).execute(&self.store.pool).await?;
            } else {
                self.fail(operation, id, action, &error).await?;
            }
        }
        Ok(())
    }
    async fn advance(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        request: &Value,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let resource = self.scoped_resource(id).await?;
        if action == "export" {
            return crate::tasks::export::advance(self, operation, &resource, request).await;
        }
        if action == "stop" && resource.status == contracts::resource::ResourceStatus::Stopped
            && resource.references.is_empty()
        {
            let mut tx = self.store.pool.begin().await?;
            finish(&mut tx, operation, &json!({"resourceId":id,"stopped":true})).await?;
            tx.commit().await?;
            return Ok(());
        }
        if matches!(action, "stop" | "delete") && resource.kind != ResourceKind::Network {
            crate::billing::before_release(self, id).await;
        }
        if action == "create" {
            if resource.status != contracts::resource::ResourceStatus::Creating {
                sqlx::query("UPDATE resource.operations SET status='cancelled',claim_until=NULL,sync_pending=true WHERE operation_id=$1").bind(operation).execute(&self.store.pool).await?;
                return Ok(());
            }
            let client = ContainerClient::new(self.kube.clone());
            if resource.owner.owner_service == OwnerService::Sandbox
                && resource.kind == ResourceKind::Container
                && !resource.references.is_empty()
            {
                // Persisted native references prove namespace provisioning completed.
                return self.create_container(operation, id, &client).await;
            }
            let (limits, _) = crate::limits::effective(
                &self.store.pool,
                &self.platform.project_defaults,
                resource.project_id,
            )
            .await?;
            let objects = network::project_objects(
                self.stage,
                resource.project_id,
                &limits,
                &self.worker_service_account,
            )?;
            client.provision_project(&objects[..1]).await?;
            namespaces.send_if_modified(|owned| owned.provisioned(resource.project_id));
            client.provision_project(&objects[1..]).await?;
            match resource.kind {
                ResourceKind::Volume => return self.create_volume(operation, id, request).await,
                ResourceKind::Vm => return crate::vm::create(self, operation, id).await,
                ResourceKind::Task => return crate::tasks::create(self, operation, id).await,
                ResourceKind::Network => {
                    return crate::networks::create(self, operation, &resource).await;
                }
                ResourceKind::Container => {
                    return self.create_container(operation, id, &client).await;
                }
            }
        }
        if action == "delete" {
            return self.delete(operation, id, request).await;
        }
        if action == "cancelOperation" {
            return Err(Error::conflict(
                "Only Task and import operations support cancellation",
            ));
        }
        if ["fileWrite", "artifactPublish", "terminal", "pi"].contains(&action) {
            return crate::data::advance(self, operation, &resource, action, request).await;
        }
        if resource.kind == ResourceKind::Task {
            return match action {
                "stop" => crate::tasks::cancel(self, operation, id).await,
                _ => Err(Error::invalid("Unsupported task operation action")),
            };
        }
        if resource.kind == ResourceKind::Vm {
            return match action {
                "start" | "stop" => {
                    crate::vm::run_state(self, operation, id, action == "start").await
                }
                _ => Err(Error::invalid("Unsupported VM operation action")),
            };
        }
        let row =
            sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
                .bind(id)
                .fetch_one(&self.store.pool)
                .await?;
        let mut plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
        let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        let target = refs
            .iter()
            .find(|r| r.kind == "StatefulSet")
            .ok_or_else(|| Error::conflict("Compute reference missing"))?;
        let client = ContainerClient::new(self.kube.clone());
        let actual = match action {
            "start" | "stop" => {
                if action == "start" {
                    let Some(annotations) =
                        crate::networks::container_annotations(self, &plan).await?
                    else {
                        return Ok(());
                    };
                    let current = client.observe(target).await?
                        .ok_or_else(|| Error::conflict("Compute disappeared"))?;
                    let priority = container::priority_class(plan.stage, plan.in_course_window);
                    if annotations != plan.network_annotations || !plan.access_machine()
                        || current.data["spec"]["template"]["spec"]["priorityClassName"] != priority {
                        plan.network_annotations = annotations;
                        let mut rendered = container::render_container(&plan)?;
                        rendered.data["spec"]["replicas"] =
                            current.data["spec"]["replicas"].clone();
                        client.reapply_owned(&plan, rendered).await?;
                        sqlx::query(
                            "UPDATE resource.resource_locations SET plan=$2 WHERE resource_id=$1",
                        )
                        .bind(id)
                        .bind(serde_json::to_value(&plan)?)
                        .execute(&self.store.pool)
                        .await?;
                    }
                }
                let actual = client.set_running(target, action == "start").await?;
                let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &target.namespace);
                if action == "stop"
                    && !pods
                        .list(
                            &ListParams::default()
                                .labels(&format!("labweaver.io/resource-id={id}")),
                        )
                        .await
                        .map_err(container::CoreError::from)?
                        .items
                        .is_empty()
                {
                    return Ok(());
                }
                if action == "start"
                    && actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1
                {
                    self.check_pod_admission(target).await?;
                    return Ok(());
                }
                actual
            }
            "update" | "manifest" => {
                return self
                    .apply_native(operation, id, action, request, &mut plan, target)
                    .await;
            }
            _ => return Err(Error::invalid("Unsupported operation action")),
        };
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2,revision=revision+1,plan=$3,spec=CASE WHEN $4::jsonb IS NULL THEN spec ELSE $4 END WHERE resource_id=$1").bind(id).bind(if action=="stop"{"stopped"}else{"ready"}).bind(serde_json::to_value(plan)?).bind(request.get("spec")).execute(&mut *tx).await?;
        finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn create_volume(&self, operation: Uuid, id: Uuid, request: &Value) -> Result<(), Error> {
        let resource = self.scoped_resource(id).await?;
        let spec: contracts::resource::VolumeResourceSpec = serde_json::from_value(resource.spec)?;
        let name = format!("r-{}", id.simple());
        let ns = network::namespace_name(self.stage, resource.project_id);
        let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
            self.kube.clone(),
            &ns,
            &network::api_resource("v1", "PersistentVolumeClaim"),
        );
        let existing = api
            .get_opt(&name)
            .await
            .map_err(container::CoreError::from)?;
        let object = if let Some(object) = existing {
            if object.labels().get("labweaver.io/resource-id") != Some(&id.to_string()) {
                return Err(Error::conflict("Volume owner changed"));
            }
            object
        } else {
            let labels = json!({"labweaver.io/stage":self.stage.as_str(),"labweaver.io/project-id":resource.project_id,"labweaver.io/resource-id":id,"labweaver.io/owner-id":resource.owner.owner_id,"labweaver.io/owner-service":crate::store::enum_text(&resource.owner.owner_service)?,"labweaver.io/volume-backing":crate::store::enum_text(&spec.backing)?});
            let object = network::dynamic(
                "v1",
                "PersistentVolumeClaim",
                json!({"metadata":{"name":name,"namespace":ns,"labels":labels},"spec":{"accessModes":[request["accessMode"]],"storageClassName":request["storageClass"],"resources":{"requests":{"storage":format!("{}Gi",spec.disk_gib)}}}}),
            )?;
            api.create(&PostParams::default(), &object)
                .await
                .map_err(container::CoreError::from)?
        };
        if resource.references.iter().any(|reference| {
            reference.kind == "PersistentVolumeClaim"
                && object.metadata.uid.as_deref() != Some(reference.uid.as_str())
        }) {
            return Err(Error::conflict("Observed volume UID changed"));
        }
        let target = ResourceRef {
            resource_id: id,
            cluster_id: self.cluster_id,
            api_version: "v1".into(),
            kind: "PersistentVolumeClaim".into(),
            namespace: ns,
            name,
            uid: object
                .uid()
                .ok_or_else(|| Error::conflict("Volume UID missing"))?,
        };
        self.save_refs(id, std::slice::from_ref(&target)).await?;
        if spec.backing == contracts::resource::VolumeBacking::Network
            && object.data["status"]["phase"] != "Bound"
        {
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='ready',uid=$2,name=$3,namespace=$4,api_version='v1' WHERE resource_id=$1").bind(id).bind(target.uid).bind(target.name).bind(target.namespace).execute(&mut *tx).await?;
        sqlx::query("UPDATE resource.resource_projection SET status='ready',last_observed_at=now() WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        finish(&mut tx, operation, &json!({"resourceId":id})).await?;
        tx.commit().await?;
        Ok(())
    }
    pub(crate) async fn save_refs(&self, id: Uuid, refs: &[ResourceRef]) -> Result<(), Error> {
        sqlx::query("UPDATE resource.resource_locations SET refs=$2 WHERE resource_id=$1")
            .bind(id)
            .bind(serde_json::to_value(refs)?)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }
    async fn ensure_volume_unbound(&self, id: Uuid) -> Result<(), Error> {
        let refs=sqlx::query("SELECT resource_id,kind,plan FROM resource.resource_locations WHERE cluster_id=$1 AND lifecycle NOT IN ('deleted','failed') AND kind IN ('container','vm')").bind(self.cluster_id).fetch_all(&self.store.pool).await?;
        for row in refs {
            let plan: Value = row.try_get("plan")?;
            let bound = if row.try_get::<String, _>("kind")? == "vm" {
                let record: crate::vm::VmRecord = serde_json::from_value(plan)?;
                record.plan.bindings.claims.contains_key(&id)
            } else {
                let plan: ContainerPlan = serde_json::from_value(plan)?;
                plan.mounts.iter().any(|m| m.resource_id == id)
            };
            if bound {
                return Err(Error::conflict(
                    "Volume is still bound to a container or VM",
                ));
            }
        }
        Ok(())
    }
    async fn delete(&self, operation: Uuid, id: Uuid, request: &Value) -> Result<(), Error> {
        let mut resource = self.scoped_resource(id).await?;
        if resource.kind == ResourceKind::Volume {
            self.ensure_volume_unbound(id).await?;
            crate::backup::remove(self, resource.resource_id, resource.project_id).await?;
        }
        sqlx::query("UPDATE resource.executions SET cancel_requested=true,cancel_reason=COALESCE(cancel_reason,$2),status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,finished_at=CASE WHEN status='queued' THEN now() ELSE finished_at END WHERE resource_id=$1 AND status IN ('queued','running')").bind(id).bind(request["cancelReason"].as_str().unwrap_or("session_deleted")).execute(&self.store.pool).await?;
        let client = ContainerClient::new(self.kube.clone());
        let mut refs = std::mem::take(&mut resource.references);
        let delegated = match resource.kind {
            ResourceKind::Task => Some(crate::tasks::delete(self, &resource, &mut refs).await?),
            ResourceKind::Network => {
                Some(crate::networks::delete(self, operation, &resource).await?)
            }
            ResourceKind::Vm => Some(crate::vm::delete(self, &resource, &mut refs).await?),
            _ => None,
        };
        if let Some(done) = delegated {
            return if done {
                self.finish_delete(operation, id).await
            } else {
                Ok(())
            };
        }
        if !self.project_namespace_exists(resource.project_id).await? {
            return self.finish_delete(operation, id).await;
        }
        self.capture_cleanup_targets(&resource, &mut refs).await?;
        for kind in [
            "Service",
            "StatefulSet",
            "Pod",
            "Secret",
            "PersistentVolumeClaim",
            "CiliumNetworkPolicy",
        ] {
            if kind == "Pod" {
                if resource.kind == ResourceKind::Container {
                    // Even when the controller vanished before we recorded its UID,
                    // a terminating Pod can still own the address and mount the PVC.
                    let namespace = network::namespace_name(self.stage, resource.project_id);
                    let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &namespace);
                    if !pods
                        .list(
                            &ListParams::default()
                                .labels(&format!("labweaver.io/resource-id={id}")),
                        )
                        .await
                        .map_err(container::CoreError::from)?
                        .items
                        .is_empty()
                    {
                        return Ok(());
                    }
                }
                continue;
            }
            if let Some(target) = refs.iter().find(|r| r.kind == kind)
                && let Some(actual) = client.observe(target).await?
            {
                let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
                    self.kube.clone(),
                    &target.namespace,
                    &network::api_resource(&target.api_version, &target.kind),
                );
                let params = DeleteParams {
                    preconditions: Some(Preconditions {
                        uid: Some(target.uid.clone()),
                        resource_version: actual.resource_version(),
                    }),
                    propagation_policy: Some(PropagationPolicy::Foreground),
                    ..DeleteParams::default()
                };
                match api.delete(&target.name, &params).await {
                    Ok(_) => {}
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(e) => return Err(container::CoreError::from(e).into()),
                }
                return Ok(());
            }
        }
        self.finish_delete(operation, id).await
    }
    async fn project_namespace_exists(&self, project: Uuid) -> Result<bool, Error> {
        let namespaces: Api<Namespace> = Api::all(self.kube.clone());
        Ok(namespaces
            .get_opt(&network::namespace_name(self.stage, project))
            .await
            .map_err(container::CoreError::from)?
            .is_some())
    }
    async fn finish_delete(&self, operation: Uuid, id: Uuid) -> Result<(), Error> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.executions SET status=CASE WHEN status IN ('queued','running') THEN 'cancelled' ELSE status END,finished_at=CASE WHEN status IN ('queued','running') THEN now() ELSE finished_at END,output_available=false WHERE resource_id=$1").bind(id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        crate::pools::course_limits::release_execution(&mut tx, id).await?;
        sqlx::query("DELETE FROM resource.start_queue WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM resource.secret_env WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let released = crate::attached_network::release_access(&mut tx, id).await?;
        sqlx::query("UPDATE resource.mutation_receipts SET object_deleted_at=now() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(id).execute(&mut *tx).await?;
        finish(&mut tx, operation, &json!({"resourceId":id,"deleted":true})).await?;
        tx.commit().await?;
        if let Some((project, _cidr)) = released
            && let Err(error) =
                crate::attached_network::delete_access_objects(self.kube.clone(), self.stage, project)
                    .await
        {
            tracing::warn!(
                event = "resource.access.release_objects_failed",
                %project,
                error = %error
            );
        }
        Ok(())
    }
    async fn fail(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        error: &Error,
    ) -> Result<(), Error> {
        if action == "export" && !crate::tasks::export::abort(self, id, operation, error).await? {
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        if matches!(action, "create" | "export") {
            // Match DELETE's lock order. A late failure must not reopen a cancelled
            // create or release a machine's /27 while a native object is still live.
            let owner: Option<String> = sqlx::query_scalar(
                "UPDATE resource.resource_locations SET lifecycle='failed',diagnostic_code=$2 \
                 WHERE resource_id=$1 AND lifecycle='creating' RETURNING owner_service",
            )
            .bind(id)
            .bind(&error.code)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(owner) = owner else { return Ok(()) };
            crate::pools::course_limits::release_execution(&mut tx, id).await?;
            sqlx::query("UPDATE resource.executions SET status='failed',diagnostic_code='resource_creation_failed',finished_at=now() WHERE resource_id=$1 AND status='queued'").bind(id).execute(&mut *tx).await?;
            if owner == OwnerService::Sandbox.as_str() {
                // Sessions cannot retry a failed container in place. Reclaim even if
                // the user never calls DELETE, preserving the failure for observers.
                sqlx::query(
                    "INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,request) \
                     SELECT $2,project_id,actor,actor_issuer,client_id,object_id,'delete','accepted',\
                       '{\"cancelReason\":\"session_deleted\"}'::jsonb \
                     FROM resource.operations WHERE operation_id=$1",
                )
                .bind(operation)
                .bind(Uuid::now_v7())
                .execute(&mut *tx)
                .await?;
                persistence::wake::notify_tx(&mut tx, "lw_resource").await;
            }
        }
        let updated = sqlx::query("UPDATE resource.operations SET status='failed',diagnostic_code=$2,detail=$3,claim_until=NULL,sync_pending=true,updated_at=clock_timestamp() WHERE operation_id=$1 AND claim_owner=$4 AND status='running'").bind(operation).bind(&error.code).bind(&error.detail).bind(&self.holder).execute(&mut *tx).await?;
        if updated.rows_affected() != 0 {
            tx.commit().await?;
        }
        Ok(())
    }
    pub async fn target(&self, id: Uuid) -> Result<ExecutionTarget, Error> {
        let r = self.scoped_resource(id).await?;
        if r.kind != ResourceKind::Container {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "execution_unsupported",
                "Files, terminals and executions are available only in containers",
            ));
        }
        let ns = network::namespace_name(self.stage, r.project_id);
        let api: Api<Pod> = Api::namespaced(self.kube.clone(), &ns);
        let pod = api
            .get_opt(&format!("r-{}-0", id.simple()))
            .await
            .map_err(container::CoreError::from)?
            .ok_or_else(|| Error::conflict("Resource container is not running"))?;
        if crate::pi::is_agent(&r) {
            crate::pi::verify_pod(&r, &pod)?;
        }
        let status = pod
            .status
            .as_ref()
            .and_then(|s| s.container_statuses.as_ref())
            .and_then(|s| s.iter().find(|s| s.name == "runtime"))
            .ok_or_else(|| Error::conflict("Runtime container unavailable"))?;
        if status
            .state
            .as_ref()
            .and_then(|s| s.running.as_ref())
            .is_none()
        {
            return Err(Error::conflict("Runtime container is not running"));
        }
        Ok(ExecutionTarget {
            namespace: ns,
            pod_name: pod.name_any(),
            pod_uid: pod
                .uid()
                .ok_or_else(|| Error::conflict("Pod UID missing"))?,
            container_id: status
                .container_id
                .clone()
                .ok_or_else(|| Error::conflict("Container ID missing"))?,
            restart_count: status.restart_count,
        })
    }
    async fn execution_tick(&self) -> Result<(), Error> {
        let ids=sqlx::query("SELECT DISTINCT e.resource_id FROM resource.executions e JOIN resource.resource_locations l USING(resource_id) WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND e.status IN ('queued','running')").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in ids {
            if let Err(error) = self.reconcile_execution(row.try_get("resource_id")?).await {
                tracing::error!(
                    event = "resource.execution.reconcile.failed",
                    diagnostic_code = error.code
                );
            }
        }
        Ok(())
    }
    async fn reconcile_execution(&self, id: Uuid) -> Result<(), Error> {
        let Some(row) = self.claim_execution(id).await? else {
            return Ok(());
        };
        let execution_id: Uuid = row.try_get("id")?;
        let old_target: Option<Value> = row.try_get("target")?;
        let target = match self.target(id).await {
            Ok(target) => target,
            Err(error) => {
                if old_target.is_some() && !error.status.is_server_error() {
                    self.interrupted(execution_id).await?;
                }
                return Ok(());
            }
        };
        if let Some(old) = &old_target {
            let old: ExecutionTarget = serde_json::from_value(old.clone())?;
            if old.pod_uid != target.pod_uid
                || old.container_id != target.container_id
                || old.restart_count != target.restart_count
            {
                self.interrupted(execution_id).await?;
                return Ok(());
            }
        } else {
            sqlx::query("UPDATE resource.executions SET target=$2 WHERE id=$1 AND target IS NULL")
                .bind(execution_id)
                .bind(serde_json::to_value(&target)?)
                .execute(&self.store.pool)
                .await?;
        }
        let request: Value = row.try_get("request")?;
        let create: CreateExecution = serde_json::from_value(request["execution"].clone())?;
        let response = if row.try_get::<bool, _>("cancel_requested")? {
            self.transport
                .request::<protocol::ExecutionStatus>(
                    &target,
                    &Request::Cancel {
                        execution_id,
                        cancel_reason: row
                            .try_get::<Option<String>, _>("cancel_reason")?
                            .map(|v| serde_json::from_value(json!(v)))
                            .transpose()?,
                    },
                )
                .await
        } else if old_target.is_none() || row.try_get::<Option<Value>, _>("receipt")?.is_none() {
            self.transport
                .request(
                    &target,
                    &Request::Start {
                        execution: protocol::Start {
                            execution_id,
                            argv: create.argv,
                            shell: create.shell,
                            cwd: create.cwd,
                            timeout_seconds: create.timeout_seconds,
                        },
                    },
                )
                .await
        } else {
            self.transport
                .request(&target, &Request::Status { execution_id })
                .await
        };
        match response {
            Ok(response) => {
                if response.error.as_ref().is_some_and(|e| e.status == 404)
                    && row.try_get::<bool, _>("cancel_requested")?
                {
                    sqlx::query("UPDATE resource.executions SET status='cancelled',finished_at=now() WHERE id=$1 AND status='running'").bind(execution_id).execute(&self.store.pool).await?;
                    return Ok(());
                }
                if let Some(error) = &response.error {
                    if error.status >= 500 {
                        return Err(Error::unavailable("Runtime execution status unavailable"));
                    }
                    let state = if error.status == 404
                        && row.try_get::<Option<Value>, _>("receipt")?.is_some()
                    {
                        "interrupted"
                    } else {
                        "failed"
                    };
                    sqlx::query("UPDATE resource.executions SET status=$2,diagnostic_code=$3,finished_at=now() WHERE id=$1 AND status='running'").bind(execution_id).bind(state).bind(&error.diagnostic_code).execute(&self.store.pool).await?;
                    return Ok(());
                }
                let status = crate::data::runtime_result(response)?;
                self.receipt(execution_id, id, status).await?;
            }
            Err(
                crate::execution::TransportError::GenerationChanged
                | crate::execution::TransportError::ContainerGone,
            ) => self.interrupted(execution_id).await?,
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
    async fn interrupted(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("UPDATE resource.executions SET status='interrupted',diagnostic_code='execution_interrupted',finished_at=now() WHERE id=$1 AND status='running'").bind(id).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn receipt(
        &self,
        id: Uuid,
        resource: Uuid,
        status: protocol::ExecutionStatus,
    ) -> Result<(), Error> {
        let started = status
            .record
            .started_at
            .as_deref()
            .map(crate::parse_time)
            .transpose()?
            .map(contracts::UtcTimestamp::get);
        let finished = status
            .record
            .finished_at
            .as_deref()
            .map(crate::parse_time)
            .transpose()?
            .map(contracts::UtcTimestamp::get);
        let terminal = status.record.terminal();
        sqlx::query("UPDATE resource.executions SET status=$2,receipt=$3,generation=$4,started_at=$5,finished_at=$6,diagnostic_code=$7 WHERE id=$1 AND status='running'").bind(id).bind(&status.record.state).bind(serde_json::to_value(&status)?).bind(serde_json::to_value(&status.record.generation)?).bind(started).bind(finished).bind(&status.record.diagnostic_code).execute(&self.store.pool).await?;
        if terminal || started.is_some() {
            self.store.activity(resource).await?;
        }
        Ok(())
    }
    async fn expire_artifacts(&self) -> Result<(), Error> {
        use artifact_store::ImmutableObjectStore;
        let rows=sqlx::query("SELECT a.id,a.object_key,a.object_version FROM resource.artifacts a JOIN resource.resource_locations l ON l.resource_id=a.source_resource_id WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND a.expires_at<=now() AND (a.state='ready' OR (a.state='expired' AND a.object_version IS NOT NULL)) LIMIT 20").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in rows {
            sqlx::query(
                "UPDATE resource.artifacts SET state='expired' WHERE id=$1 AND state<>'deleted'",
            )
            .bind(row.try_get::<Uuid, _>("id")?)
            .execute(&self.store.pool)
            .await?;
            let version: Option<String> = row.try_get("object_version")?;
            if let Some(version) = version {
                self.artifacts
                    .delete_orphan(&row.try_get::<String, _>("object_key")?, &version)
                    .await
                    .map_err(crate::object_store)?;
            }
            sqlx::query("UPDATE resource.artifacts SET object_version=NULL WHERE id=$1")
                .bind(row.try_get::<Uuid, _>("id")?)
                .execute(&self.store.pool)
                .await?;
        }
        let deleted=sqlx::query("SELECT a.id,a.object_key FROM resource.artifacts a JOIN resource.resource_locations l ON l.resource_id=a.source_resource_id WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND a.state='deleted' AND a.object_version IS NOT NULL LIMIT 20").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in deleted {
            crate::data::remove_deleted_object(
                self,
                row.try_get("id")?,
                &row.try_get::<String, _>("object_key")?,
            )
            .await?;
        }
        Ok(())
    }
}
fn quota_rejection(event: &Event, uid: &str) -> bool {
    event.involved_object.uid.as_deref() == Some(uid)
        && event.involved_object.kind.as_deref() == Some("StatefulSet")
        && event.reason.as_deref() == Some("FailedCreate")
        && event.message.as_deref().is_some_and(|message| message.contains("exceeded quota"))
}
pub(crate) fn check_quota(quota: &ResourceQuota, pod: &Value, disk_gib: u32) -> Result<(), Error> {
    use crate::nodes::milli;
    let Some(status) = &quota.status else { return Ok(()) };
    let (Some(hard), Some(used)) = (&status.hard, &status.used) else { return Ok(()) };
    for (key, limit) in hard {
        let Some((scope, resource)) = key.split_once('.') else { continue };
        if !matches!(scope, "requests" | "limits") {
            continue;
        }
        let requested = if key == "requests.storage" {
            u128::from(disk_gib) * (1 << 30) * 1000
        } else {
            let quantity = |item: &Value| {
                item["resources"][scope][resource].as_str().and_then(milli).unwrap_or(0)
            };
            // Init containers run one at a time, before all regular containers.
            let regular = pod["containers"].as_array().into_iter().flatten().map(quantity).sum::<u128>();
            let init = pod["initContainers"].as_array().into_iter().flatten().map(quantity).max().unwrap_or(0);
            regular.max(init)
        };
        if requested == 0 {
            continue;
        }
        let current = used.get(key).map_or("0", |value| value.0.as_str());
        if let (Some(cap), Some(in_use)) = (milli(&limit.0), milli(current))
            && in_use.saturating_add(requested) > cap
        {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "quota_exceeded",
                format!("Project quota {key} would be exceeded ({current} used, {} allowed)", limit.0),
            ));
        }
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn reservation_cleanup_excludes_replacements_and_other_deployments() {
    let id = Uuid::from_u128(12);
    let name = format!("hold-{}", id.simple());
    let labels = json!({
        "labweaver.io/stage":"test",
        "labweaver.io/reservation-id":id,
        "app.kubernetes.io/name":"lw-reservation-hold",
        "app.kubernetes.io/instance":name
    });
    let manifest = json!({
        "apiVersion":"apps/v1","kind":"Deployment",
        "metadata":{"uid":"hold-uid","resourceVersion":"5","name":name,
                    "namespace":"lw-test-reservations","labels":labels},
        "spec":{"selector":{"matchLabels":{"labweaver.io/reservation-id":id}},
                "template":{"metadata":{"labels":labels},
                    "spec":{"priorityClassName":"lw-reservation-hold","containers":[{"name":"hold"}]}}}
    });
    let native: Deployment = serde_json::from_value(manifest.clone()).unwrap();
    assert_eq!(owned_hold(container::Stage::Test, &native), Some(id));
    assert_eq!(owned_hold(container::Stage::Prod, &native), None);
    for (path, value) in [
        ("/metadata/namespace", json!("lw-test-students")),
        ("/metadata/name", json!("another-deployment")),
        ("/metadata/uid", Value::Null),
        ("/metadata/resourceVersion", Value::Null),
        ("/metadata/labels/labweaver.io~1stage", json!("prod")),
        ("/metadata/labels/labweaver.io~1reservation-id", json!(Uuid::from_u128(13))),
        ("/spec/selector/matchLabels/labweaver.io~1reservation-id", json!(Uuid::from_u128(13))),
        ("/spec/template/spec/containers/0/name", json!("runtime")),
        ("/spec/template/spec/priorityClassName", json!("lw-course-window")),
    ] {
        let mut other = manifest.clone();
        *other.pointer_mut(path).unwrap() = value;
        let other = serde_json::from_value(other).unwrap();
        assert_eq!(owned_hold(container::Stage::Test, &other), None, "{path}");
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn quota_charges_maximum_of_init_and_regular_and_includes_disk_and_gpu() -> Result<(), Error> {
        let quota: ResourceQuota = serde_json::from_value(json!({"status":{
            "hard":{"requests.cpu":"1","requests.storage":"10Gi","requests.nvidia.com/gpu":"1"},
            "used":{"requests.cpu":"500m","requests.storage":"5120Mi","requests.nvidia.com/gpu":"0"}
        }}))?;
        let mut pod = json!({
            "containers":[{"resources":{"requests":{"cpu":"0.4","nvidia.com/gpu":"1"}}}],
            "initContainers":[{"resources":{"requests":{"cpu":"500m"}}}]
        });
        check_quota(&quota, &pod, 5)?;
        let disk = check_quota(&quota, &pod, 6).expect_err("PVC exceeds remaining capacity");
        assert_eq!(disk.code, "quota_exceeded");
        assert!(disk.detail.contains("requests.storage"));
        pod["containers"][0]["resources"]["requests"]["nvidia.com/gpu"] = json!("2");
        let gpu = check_quota(&quota, &pod, 5).expect_err("GPU exhausted");
        assert!(gpu.detail.contains("nvidia.com/gpu"));
        pod["containers"][0]["resources"]["requests"]["nvidia.com/gpu"] = json!("1");
        pod["initContainers"][0]["resources"]["requests"]["cpu"] = json!("501m");
        let init = check_quota(&quota, &pod, 5).expect_err("init exceeds remaining CPU");
        assert!(init.detail.contains("requests.cpu"));
        Ok(())
    }

    #[test]
    fn only_this_controller_quota_rejection_fails_creation() {
        let mut event = Event::default();
        event.involved_object.kind = Some("StatefulSet".into());
        event.involved_object.uid = Some("controller".into());
        event.reason = Some("FailedCreate".into());
        event.message = Some("pods are forbidden: exceeded quota: project, requested: cpu=1".into());
        assert!(quota_rejection(&event, "controller"));
        assert!(!quota_rejection(&event, "replacement"));
        event.message = Some("waiting for a volume".into());
        assert!(!quota_rejection(&event, "controller"));
        event.reason = Some("FailedScheduling".into());
        event.message = Some("Insufficient cpu".into());
        assert!(!quota_rejection(&event, "controller"));
        assert_eq!(
            crate::kubernetes_rejection(403, "exceeded quota: project", "create", time::Duration::ZERO),
            Some((http::StatusCode::CONFLICT, "quota_exceeded")),
        );
        assert!(crate::kubernetes_rejection(403, "RBAC not yet available", "create", time::Duration::ZERO).is_none());
    }
}
fn chrono_now() -> Result<k8s_openapi::chrono::DateTime<k8s_openapi::chrono::Utc>, Error> {
    k8s_openapi::chrono::DateTime::from_timestamp(
        time::OffsetDateTime::now_utc().unix_timestamp(),
        0,
    )
    .ok_or_else(|| Error::invalid("Clock outside timestamp range"))
}
impl Worker {
    async fn sync_operations(&self) -> Result<(), Error> {
        let rows=sqlx::query("SELECT o.* FROM resource.operations o LEFT JOIN resource.resource_locations l ON l.resource_id=o.object_id WHERE (l.cluster_id=$1 OR l.resource_id IS NULL) AND o.sync_pending ORDER BY o.created_at,o.operation_id LIMIT 50").bind(self.cluster_id).fetch_all(&self.store.pool).await?;
        for row in rows {
            let id: Uuid = row.try_get("operation_id")?;
            let status: String = row.try_get("status")?;
            let event = json!({"sourceService":"resource","sourceOperationId":id,"projectId":row.try_get::<Option<Uuid>,_>("project_id")?,"actor":row.try_get::<String,_>("actor")?,"actorIssuer":row.try_get::<String,_>("actor_issuer")?,"clientId":row.try_get::<String,_>("client_id")?,"objectId":row.try_get::<Uuid,_>("object_id")?,"action":row.try_get::<String,_>("action")?,"status":status,"createdAt":crate::timestamp(row.try_get("created_at")?)?});
            let target = self
                .supervisor_base
                .join("/internal/v1/user-operations")
                .map_err(|_| Error::invalid("Invalid Supervisor projection endpoint"))?;
            let mut headers = http::HeaderMap::new();
            self.outbound_tokens
                .bearer_auth_for(
                    &mut headers,
                    "labweaver-supervisor",
                    &std::collections::BTreeSet::from(["invoke".into()]),
                )
                .await
                .map_err(|_| {
                    Error::unavailable("Operation projection authentication unavailable")
                })?;
            let response = self
                .outbound_http
                .post(target)
                .headers(headers)
                .json(&event)
                .send()
                .await?;
            if !response.status().is_success() {
                return Err(Error::unavailable(
                    "Supervisor operation projection unavailable",
                ));
            }
            if status == "succeeded" && row.try_get::<Value,_>("request")?["idleStop"] == true {
                self.notify_idle(id, row.try_get("object_id")?).await?;
            }
            sqlx::query("UPDATE resource.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2").bind(id).bind(status).execute(&self.store.pool).await?;
        }
        Ok(())
    }
}
impl Worker {
    async fn apply_native(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        request: &Value,
        plan: &mut ContainerPlan,
        target: &ResourceRef,
    ) -> Result<(), Error> {
        let client = ContainerClient::new(self.kube.clone());
        let actual = client.observe(target).await?.ok_or_else(Error::not_found)?;
        let progress: Value =
            sqlx::query_scalar("SELECT progress FROM resource.operations WHERE operation_id=$1")
                .bind(operation)
                .fetch_one(&self.store.pool)
                .await?;
        if let Some(applied) = progress.get("applied") {
            if &Self::fingerprint(&actual)? != applied {
                return Err(Error::conflict(
                    "Native spec changed after this operation applied; preview again",
                ));
            }
            let stopped = actual.data["spec"]["replicas"].as_i64() == Some(0);
            if !stopped && actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1 {
                return Ok(());
            }
            let mut tx = self.store.pool.begin().await?;
            sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2 WHERE resource_id=$1")
                .bind(id)
                .bind(if stopped { "stopped" } else { "ready" })
                .execute(&mut *tx)
                .await?;
            finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
            tx.commit().await?;
            return Ok(());
        }
        let mut manifest = if action == "manifest" {
            serde_json::from_value(request["manifest"].clone())?
        } else {
            let spec: contracts::resource::ContainerResourceSpec =
                serde_json::from_value(request["spec"].clone())?;
            let env_changed = plan.spec.env != spec.env;
            plan.spec = container::ContainerSpec {
                desktop: spec.desktop,
                env: spec.env,
                ports: spec.ports,
            };
            if env_changed {
                plan.env_revision += 1;
                let env = self.container_env(plan).await?;
                client.apply_env_secret(plan, &env).await?;
            }
            let mut rendered = container::render_container(plan)?;
            rendered.data["spec"]["replicas"] = actual.data["spec"]["replicas"].clone();
            rendered
        };
        if manifest.data["spec"]["replicas"] != actual.data["spec"]["replicas"] {
            return Err(Error::invalid("Use start or stop to change replicas"));
        }
        let updated = container::validate_manifest(plan, &manifest)?;
        let before = request
            .get("beforeFingerprint")
            .ok_or_else(|| Error::conflict("Native operation has no acceptance spec identity"))?;
        let actual_identity = Self::fingerprint(&actual)?;
        let intended =
            container::validate_manifest(&updated, &actual).is_ok_and(|p| p.spec == updated.spec);
        let applied = if actual_identity != *before && intended {
            actual
        } else {
            if actual_identity != *before {
                return Err(Error::conflict("Native spec changed before apply"));
            }
            let rv = if action == "manifest" {
                request["resourceVersion"]
                    .as_str()
                    .ok_or_else(|| Error::invalid("resourceVersion required"))?
                    .to_owned()
            } else {
                actual
                    .resource_version()
                    .ok_or_else(|| Error::conflict("Native resourceVersion missing"))?
            };
            manifest.metadata.resource_version = Some(rv.clone());
            client.manifest_put(target, plan, &manifest, &rv).await?
        };
        let marker = Self::fingerprint(&applied)?;
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.operations SET progress=jsonb_set(progress,'{applied}',$2),claim_until=NULL WHERE operation_id=$1").bind(operation).bind(marker).execute(&mut *tx).await?;
        sqlx::query("UPDATE resource.resource_locations SET plan=$2,spec=jsonb_set(jsonb_set(spec,'{env}',$3),'{ports}',$4),revision=revision+1 WHERE resource_id=$1").bind(id).bind(serde_json::to_value(&updated)?).bind(sqlx::types::Json(&updated.spec.env)).bind(sqlx::types::Json(&updated.spec.ports)).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
impl Worker {
    async fn create_container(
        &self,
        operation: Uuid,
        id: Uuid,
        client: &ContainerClient,
    ) -> Result<(), Error> {
        let row =
            sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
                .bind(id)
                .fetch_one(&self.store.pool)
                .await?;
        let mut plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
        let Some(annotations) = crate::networks::container_annotations(self, &plan).await? else {
            return Ok(());
        };
        if annotations != plan.network_annotations {
            plan.network_annotations = annotations;
            sqlx::query("UPDATE resource.resource_locations SET plan=$2 WHERE resource_id=$1")
                .bind(id)
                .bind(serde_json::to_value(&plan)?)
                .execute(&self.store.pool)
                .await?;
        }
        let mut refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        // The StatefulSet is always last. While waiting for it, do not rebuild
        // secrets or re-apply every project and session object on each tick.
        if !refs.iter().any(|r| r.kind == "StatefulSet") {
            let env = self.container_env(&plan).await?;
            let (egress, egress_revision) =
                crate::egress::definition(&self.store.pool, &plan.profile.egress_policy).await?;
            if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1")
                    .bind(id)
                    .bind(egress_revision)
                    .execute(&self.store.pool)
                    .await?;
            }
            let objects = container::plan_create(
                &plan,
                &self.facts,
                &self.endpoints,
                &self.platform.model_endpoints,
                &egress,
                &env,
            )?;
            if refs.is_empty() {
                let compute = objects.last().ok_or_else(|| Error::conflict("Compute missing"))?;
                self.admit_project_quota(&plan, &compute.data["spec"]["template"]["spec"]).await?;
            }
            for object in objects {
                let recorded = refs.iter().find(|r| {
                    r.kind == object.types.as_ref().map_or("", |t| t.kind.as_str())
                        && r.name == object.name_any()
                });
                let target = client
                    .apply_create_step(&plan, &object, recorded.map(|r| r.uid.as_str()))
                    .await?;
                if recorded.is_none() {
                    refs.push(target);
                    self.save_refs(id, &refs).await?;
                    if plan.access_machine() {
                        return Ok(());
                    }
                }
            }
        }
        let target = refs
            .iter()
            .find(|r| r.kind == "StatefulSet")
            .ok_or_else(|| Error::conflict("Compute reference missing"))?;
        let actual = client
            .observe(target)
            .await?
            .ok_or_else(|| Error::conflict("Compute disappeared during creation"))?;
        let template = &actual.data["spec"]["template"];
        if !plan.access_machine() && container::has_project_access(template) {
            client.reapply_owned(&plan, container::render_container(&plan)?).await?;
            return Ok(());
        }
        if actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1 {
            self.check_pod_admission(target).await?;
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        let changed = sqlx::query("UPDATE resource.resource_locations SET lifecycle='ready',uid=$2,name=$3,namespace=$4,api_version=$5 WHERE resource_id=$1 AND lifecycle='creating'").bind(id).bind(&target.uid).bind(&target.name).bind(&target.namespace).bind(&target.api_version).execute(&mut *tx).await?;
        if changed.rows_affected() == 0 {
            return Ok(());
        }
        // The create itself is the authoritative readiness evidence; the
        // informer projection can miss the fresh namespace's first event.
        sqlx::query("UPDATE resource.resource_projection SET status='ready',last_observed_at=now() WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        finish(&mut tx, operation, &json!({"resourceId":id})).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn admit_project_quota(&self, plan: &ContainerPlan, pod: &Value) -> Result<(), Error> {
        let quotas: Api<ResourceQuota> = Api::namespaced(self.kube.clone(), &plan.namespace());
        if let Some(quota) = quotas.get_opt("project").await.map_err(container::CoreError::from)? {
            check_quota(&quota, pod, plan.profile.disk_gib)?;
        }
        Ok(())
    }
    /// Concurrent creates may all pass preflight. A StatefulSet can then be
    /// admitted but have its Pod refused. A Pod that exists (even Pending)
    /// has already passed admission and must never be counted a second time.
    async fn check_pod_admission(&self, target: &ResourceRef) -> Result<(), Error> {
        let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &target.namespace);
        let name = format!("{}-0", target.name);
        if pods.get_opt(&name).await.map_err(container::CoreError::from)?.is_some() {
            return Ok(());
        }
        let events: Api<Event> = Api::namespaced(self.kube.clone(), &target.namespace);
        let selector = format!("involvedObject.uid={},reason=FailedCreate", target.uid);
        let events = events
            .list(&ListParams::default().fields(&selector))
            .await
            .map_err(container::CoreError::from)?;
        if events.items.iter().any(|event| quota_rejection(event, &target.uid))
            && pods.get_opt(&name).await.map_err(container::CoreError::from)?.is_none()
        {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "quota_exceeded",
                "Project resource quota rejected the container Pod; free capacity or raise the project limit",
            ));
        }
        Ok(())
    }
    async fn container_env(
        &self,
        plan: &ContainerPlan,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        let row =
            sqlx::query("SELECT key_id,payload FROM resource.secret_env WHERE resource_id=$1")
                .bind(plan.resource_id)
                .fetch_optional(&self.store.pool)
                .await?;
        let secret = match row {
            Some(row) => self.secrets.decrypt(
                plan.resource_id,
                &auth::EncryptedValue {
                    key_id: row.try_get("key_id")?,
                    payload: row.try_get("payload")?,
                },
            )?,
            None => std::collections::BTreeMap::new(),
        };
        crate::secret::merge(&plan.spec.env, secret)
    }

    fn reservations_namespace(&self) -> String {
        format!("lw-{}-reservations", self.stage.as_str())
    }

    /// Keep one hold Deployment per approved reservation: `count` pause Pods from
    /// ten minutes before the window until it ends. Holds only take capacity that
    /// is already free because every LabWeaver PriorityClass has
    /// `preemptionPolicy: Never`; nothing here evicts a running workload.
    async fn reservations_tick(&self) -> Result<(), Error> {
        let api: Api<Deployment> = Api::namespaced(self.kube.clone(), &self.reservations_namespace());
        let selector = format!(
            "labweaver.io/stage={},app.kubernetes.io/name={},labweaver.io/reservation-id",
            self.stage.as_str(), RESERVATION_HOLD_PRIORITY_CLASS,
        );
        let mut holds = std::collections::BTreeMap::new();
        for deployment in api.list(&ListParams::default().labels(&selector))
            .await.map_err(container::CoreError::from)?.items
        {
            if let Some(id) = owned_hold(self.stage, &deployment) {
                holds.insert(id, deployment);
            }
        }
        let present: Vec<_> = holds.keys().copied().collect();
        // Never enumerate cancellation history or delete by exclusion: the
        // reservation row must exist and match a verified native hold.
        let rows = sqlx::query(
            "SELECT r.id,r.course_id,r.weekday_mask,r.start_time,r.end_time,r.timezone,
                    r.template_version_id,r.count,r.node_group,
                    (r.status IN ('approved','active') AND c.archived_at IS NULL) AS enabled
             FROM resource.reservations r JOIN experiment.courses c ON c.id=r.course_id
             WHERE (r.status IN ('approved','active') AND c.archived_at IS NULL) OR r.id=ANY($1)
             ORDER BY r.id",
        )
        .bind(&present)
        .fetch_all(&self.store.pool)
        .await?;
        let now = time::OffsetDateTime::now_utc();
        let mut desired = Vec::new();
        for row in &rows {
            let id: Uuid = row.try_get("id")?;
            if row.try_get::<bool, _>("enabled")? && crate::pools::window_active(
                row.try_get("weekday_mask")?,
                row.try_get("start_time")?,
                row.try_get("end_time")?,
                now.to_offset(crate::pools::reservation_offset(row.try_get("timezone")?)),
                RESERVATION_HOLD_LEAD_SECONDS,
            ) {
                desired.push((id, row));
                continue;
            }
            if let Some(existing) = holds.remove(&id) {
                let params = DeleteParams {
                    preconditions: Some(Preconditions {
                        uid: existing.metadata.uid,
                        resource_version: existing.metadata.resource_version,
                    }),
                    propagation_policy: Some(PropagationPolicy::Foreground),
                    ..DeleteParams::default()
                };
                let name = format!("hold-{}", id.simple());
                match api.delete(&name, &params).await {
                    Ok(_) => tracing::info!(event = "resource.reservation.hold_deleted", reservation_id = %id),
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(_) => tracing::warn!(event = "resource.reservation.hold_delete_failed", reservation_id = %id),
                }
            }
        }
        if self.platform.reservation_hold_pause.is_empty() {
            if !desired.is_empty() {
                tracing::warn!(event = "resource.reservation.image_unconfigured");
            }
            return Ok(());
        }
        for (id, row) in desired {
            let name = format!("hold-{}", id.simple());
            let requests = match self
                .template_requests(row.try_get("template_version_id")?, row.try_get("course_id")?)
                .await
            {
                Ok(Some(requests)) => requests,
                Ok(None) => {
                    tracing::warn!(
                        event = "resource.reservation.template_unavailable",
                        reservation_id = %id
                    );
                    continue;
                }
                Err(error) => {
                    tracing::warn!(
                        event = "resource.reservation.template_unavailable",
                        reservation_id = %id,
                        diagnostic_code = error.code
                    );
                    continue;
                }
            };
            // A desired replica count, not a decrement per attempt: retries,
            // multiple machines and worker failover cannot double-spend a hold.
            let occupied: i32 = sqlx::query_scalar(
                "SELECT count(DISTINCT l.owner_id)::int FROM resource.resource_locations l
                 JOIN workspace.classroom_origins w ON w.workspace_id=l.owner_id
                 LEFT JOIN resource.start_queue q USING(resource_id)
                 WHERE l.course_id=$1 AND w.template_version_id=$2
                 AND (l.lifecycle='ready' OR q.admitted_at IS NOT NULL)",
            ).bind(row.try_get::<Uuid,_>("course_id")?).bind(row.try_get::<Uuid,_>("template_version_id")?)
                .fetch_one(&self.store.pool).await?;
            let replicas = (row.try_get::<i32,_>("count")? - occupied).max(0);
            let object = self.hold_deployment(
                id,
                replicas,
                row.try_get::<String, _>("node_group")?.as_str(),
                &requests,
            )?;
            match holds.get(&id) {
                Some(existing) => {
                    let current = existing.spec.as_ref().and_then(|spec| spec.replicas);
                    let applied = existing
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.template.spec.as_ref())
                        .and_then(|spec| spec.containers.first())
                        .and_then(|container| container.resources.as_ref())
                        .and_then(|resources| resources.requests.as_ref());
                    let wanted = object
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.template.spec.as_ref())
                        .and_then(|spec| spec.containers.first())
                        .and_then(|container| container.resources.as_ref())
                        .and_then(|resources| resources.requests.as_ref());
                    let rescale = current != Some(replicas);
                    if rescale || applied != wanted {
                        let mut patch = json!({
                            "metadata":{"uid":existing.metadata.uid,"resourceVersion":existing.metadata.resource_version},
                            "spec":{"template":object.spec.as_ref().map(|spec| &spec.template)},
                        });
                        if rescale {
                            patch["spec"]["replicas"] = json!(replicas);
                        }
                        if api.patch(&name, &PatchParams::default(), &Patch::Merge(patch)).await.is_err() {
                            tracing::warn!(event = "resource.reservation.hold_patch_failed", reservation_id = %id);
                            continue;
                        }
                        tracing::info!(
                            event = "resource.reservation.hold_patched",
                            reservation_id = %id,
                            replicas
                        );
                    }
                }
                None => {
                    // A name collision is not permission to adopt or replace
                    // an unrelated Deployment. Observe it again on the next tick.
                    if api.create(&PostParams::default(), &object).await.is_err() {
                        tracing::warn!(event = "resource.reservation.hold_create_failed", reservation_id = %id);
                        continue;
                    }
                    tracing::info!(
                        event = "resource.reservation.hold_created",
                        reservation_id = %id,
                        replicas
                    );
                }
            }
        }
        Ok(())
    }

    fn hold_deployment(
        &self,
        reservation: Uuid,
        replicas: i32,
        node_group: &str,
        requests: &std::collections::BTreeMap<String, String>,
    ) -> Result<k8s_openapi::api::apps::v1::Deployment, Error> {
        let id = reservation.to_string();
        let name = format!("hold-{}", reservation.simple());
        let mut labels = std::collections::BTreeMap::from([
            ("labweaver.io/stage".to_owned(), self.stage.as_str().to_owned()),
            ("labweaver.io/reservation-id".to_owned(), id.clone()),
            ("app.kubernetes.io/name".to_owned(), "lw-reservation-hold".to_owned()),
        ]);
        labels.insert("app.kubernetes.io/instance".to_owned(), name.clone());
        let pod_labels = k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
            labels: Some(labels.clone()),
            ..Default::default()
        };
        let mut pod_spec = k8s_openapi::api::core::v1::PodSpec {
            runtime_class_name: Some(container::USER_RUNTIME_CLASS.to_owned()),
            priority_class_name: Some(RESERVATION_HOLD_PRIORITY_CLASS.to_owned()),
            host_users: Some(false),
            automount_service_account_token: Some(false),
            enable_service_links: Some(false),
            security_context: Some(k8s_openapi::api::core::v1::PodSecurityContext {
                run_as_user: Some(1000),
                run_as_group: Some(1000),
                fs_group: Some(1000),
                seccomp_profile: Some(k8s_openapi::api::core::v1::SeccompProfile {
                    type_: "RuntimeDefault".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            containers: vec![k8s_openapi::api::core::v1::Container {
                name: "hold".to_owned(),
                image: Some(self.platform.reservation_hold_pause.clone()),
                security_context: Some(k8s_openapi::api::core::v1::SecurityContext {
                    allow_privilege_escalation: Some(false),
                    capabilities: Some(k8s_openapi::api::core::v1::Capabilities {
                        drop: Some(vec!["ALL".to_owned()]),
                        ..Default::default()
                    }),
                    run_as_user: Some(1000),
                    run_as_group: Some(1000),
                    ..Default::default()
                }),
                resources: Some(k8s_openapi::api::core::v1::ResourceRequirements {
                    limits: Some(requests.iter().filter(|(name, _)| name.contains('/'))
                        .map(|(name, value)| (name.clone(),
                            k8s_openapi::apimachinery::pkg::api::resource::Quantity(value.clone())))
                        .collect()),
                    requests: Some(
                        requests
                            .iter()
                            .map(|(name, quantity)| {
                                (
                                    name.clone(),
                                    k8s_openapi::apimachinery::pkg::api::resource::Quantity(
                                        quantity.clone(),
                                    ),
                                )
                            })
                            .collect(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        if !node_group.is_empty() {
            pod_spec.node_selector = Some(std::collections::BTreeMap::from([(
                crate::nodes::GROUP_LABEL.to_owned(),
                node_group.to_owned(),
            )]));
        }
        Ok(Deployment {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name),
                namespace: Some(self.reservations_namespace()),
                labels: Some(labels),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::apps::v1::DeploymentSpec {
                replicas: Some(replicas),
                selector: k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector {
                    match_labels: Some(std::collections::BTreeMap::from([(
                        "labweaver.io/reservation-id".to_owned(),
                        id,
                    )])),
                    ..Default::default()
                },
                template: k8s_openapi::api::core::v1::PodTemplateSpec {
                    metadata: Some(pod_labels),
                    spec: Some(pod_spec),
                },
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// Requests of one workspace built from a template: the sum of the container,
    /// VM and Task specs. Templates live in the workspace schema, which Resource
    /// may only read; a missing table or template skips the reservation.
    async fn template_requests(
        &self,
        template_version_id: Uuid,
        course_id: Uuid,
    ) -> Result<Option<std::collections::BTreeMap<String, String>>, Error> {
        let resources: Option<Value> = sqlx::query_scalar(
            "SELECT resources FROM workspace.template_versions WHERE id=$1 AND
             (visibility='platform' OR (visibility='course' AND owner_id=$2))",
        )
        .bind(template_version_id)
        .bind(course_id)
        .fetch_optional(&self.store.pool)
        .await
        .map_err(|_| Error::unavailable("Reservation template versions are unreadable"))?;
        let Some(resources) = resources else {
            return Ok(None);
        };
        let Some(items) = resources.as_array() else {
            return Err(Error::invalid("Reservation template resources are not a list"));
        };
        let mut cpu_milli = 0_i64;
        let mut memory_bytes = 0_i64;
        let mut ephemeral_bytes = 0_i64;
        let mut gpu = 0_i64;
        let mut shared_gpu = 0_i64;
        for item in items {
            let Some(spec) = item.get("spec") else {
                continue;
            };
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
            if !matches!(kind, "container" | "vm") {
                continue;
            }
            let profile = spec.get("profile");
            if let Some(cpu) = profile
                .and_then(|profile| profile.get("cpu"))
                .or_else(|| spec.get("cpu"))
            {
                cpu_milli += match cpu {
                    Value::String(value) => crate::pools::cpu_milli(value)?,
                    Value::Number(number) => {
                        let value = number
                            .as_f64()
                            .filter(|value| value.is_finite() && *value >= 0.0)
                            .ok_or_else(|| Error::invalid("Invalid template CPU"))?;
                        (value * 1000.0).round() as i64
                    }
                    _ => return Err(Error::invalid("Invalid template CPU")),
                };
            }
            if let Some(memory) = profile
                .and_then(|profile| profile.get("memory"))
                .or_else(|| spec.get("memory"))
            {
                let memory = memory.as_str()
                    .ok_or_else(|| Error::invalid("Invalid template memory"))?;
                let effective;
                let request = if kind == "container" && spec["desktop"] == true {
                    effective = crate::profile::desktop_memory(memory)?;
                    &effective
                } else {
                    memory
                };
                memory_bytes = memory_bytes.checked_add(crate::pools::memory_bytes(request)?)
                    .ok_or_else(|| Error::invalid("Reservation memory exceeds supported range"))?;
            }
            // Containers are rendered with a fixed ephemeral-storage request; VM
            // disks are PVCs and Tasks request none, so only containers add here.
            if kind == "container" {
                ephemeral_bytes += crate::pools::memory_bytes(container::EPHEMERAL_LIMIT)?;
            }
            let gpu_request = profile
                .and_then(|profile| profile.get("gpu"))
                .or_else(|| spec.get("gpu"));
            if let Some(gpu_request) = gpu_request {
                let count = gpu_request.get("count").and_then(Value::as_u64).unwrap_or(0);
                if kind != "vm"
                    && gpu_request.get("mode").and_then(Value::as_str) == Some("time_slice")
                {
                    shared_gpu += 1;
                } else {
                    gpu += i64::try_from(count).unwrap_or(0);
                }
            }
        }
        if cpu_milli == 0 && memory_bytes == 0 {
            return Ok(None);
        }
        let mut requests = std::collections::BTreeMap::from([
            ("cpu".to_owned(), format!("{cpu_milli}m")),
            ("memory".to_owned(), memory_bytes.to_string()),
        ]);
        if ephemeral_bytes > 0 {
            requests.insert("ephemeral-storage".to_owned(), ephemeral_bytes.to_string());
        }
        if gpu > 0 {
            requests.insert("nvidia.com/gpu".to_owned(), gpu.to_string());
        }
        if shared_gpu > 0 {
            requests.insert("nvidia.com/gpu.shared".to_owned(), shared_gpu.to_string());
        }
        Ok(Some(requests))
    }

    /// Stop a course student environment that has had no interactive use and no
    /// experiment-network flow for the configured window, and whose average CPU over
    /// that window stayed under 5%. Missing monitoring data never stops anything.
    /// The stop is enqueued as a real operation so it runs through the same pipeline
    /// as a user-requested stop and leaves the same record.
    async fn idle_stop_tick(&self) -> Result<(), Error> {
        let idle_seconds: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT value::text::bigint FROM platform.site_settings WHERE key='course_idle_seconds'),3600)",
        )
        .fetch_one(&self.store.pool)
        .await?;
        if idle_seconds <= 0 { return Ok(()); }
        let candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT l.owner_id FROM resource.resource_locations l
             LEFT JOIN resource.activity a USING(resource_id)
             WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2)
               AND l.course_id IS NOT NULL AND l.lifecycle='ready'
             GROUP BY l.owner_id HAVING max(greatest(a.last_interactive_at,a.last_flow_at,l.created_at))
               < now()-make_interval(secs=>$3::bigint) ORDER BY l.owner_id",
        ).bind(self.cluster_id).bind(self.project_scope).bind(idle_seconds).fetch_all(&self.store.pool).await?;
        for owner in candidates {
            let machines = sqlx::query(
                "SELECT resource_id,kind,project_id FROM resource.resource_locations
                 WHERE owner_id=$1 AND course_id IS NOT NULL AND lifecycle='ready' ORDER BY resource_id",
            ).bind(owner).fetch_all(&self.store.pool).await?;
            let mut ids = Vec::new();
            for row in &machines {
                let id: Uuid = row.try_get("resource_id")?;
                let namespace = network::namespace_name(self.stage, row.try_get("project_id")?);
                let name = format!("r-{}", id.simple());
                let cpu = self.average_cpu(row.try_get("kind")?, &namespace, &name, idle_seconds).await?;
                if !cpu.is_some_and(|value| (0.0..0.05).contains(&value)) { break; }
                ids.push(id);
            }
            if ids.len()!=machines.len() || ids.is_empty() { continue; }
            let mut tx = self.store.pool.begin().await?;
            sqlx::query("SELECT resource_id FROM resource.resource_locations WHERE resource_id=ANY($1)
                         ORDER BY resource_id FOR UPDATE").bind(&ids).execute(&mut *tx).await?;
            let stopped = sqlx::query(
                "INSERT INTO resource.operations(operation_id,project_id,actor,client_id,object_id,action,status,request,actor_issuer)
                 SELECT gen_random_uuid(),l.project_id,'resource-worker','labweaver-resource',l.resource_id,'stop','accepted',
                        '{\"idleStop\":true}'::jsonb,'labweaver'
                 FROM resource.resource_locations l LEFT JOIN resource.activity a USING(resource_id)
                 WHERE l.resource_id=ANY($1) AND l.lifecycle='ready'
                   AND greatest(a.last_interactive_at,a.last_flow_at,l.created_at)<now()-make_interval(secs=>$2::bigint)
                   AND NOT EXISTS(SELECT FROM resource.operations o JOIN resource.resource_locations m ON m.resource_id=o.object_id
                      WHERE m.owner_id=l.owner_id AND m.course_id=l.course_id AND o.status IN ('accepted','running'))",
            ).bind(&ids).bind(idle_seconds).execute(&mut *tx).await?;
            if stopped.rows_affected()==ids.len() as u64 { tx.commit().await?; }
        }
        Ok(())
    }

    /// The average CPU of a resource's runtime container over the idle window, or
    /// `None` when Prometheus has no sample for it.
    async fn average_cpu(
        &self,
        kind: &str,
        namespace: &str,
        name: &str,
        idle_seconds: i64,
    ) -> Result<Option<f64>, Error> {
        let window = format!("{}m", (idle_seconds / 60).max(1));
        let promql = if kind == "vm" {
            // A VM's launcher Pod carries the guest's CPU under the compute container.
            format!(
                "avg_over_time(sum(rate(container_cpu_usage_seconds_total{{namespace=\"{namespace}\",pod=~\"virt-launcher-{name}-.*\",container=\"compute\"}}[2m]))[{window}:1m])"
            )
        } else {
            format!(
                "avg_over_time(sum(rate(container_cpu_usage_seconds_total{{namespace=\"{namespace}\",pod=\"{name}-0\",container=\"runtime\"}}[2m]))[{window}:1m])"
            )
        };
        Ok(crate::prometheus::fresh_scalar(&self.prometheus, &promql).await)
    }

    async fn governance_tick(&self, vm_policies_converged: &mut bool) {
        if !*vm_policies_converged {
            match self.converge_vm_policies().await {
                Ok(()) => *vm_policies_converged = true,
                Err(e) => tracing::error!(
                    event = "resource.vm.policy_converge.failed",
                    diagnostic_code = e.code
                ),
            }
        }
        if let Err(e) = self.recompile_egress().await {
            tracing::error!(
                event = "resource.egress.recompile.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::limits::reprovision(self).await {
            tracing::error!(
                event = "resource.limits.reprovision.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::queues::converge(self).await {
            tracing::error!(
                event = "resource.queue.converge.failed",
                diagnostic_code = e.code
            );
        }
        if let Err(e) = crate::tasks::tick(self).await {
            tracing::error!(
                event = "resource.task.tick.failed",
                diagnostic_code = e.code
            );
        }
    }
    async fn recompile_egress(&self) -> Result<(), Error> {
        let rows = sqlx::query("SELECT l.resource_id,l.kind,l.plan,l.refs,p.mode,p.tcp_ports,p.rules,p.revision FROM resource.resource_locations l JOIN resource.egress_policies p ON p.name=l.egress_policy WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND l.kind IN ('container','vm','task') AND l.lifecycle IN ('creating','ready','stopped') AND l.egress_policy_revision<p.revision ORDER BY l.resource_id LIMIT 50")
            .bind(self.cluster_id)
            .bind(self.project_scope)
            .fetch_all(&self.store.pool)
            .await?;
        let client = ContainerClient::new(self.kube.clone());
        for row in rows {
            let id: Uuid = row.try_get("resource_id")?;
            let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
            if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                continue;
            }
            let (definition, revision) = crate::egress::definition_row(&row)?;
            if row.try_get::<String, _>("kind")? == "container" {
                let plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
                let policy = network::sandbox_policy(
                    plan.stage,
                    plan.owner.project_id,
                    plan.resource_id,
                    &self.facts,
                    &self.endpoints,
                    &self.platform.model_endpoints,
                    &definition,
                    plan.profile.docker_mode != contracts::resource::DockerMode::None,
                )?;
                client.reapply_owned(&plan, policy).await?;
            } else if row.try_get::<String, _>("kind")? == "task" {
                let record: crate::tasks::TaskRecord =
                    serde_json::from_value(row.try_get("plan")?)?;
                let policy = crate::tasks::policy(self, &record, &definition)?;
                crate::vm::reapply_owned(self, &record.plan.context, policy).await?;
            } else {
                let resource = self.scoped_resource(id).await?;
                let context = crate::vm::context(self.stage, &resource);
                let policy = crate::vm::policy(self, &context, &definition)?;
                crate::vm::reapply_owned(self, &context, policy).await?;
            }
            sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1 AND egress_policy_revision<$2")
                .bind(id)
                .bind(revision)
                .execute(&self.store.pool)
                .await?;
        }
        Ok(())
    }
    async fn converge_vm_policies(&self) -> Result<(), Error> {
        let rows = sqlx::query("SELECT l.resource_id,l.refs,p.mode,p.tcp_ports,p.rules,p.revision FROM resource.resource_locations l JOIN resource.egress_policies p ON p.name=l.egress_policy WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND l.kind='vm' AND l.lifecycle IN ('creating','ready','stopped') ORDER BY l.resource_id")
            .bind(self.cluster_id)
            .bind(self.project_scope)
            .fetch_all(&self.store.pool)
            .await?;
        for row in rows {
            let id: Uuid = row.try_get("resource_id")?;
            let applied = async {
                let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
                if !refs.iter().any(|r| r.kind == "CiliumNetworkPolicy") {
                    return Ok(());
                }
                let (definition, revision) = crate::egress::definition_row(&row)?;
                let resource = self.scoped_resource(id).await?;
                let context = crate::vm::context(self.stage, &resource);
                let policy = crate::vm::policy(self, &context, &definition)?;
                crate::vm::reapply_owned(self, &context, policy).await?;
                sqlx::query("UPDATE resource.resource_locations SET egress_policy_revision=$2 WHERE resource_id=$1 AND egress_policy_revision<$2")
                    .bind(id)
                    .bind(revision)
                    .execute(&self.store.pool)
                    .await?;
                Ok::<(), Error>(())
            }
            .await;
            if let Err(e) = applied {
                tracing::error!(
                    event = "resource.vm.policy_reapply.failed",
                    resource_id = %id,
                    diagnostic_code = e.code
                );
            }
        }
        Ok(())
    }
    async fn capture_cleanup_targets(
        &self,
        resource: &contracts::resource::Resource,
        refs: &mut Vec<ResourceRef>,
    ) -> Result<(), Error> {
        // A crash can occur after K8s accepts CREATE but before save_refs. Recover
        // by immutable identity, never by re-rendering a possibly invalid profile.
        let id = resource.resource_id;
        let name = format!("r-{}", id.simple());
        let namespace = network::namespace_name(self.stage, resource.project_id);
        let mut labels = network::project_labels(self.stage, resource.project_id);
        labels.extend([
            ("labweaver.io/resource-id".into(), id.to_string()),
            ("labweaver.io/owner-id".into(), resource.owner.owner_id.to_string()),
            ("labweaver.io/owner-service".into(), resource.owner.owner_service.as_str().into()),
        ]);
        let before = refs.len();
        for (version, kind) in [
            ("v1", "PersistentVolumeClaim"),
            ("apps/v1", "StatefulSet"),
            ("v1", "Secret"),
            ("v1", "Service"),
            ("cilium.io/v2", "CiliumNetworkPolicy"),
        ] {
            if resource.kind == ResourceKind::Volume && kind != "PersistentVolumeClaim" {
                break;
            }
            if refs.iter().any(|r| r.kind == kind) {
                continue;
            }
            let target = if kind == "Secret" { format!("{name}-env") } else { name.clone() };
            let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
                self.kube.clone(),
                &namespace,
                &network::api_resource(version, kind),
            );
            if let Some(actual) = api.get_opt(&target).await.map_err(container::CoreError::from)? {
                if !labels.iter().all(|(k, v)| actual.labels().get(k) == Some(v)) {
                    return Err(Error::conflict("Cleanup owner changed"));
                }
                refs.push(ResourceRef {
                    resource_id: id,
                    cluster_id: self.cluster_id,
                    api_version: version.into(),
                    kind: kind.into(),
                    namespace: namespace.clone(),
                    name: target,
                    uid: actual.uid().ok_or_else(|| Error::conflict("UID missing"))?,
                });
            }
        }
        if refs.len() != before {
            self.save_refs(id, refs).await?;
        }
        Ok(())
    }
    async fn claim_execution(&self, id: Uuid) -> Result<Option<sqlx::postgres::PgRow>, Error> {
        if let Some(row)=sqlx::query("SELECT * FROM resource.executions WHERE resource_id=$1 AND status='running' ORDER BY created_at,id LIMIT 1").bind(id).fetch_optional(&self.store.pool).await?{return Ok(Some(row));}
        let mut tx = self.store.pool.begin().await?;
        let lifecycle: String = sqlx::query_scalar(
            "SELECT lifecycle FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if lifecycle != "ready" {
            return Ok(None);
        }
        let row=sqlx::query("UPDATE resource.executions SET status='running' WHERE id=(SELECT id FROM resource.executions WHERE resource_id=$1 AND status='queued' AND NOT cancel_requested AND NOT EXISTS(SELECT 1 FROM resource.executions active WHERE active.resource_id=$1 AND active.status='running') ORDER BY created_at,id LIMIT 1) RETURNING *").bind(id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(row)
    }
}
impl Worker {
    async fn live_projects(&self) -> Result<Vec<Uuid>, Error> {
        Ok(sqlx::query_scalar("SELECT DISTINCT project_id FROM resource.resource_locations WHERE cluster_id=$1 AND ($2::uuid IS NULL OR project_id=$2) AND lifecycle<>'deleted'").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?)
    }
    async fn refresh_namespaces(
        &self,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let revision = namespaces.borrow().revision();
        let projects = self.live_projects().await?;
        namespaces
            .send_if_modified(|owned| owned.reconcile_snapshot(revision, projects.iter().copied()));
        Ok(())
    }
}
