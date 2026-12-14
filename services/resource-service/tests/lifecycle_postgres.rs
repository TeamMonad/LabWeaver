use contracts::resource::{OwnerService, ResourceKind};
use resource_service::{
    Error,
    identity::Actor,
    store::{Accepted, Store},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use test_support::{TestResult, postgres};
use uuid::Uuid;

const BLOCK: &str = "172.30.0.0/26";

mod course_quota;

struct Fixture {
    store: Store,
    actor: Actor,
    project: Uuid,
    cluster: Uuid,
}
impl Fixture {
    async fn new(pool: &PgPool) -> TestResult<Self> {
        let (caller, _) = test_support::verified_caller("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
        let issuer = caller.issuer.clone();
        let subject = caller.claims.sub.clone();
        let client_id = caller.client_id().to_owned();
        let actor = Actor {
            issuer: issuer.clone(),
            subject: subject.clone(),
            client_id: client_id.clone(),
            admin: caller.platform_admin(),
            scope: persistence::mutation::MutationScope::User { issuer, client_id, subject },
            service: None,
            mapped_project: None,
            caller: Some(caller),
            delegation: http::HeaderMap::new(),
            continuation: None,
        };
        let project = Uuid::now_v7();
        let cluster = Uuid::now_v7();
        sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'session lifecycle',$1)")
            .bind(project).execute(pool).await?;
        sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,$2,'https://api.invalid','credential','ca','https://access.invalid')")
            .bind(cluster).bind(cluster.to_string()).execute(pool).await?;
        Ok(Self { store: Store { pool: pool.clone() }, actor, project, cluster })
    }
    async fn accept(&self, id: Uuid, owner: OwnerService, kind: ResourceKind) -> Result<Accepted, Error> {
        let owner_id = if owner == OwnerService::Project { self.project } else { id };
        let body = json!({
            "projectId": self.project, "clusterId": self.cluster, "kind": kind, "spec": {},
            "owner": {"projectId": self.project, "ownerService": owner, "ownerId": owner_id},
        });
        self.store.accept_with_secret(
            &self.actor, &id.to_string(), "POST", "/api/v1/resources", &json!({}), &body,
            id, self.project, "create", &json!({"create":body,"billingProjectId":self.project}),
            202, Value::Null, None, Some(BLOCK),
        ).await
    }
    async fn delete(&self, id: Uuid, key: &str) -> Result<Accepted, Error> {
        self.store.accept(
            &self.actor, key, "DELETE", "/api/v1/resources/{id}", &json!({"id":id}), &Value::Null,
            id, self.project, "delete", &json!({"cancelReason":"session_deleted"}), 202, Value::Null,
        ).await
    }
}

