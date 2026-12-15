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
mod containers;
mod executions;
mod governance;
mod operations;
pub(crate) use containers::check_quota;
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
    pub operation_projection_cursor: Arc<std::sync::Mutex<Option<(time::OffsetDateTime, Uuid)>>>,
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
            let mut next_course_queue = tokio::time::Instant::now();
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
                if tokio::time::Instant::now() >= next_course_queue {
                    next_course_queue = tokio::time::Instant::now() + Duration::from_secs(2);
                    if let Err(e) = self.course_queue_tick().await {
                        tracing::error!(
                            event = "resource.course_queue.failed",
                            diagnostic_code = e.code
                        );
                    }
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), Error>(())
        };
        // Isolate slow periodic housekeeping (backups, Prometheus idle checks, S3 expiry,
        // tailnet sync, operation projections) so they never head-of-line block user ops.
        let maintenance = async {
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut next_housekeeping = tokio::time::Instant::now();
            let mut next_egress = tokio::time::Instant::now();
            let mut next_access = tokio::time::Instant::now();
            let mut next_grants = tokio::time::Instant::now();
            let mut next_idle = tokio::time::Instant::now();
            let mut next_backup = tokio::time::Instant::now();
            let mut vm_policies_converged = false;
            loop {
                tick.tick().await;
                if let Err(e) = self.sync_operations().await {
                    tracing::error!(
                        event = "resource.operation.projection.failed",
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
            maintenance,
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
            if let Some(object) = update.object.as_deref() {
                Some(serde_json::to_value(object)?)
            } else {
                ContainerClient::new(self.kube.clone())
                    .observe(&update.resource)
                    .await?
                    .map(serde_json::to_value)
                    .transpose()?
            }
        } else {
            None
        };
        sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=CASE WHEN $2='unknown' THEN p.last_observed_at ELSE $4 END,resource_version=$5,native_config=COALESCE($6,p.native_config) FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind=$7 AND l.cluster_id=$8 AND (l.uid IS NULL OR l.uid=$9)").bind(update.resource.resource_id).bind(status).bind(serde_json::to_value(update.conditions)?).bind(update.last_observed_at).bind(update.resource_version).bind(native).bind(expected).bind(self.cluster_id).bind(update.resource.uid).execute(&self.store.pool).await?;
        Ok(())
    }
}
fn chrono_now() -> Result<k8s_openapi::chrono::DateTime<k8s_openapi::chrono::Utc>, Error> {
    k8s_openapi::chrono::DateTime::from_timestamp(
        time::OffsetDateTime::now_utc().unix_timestamp(),
        0,
    )
    .ok_or_else(|| Error::invalid("Clock outside timestamp range"))
}
fn legacy_internal_idle_stop(
    operation_id: Uuid,
    action: &str,
    actor: &str,
    actor_issuer: &str,
    client_id: &str,
    request: &Value,
) -> bool {
    operation_id.get_version_num() == 4
        && action == "stop"
        && actor == "resource-worker"
        && actor_issuer == "labweaver"
        && client_id == "labweaver-resource"
        && request.as_object().is_some_and(|fields| {
            fields.len() == 1 && fields.get("idleStop") == Some(&Value::Bool(true))
        })
}
fn legacy_idle_stop_public_id(
    operation_id: Uuid,
    created_at: time::OffsetDateTime,
) -> Result<Uuid, Error> {
    let millis = created_at.unix_timestamp_nanos() / 1_000_000;
    let millis = u64::try_from(millis)
        .ok()
        .filter(|value| *value <= 0x0000_ffff_ffff_ffff)
        .ok_or_else(|| Error::invalid("Legacy idleStop timestamp is outside UUIDv7 range"))?;
    let old = operation_id.into_bytes();
    let mut bytes = [0_u8; 16];
    // UUIDv7 timestamp comes from the local creation time; its 74 random bits
    // keep the original v4 random payload below the version/variant fields.
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6] = 0x70 | (old[6] & 0x0f);
    bytes[7] = old[7];
    bytes[8] = 0x80 | (old[8] & 0x3f);
    bytes[9..].copy_from_slice(&old[9..]);
    Ok(Uuid::from_bytes(bytes))
}
fn published_operation_id(row: &sqlx::postgres::PgRow) -> Result<Uuid, Error> {
    let operation_id: Uuid = row.try_get("operation_id")?;
    if operation_id.get_version_num() == 7 {
        return Ok(operation_id);
    }
    let created_at: time::OffsetDateTime = row.try_get("created_at")?;
    let action: String = row.try_get("action")?;
    let actor: String = row.try_get("actor")?;
    let actor_issuer: String = row.try_get("actor_issuer")?;
    let client_id: String = row.try_get("client_id")?;
    let request: Value = row.try_get("request")?;
    if legacy_internal_idle_stop(operation_id, &action, &actor, &actor_issuer, &client_id, &request) {
        legacy_idle_stop_public_id(operation_id, created_at)
    } else {
        Ok(operation_id)
    }
}
async fn project_all<T, F, Fut>(items: Vec<T>, mut project: F) -> Result<(), Error>
where
    F: FnMut(T) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let mut first_error = None;
    for item in items {
        if let Err(error) = project(item).await {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}
type OperationProjectionCursor = std::sync::Mutex<Option<(time::OffsetDateTime, Uuid)>>;
const OPERATION_PROJECTION_BATCH: usize = 50;
async fn pending_operations(
    pool: &sqlx::PgPool,
    cluster_id: Uuid,
    cursor: &OperationProjectionCursor,
) -> Result<Vec<sqlx::postgres::PgRow>, Error> {
    let batch = i64::try_from(OPERATION_PROJECTION_BATCH)
        .map_err(|_| Error::invalid("Invalid operation projection batch size"))?;
    loop {
        let selected = cursor
            .lock()
            .map_err(|_| Error::unavailable("Operation projection cursor unavailable"))?
            .clone();
        let (after_created, after_id) = match selected {
            Some((created_at, operation_id)) => (Some(created_at), operation_id),
            None => (None, Uuid::nil()),
        };
        let rows = sqlx::query("SELECT o.* FROM resource.operations o LEFT JOIN resource.resource_locations l ON l.resource_id=o.object_id WHERE (l.cluster_id=$1 OR l.resource_id IS NULL) AND o.sync_pending AND o.action<>'billing.charge' AND ($2::timestamptz IS NULL OR (o.created_at,o.operation_id)>($2,$3)) ORDER BY o.created_at,o.operation_id LIMIT $4")
            .bind(cluster_id)
            .bind(after_created)
            .bind(after_id)
            .bind(batch)
            .fetch_all(pool)
            .await?;
        let mut guard = cursor
            .lock()
            .map_err(|_| Error::unavailable("Operation projection cursor unavailable"))?;
        if rows.is_empty() {
            if selected.is_some() {
                *guard = None;
                continue;
            }
            break Ok(rows);
        }
        if rows.len() < OPERATION_PROJECTION_BATCH {
            *guard = None;
        } else {
            let last = rows
                .last()
                .ok_or_else(|| Error::invalid("Operation projection batch is empty"))?;
            *guard = Some((last.try_get("created_at")?, last.try_get("operation_id")?));
        }
        break Ok(rows);
    }
}
impl Worker {
    async fn sync_operations(&self) -> Result<(), Error> {
        let rows = pending_operations(
            &self.store.pool,
            self.cluster_id,
            &self.operation_projection_cursor,
        )
        .await?;
        project_all(rows, |row| async move { self.sync_operation(&row).await }).await
    }
    async fn sync_operation(&self, row: &sqlx::postgres::PgRow) -> Result<(), Error> {
        let id: Uuid = row.try_get("operation_id")?;
        let status: String = row.try_get("status")?;
        match self.project_operation(row, id, &status).await {
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::warn!(
                    event = "resource.operation.projection.failed",
                    operation_id = %id,
                    status = %status,
                    diagnostic_code = %error.code,
                    http_status = error.status.as_u16(),
                    sync_pending = true,
                );
                Err(error)
            }
        }
    }
    async fn project_operation(
        &self,
        row: &sqlx::postgres::PgRow,
        id: Uuid,
        status: &str,
    ) -> Result<(), Error> {
        let public_id = published_operation_id(row)?;
        let event = json!({"sourceService":"resource","sourceOperationId":public_id,"projectId":row.try_get::<Option<Uuid>,_>("project_id")?,"actor":row.try_get::<String,_>("actor")?,"actorIssuer":row.try_get::<String,_>("actor_issuer")?,"clientId":row.try_get::<String,_>("client_id")?,"objectId":row.try_get::<Uuid,_>("object_id")?,"action":row.try_get::<String,_>("action")?,"status":status,"createdAt":crate::timestamp(row.try_get("created_at")?)?});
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
            .await
            .map_err(|_| Error::unavailable("Supervisor operation projection unavailable"))?;
        let http_status = response.status();
        if !http_status.is_success() {
            let problem: Value = response.json().await.unwrap_or(Value::Null);
            let code = problem["diagnosticCode"]
                .as_str()
                .filter(|code| contracts::diagnostic::PLATFORM_DIAGNOSTICS.contains(code))
                .unwrap_or("cluster_unavailable");
            return Err(Error::new(
                http_status,
                code,
                problem["detail"]
                    .as_str()
                    .unwrap_or("Supervisor rejected operation projection"),
            ));
        }
        if status == "succeeded" && row.try_get::<Value, _>("request")?["idleStop"] == true {
            self.notify_idle(public_id, row.try_get("object_id")?).await?;
        }
        sqlx::query("UPDATE resource.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2")
            .bind(id)
            .bind(status)
            .execute(&self.store.pool)
            .await?;
        Ok(())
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
#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;
    use std::sync::{Arc, Mutex};
    fn legacy_v4(seed: u8) -> Uuid {
        let mut bytes = [seed; 16];
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes)
    }
    #[test]
    fn legacy_idle_stop_mapping_is_v7_and_preserves_random_bits() -> test_support::TestResult {
        let old = legacy_v4(0x5a);
        let at = time::OffsetDateTime::from_unix_timestamp(1_760_000_000)?
            .replace_nanosecond(123_000_000)?;
        let mapped = legacy_idle_stop_public_id(old, at)?;
        assert_eq!(mapped.get_version_num(), 7);
        let old_bytes = old.into_bytes();
        let mapped_bytes = mapped.into_bytes();
        assert_eq!(mapped_bytes[8] & 0xc0, 0x80);
        let millis = u64::try_from(at.unix_timestamp_nanos() / 1_000_000)?;
        assert_eq!(&mapped_bytes[..6], &millis.to_be_bytes()[2..]);
        assert_eq!(mapped_bytes[6] & 0x0f, old_bytes[6] & 0x0f);
        assert_eq!(mapped_bytes[7], old_bytes[7]);
        assert_eq!(mapped_bytes[8] & 0x3f, old_bytes[8] & 0x3f);
        assert_eq!(&mapped_bytes[9..], &old_bytes[9..]);
        assert_eq!(legacy_idle_stop_public_id(old, at)?, mapped);
        let decoded: contracts::OperationId = serde_json::from_value(json!(mapped.to_string()))?;
        assert_eq!(decoded.as_uuid(), mapped);
        assert!(
            serde_json::from_value::<contracts::OperationId>(json!(old.to_string())).is_err(),
            "legacy UUIDv4 must not satisfy the contract"
        );
        let request = json!({"idleStop":true});
        assert!(legacy_internal_idle_stop(
            old,
            "stop",
            "resource-worker",
            "labweaver",
            "labweaver-resource",
            &request
        ));
        for (id, action, actor, issuer, client, request) in [
            (old, "start", "resource-worker", "labweaver", "labweaver-resource", json!({"idleStop":true})),
            (old, "stop", "learner", "labweaver", "labweaver-resource", json!({"idleStop":true})),
            (old, "stop", "resource-worker", "other", "labweaver-resource", json!({"idleStop":true})),
            (old, "stop", "resource-worker", "labweaver", "other-client", json!({"idleStop":true})),
            (old, "stop", "resource-worker", "labweaver", "labweaver-resource", json!({})),
            (old, "stop", "resource-worker", "labweaver", "labweaver-resource", json!({"idleStop":true,"extra":1})),
            (Uuid::now_v7(), "stop", "resource-worker", "labweaver", "labweaver-resource", json!({"idleStop":true})),
        ] {
            assert!(!legacy_internal_idle_stop(
                id, action, actor, issuer, client, &request
            ));
        }
        Ok(())
    }
    #[tokio::test]
    async fn legacy_idle_stop_rows_map_without_rewriting_local_ids() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let created_at = time::OffsetDateTime::from_unix_timestamp(1_760_000_000)?
                .replace_nanosecond(123_000_000)?;
            let legacy = legacy_v4(0x11);
            let stop_for_user = legacy_v4(0x22);
            let wrong_actor = legacy_v4(0x33);
            let extra_request = legacy_v4(0x44);
            let already_v7 = Uuid::now_v7();
            for (id, actor, action, request, created) in [
                (legacy, "resource-worker", "stop", json!({"idleStop":true}), created_at),
                (stop_for_user, "resource-worker", "stop", json!({}), created_at),
                (wrong_actor, "learner", "stop", json!({"idleStop":true}), created_at),
                (extra_request, "resource-worker", "stop", json!({"idleStop":true,"extra":1}), created_at),
                (already_v7, "resource-worker", "stop", json!({"idleStop":true}), created_at),
            ] {
                sqlx::query(
                    "INSERT INTO resource.operations(operation_id,actor,actor_issuer,client_id,object_id,action,status,request,sync_pending,created_at) \
                     VALUES($1,$2,'labweaver','labweaver-resource',$3,$4,'succeeded',$5,true,$6)",
                )
                .bind(id)
                .bind(actor)
                .bind(Uuid::now_v7())
                .bind(action)
                .bind(&request)
                .bind(created)
                .execute(&pool)
                .await?;
            }
            let rows = sqlx::query("SELECT * FROM resource.operations ORDER BY operation_id")
                .fetch_all(&pool)
                .await?;
            let expected = legacy_idle_stop_public_id(legacy, created_at)?;
            for row in rows {
                let local: Uuid = row.try_get("operation_id")?;
                let published = published_operation_id(&row)?;
                if local == legacy {
                    assert_eq!(published, expected);
                    assert_eq!(published.get_version_num(), 7);
                    assert_ne!(published, local);
                } else {
                    assert_eq!(published, local);
                }
                let stored: Uuid = sqlx::query_scalar(
                    "SELECT operation_id FROM resource.operations WHERE operation_id=$1",
                )
                .bind(local)
                .fetch_one(&pool)
                .await?;
                assert_eq!(stored, local);
            }
            Ok(())
        })
        .await
    }
    #[tokio::test]
    async fn new_idle_stop_operations_use_uuid_v7() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let project = Uuid::now_v7();
            sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'idle-project',$1)")
                .bind(project)
                .execute(&pool)
                .await?;
            let cluster = Uuid::now_v7();
            sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,'primary','https://api.invalid','credential','ca','https://access.invalid')")
                .bind(cluster)
                .execute(&pool)
                .await?;
            let machine = Uuid::now_v7();
            let owner = Uuid::now_v7();
            sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle,course_id,created_at) VALUES($1,$2,$2,$3,'workspace',$4,'container','ready',$5,now()-interval '2 hours')")
                .bind(machine)
                .bind(project)
                .bind(cluster)
                .bind(owner)
                .bind(Uuid::now_v7())
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resource.activity(resource_id,last_interactive_at,last_flow_at) VALUES($1,now()-interval '2 hours',now()-interval '2 hours')")
                .bind(machine)
                .execute(&pool)
                .await?;
            let mut tx = pool.begin().await?;
            assert_eq!(
                governance::enqueue_idle_stops(&mut tx, &[machine], 3600).await?,
                1
            );
            tx.commit().await?;
            let row = sqlx::query("SELECT operation_id,action,status,request,actor,actor_issuer,client_id FROM resource.operations WHERE object_id=$1")
                .bind(machine)
                .fetch_one(&pool)
                .await?;
            let operation: Uuid = row.try_get("operation_id")?;
            assert_eq!(operation.get_version_num(), 7);
            assert_eq!(row.try_get::<String, _>("action")?, "stop");
            assert_eq!(row.try_get::<String, _>("status")?, "accepted");
            assert_eq!(row.try_get::<Value, _>("request")?, json!({"idleStop":true}));
            assert_eq!(row.try_get::<String, _>("actor")?, "resource-worker");
            assert_eq!(row.try_get::<String, _>("actor_issuer")?, "labweaver");
            assert_eq!(row.try_get::<String, _>("client_id")?, "labweaver-resource");
            Ok(())
        })
        .await
    }
    #[tokio::test]
    async fn projection_failures_do_not_block_later_operations() {
        let visited = Arc::new(Mutex::new(Vec::new()));
        let result = project_all(vec![1, 2, 3], |item| {
            let visited = Arc::clone(&visited);
            async move {
                visited
                    .lock()
                    .map_err(|_| Error::unavailable("lock poisoned"))?
                    .push(item);
                if item == 1 {
                    Err(Error::conflict("persistent projection conflict"))
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert_eq!(
            result.err().map(|error| (error.status, error.code)),
            Some((http::StatusCode::CONFLICT, "conflict".into()))
        );
        assert_eq!(*visited.lock().expect("visited lock"), vec![1, 2, 3]);
    }
    #[tokio::test]
    async fn projection_rotation_reaches_rows_after_a_full_failed_batch() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let cluster = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO resource.operations(operation_id,actor,client_id,object_id,action,status,sync_pending,created_at) \
                 SELECT gen_random_uuid(),'actor','labweaver-resource',gen_random_uuid(),'stop','failed',true,now()+make_interval(secs=>g) \
                 FROM generate_series(1,60) g",
            )
            .execute(&pool)
            .await?;
            let cursor = Mutex::new(None);
            let first = pending_operations(&pool, cluster, &cursor).await?;
            assert_eq!(first.len(), 50);
            let first_ids: Vec<Uuid> = first
                .iter()
                .map(|row| row.try_get("operation_id"))
                .collect::<Result<_, _>>()?;
            assert!(cursor.lock().expect("cursor lock").is_some());
            let second = pending_operations(&pool, cluster, &cursor).await?;
            assert_eq!(second.len(), 10);
            let second_ids: Vec<Uuid> = second
                .iter()
                .map(|row| row.try_get("operation_id"))
                .collect::<Result<_, _>>()?;
            assert!(
                first_ids
                    .iter()
                    .all(|operation| !second_ids.contains(operation))
            );
            assert!(cursor.lock().expect("cursor lock").is_none());
            let last_second = second.last().ok_or("second batch empty")?;
            *cursor.lock().expect("cursor lock") = Some((
                last_second.try_get("created_at")?,
                last_second.try_get("operation_id")?,
            ));
            let wrapped = pending_operations(&pool, cluster, &cursor).await?;
            assert_eq!(wrapped.len(), 50);
            let wrapped_ids: Vec<Uuid> = wrapped
                .iter()
                .map(|row| row.try_get("operation_id"))
                .collect::<Result<_, _>>()?;
            assert_eq!(wrapped_ids, first_ids);
            Ok(())
        })
        .await
    }
}
