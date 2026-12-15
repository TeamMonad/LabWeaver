//! Exercise operation projection transitions against a disposable migrated database.
use contracts::{
    OperationId, UtcTimestamp,
    platform::{OperationStatus, UserOperationEvent},
};
use sqlx::PgPool;
use supervisor_service::store::Store;
use test_support::{TestResult, postgres};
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
