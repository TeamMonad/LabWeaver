//! Exercise operation projection transitions against a disposable migrated database.
use auth::KeyRing;
use contracts::{
    OperationId, UtcTimestamp,
    platform::{OperationStatus, UserOperationEvent},
};
use persistence::mutation::MutationScope;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeSet, time::Duration};
use supervisor_service::{identity::Actor, store::Store};
use test_support::{TestResult, postgres};
use tokio::task::JoinSet;
use uuid::Uuid;

fn event(
    source: &str,
    action: &str,
    status: OperationStatus,
    operation: OperationId,
    created_at: UtcTimestamp,
) -> UserOperationEvent {
    UserOperationEvent {
        source_service: source.into(),
        source_operation_id: operation,
        project_id: None,
        actor: "learner".into(),
        actor_issuer: "issuer".into(),
        client_id: "labweaver-web".into(),
        object_id: Uuid::now_v7(),
        action: action.into(),
        status,
        created_at,
    }
}

async fn stored_status(pool: &PgPool, operation: OperationId) -> TestResult<String> {
    Ok(
        sqlx::query_scalar("SELECT status FROM platform.user_operations WHERE source_operation_id=$1")
            .bind(operation.as_uuid())
            .fetch_one(pool)
            .await?,
    )
}

async fn conflict(store: &Store, event: &UserOperationEvent) -> TestResult<()> {
    let error = store
        .project_user_operation(event)
        .await
        .expect_err("transition must be rejected");
    assert_eq!(error.status, http::StatusCode::CONFLICT, "{error}");
    assert_eq!(error.code, "conflict", "{error}");
    Ok(())
}

#[tokio::test]
async fn stale_intermediates_do_not_regress_failed_and_only_real_retries_finalize() -> TestResult {
    postgres::run(|pool| async move {
        let store = Store {
            pool: pool.clone(),
            smtp: false,
        };
        let created_at = UtcTimestamp::from_utc(
            time::OffsetDateTime::from_unix_timestamp(1_700_000_000)?.replace_nanosecond(0)?,
        )?;

        // Resource retry keeps the operation ID and creation time. A delayed
        // accepted/running event is acknowledged without overwriting failed.
        let operation = OperationId::new();
        let mut retried = event(
            "resource",
            "stop",
            OperationStatus::Failed,
            operation,
            created_at,
        );
        store.project_user_operation(&retried).await?;
        assert_eq!(stored_status(&pool, operation).await?, "failed");
        for stale in [OperationStatus::Accepted, OperationStatus::Running] {
            retried.status = stale;
            store.project_user_operation(&retried).await?;
            assert_eq!(stored_status(&pool, operation).await?, "failed");
        }
        retried.status = OperationStatus::Succeeded;
        store.project_user_operation(&retried).await?;
        assert_eq!(stored_status(&pool, operation).await?, "succeeded");
        // A late failure cannot downgrade a completed retry.
        let late = UserOperationEvent {
            status: OperationStatus::Failed,
            ..retried.clone()
        };
        conflict(&store, &late).await?;
        assert_eq!(stored_status(&pool, operation).await?, "succeeded");

        // Workspace retries project only their final state, including cancel.
        let workspace = OperationId::new();
        let mut ws = event(
            "workspace",
            "create",
            OperationStatus::Failed,
            workspace,
            created_at,
        );
        store.project_user_operation(&ws).await?;
        ws.status = OperationStatus::Succeeded;
        store.project_user_operation(&ws).await?;
        assert_eq!(stored_status(&pool, workspace).await?, "succeeded");

        let workspace_cancel = OperationId::new();
        let mut ws_cancel = event(
            "workspace",
            "create",
            OperationStatus::Failed,
            workspace_cancel,
            created_at,
        );
        store.project_user_operation(&ws_cancel).await?;
        ws_cancel.status = OperationStatus::Cancelled;
        store.project_user_operation(&ws_cancel).await?;
        assert_eq!(stored_status(&pool, workspace_cancel).await?, "cancelled");

        // Sources/actions without same-ID retry semantics cannot finalize failed.
        for (source, action) in [
            ("resource", "fileWrite"),
            ("resource", "cancelOperation"),
            ("workspace", "publish_template"),
            ("experiment", "experimentCreateAssignment"),
            ("sandbox", "deleteSandbox"),
        ] {
            let operation = OperationId::new();
            let mut forged = event(
                source,
                action,
                OperationStatus::Failed,
                operation,
                created_at,
            );
            store.project_user_operation(&forged).await?;
            forged.status = OperationStatus::Accepted;
            store.project_user_operation(&forged).await?;
            assert_eq!(stored_status(&pool, operation).await?, "failed");
            forged.status = OperationStatus::Succeeded;
            conflict(&store, &forged).await?;
            assert_eq!(stored_status(&pool, operation).await?, "failed");
        }

        // Identity and timestamp checks still prevent cross-identity/source forgery.
        let guarded = OperationId::new();
        let original = event(
            "resource",
            "start",
            OperationStatus::Failed,
            guarded,
            created_at,
        );
        store.project_user_operation(&original).await?;
        let mut other_actor = original.clone();
        other_actor.actor = "other".into();
        other_actor.status = OperationStatus::Succeeded;
        conflict(&store, &other_actor).await?;
        let mut other_time = original.clone();
        other_time.created_at = UtcTimestamp::from_utc(
            original.created_at.get() + time::Duration::seconds(1),
        )?;
        other_time.status = OperationStatus::Succeeded;
        conflict(&store, &other_time).await?;
        let mut other_source = original.clone();
        other_source.source_service = "workspace".into();
        other_source.status = OperationStatus::Succeeded;
        conflict(&store, &other_source).await?;
        assert_eq!(stored_status(&pool, guarded).await?, "failed");
        let source: String = sqlx::query_scalar(
            "SELECT source_service FROM platform.user_operations WHERE source_operation_id=$1",
        )
        .bind(guarded.as_uuid())
        .fetch_one(&pool)
        .await?;
        assert_eq!(source, "resource");
        Ok(())
    })
    .await
}

