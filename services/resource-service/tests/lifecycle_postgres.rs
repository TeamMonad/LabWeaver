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
async fn verified_actor(token_file: &str) -> TestResult<Actor> {
    let (caller, _) = test_support::verified_caller(token_file).await?;
    let issuer = caller.issuer.clone();
    let subject = caller.claims.sub.clone();
    let client_id = caller.client_id().to_owned();
    Ok(Actor {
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
    })
}

impl Fixture {
    async fn new(pool: &PgPool) -> TestResult<Self> {
        let actor = verified_actor("LABWEAVER_TEST_USER_A_TOKEN_FILE").await?;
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
async fn reservation_decisions_are_scoped_versioned_and_never_recreate_cancelled_holds() -> TestResult {
    use contracts::{experiment::TemplateCourses, resource::CreateReservation};
    use resource_service::requests::{ReservationChange::{Approve, Cancel, Create}, change_reservation};

    postgres::run(|pool| async move {
        let f = Fixture::new(&pool).await?;
        let teacher = &f.actor;
        let admin = verified_actor("LABWEAVER_TEST_ADMIN_TOKEN_FILE").await?;
        assert!(admin.admin && !teacher.admin);
        let course = Uuid::now_v7();
        let other = Uuid::now_v7();
        let template = Uuid::now_v7();
        sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'course',$3),($2,'other',$3)")
            .bind(course).bind(other).bind(f.project).execute(&pool).await?;
        sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
                     VALUES($1,$2,$3,$4,'teacher')")
            .bind(Uuid::now_v7()).bind(course).bind(&teacher.issuer).bind(&teacher.subject)
            .execute(&pool).await?;
        sqlx::query("INSERT INTO workspace.template_versions(id,template_id,name,version,parameters,resources,visibility)
                     VALUES($1,$1,'class','1','{}','[]','platform')")
            .bind(template).execute(&pool).await?;
        let allowed = sqlx::query_scalar::<_, Uuid>(
            "SELECT course_id FROM experiment.course_memberships WHERE issuer=$1 AND subject_id=$2 AND role='teacher'",
        ).bind(&teacher.issuer).bind(&teacher.subject).fetch_all(&pool).await?;
        let teaching = TemplateCourses { readable: allowed.clone(), writable: allowed };
        let all = TemplateCourses { readable: vec![course, other], writable: vec![course, other] };
        let request = CreateReservation {
            course_id: course, weekday_mask: 1, start_time: "08:00:12".into(),
            end_time: "09:00:20".into(), timezone: "Asia/Shanghai".into(),
            template_version_id: template, count: 2, node_group: String::new(),
        };
        let pending = change_reservation(&pool, teacher, &teaching, "create", Create(&request)).await?;
        assert_eq!(pending.status, "pending");
        let id = pending.id;
        let duplicate = change_reservation(&pool, &admin, &all, "duplicate", Create(&request)).await.unwrap_err();
        assert_eq!(duplicate.code, "conflict");
        let approve = Approve { id, revision: pending.revision };
        assert_eq!(change_reservation(&pool, teacher, &teaching, "approve", approve).await.unwrap_err().code, "forbidden");
        let (first, replay) = tokio::try_join!(
            change_reservation(&pool, &admin, &all, "approve", approve),
            change_reservation(&pool, &admin, &all, "approve", approve),
        )?;
        assert_eq!((first.id, first.revision, first.status.as_str()), (id, 2, "approved"));
        assert_eq!(replay.revision, first.revision);
        assert_eq!(first.start_time, "08:00:12");
        let cancel = Cancel { id, revision: first.revision };
        assert_eq!(change_reservation(&pool, teacher, &teaching, "withdraw", cancel).await.unwrap_err().code, "forbidden");
        assert_eq!(change_reservation(&pool, &admin, &all, "stale", Cancel { id, revision: 1 }).await.unwrap_err().code, "conflict");
        let closed = change_reservation(&pool, &admin, &all, "cancel", cancel).await?;
        assert_eq!((closed.status.as_str(), closed.revision), ("cancelled", 3));
        assert_eq!(change_reservation(&pool, &admin, &all, "cancel", cancel).await?.revision, closed.revision);
        assert_eq!(change_reservation(&pool, &admin, &all, "cancel", Cancel { id, revision: 3 }).await.unwrap_err().code, "idempotency_conflict");
        assert_eq!(change_reservation(&pool, teacher, &teaching, "create", Create(&request)).await?.id, id);
        assert_eq!(change_reservation(&pool, &admin, &all, "approve", approve).await?.id, id);
        let history: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,status FROM resource.reservations WHERE course_id=$1")
            .bind(course).fetch_all(&pool).await?;
        assert_eq!(history, vec![(id, "cancelled".to_owned())]);

        let fresh = change_reservation(&pool, teacher, &teaching, "fresh", Create(&request)).await?;
        let withdrawal = Cancel { id: fresh.id, revision: fresh.revision };
        assert_eq!(change_reservation(&pool, teacher, &teaching, "withdraw", withdrawal).await?.status, "cancelled");
        let elsewhere = CreateReservation { course_id: other, ..request };
        let private = change_reservation(&pool, &admin, &all, "direct", Create(&elsewhere)).await?;
        assert_eq!(private.status, "approved");
        let cancel_private = Cancel { id: private.id, revision: private.revision };
        assert_eq!(change_reservation(&pool, teacher, &teaching, "foreign", cancel_private).await.unwrap_err().code, "not_found");
        sqlx::query("UPDATE experiment.courses SET archived_at=now() WHERE id=$1")
            .bind(other).execute(&pool).await?;
        assert_eq!(change_reservation(&pool, &admin, &all, "archive", cancel_private).await.unwrap_err().code, "forbidden");
        Ok(())
    }).await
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