#[tokio::test]
async fn artifact_backup_pages_only_contain_current_bound_publications() -> TestResult {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use contracts::resource::ListQuery;
    use resource_service::secret::SecretKeys;
    postgres::run(|pool| async move {
        let f = Fixture::new(&pool).await?;
        let material = format!("test:{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let ring = auth::KeyRing::parse("test".into(), &material)?;
        let keys = SecretKeys::new(ring, rand::random());
        let container = Uuid::now_v7();
        let task = Uuid::now_v7();
        f.accept(container, OwnerService::Project, ResourceKind::Container).await?;
        f.accept(task, OwnerService::Project, ResourceKind::Task).await?;
        let mut visible = Vec::new();
        for (source, key, state, version, lifetime, eligible) in [
            (container, "resources/{id}".to_owned(), "ready", Some("v1"), 3600, true),
            (task, format!("resources/tasks/{}/0", task.simple()), "ready", Some("v2"), 3600, true),
            (container, "resources/{id}".into(), "ready", Some("v3"), 3600, true),
            (container, "resources/{id}".into(), "ready", Some("v1"), -1, false),
            (container, "resources/{id}".into(), "deleted", Some("v1"), 3600, false),
            (container, "resources/{id}".into(), "staging", Some("v1"), 3600, false),
            (container, "resources/{id}".into(), "ready", None, 3600, false),
            (container, "resources/{id}".into(), "ready", Some(" "), 3600, false),
            (container, "resources/staging/{id}".into(), "ready", Some("v1"), 3600, false),
            (container, "resources/images/{id}".into(), "ready", Some("v1"), 3600, false),
            (task, format!("resources/tasks/{}/1", container.simple()), "ready", Some("v1"), 3600, false),
            (task, format!("resources/tasks/{}/../0", task.simple()), "ready", Some("v1"), 3600, false),
        ] {
            let id = Uuid::now_v7();
            let key = key.replace("{id}", &id.to_string());
            sqlx::query(
                "INSERT INTO resource.artifacts
                 (id,project_id,source_resource_id,name,media_type,size,sha256,object_key,expires_at,state,object_version)
                 VALUES ($1,$2,$3,'private filename','text/plain',42,repeat('a',64),$4,
                         now()+$5::integer*interval '1 second',$6,$7)",
            )
            .bind(id).bind(f.project).bind(source).bind(&key).bind(lifetime).bind(state).bind(version)
            .execute(&pool).await?;
            let lookup = f.store.backup_artifact("resources/", f.project, id).await;
            if eligible {
                visible.push(id);
                let record = lookup?;
                assert_eq!(record.key, key);
                assert_eq!(record.version, version.unwrap());
                assert_eq!(record.size, 42);
                let wrong = f.store.backup_artifact("resources/", Uuid::now_v7(), id).await.unwrap_err();
                assert_eq!(wrong.status, http::StatusCode::NOT_FOUND);
            } else {
                assert_eq!(lookup.unwrap_err().status, http::StatusCode::NOT_FOUND);
            }
        }
        visible.sort_unstable_by(|a, b| b.cmp(a));
        let mut query = ListQuery { limit: Some(1), cursor: None };
        for id in visible {
            let page = f.store.backup_artifacts("resources/", &keys, &query).await?;
            assert_eq!(page.items.len(), 1);
            assert_eq!(page.items[0].artifact_id, id);
            query.cursor = page.next_cursor;
        }
        assert!(query.cursor.is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn sessions_bypass_full_machine_subnet_and_machine_retries_keep_the_address() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(&pool).await?;
        let machine = Uuid::now_v7();
        let first = f.accept(machine, OwnerService::Project, ResourceKind::Container).await?;
        let address = || sqlx::query_scalar::<_, String>("SELECT host(ip) FROM resource.access_addresses WHERE resource_id=$1")
            .bind(machine).fetch_one(&pool);
        let original = address().await?;
        assert_eq!(original, "172.30.0.34");
        for n in 0..28 {
            let owner = if n % 2 == 0 { OwnerService::Workspace } else { OwnerService::Experiment };
            f.accept(Uuid::now_v7(), owner, ResourceKind::Vm).await?;
        }
        let full = f.accept(Uuid::now_v7(), OwnerService::Project, ResourceKind::Container)
            .await.err().ok_or("30th machine should not fit in a /27")?;
        assert_eq!(full.code, "access_subnet_full");
        f.accept(Uuid::now_v7(), OwnerService::Project, ResourceKind::Task).await?;
        for result in futures_util::future::join_all((0..32).map(|_| {
            f.accept(Uuid::now_v7(), OwnerService::Sandbox, ResourceKind::Container)
        })).await {
            result?;
        }
        let reservations: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.access_addresses WHERE project_id=$1")
            .bind(f.project).fetch_one(&pool).await?;
        assert_eq!(reservations, 29);
        sqlx::query("UPDATE resource.operations SET status='failed' WHERE operation_id=$1")
            .bind(first.operation_id).execute(&pool).await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='failed' WHERE resource_id=$1")
            .bind(machine).execute(&pool).await?;
        f.store.retry(&f.actor, "retry", first.operation_id, Some(BLOCK)).await?;
        assert_eq!(address().await?, original);
        Ok(())
    }).await
}

#[tokio::test]
async fn only_verified_assignment_machines_wait_and_cancel_the_original_operation() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(&pool).await?;
        let course = Uuid::now_v7();
        let assignment = Uuid::now_v7();
        let workspace = Uuid::now_v7();
        sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id,concurrency_cap) VALUES($1,'classroom',$2,0)")
            .bind(course).bind(f.project).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.labs(id,project_id,course_id,title) VALUES($1,$2,$1,'lab')")
            .bind(course).bind(f.project).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$2,1,'{}')")
            .bind(assignment).bind(course).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,cluster_id,billing_project_id) VALUES($1,$1,$2,$3,$2)")
            .bind(assignment).bind(f.project).bind(f.cluster).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,client_id,object_id,action,status)
                     VALUES($1,$2,$3,$4,$1,'experimentCreateAssignment','running')")
            .bind(assignment).bind(f.project).bind(&f.actor.subject).bind(&f.actor.client_id).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'workspace',$1,'{}')")
            .bind(assignment).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace.workspaces(id,project_id,cluster_id,name,parameters,status,origin_operation_id)
                     VALUES($1,$2,$3,'assignment','{}','creating',$4),($5,$2,$3,'personal',jsonb_build_object('courseId',$5::uuid),'creating',NULL)")
            .bind(workspace).bind(f.project).bind(f.cluster).bind(assignment).bind(course).execute(&pool).await?;
        let accepted = f.accept(workspace, OwnerService::Workspace, ResourceKind::Container).await?;
        let replay = f.accept(workspace, OwnerService::Workspace, ResourceKind::Container).await?;
        assert_eq!(accepted.operation_id, replay.operation_id);
        let waiting = f.store.operation(accepted.operation_id).await?;
        assert_eq!(waiting.diagnostic_code.as_deref(), Some("course_pool_full"));
        let personal = f.accept(course, OwnerService::Workspace, ResourceKind::Vm).await?;
        let claimed = f.store.claim_operations(f.cluster, Some(f.project), "leader").await?;
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].try_get::<Uuid,_>("operation_id")?, personal.operation_id);
        f.delete(workspace, "cancel-waiting").await?;
        assert_eq!(f.store.operation(accepted.operation_id).await?.status,
            contracts::resource::OperationStatus::Cancelled);
        let queued: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM resource.start_queue WHERE resource_id=$1)")
            .bind(workspace).fetch_one(&pool).await?;
        assert!(!queued);
        Ok(())
    }).await
}