fn actor(issuer: &str, subject: &str, admin: bool) -> Actor {
    Actor {
        issuer: issuer.into(),
        subject: subject.into(),
        client_id: "labweaver-web".into(),
        admin,
        teacher: false,
        scope: MutationScope::User {
            issuer: issuer.into(),
            client_id: "labweaver-web".into(),
            subject: subject.into(),
        },
        consumer_id: None,
        tenant: None,
        mapped_project: None,
        service: None,
    }
}

#[tokio::test]
async fn get_operation_does_not_borrow_a_second_pool_connection() -> TestResult {
    postgres::run(|pool| async move {
        let project = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'Pool Project',$1)",
        )
        .bind(project)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,'issuer','member','editor')",
        )
        .bind(Uuid::now_v7())
        .bind(project)
        .execute(&pool)
        .await?;
        let mut operations = Vec::new();
        for _ in 0..8 {
            let operation = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO platform.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,result,sync_pending) VALUES($1,$2,'member','issuer','labweaver-web',$3,'createProject','succeeded',$4,false)",
            )
            .bind(operation)
            .bind(project)
            .bind(Uuid::now_v7())
            .bind(serde_json::json!({"ok": true}))
            .execute(&pool)
            .await?;
            operations.push(operation);
        }

        // Eight simultaneous reads against a two-connection pool: holding the
        // transaction while borrowing a second pooled connection starves here.
        let limited = PgPoolOptions::new()
            .max_connections(2)
            .min_connections(2)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with((*pool.connect_options()).clone())
            .await?;
        let store = Store {
            pool: limited.clone(),
            smtp: false,
        };
        let member = actor("issuer", "member", false);
        let keys = KeyRing::parse(
            "test".into(),
            "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
        )?;
        let mut tasks = JoinSet::new();
        for operation in &operations {
            let store = store.clone();
            let member = member.clone();
            let keys = keys.clone();
            let operation = *operation;
            tasks.spawn(async move { store.get_operation(&member, operation, &keys).await });
        }
        let mut returned = BTreeSet::new();
        while let Some(joined) = tasks.join_next().await {
            let operation = joined
                .map_err(|error| format!("get_operation task failed: {error}"))??;
            assert_eq!(operation.status, OperationStatus::Succeeded);
            returned.insert(operation.operation_id.as_uuid().to_string());
        }
        assert_eq!(
            returned,
            operations.iter().map(Uuid::to_string).collect::<BTreeSet<_>>()
        );

        // Authorization semantics remain: a non-member cannot read a project
        // operation, and project-less operations remain admin-only.
        let outsider = actor("issuer", "outsider", false);
        let denied = match store.get_operation(&outsider, operations[0], &keys).await {
            Ok(_) => return Err("non-member read must be rejected".into()),
            Err(error) => error,
        };
        assert_eq!(denied.status, http::StatusCode::NOT_FOUND);
        let admin_only = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO platform.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,result,sync_pending) VALUES($1,NULL,'member','issuer','labweaver-web',$2,'resolveExternal','succeeded',$3,false)",
        )
        .bind(admin_only)
        .bind(Uuid::now_v7())
        .bind(serde_json::json!({"ok": true}))
        .execute(&store.pool)
        .await?;
        let denied = match store.get_operation(&member, admin_only, &keys).await {
            Ok(_) => return Err("non-admin project-less read must be rejected".into()),
            Err(error) => error,
        };
        assert_eq!(denied.status, http::StatusCode::FORBIDDEN);
        let admin = actor("issuer", "admin", true);
        store.get_operation(&admin, admin_only, &keys).await?;

        limited.close().await;
        Ok(())
    })
    .await
}
