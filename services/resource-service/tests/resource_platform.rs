//! Real `PostgreSQL` persistence and Kubernetes/runtime consumer tests.
//! Each case receives a private migrated database; OIDC and Kubernetes are real.
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use contracts::{
    platform::CreateProject,
    resource::{
        CancelReason, Execution, ExecutionState, OperationStatus, OutputPreview, ResourceStatus,
    },
};
use http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION};
use kube::ResourceExt;
use persistence::mutation::MutationScope;
use resource_service::{execution::ExecutionTransport, identity::Actor, store::Store};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use test_support::{TestResult, postgres, protected};
use uuid::Uuid;

async fn fixture(pool: sqlx::PgPool) -> TestResult<(Store, Actor, Uuid, Uuid)> {
    let (caller, _) = test_support::verified_caller("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
    let actor = Actor {
        issuer: caller.issuer.clone(),
        subject: caller.claims.sub.clone(),
        client_id: caller.client_id().to_owned(),
        admin: caller.platform_admin(),
        scope: MutationScope::User {
            issuer: caller.issuer.clone(),
            client_id: caller.client_id().to_owned(),
            subject: caller.claims.sub.clone(),
        },
        service: None,
        mapped_project: None,
        caller: Some(caller),
        delegation: HeaderMap::new(),
        continuation: None,
    };
    // Fixtures use the actual Supervisor domain transaction, never fake project rows.
    let supervisor = supervisor_service::identity::Actor {
        issuer: actor.issuer.clone(),
        subject: actor.subject.clone(),
        client_id: actor.client_id.clone(),
        admin: actor.admin,
        teacher: false,
        scope: actor.scope.clone(),
        consumer_id: None,
        tenant: None,
        mapped_project: None,
    };
    let request = json!({"name":"resource-verification","description":null});
    let project = supervisor_service::store::Store {
        pool: pool.clone(),
        smtp: false,
    }
    .change(
        &supervisor,
        "fixture-project",
        supervisor_service::store::Change::CreateProject(serde_json::from_value::<CreateProject>(
            request.clone(),
        )?),
        &request,
    )
    .await?;
    let project: Uuid = project.body["id"]
        .as_str()
        .ok_or("Project ID missing")?
        .parse()?;
    let cluster = Uuid::now_v7();
    let locator = test_support::var("LABWEAVER_TEST_KUBECONFIG")?;
    let kubeconfig = kube::config::Kubeconfig::read_from(&locator)?;
    let config = kube::Config::from_custom_kubeconfig(
        kubeconfig,
        &kube::config::KubeConfigOptions::default(),
    )
    .await?;
    if config.accept_invalid_certs {
        return Err("Kubernetes test credentials must verify TLS".into());
    }
    let api_server = config.cluster_url.to_string();
    let client = kube::Client::try_from(config)?;
    let namespaces: kube::Api<k8s_openapi::api::core::v1::Namespace> = kube::Api::all(client);
    let namespace = namespaces.get("kube-system").await?;
    let uid = namespace.metadata.uid.ok_or("kube-system UID absent")?;
    sqlx::query("INSERT INTO resource.clusters(id,name,kube_system_uid,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,'primary',$2,$3,$4,$5,$6)").bind(cluster).bind(uid).bind(api_server).bind(locator).bind(test_support::var("LABWEAVER_TEST_CA_FILE")?).bind(test_support::var("LABWEAVER_TEST_RESOURCE_BASE_URL")?).execute(&pool).await?;
    Ok((Store { pool }, actor, project, cluster))
}
async fn create(
    store: &Store,
    actor: &Actor,
    project: Uuid,
    cluster: Uuid,
    key: &str,
    spec: Value,
) -> TestResult<resource_service::store::Accepted> {
    let body = json!({"projectId":project,"clusterId":cluster,"owner":{"projectId":project,"ownerService":"project","ownerId":project},"kind":"container","spec":spec});
    Ok(store
        .accept(
            actor,
            key,
            "POST",
            "/api/v1/resources",
            &json!({}),
            &body,
            Uuid::now_v7(),
            project,
            "create",
            &json!({"create":body,"billingProjectId":project}),
            202,
            Value::Null,
        )
        .await?)
}
#[tokio::test]
async fn scoped_idempotency_concurrent_create_replays_original_operation() -> TestResult {
    postgres::run(|pool| async move {
        let (store, actor, project, cluster) = fixture(pool).await?;
        let futures = (0..10).map(|_| {
            create(
                &store,
                &actor,
                project,
                cluster,
                "same",
                json!({"env":{},"ports":[]}),
            )
        });
        let results = futures_util::future::try_join_all(futures).await?;
        let first = &results[0];
        for replay in &results {
            assert_eq!(replay.operation_id, first.operation_id);
            assert_eq!(replay.response.status, 202);
            assert_eq!(replay.response.body, first.response.body);
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.resource_locations")
            .fetch_one(&store.pool)
            .await?;
        assert_eq!(count, 1);
        let error = create(
            &store,
            &actor,
            project,
            cluster,
            "same",
            json!({"env":{"X":"changed"},"ports":[]}),
        )
        .await
        .err()
        .ok_or("Changed body was accepted")?;
        assert!(error.to_string().contains("idempotency_conflict"));
        Ok(())
    })
    .await
}
#[tokio::test]
async fn queued_cancel_is_durable_without_runtime_dispatch() -> TestResult {
    postgres::run(|pool|async move{
        let(store,actor,project,cluster)=fixture(pool).await?;let created=create(&store,&actor,project,cluster,"create",json!({"env":{},"ports":[]})).await?;
        let resource=store.operation(created.operation_id).await?.resource_id;let execution_id=Uuid::now_v7();
        let body=json!({"executionId":execution_id,"argv":["/bin/bash","-lc","echo should-not-run"],"shell":null,"cwd":"/workspace","timeoutSeconds":120});
        let execution=Execution{execution_id,resource_id:resource,state:ExecutionState::Queued,argv:Some(vec!["/bin/bash".into(),"-lc".into(),"echo should-not-run".into()]),shell:None,cwd:"/workspace".into(),timeout_seconds:120,created_at:resource_service::now()?,started_at:None,finished_at:None,exit_code:None,cancel_requested:false,cancel_reason:None,diagnostic_code:None,stdout:OutputPreview::default(),stderr:OutputPreview::default(),output_available:true};
        store.accept(&actor,"execute","POST","/api/v1/resources/{id}/executions",&json!({"id":resource}),&body,resource,project,"execution",&json!({"execution":body}),202,serde_json::to_value(&execution)?).await?;
        store.accept(&actor,"cancel","POST","/api/v1/resources/{id}/executions/{executionId}/cancel",&json!({"id":resource,"executionId":execution_id}),&json!({"cancelReason":"session_deleted"}),resource,project,"cancelExecution",&json!({"executionId":execution_id,"cancelReason":"session_deleted"}),200,serde_json::to_value(&execution)?).await?;
        let result=store.execution(resource,execution_id).await?;assert_eq!(result.state,ExecutionState::Cancelled);assert_eq!(result.cancel_reason,Some(CancelReason::SessionDeleted));assert!(result.started_at.is_none());
        let target:Option<Value>=sqlx::query_scalar("SELECT target FROM resource.executions WHERE id=$1").bind(execution_id).fetch_one(&store.pool).await?;assert!(target.is_none());Ok(())
    }).await
}
#[tokio::test]
async fn delete_acceptance_fences_unfinished_create_and_keeps_original_receipt() -> TestResult {
    postgres::run(|pool| async move {
        let (store, actor, project, cluster) = fixture(pool).await?;
        let created = create(
            &store,
            &actor,
            project,
            cluster,
            "create",
            json!({"env":{},"ports":[]}),
        )
        .await?;
        let resource = store.operation(created.operation_id).await?.resource_id;
        store
            .accept(
                &actor,
                "delete",
                "DELETE",
                "/api/v1/resources/{id}",
                &json!({"id":resource}),
                &Value::Null,
                resource,
                project,
                "delete",
                &json!({}),
                202,
                Value::Null,
            )
            .await?;
        assert_eq!(
            store.resource(resource).await?.status,
            ResourceStatus::Deleting
        );
        assert_eq!(
            store.operation(created.operation_id).await?.status,
            OperationStatus::Cancelled
        );
        let replay = create(
            &store,
            &actor,
            project,
            cluster,
            "create",
            json!({"env":{},"ports":[]}),
        )
        .await?;
        assert_eq!(replay.operation_id, created.operation_id);
        assert_eq!(replay.response.body, created.response.body);
        Ok(())
    })
    .await
}

#[path = "../../http_transport.rs"]
mod http_transport;
#[path = "../../service_runtime.rs"]
mod service_runtime;
struct RuntimeFixture {
    state: std::sync::Arc<resource_service::api::ApiState>,
    app: axum::Router,
    project: Uuid,
    /// Catalog ID of the deployment's builtin `ubuntu-24.04` image.
    image: Uuid,
    user_a: String,
    user_b: String,
    worker: tokio::task::JoinHandle<Result<(), resource_service::Error>>,
    supervisor: tokio_util::task::AbortOnDropHandle<Result<(), http_transport::HttpTransportError>>,
    _tls: tempfile::TempDir,
    _staging: tempfile::TempDir,
}
impl RuntimeFixture {
    async fn new(pool: sqlx::PgPool) -> TestResult<Self> {
        use std::sync::Arc;
        let (store, _, project, cluster) = fixture(pool.clone()).await?;
        let mut config: resource_service::settings::Config = serde_yaml::from_slice(
            &std::fs::read(test_support::var("LABWEAVER_TEST_RESOURCE_CONFIG")?)?,
        )?;
        config.cluster_id = cluster;
        let SupervisorFixture {
            http,
            callers,
            base: supervisor_base,
            task: supervisor,
            tls,
        } = start_supervisor(&config, pool).await?;
        let services = fixture_resource_verifier(&mut config, http.clone()).await?;
        let platform = config.platform()?;
        let secrets = config.secret_keys()?;
        let tokens = test_tokens(
            &config.issuer,
            config.service_client_id,
            &config.service_client_secret_ref,
            http.clone(),
        )
        .await?;
        let clients = test_cluster(config.kubeconfig_secret_ref).await?;
        let prefix = config.s3.object_prefix.clone();
        let artifacts = test_artifact_store(
            config.s3,
            config.s3_access_key_secret_ref,
            config.s3_secret_key_secret_ref,
        )
        .await?;
        let staging = tempfile::tempdir_in(config.staging_directory)?;
        let worker = resource_service::worker::Worker {
            store: store.clone(),
            kube: clients.request.clone(),
            watch_kube: clients.watch,
            stream_kube: clients.stream,
            cluster_id: cluster,
            stage: config.stage,
            namespace: format!("lw-{}", config.stage.as_str()),
            holder: format!("verification-{}", Uuid::now_v7()),
            lease_name: format!("test-resource-{}", Uuid::now_v7().simple()),
            worker_service_account: "test-runner".into(),
            project_scope: Some(project),
            facts: config.network,
            endpoints: config.platform_endpoints,
            platform: platform.clone(),
            transport: ExecutionTransport::new(clients.request, std::time::Duration::from_mins(5)),
            artifacts,
            staging: std::fs::canonicalize(staging.path())?,
            outbound_http: http.clone(),
            outbound_tokens: tokens.clone(),
            supervisor_base: supervisor_base.clone(),
            secrets,
        };
        // Builtin rows come from the deployment's digest-pinned references through the
        // production seeding path. Their selftest Pod runs in lw-<stage>-images, which this
        // project-scoped identity cannot use; containers here run that digest unchanged.
        resource_service::catalog::seed(&worker).await?;
        let image: Uuid = sqlx::query_scalar("UPDATE resource.images SET status='ready',import_state='{}' WHERE source->'builtin'->>'name'='ubuntu-24.04' AND digest IS NOT NULL RETURNING id")
            .fetch_optional(&store.pool)
            .await?
            .ok_or("Deployment config has no ubuntu-24.04 builtin image")?;
        let identity = resource_service::identity::Identity {
            callers,
            services,
            http,
            tokens,
            supervisor: supervisor_base,
            interactive: config.allowed_client_ids,
            scenarios: config.scenarios,
        };
        let state = Arc::new(resource_service::api::ApiState {
            store,
            identity,
            worker: worker.clone(),
            platform,
            prometheus: config.prometheus_base,
            artifact_prefix: prefix,
            gateway_clients: config.gateway_client_ids,
        });
        let app = resource_service::api::router(Arc::clone(&state));
        let worker = tokio::spawn(worker.run());
        Ok(Self {
            state,
            app,
            project,
            image,
            user_a: test_support::secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?,
            user_b: test_support::secret("LABWEAVER_TEST_USER_B_TOKEN_FILE")?,
            worker,
            supervisor,
            _tls: tls,
            _staging: staging,
        })
    }
    async fn call(
        &self,
        token: &str,
        method: &str,
        path: &str,
        key: Option<&str>,
        headers: &[(&str, String)],
        body: axum::body::Body,
    ) -> TestResult<(http::StatusCode, HeaderMap, Vec<u8>)> {
        use tower::ServiceExt;
        let mut credential = HeaderValue::from_str(&format!("Bearer {token}"))?;
        credential.set_sensitive(true);
        let mut request = http::Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, credential);
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await?;
        Ok((status, headers, bytes.to_vec()))
    }
    async fn json(
        &self,
        token: &str,
        method: &str,
        path: &str,
        key: Option<&str>,
        body: Value,
    ) -> TestResult<(StatusCode, Value)> {
        let (status, _, bytes) = self
            .call(
                token,
                method,
                path,
                key,
                &[("Content-Type", "application/json".into())],
                axum::body::Body::from(serde_json::to_vec(&body)?),
            )
            .await?;
        Ok((
            status,
            if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes)?
            },
        ))
    }
    /// Smallest valid profile on the real builtin image; no sudo, Docker, GPU or egress.
    fn spec(&self, extra: Value) -> Value {
        let mut spec = json!({"env":{},"ports":[],"profile":{
            "name":"ubuntu-24.04","imageId":self.image,"cpu":"1","memory":"1Gi","diskGiB":5,
            "sudo":false,"dockerMode":"none","egressPolicy":"offline","maxTimeoutSeconds":600}});
        if let (Some(spec), Value::Object(extra)) = (spec.as_object_mut(), extra) {
            spec.extend(extra);
        }
        spec
    }
    async fn create(&self) -> TestResult<Uuid> {
        let body = json!({"projectId":self.project,"clusterId":self.state.worker.cluster_id,"owner":{"projectId":self.project,"ownerService":"project","ownerId":self.project},"kind":"container","spec":self.spec(Value::Null)});
        let (status, accepted) = self
            .json(
                &self.user_a,
                "POST",
                "/api/v1/resources",
                Some("runtime-create"),
                body.clone(),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        let (status, replay) = self
            .json(
                &self.user_a,
                "POST",
                "/api/v1/resources",
                Some("runtime-create"),
                body,
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(accepted, replay);
        let operation: Uuid = accepted["operationId"]
            .as_str()
            .ok_or("Missing operationId")?
            .parse()?;
        Ok(self.state.store.operation(operation).await?.resource_id)
    }
    async fn ready(&self, id: Uuid) -> TestResult {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(4);
        loop {
            let resource = self.state.store.resource(id).await?;
            if resource.status == ResourceStatus::Ready {
                return Ok(());
            }
            if resource.status == ResourceStatus::Failed || tokio::time::Instant::now() >= deadline
            {
                return Err(format!(
                    "Resource did not become ready: {resource:?}; {}",
                    self.diagnostics(id).await
                )
                .into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
    async fn execute(
        &self,
        id: Uuid,
        shell: &str,
        key: &str,
        timeout: u64,
    ) -> TestResult<Execution> {
        let (status, body) = self
            .json(
                &self.user_a,
                "POST",
                &format!("/api/v1/resources/{id}/executions?waitSeconds=10"),
                Some(key),
                json!({"argv":null,"shell":shell,"cwd":"/workspace","timeoutSeconds":timeout}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let execution: Execution = serde_json::from_value(body)?;
        self.execution_done(id, execution.execution_id).await
    }
    async fn execution_done(&self, id: Uuid, eid: Uuid) -> TestResult<Execution> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(1);
        loop {
            let e = self.state.store.execution(id, eid).await?;
            if !matches!(e.state, ExecutionState::Queued | ExecutionState::Running) {
                return Ok(e);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "Execution {eid} remained active: {}",
                    self.diagnostics(id).await
                )
                .into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    async fn cleanup(&self, id: Uuid) -> TestResult {
        let (status, body) = self
            .json(
                &self.user_a,
                "DELETE",
                &format!("/api/v1/resources/{id}"),
                Some("cleanup"),
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        self.wait_deleted(id, "Compute/PVC cleanup did not finish")
            .await?;
        self.delete_namespace().await
    }
    /// Deletes the task (retrying while its outputs are still being published),
    /// every artifact it published, then this project's Namespace.
    async fn cleanup_task(&self, id: Uuid) -> TestResult {
        if self.state.store.resource(id).await?.status != ResourceStatus::Deleted {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(2);
            loop {
                let (status, body) = self
                    .json(
                        &self.user_a,
                        "DELETE",
                        &format!("/api/v1/resources/{id}"),
                        Some("task-delete"),
                        Value::Null,
                    )
                    .await?;
                if status == StatusCode::ACCEPTED {
                    break;
                }
                if status != StatusCode::CONFLICT || tokio::time::Instant::now() >= deadline {
                    return Err(format!("Task cleanup DELETE answered {status}: {body}").into());
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            self.wait_deleted(id, "Task cleanup did not finish").await?;
        }
        let artifacts: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM resource.artifacts WHERE source_resource_id=$1 AND state<>'deleted'",
        )
        .bind(id)
        .fetch_all(&self.state.store.pool)
        .await?;
        for artifact in artifacts {
            let (status, body) = self
                .json(
                    &self.user_a,
                    "DELETE",
                    &format!("/api/v1/artifacts/{artifact}"),
                    Some(&format!("artifact-cleanup-{artifact}")),
                    Value::Null,
                )
                .await?;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        self.delete_namespace().await
    }
    /// Deletes this project's Namespace (UID precondition) if it still exists.
    async fn delete_namespace(&self) -> TestResult {
        let ns = resource_service::network::namespace_name(self.state.worker.stage, self.project);
        let namespaces: kube::Api<k8s_openapi::api::core::v1::Namespace> =
            kube::Api::all(self.state.worker.kube.clone());
        if let Some(namespace) = namespaces.get_opt(&ns).await? {
            let params = kube::api::DeleteParams {
                preconditions: Some(kube::api::Preconditions {
                    uid: namespace.uid(),
                    resource_version: namespace.resource_version(),
                }),
                ..kube::api::DeleteParams::default()
            };
            namespaces.delete(&ns, &params).await?;
        }
        Ok(())
    }
    async fn wait_deleted(&self, id: Uuid, failure: &str) -> TestResult {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(3);
        while self.state.store.resource(id).await?.status != ResourceStatus::Deleted {
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("{failure}: {}", self.diagnostics(id).await).into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        Ok(())
    }
    /// Stops the in-process worker, then deletes its own `test-resource-*` Lease
    /// (UID precondition) so no run leaves a Lease behind in `lw-<stage>`.
    async fn release_lease(&self) -> TestResult {
        self.worker.abort();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while !self.worker.is_finished() {
            if tokio::time::Instant::now() >= deadline {
                return Err("Worker task did not stop before Lease cleanup".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let worker = &self.state.worker;
        let leases: kube::Api<k8s_openapi::api::coordination::v1::Lease> =
            kube::Api::namespaced(worker.kube.clone(), &worker.namespace);
        if let Some(lease) = leases.get_opt(&worker.lease_name).await? {
            let params = kube::api::DeleteParams {
                preconditions: Some(kube::api::Preconditions {
                    uid: lease.uid(),
                    resource_version: None,
                }),
                ..kube::api::DeleteParams::default()
            };
            leases.delete(&worker.lease_name, &params).await?;
        }
        Ok(())
    }
    /// Everything needed to explain a stuck resource from one cluster run: durable
    /// lifecycle/projection, every operation and execution row, whether the in-process
    /// worker is still alive, and a live `lw-runtime` exec probe of the runtime container.
    async fn diagnostics(&self, id: Uuid) -> String {
        let pool = &self.state.store.pool;
        let text =
            |result: Result<Value, sqlx::Error>| result.unwrap_or_else(|e| json!(e.to_string()));
        let resource = text(sqlx::query_scalar("SELECT json_build_object('lifecycle',l.lifecycle,'diagnosticCode',l.diagnostic_code,'observedStatus',p.status,'conditions',p.conditions,'lastObservedAt',p.last_observed_at,'refs',l.refs) FROM resource.resource_locations l LEFT JOIN resource.resource_projection p USING(resource_id) WHERE l.resource_id=$1").bind(id).fetch_one(pool).await);
        let operations = text(sqlx::query_scalar("SELECT coalesce(json_agg(json_build_object('operationId',operation_id,'action',action,'status',status,'diagnosticCode',diagnostic_code,'detail',detail,'claimOwner',claim_owner,'claimUntil',claim_until,'createdAt',created_at) ORDER BY created_at,operation_id),'[]') FROM resource.operations WHERE object_id=$1").bind(id).fetch_one(pool).await);
        let executions = text(sqlx::query_scalar("SELECT coalesce(json_agg(json_build_object('executionId',id,'status',status,'cancelRequested',cancel_requested,'cancelReason',cancel_reason,'diagnosticCode',diagnostic_code,'target',target,'record',receipt->'record','startedAt',started_at,'finishedAt',finished_at) ORDER BY created_at,id),'[]') FROM resource.executions WHERE resource_id=$1").bind(id).fetch_one(pool).await);
        let runtime = match self.state.worker.target(id).await {
            Err(error) => json!({"target": format!("{error:?}")}),
            Ok(target) => {
                // An unknown execution ID: a working exec answers with a 404 envelope.
                let probe = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    self.state.worker.transport.request::<Value>(
                        &target,
                        &sandbox_runtime::protocol::Request::Status {
                            execution_id: Uuid::now_v7(),
                        },
                    ),
                )
                .await;
                let probe = match probe {
                    Ok(Ok(response)) => {
                        serde_json::to_value(response).unwrap_or_else(|e| json!(e.to_string()))
                    }
                    Ok(Err(error)) => json!(format!("exec failed: {error}")),
                    Err(_) => json!("exec probe timed out after 30 s"),
                };
                json!({"target": target, "statusProbe": probe})
            }
        };
        json!({
            "resource": resource,
            "operations": operations,
            "executions": executions,
            "workerTaskFinished": self.worker.is_finished(),
            "runtime": runtime,
        })
        .to_string()
    }
}
impl Drop for RuntimeFixture {
    fn drop(&mut self) {
        self.worker.abort();
        self.supervisor.abort();
    }
}
/// Cleanup always runs. A passing cleanup re-raises the body's own outcome; a failing
/// cleanup reports itself together with the body's earlier failure instead of hiding it.
fn outcome(
    body: Result<TestResult, Box<dyn std::any::Any + Send>>,
    cleanup: TestResult,
) -> TestResult {
    match (body, cleanup) {
        (Ok(result), Ok(())) => result,
        (Err(panic), Ok(())) => std::panic::resume_unwind(panic),
        (Ok(Ok(())), Err(cleanup)) => Err(cleanup),
        (Ok(Err(error)), Err(cleanup)) => {
            Err(format!("{cleanup}; test body failed first: {error}").into())
        }
        (Err(panic), Err(cleanup)) => {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic payload");
            Err(format!("{cleanup}; test body panicked first: {message}").into())
        }
    }
}

#[tokio::test]
async fn real_container_execution_binary_files_artifact_and_cleanup() -> TestResult {
    postgres::run(|pool|async move{
        use futures_util::FutureExt;
        let f=Box::pin(RuntimeFixture::new(pool)).await?;
        let run=std::panic::AssertUnwindSafe(async{
        let id=f.create().await?;
        let result=std::panic::AssertUnwindSafe(async{
            let(status,_)=f.json(&f.user_b,"GET",&format!("/api/v1/resources/{id}"),None,Value::Null).await?;assert_eq!(status,StatusCode::NOT_FOUND);
            // Queued cancellation must not create a command process even during provisioning.
            let eid=Uuid::now_v7();let(status,body)=f.json(&f.user_a,"POST",&format!("/api/v1/resources/{id}/executions"),Some("queued"),json!({"executionId":eid,"argv":["touch","/workspace/should-not-exist"],"shell":null,"cwd":"/workspace","timeoutSeconds":120})).await?;assert_eq!(status,StatusCode::ACCEPTED,"{body}");
            let(status,body)=f.json(&f.user_a,"POST",&format!("/api/v1/resources/{id}/executions/{eid}/cancel"),Some("queued-cancel"),json!({"cancelReason":null})).await?;assert_eq!(status,StatusCode::OK,"{body}");
            f.ready(id).await?;assert_eq!(f.state.store.execution(id,eid).await?.state,ExecutionState::Cancelled);
            let e=f.execute(id,"test ! -e /workspace/should-not-exist; printf stdout; printf stderr >&2","success",120).await?;assert_eq!(e.state,ExecutionState::Succeeded);assert_eq!(e.stdout.text,"stdout");assert_eq!(e.stderr.text,"stderr");
            let e=f.execute(id,"exit 7","exit-seven",120).await?;assert_eq!(e.state,ExecutionState::Failed);assert_eq!(e.exit_code,Some(7));
            let e=f.execute(id,"sleep 30","timeout",1).await?;assert_eq!(e.state,ExecutionState::TimedOut);
            manifest_injection_rejected(&f,id).await?;
            runtime_files_and_artifacts(&f,id).await?;Ok::<(),Box<dyn std::error::Error+Send+Sync>>(())
        }).catch_unwind().await;
        let cleanup=f.cleanup(id).await;
        outcome(result,cleanup)
        }).catch_unwind().await;
        outcome(run,f.release_lease().await)
    }).await
}
/// A settled task's outputs are artifacts: deleting the task keeps them `ready`
/// and downloadable (deletion removes only unsettled staged outputs).
#[tokio::test]
async fn task_delete_keeps_published_output_artifacts() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let run = std::panic::AssertUnwindSafe(async {
            let body = json!({"projectId":f.project,"clusterId":f.state.worker.cluster_id,
                "owner":{"projectId":f.project,"ownerService":"project","ownerId":f.project},"kind":"task",
                "spec":{"imageId":f.image,"argv":["/bin/sh","-c","printf task-output > result.txt"],
                    "cpu":"500m","memory":"512Mi","timeoutSeconds":300,"outputPaths":["result.txt"],
                    "egressPolicy":"offline"}});
            let (status, accepted) = f
                .json(&f.user_a, "POST", "/api/v1/resources", Some("task-create"), body)
                .await?;
            assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
            let operation: Uuid = accepted["operationId"]
                .as_str()
                .ok_or("Missing operationId")?
                .parse()?;
            let id = f.state.store.operation(operation).await?.resource_id;
            let result = std::panic::AssertUnwindSafe(task_outputs_survive_delete(&f, id))
                .catch_unwind()
                .await;
            let cleanup = f.cleanup_task(id).await;
            outcome(result, cleanup)
        })
        .catch_unwind()
        .await;
        outcome(run, f.release_lease().await)
    })
    .await
}
async fn task_outputs_survive_delete(f: &RuntimeFixture, id: Uuid) -> TestResult {
    let pool = &f.state.store.pool;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(5);
    loop {
        let (settled, failure): (Option<bool>, Option<String>) = sqlx::query_as(
            "SELECT (plan->>'settled')::boolean,plan->>'publishFailure' FROM resource.resource_locations WHERE resource_id=$1",
        )
        .bind(id)
        .fetch_one(pool)
        .await?;
        if settled == Some(true) {
            assert_eq!(failure, None, "task outputs failed to publish");
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("Task did not settle: {}", f.diagnostics(id).await).into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let artifact: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM resource.artifacts WHERE source_resource_id=$1 AND state='ready'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(artifact) = artifact else {
        return Err(format!(
            "Settled task published no artifact: {}",
            f.diagnostics(id).await
        )
        .into());
    };
    let (status, body) = f
        .json(
            &f.user_a,
            "DELETE",
            &format!("/api/v1/resources/{id}"),
            Some("task-delete"),
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    f.wait_deleted(id, "Task delete did not finish").await?;
    let (state, version): (String, Option<String>) =
        sqlx::query_as("SELECT state,object_version FROM resource.artifacts WHERE id=$1")
            .bind(artifact)
            .fetch_one(pool)
            .await?;
    assert_eq!(state, "ready");
    assert!(
        version.is_some(),
        "published artifact keeps its object version"
    );
    let (status, body) = f
        .json(
            &f.user_a,
            "GET",
            &format!("/api/v1/artifacts/{artifact}"),
            None,
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, headers, _) = f
        .call(
            &f.user_a,
            "GET",
            &format!("/api/v1/artifacts/{artifact}/download"),
            None,
            &[],
            axum::body::Body::empty(),
        )
        .await?;
    assert_eq!(status, StatusCode::FOUND);
    let location = headers
        .get(http::header::LOCATION)
        .ok_or("Presign Location missing")?
        .to_str()?;
    let downloaded = f.state.identity.http.get(location).send().await?;
    assert!(downloaded.status().is_success());
    assert_eq!(downloaded.bytes().await?.as_ref(), b"task-output");
    Ok(())
}
/// V0-15: a privilege injection in a native manifest PUT is a synchronous 422 and
/// never becomes an operation that fails later.
async fn manifest_injection_rejected(f: &RuntimeFixture, id: Uuid) -> TestResult {
    let path = format!("/api/v1/resources/{id}/manifest");
    let (status, current) = f.json(&f.user_a, "GET", &path, None, Value::Null).await?;
    assert_eq!(status, StatusCode::OK, "{current}");
    let mut manifest = current["manifest"].clone();
    manifest["spec"]["template"]["spec"]["hostUsers"] = json!(true);
    let version = current["resourceVersion"]
        .as_str()
        .ok_or("manifest resourceVersion missing")?
        .to_owned();
    let body = json!({"manifest":manifest,"resourceVersion":version});
    let (status, _, response) = f
        .call(
            &f.user_a,
            "PUT",
            &path,
            Some("manifest-host-users"),
            &[
                ("Content-Type", "application/json".into()),
                ("If-Match", format!("\"{version}\"")),
            ],
            axum::body::Body::from(serde_json::to_vec(&body)?),
        )
        .await?;
    let response: Value = serde_json::from_slice(&response)?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["diagnosticCode"], "invalid_argument", "{response}");
    let operations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.operations WHERE object_id=$1 AND action='manifest'",
    )
    .bind(id)
    .fetch_one(&f.state.store.pool)
    .await?;
    assert_eq!(operations, 0);
    Ok(())
}
async fn runtime_files_and_artifacts(f: &RuntimeFixture, id: Uuid) -> TestResult {
    let bytes = vec![0, 255, 128, 1, 0, 200];
    let path = format!("/api/v1/resources/{id}/files?path=binary.dat");
    let (status, _, body) = f
        .call(
            &f.user_a,
            "PUT",
            &path,
            Some("binary"),
            &[
                ("Content-Type", "application/octet-stream".into()),
                ("Content-Length", bytes.len().to_string()),
            ],
            axum::body::Body::from(bytes.clone()),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, download) = f
        .call(
            &f.user_a,
            "GET",
            &format!("{path}&view=content"),
            None,
            &[],
            axum::body::Body::empty(),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(download, bytes);
    let (status, _, _) = f
        .call(
            &f.user_a,
            "PUT",
            &path,
            Some("stale-etag"),
            &[
                ("Content-Type", "application/octet-stream".into()),
                ("Content-Length", "1".into()),
                ("If-Match", "0".repeat(64)),
            ],
            axum::body::Body::from("x"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, _) = f
        .call(
            &f.user_a,
            "GET",
            &format!("/api/v1/resources/{id}/files?path=../etc/passwd&view=content"),
            None,
            &[],
            axum::body::Body::empty(),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let e = f.execute(id, "ln -s /etc escape", "symlink", 120).await?;
    assert_eq!(e.state, ExecutionState::Succeeded);
    let (status, _, _) = f
        .call(
            &f.user_a,
            "GET",
            &format!("/api/v1/resources/{id}/files?path=escape/passwd&view=content"),
            None,
            &[],
            axum::body::Body::empty(),
        )
        .await?;
    assert!(!status.is_success());
    runtime_artifacts(f, id, &bytes).await
}

#[tokio::test]
async fn scenario_owned_resource_rejects_direct_mutations() -> TestResult {
    postgres::run(|pool|async move{
        use futures_util::FutureExt;
        let f=Box::pin(RuntimeFixture::new(pool)).await?;
        let run=std::panic::AssertUnwindSafe(async{
        let service=test_support::secret("LABWEAVER_TEST_SANDBOX_SERVICE_TOKEN_FILE")?;
        let owner=Uuid::now_v7();let expiry=resource_service::timestamp(time::OffsetDateTime::now_utc()+time::Duration::hours(1))?;
        let body=json!({"projectId":f.project,"clusterId":f.state.worker.cluster_id,"owner":{"projectId":f.project,"ownerService":"sandbox","ownerId":owner},"kind":"container","spec":f.spec(json!({"maxExpiresAt":expiry}))});
        let(status,_,accepted)=f.call(&service,"POST","/api/v1/resources",Some("scene-create"),&[("Content-Type","application/json".into()),("X-Labweaver-Caller-Token",f.user_a.clone())],axum::body::Body::from(serde_json::to_vec(&body)?)).await?;assert_eq!(status,StatusCode::ACCEPTED,"{}",String::from_utf8_lossy(&accepted));let accepted:Value=serde_json::from_slice(&accepted)?;
        let operation:Uuid=accepted["operationId"].as_str().ok_or("Operation ID missing")?.parse()?;let id=f.state.store.operation(operation).await?.resource_id;
        let result=std::panic::AssertUnwindSafe(async{
            // The PATCH repeats the stored spec, so only scenario ownership can deny it.
            for(method,path,body)in [("DELETE",format!("/api/v1/resources/{id}"),Value::Null),("POST",format!("/api/v1/resources/{id}/stop"),Value::Null),("PATCH",format!("/api/v1/resources/{id}"),json!({"spec":f.spec(json!({"maxExpiresAt":expiry}))}))]{let(status,_)=f.json(&f.user_a,method,&path,Some(&format!("deny-{method}")),body).await?;assert_eq!(status,StatusCode::FORBIDDEN);}
            Ok::<(),Box<dyn std::error::Error+Send+Sync>>(())
        }).catch_unwind().await;
        let(status,_,body)=f.call(&service,"DELETE",&format!("/api/v1/resources/{id}"),Some("scene-cleanup"),&[("X-Labweaver-Caller-Token",f.user_a.clone())],axum::body::Body::empty()).await?;assert_eq!(status,StatusCode::ACCEPTED,"{}",String::from_utf8_lossy(&body));
        let cleanup=f.wait_deleted(id,"Scenario resource cleanup timed out").await;
        outcome(result,cleanup)
        }).catch_unwind().await;
        outcome(run,f.release_lease().await)
    }).await
}

/// Browser terminal path: open a terminal, then attach through the forwarded-caller
/// `/internal/v1/terminals/{id}/stream` WebSocket exactly as the access gateway does.
/// The attach then idles 45 s (past the 20 s request read timeout) and must still run input.
#[tokio::test]
async fn real_container_terminal_stream_runs_shell_input() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let run = std::panic::AssertUnwindSafe(async {
            let id = f.create().await?;
            let result = std::panic::AssertUnwindSafe(terminal_stream_round_trip(&f, id))
                .catch_unwind()
                .await;
            let cleanup = f.cleanup(id).await;
            outcome(result, cleanup)
        })
        .catch_unwind()
        .await;
        outcome(run, f.release_lease().await)
    })
    .await
}
async fn terminal_stream_round_trip(f: &RuntimeFixture, id: Uuid) -> TestResult {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::{Error as WsError, Message, client::IntoClientRequest};
    f.ready(id).await?;
    let (status, terminal) = f
        .json(
            &f.user_a,
            "POST",
            &format!("/api/v1/resources/{id}/terminals"),
            Some("terminal"),
            json!({}),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{terminal}");
    let terminal_id: Uuid = terminal["terminalId"]
        .as_str()
        .ok_or("Terminal identity missing")?
        .parse()?;
    // WebSocket upgrades need a real connection; serve the same router on loopback.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = f.app.clone();
    let _server = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(listener, app).await
    }));
    // The gateway forwards the verified caller token under a registered service client.
    let service = test_support::secret("LABWEAVER_TEST_SANDBOX_SERVICE_TOKEN_FILE")?;
    let mut request = format!("ws://{address}/internal/v1/terminals/{terminal_id}/stream")
        .into_client_request()?;
    let mut credential = HeaderValue::from_str(&format!("Bearer {service}"))?;
    credential.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, credential);
    let mut caller = HeaderValue::from_str(&f.user_a)?;
    caller.set_sensitive(true);
    request
        .headers_mut()
        .insert(auth::caller::CALLER_TOKEN, caller);
    let connection = tokio::net::TcpStream::connect(address).await?;
    let mut socket = match tokio_tungstenite::client_async(request, connection).await {
        Ok((socket, _)) => socket,
        Err(WsError::Http(response)) => {
            return Err(format!(
                "Terminal stream refused: {} {}",
                response.status(),
                String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
            )
            .into());
        }
        Err(error) => return Err(error.into()),
    };
    socket
        .send(Message::text(r#"{"type":"resize","cols":120,"rows":40}"#))
        .await?;
    // The tty echoes typed input; printf keeps the marker out of it, so only the
    // shell's executed output can contain `lw-terminal-ok`.
    socket
        .send(Message::binary(b"printf 'lw-terminal-%s\\n' ok\n".to_vec()))
        .await?;
    terminal_output(&mut socket, "lw-terminal-ok").await?;
    // No frame in either direction: an idle portal terminal must stay attached.
    tokio::time::sleep(std::time::Duration::from_secs(45)).await;
    socket
        .send(Message::binary(
            b"printf 'lw-terminal-%s\\n' idle-ok\n".to_vec(),
        ))
        .await?;
    terminal_output(&mut socket, "lw-terminal-idle-ok").await?;
    socket.close(None).await?;
    Ok(())
}
/// Reads terminal frames for at most one minute until `marker` appears.
async fn terminal_output(
    socket: &mut (
             impl futures_util::Stream<
        Item = Result<
            tokio_tungstenite::tungstenite::Message,
            tokio_tungstenite::tungstenite::Error,
        >,
    > + Unpin
         ),
    marker: &str,
) -> TestResult {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let mut output = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(1);
    while !String::from_utf8_lossy(&output).contains(marker) {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Err(_) => {
                return Err(format!(
                    "Terminal output lacked {marker}: {}",
                    String::from_utf8_lossy(&output)
                )
                .into());
            }
            Ok(Some(Ok(Message::Binary(bytes)))) => output.extend_from_slice(&bytes),
            Ok(Some(Ok(Message::Close(frame)))) => {
                return Err(format!("Terminal stream closed before {marker}: {frame:?}").into());
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => return Err(error.into()),
            Ok(None) => return Err(format!("Terminal stream ended before {marker}").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn runtime_tree_cancel_and_pod_generation_interrupt() -> TestResult {
    postgres::run(|pool|async move{
        use futures_util::FutureExt;
        let f=Box::pin(RuntimeFixture::new(pool)).await?;
        let run=std::panic::AssertUnwindSafe(async{
        let id=f.create().await?;
        let result=std::panic::AssertUnwindSafe(async{
            f.ready(id).await?;
            let(status,execution)=f.json(&f.user_a,"POST",&format!("/api/v1/resources/{id}/executions?waitSeconds=1"),Some("tree"),json!({"argv":null,"shell":"trap '' TERM; (trap '' TERM; while :; do echo tick >> /workspace/tree.log; sleep 1; done) & wait","cwd":"/workspace","timeoutSeconds":120})).await?;assert_eq!(status,StatusCode::ACCEPTED,"{execution}");let eid:Uuid=execution["executionId"].as_str().ok_or("Execution identity missing")?.parse()?;
            let(status,body)=f.json(&f.user_a,"POST",&format!("/api/v1/resources/{id}/executions/{eid}/cancel"),Some("tree-cancel"),json!({"cancelReason":null})).await?;assert_eq!(status,StatusCode::OK,"{body}");assert_eq!(f.execution_done(id,eid).await?.state,ExecutionState::Cancelled);
            let e=f.execute(id,"cp tree.log tree.before; sleep 2; cmp tree.log tree.before","tree-stopped",120).await?;assert_eq!(e.state,ExecutionState::Succeeded);
            let(status,execution)=f.json(&f.user_a,"POST",&format!("/api/v1/resources/{id}/executions?waitSeconds=1"),Some("interrupt"),json!({"argv":null,"shell":"echo retained > /workspace/retained.txt; sleep 120","cwd":"/workspace","timeoutSeconds":180})).await?;assert_eq!(status,StatusCode::ACCEPTED,"{execution}");let eid:Uuid=execution["executionId"].as_str().ok_or("Execution identity missing")?.parse()?;
            let target=f.state.worker.target(id).await?;let pods:kube::Api<k8s_openapi::api::core::v1::Pod>=kube::Api::namespaced(f.state.worker.kube.clone(),&target.namespace);let pod=pods.get(&target.pod_name).await?;
            pods.delete(&target.pod_name,&kube::api::DeleteParams{preconditions:Some(kube::api::Preconditions{uid:pod.uid(),resource_version:pod.resource_version()}),..kube::api::DeleteParams::default()}).await?;
            assert_eq!(f.execution_done(id,eid).await?.state,ExecutionState::Interrupted);f.ready(id).await?;
            let e=f.execute(id,"test $(cat retained.txt) = retained","persisted-workspace",120).await?;assert_eq!(e.state,ExecutionState::Succeeded);
            Ok::<(),Box<dyn std::error::Error+Send+Sync>>(())
        }).catch_unwind().await;
        let cleanup=f.cleanup(id).await;
        outcome(result,cleanup)
        }).catch_unwind().await;
        outcome(run,f.release_lease().await)
    }).await
}

/// A project's Namespace outlives resource deletion while the project is live, and
/// the worker reclaims it after the Supervisor soft-deletes the project.
#[tokio::test]
async fn deleted_project_namespace_is_reclaimed() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let result = std::panic::AssertUnwindSafe(project_namespace_reclaimed(&f))
            .catch_unwind()
            .await;
        // After a pass the Namespace is already gone; this only cleans failed runs.
        let namespace = f.delete_namespace().await;
        let lease = f.release_lease().await;
        outcome(result, namespace.and(lease))
    })
    .await
}
async fn project_namespace_reclaimed(f: &RuntimeFixture) -> TestResult {
    let id = f.create().await?;
    f.ready(id).await?;
    let (status, body) = f
        .json(
            &f.user_a,
            "DELETE",
            &format!("/api/v1/resources/{id}"),
            Some("reclaim-delete"),
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    f.wait_deleted(id, "Resource delete before project delete did not finish")
        .await?;
    let name = resource_service::network::namespace_name(f.state.worker.stage, f.project);
    let namespaces: kube::Api<k8s_openapi::api::core::v1::Namespace> =
        kube::Api::all(f.state.worker.kube.clone());
    assert!(
        namespaces.get_opt(&name).await?.is_some(),
        "a live project keeps its Namespace"
    );
    // The real Supervisor project DELETE (soft delete) over its HTTP API.
    let identity = &f.state.identity;
    let url = identity
        .supervisor
        .join(&format!("/api/v1/projects/{}", f.project))?;
    let project: Value = identity
        .http
        .get(url.clone())
        .bearer_auth(&f.user_a)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let revision = project["revision"]
        .as_u64()
        .ok_or("Project revision missing")?;
    let response = identity
        .http
        .delete(url)
        .bearer_auth(&f.user_a)
        .header("If-Match", revision.to_string())
        .header("Idempotency-Key", Uuid::now_v7().to_string())
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    assert!(status.is_success(), "Project delete: {status} {body}");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(5);
    while namespaces.get_opt(&name).await?.is_some() {
        if tokio::time::Instant::now() >= deadline {
            return Err(
                format!("Namespace {name} of the deleted project was not reclaimed").into(),
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Ok(())
}
/// Account offboarding: only the Supervisor service may call the endpoint; the
/// real Supervisor snapshot selects the solely owned project, whose running
/// container receives exactly one ordinary stop operation and stops.
#[tokio::test]
async fn offboarding_stops_solely_owned_resources_once() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let result = std::panic::AssertUnwindSafe(offboarded(&f))
            .catch_unwind()
            .await;
        // After success the resource is deleted already; this only cleans failed runs.
        let namespace = f.delete_namespace().await;
        let lease = f.release_lease().await;
        outcome(result, namespace.and(lease))
    })
    .await
}
async fn verified_subject(f: &RuntimeFixture, token: &str) -> TestResult<(String, String)> {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}"))?,
    );
    let caller = f.state.identity.callers.authenticate(&headers).await?;
    Ok((caller.issuer.clone(), caller.claims.sub.clone()))
}
async fn offboarded(f: &RuntimeFixture) -> TestResult {
    use resource_service::{
        access_sync::{self, Feed, sole_owned},
        offboard::stop_projects,
    };
    let id = f.create().await?;
    f.ready(id).await?;
    let (issuer, subject) = verified_subject(f, &f.user_a).await?;
    let body = json!({"issuer":issuer,"subject":subject});
    let service = test_support::secret("LABWEAVER_TEST_SANDBOX_SERVICE_TOKEN_FILE")?;
    // A verified service other than the Supervisor, and an end user, are refused.
    let path = "/internal/v1/subjects/offboard";
    let (status, denied) = f.json(&service, "POST", path, None, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let (status, denied) = f.json(&f.user_a, "POST", path, None, body).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{denied}");
    // The Supervisor's real access feed, read with Resource's service identity
    // into this case's copy; sole owners are answered from the copy.
    let identity = &f.state.identity;
    let feed = Feed {
        http: &identity.http,
        tokens: &identity.tokens,
        supervisor: &identity.supervisor,
    };
    let pool = &f.state.store.pool;
    let revision = access_sync::sync(pool, &feed).await?;
    assert!(revision > 0);
    let projects = sole_owned(pool, &issuer, &subject).await?;
    assert_eq!(projects, vec![f.project]);
    let (other_issuer, other) = verified_subject(f, &f.user_b).await?;
    assert!(sole_owned(pool, &other_issuer, &other).await?.is_empty());
    // A repeated pull is incremental and never moves the copy backwards.
    assert!(access_sync::sync(pool, &feed).await? >= revision);
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {service}"))?,
    );
    let actor = f.state.identity.authenticate_service(&headers).await?;
    let first = stop_projects(&f.state.store, &actor, &projects).await?;
    assert_eq!(
        (
            first.projects,
            first.stopped_resources,
            first.cancelled_tasks
        ),
        (1, 1, 0)
    );
    // A repeated call while the stop is pending adds nothing.
    let again = stop_projects(&f.state.store, &actor, &projects).await?;
    assert_eq!((again.projects, again.stopped_resources), (1, 0));
    let stops: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.operations WHERE object_id=$1 AND action='stop'",
    )
    .bind(id)
    .fetch_one(&f.state.store.pool)
    .await?;
    assert_eq!(stops, 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(3);
    while f.state.store.resource(id).await?.status != ResourceStatus::Stopped {
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "Offboarded container did not stop: {}",
                f.diagnostics(id).await
            )
            .into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let after = stop_projects(&f.state.store, &actor, &projects).await?;
    assert_eq!(after.stopped_resources, 0);
    f.cleanup(id).await
}
/// Project purge (retention of a disabled sole owner's project): only the
/// Supervisor service may request it; the worker deletes the running container
/// through an ordinary delete operation and the purge reports success.
#[tokio::test]
async fn project_purge_deletes_every_resource_then_succeeds() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let result = std::panic::AssertUnwindSafe(purged(&f))
            .catch_unwind()
            .await;
        let namespace = f.delete_namespace().await;
        let lease = f.release_lease().await;
        outcome(result, namespace.and(lease))
    })
    .await
}
async fn purged(f: &RuntimeFixture) -> TestResult {
    use contracts::resource::ProjectPurgeStatus;
    use resource_service::purge;
    let id = f.create().await?;
    f.ready(id).await?;
    let service = test_support::secret("LABWEAVER_TEST_SANDBOX_SERVICE_TOKEN_FILE")?;
    let path = format!("/internal/v1/projects/{}/purge", f.project);
    // A verified service other than the Supervisor, and an end user, are refused.
    let (status, denied) = f.json(&service, "POST", &path, None, Value::Null).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let (status, denied) = f.json(&f.user_a, "POST", &path, None, Value::Null).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{denied}");
    let pool = &f.state.store.pool;
    assert_eq!(
        purge::state(pool, f.project).await.err().map(|e| e.status),
        Some(StatusCode::NOT_FOUND)
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {service}"))?,
    );
    let actor = f.state.identity.authenticate_service(&headers).await?;
    purge::start(pool, &actor, f.project).await?;
    purge::advance(&f.state.worker, f.project).await?;
    let first = purge::state(pool, f.project).await?;
    assert_eq!(first.status, ProjectPurgeStatus::Running);
    assert_eq!(first.remaining_resources, 1);
    // Repeated requests reuse the purge and its single delete operation.
    purge::start(pool, &actor, f.project).await?;
    purge::advance(&f.state.worker, f.project).await?;
    assert_eq!(
        purge::state(pool, f.project).await?.operation_id,
        first.operation_id
    );
    let deletes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.operations WHERE object_id=$1 AND action='delete'",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    assert_eq!(deletes, 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_mins(3);
    loop {
        purge::advance(&f.state.worker, f.project).await?;
        let state = purge::state(pool, f.project).await?;
        if state.status == ProjectPurgeStatus::Succeeded {
            assert_eq!(
                (state.remaining_resources, state.remaining_artifacts),
                (0, 0)
            );
            assert!(state.completed_at.is_some());
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("Purge did not finish: {}", f.diagnostics(id).await).into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert_eq!(
        f.state.store.resource(id).await?.status,
        ResourceStatus::Deleted
    );
    Ok(())
}
/// Organization administrators (real Supervisor `access.role = org_admin`) may
/// view and stop a project's resources but never create, change or delete them.
#[tokio::test]
async fn organization_admin_views_and_stops_but_never_mutates() -> TestResult {
    postgres::run(|pool| async move {
        use futures_util::FutureExt;
        let f = Box::pin(RuntimeFixture::new(pool)).await?;
        let result = std::panic::AssertUnwindSafe(organization_admin_access(&f))
            .catch_unwind()
            .await;
        outcome(result, f.release_lease().await)
    })
    .await
}
async fn supervisor_post(
    f: &RuntimeFixture,
    token: &str,
    path: &str,
    body: Value,
) -> TestResult<Value> {
    let identity = &f.state.identity;
    let response = identity
        .http
        .post(identity.supervisor.join(path)?)
        .bearer_auth(token)
        .header("Idempotency-Key", Uuid::now_v7().to_string())
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    assert!(status.is_success(), "Supervisor {path}: {status} {text}");
    Ok(serde_json::from_str(&text)?)
}
async fn organization_admin_access(f: &RuntimeFixture) -> TestResult {
    let admin = test_support::secret("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
    let (issuer, user_b) = verified_subject(f, &f.user_b).await?;
    let organization = supervisor_post(
        f,
        &admin,
        "/api/v1/admin/organizations",
        json!({"parentId":null,"name":"resource-org-admin","kind":"college"}),
    )
    .await?;
    let organization = organization["id"]
        .as_str()
        .ok_or("Organization ID missing")?;
    let project = supervisor_post(
        f,
        &admin,
        "/api/v1/projects",
        json!({"name":"org-admin-access","description":null,"organizationId":organization}),
    )
    .await?;
    let project: Uuid = project["id"]
        .as_str()
        .ok_or("Project ID missing")?
        .parse()?;
    // The resource row only; the project-scoped worker never runs it.
    let body = json!({"projectId":project,"clusterId":f.state.worker.cluster_id,"owner":{"projectId":project,"ownerService":"project","ownerId":project},"kind":"container","spec":f.spec(Value::Null)});
    let (status, accepted) = f
        .json(
            &admin,
            "POST",
            "/api/v1/resources",
            Some("org-create"),
            body.clone(),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let operation: Uuid = accepted["operationId"]
        .as_str()
        .ok_or("Missing operationId")?
        .parse()?;
    let id = f.state.store.operation(operation).await?.resource_id;
    let path = format!("/api/v1/resources/{id}");
    let (status, _) = f.json(&f.user_b, "GET", &path, None, Value::Null).await?;
    assert!(
        matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN),
        "an unrelated user sees the resource: {status}"
    );
    supervisor_post(
        f,
        &admin,
        &format!("/api/v1/admin/organizations/{organization}/admins"),
        json!({"issuer":issuer,"subjectId":user_b}),
    )
    .await?;
    let (status, read) = f.json(&f.user_b, "GET", &path, None, Value::Null).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    let manifest = format!("{path}/manifest");
    let denied = [
        ("POST", "/api/v1/resources".to_owned(), body),
        ("PATCH", path.clone(), json!({"spec":f.spec(Value::Null)})),
        (
            "PUT",
            manifest,
            json!({"manifest":{},"resourceVersion":"1"}),
        ),
        ("POST", format!("{path}/start"), Value::Null),
        ("DELETE", path.clone(), Value::Null),
    ];
    for (method, target, request) in denied {
        let (status, problem) = f
            .json(
                &f.user_b,
                method,
                &target,
                Some(&format!("org-{method}")),
                request,
            )
            .await?;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {target}: {problem}"
        );
    }
    let (status, stopped) = f
        .json(
            &f.user_b,
            "POST",
            &format!("{path}/stop"),
            Some("org-stop"),
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{stopped}");
    Ok(())
}
struct SupervisorFixture {
    http: reqwest::Client,
    callers: CallerTokenVerifier,
    base: url::Url,
    task: tokio_util::task::AbortOnDropHandle<Result<(), http_transport::HttpTransportError>>,
    tls: tempfile::TempDir,
}
async fn start_supervisor(
    config: &resource_service::settings::Config,
    pool: sqlx::PgPool,
) -> TestResult<SupervisorFixture> {
    use std::{os::unix::fs::PermissionsExt, sync::Arc};
    let tls = tempfile::tempdir()?;
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let certificate = tls.path().join("certificate.pem");
    let key = tls.path().join("key.pem");
    std::fs::write(&certificate, certified.cert.pem())?;
    std::fs::write(&key, certified.signing_key.serialize_pem())?;
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    let mut ca = std::fs::read(&config.ca_secret_ref)?;
    ca.extend_from_slice(certified.cert.pem().as_bytes());
    let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = url::Url::parse(&format!(
        "https://localhost:{}/",
        listener.local_addr()?.port()
    ))?;
    let caller_config = ServiceAuthConfig::new(
        &config.issuer,
        "labweaver-api".into(),
        config.allowed_client_ids.clone(),
        BTreeSet::new(),
        config.jwt_algorithms.clone(),
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
    let services = auth::ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-supervisor".into(),
            BTreeSet::from([config.service_client_id.clone()]),
            BTreeSet::from(["invoke".into()]),
            config.jwt_algorithms.clone(),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http.clone(),
    )
    .await?;
    let directory = fixture_directory(&http, &config.issuer).await?;
    let router = supervisor_service::api::router(Arc::new(supervisor_service::api::ApiState {
        store: supervisor_service::store::Store { pool, smtp: false },
        credential_keys: fixture_keys()?,
        directory,
        resource_service_client_id: config.service_client_id.clone(),
        callers: callers.clone(),
        services,
        interactive_clients: config.allowed_client_ids.clone(),
        operation_sources: std::collections::BTreeMap::from([(
            config.service_client_id.clone(),
            "resource".into(),
        )]),
    }));
    let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(http_transport::serve_tls(
        listener,
        router,
        http_transport::load_server_config(&certificate, &key)?,
    )));
    Ok(SupervisorFixture {
        http,
        callers,
        base,
        task,
        tls,
    })
}
async fn runtime_artifacts(f: &RuntimeFixture, id: Uuid, bytes: &[u8]) -> TestResult {
    let (status, published) = f
        .json(
            &f.user_a,
            "POST",
            &format!("/api/v1/resources/{id}/artifacts"),
            Some("publish"),
            json!({"paths":["binary.dat"],"retentionSeconds":30}),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let artifact = published["items"][0]["artifactId"]
        .as_str()
        .ok_or("Artifact ID missing")?;
    let (status, headers, _) = f
        .call(
            &f.user_a,
            "GET",
            &format!("/api/v1/artifacts/{artifact}/download"),
            None,
            &[],
            axum::body::Body::empty(),
        )
        .await?;
    assert_eq!(status, StatusCode::FOUND);
    let location = headers
        .get(http::header::LOCATION)
        .ok_or("Presign Location missing")?
        .to_str()?;
    let downloaded = f.state.identity.http.get(location).send().await?;
    assert!(downloaded.status().is_success());
    assert_eq!(downloaded.bytes().await?.as_ref(), bytes);
    let (status, _) = f
        .json(
            &f.user_b,
            "GET",
            &format!("/api/v1/artifacts/{artifact}"),
            None,
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    tokio::time::sleep(std::time::Duration::from_secs(31)).await;
    let (status, _) = f
        .json(
            &f.user_a,
            "GET",
            &format!("/api/v1/artifacts/{artifact}"),
            None,
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::GONE);
    runtime_artifact_delete(f, artifact).await
}
/// Deletion: a non-member cannot see it; an editor deletes an expired artifact,
/// the same key replays 204, and it is then absent from every read and reference.
async fn runtime_artifact_delete(f: &RuntimeFixture, artifact: &str) -> TestResult {
    let path = format!("/api/v1/artifacts/{artifact}");
    let (status, _) = f
        .json(
            &f.user_b,
            "DELETE",
            &path,
            Some("foreign-delete"),
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for _ in 0..2 {
        let (status, body) = f
            .json(
                &f.user_a,
                "DELETE",
                &path,
                Some("artifact-delete"),
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    let (status, _) = f
        .json(
            &f.user_a,
            "DELETE",
            &path,
            Some("artifact-delete-again"),
            Value::Null,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for read in [path.clone(), format!("{path}/download")] {
        let (status, _) = f.json(&f.user_a, "GET", &read, None, Value::Null).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{read}");
    }
    let (state, version): (String, Option<String>) =
        sqlx::query_as("SELECT state,object_version FROM resource.artifacts WHERE id=$1")
            .bind(artifact.parse::<Uuid>()?)
            .fetch_one(&f.state.store.pool)
            .await?;
    assert_eq!(state, "deleted");
    assert_eq!(version, None);
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource.project_references WHERE object_id=$1")
            .bind(artifact.parse::<Uuid>()?)
            .fetch_one(&f.state.store.pool)
            .await?;
    assert_eq!(
        live, 0,
        "deleted artifact no longer blocks project deletion"
    );
    Ok(())
}

/// The production client set (and its read timeouts) for the test credentials.
async fn test_cluster(
    locator: std::path::PathBuf,
) -> TestResult<resource_service::worker::ClusterClients> {
    let credentials = kube::config::Kubeconfig::read_from(locator)?;
    let connection = kube::Config::from_custom_kubeconfig(
        credentials,
        &kube::config::KubeConfigOptions::default(),
    )
    .await?;
    if connection.accept_invalid_certs {
        return Err("Runtime tests must verify Kubernetes TLS".into());
    }
    Ok(resource_service::worker::ClusterClients::new(connection)?)
}
async fn test_artifact_store(
    config: artifact_store::S3StoreConfig,
    access: std::path::PathBuf,
    secret: std::path::PathBuf,
) -> TestResult<std::sync::Arc<artifact_store::S3ImmutableObjectStore>> {
    Ok(std::sync::Arc::new(
        artifact_store::S3ImmutableObjectStore::new(
            config,
            artifact_store::S3Credential {
                access_key_id: protected(&access)?,
                secret_access_key: protected(&secret)?,
                session_token: None,
            },
        )
        .await?,
    ))
}

async fn test_tokens(
    issuer: &str,
    client_id: String,
    secret: &std::path::Path,
    http: reqwest::Client,
) -> TestResult<auth::ServiceTokenClient> {
    Ok(auth::ServiceTokenClient::discover(
        auth::ServiceTokenClientConfig::new(
            issuer,
            client_id,
            protected(secret)?,
            "labweaver-supervisor".into(),
            BTreeSet::from(["invoke".into()]),
            30,
            TransportSecurityMode::Strict,
        )?,
        http,
    )
    .await?)
}

fn fixture_keys() -> TestResult<auth::KeyRing> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
    Ok(auth::KeyRing::parse(
        "test".into(),
        &format!(
            "test:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        ),
    )?)
}
async fn fixture_directory(
    http: &reqwest::Client,
    issuer: &str,
) -> TestResult<supervisor_service::directory::Directory> {
    Ok(supervisor_service::directory::Directory {
        http: http.clone(),
        tokens: test_support::realm_management_tokens(
            http,
            issuer,
            "LABWEAVER_TEST_DIRECTORY_CLIENT_ID",
            "LABWEAVER_TEST_DIRECTORY_SECRET_FILE",
        )
        .await?,
        admin_base: test_support::var("LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE")?.parse()?,
        issuer: issuer.into(),
    })
}

async fn fixture_resource_verifier(
    config: &mut resource_service::settings::Config,
    http: reqwest::Client,
) -> TestResult<auth::ServiceTokenVerifier> {
    Ok(auth::ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &config.issuer,
            "labweaver-resource".into(),
            std::mem::take(&mut config.allowed_service_client_ids),
            BTreeSet::from(["invoke".into()]),
            std::mem::take(&mut config.jwt_algorithms),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        http,
    )
    .await?)
}