#[tokio::test]
async fn pending_batch_cannot_starve_a_later_delete_or_fork_it_under_contention() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(&pool).await?;
        for _ in 0..40 {
            f.accept(Uuid::now_v7(), OwnerService::Sandbox, ResourceKind::Container).await?;
        }
        let id = Uuid::now_v7();
        f.accept(id, OwnerService::Sandbox, ResourceKind::Container).await?;
        let (a, b) = tokio::try_join!(f.delete(id, "delete-a"), f.delete(id, "delete-b"))?;
        assert_eq!(a.operation_id, b.operation_id);
        sqlx::query("UPDATE resource.operations SET updated_at=now()-CASE WHEN action='delete' THEN interval '1 minute' ELSE interval '2 minutes' END")
            .execute(&pool).await?;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2 {
            for row in f.store.claim_operations(f.cluster, Some(f.project), "leader").await? {
                assert!(row.try_get::<bool, _>("session_work")?);
                let operation: Uuid = row.try_get("operation_id")?;
                if row.try_get::<Uuid, _>("object_id")? == id {
                    assert_eq!(operation, a.operation_id, "cancelled create must not be reclaimed");
                }
                seen.insert(operation);
            }
        }
        assert!(seen.contains(&a.operation_id));
        assert_eq!(seen.len(), 41, "Pending work must rotate across the entire backlog");
        assert!(f.store.claim_operations(f.cluster, Some(f.project), "other").await?.is_empty());
        Ok(())
    }).await
}
