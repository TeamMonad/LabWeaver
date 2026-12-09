//! Real PostgreSQL atomic acceptance and scoped concurrency. Run only in lw-dev/lw-test.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use persistence::mutation::MutationScope;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;
use workspace_service::{
    Error,
    store::{Actor, Step, Store, accepted},
};
async fn actor() -> support::TestResult<Actor> {
    let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
    let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
    let config = ServiceAuthConfig::new(
        &issuer,
        "labweaver-api".into(),
        std::env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
            .split(',')
            .map(str::to_owned)
            .collect(),
        BTreeSet::new(),
        BTreeSet::from(["RS256".into()]),
        600,
        5,
        TransportSecurityMode::Strict,
    )?;
    let verifier = CallerTokenVerifier::discover(
        &config,
        auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?,
    )
    .await?;
    let token = std::fs::read_to_string(std::env::var("LABWEAVER_TEST_USER_A_TOKEN_FILE")?)?;
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
    value.set_sensitive(true);
    headers.insert(AUTHORIZATION, value);
    let caller = verifier.authenticate(&headers).await?;
    let scope = MutationScope::User {
        issuer: caller.issuer.clone(),
        client_id: caller.client_id().to_owned(),
        subject: caller.claims.sub.clone(),
    };
    Ok(Actor {
        issuer: caller.issuer.clone(),
        subject: caller.claims.sub.clone(),
        client_id: caller.client_id().to_owned(),
        scope,
    })
}
async fn seed(pool: &sqlx::PgPool) -> support::TestResult<(Uuid, Uuid)> {
    let project = Uuid::now_v7();
    let workspace = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'Workspace test',$1)",
    )
    .bind(project)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO workspace.workspaces(id,project_id,cluster_id,name,parameters,status) VALUES($1,$2,$3,'Workspace test','{}','ready')").bind(workspace).bind(project).bind(Uuid::now_v7()).execute(pool).await?;
    Ok((project, workspace))
}
async fn accept(
    store: Store,
    actor: Actor,
    project: Uuid,
    workspace: Uuid,
    key: String,
    body: Value,
) -> Result<Value, Error> {
    let route = "/api/v1/workspaces/{id}/start";
    let (mut tx, replay) = store
        .begin(&actor, &key, "POST", route, &json!({"id":workspace}), &body)
        .await?;
    if let Some(replay) = replay {
        return Ok(replay.body);
    }
    let operation = Store::accept(
        &mut tx,
        &actor,
        workspace,
        Some(project),
        Some(project),
        "start",
        &[],
    )
    .await?;
    let response = accepted(workspace, operation)?;
    Store::receipt(
        &mut tx, &actor, &key, "POST", route, workspace, operation, &response,
    )
    .await?;
    tx.commit().await?;
    Ok(response.body)
}
#[tokio::test]
async fn ten_concurrent_same_scope_requests_accept_one_operation() -> support::TestResult {
    support::run(|pool| async move {
        let actor = actor().await?;
        let (project, workspace) = seed(&pool).await?;
        let store = Store { pool: pool.clone() };
        let key = Uuid::now_v7().to_string();
        let mut tasks = Vec::new();
        for _ in 0..10 {
            tasks.push(tokio::spawn(accept(
                store.clone(),
                actor.clone(),
                project,
                workspace,
                key.clone(),
                json!({}),
            )));
        }
        let mut original = None;
        for task in tasks {
            let response = task.await??;
            if let Some(original) = &original {
                assert_eq!(original, &response);
            } else {
                original = Some(response);
            }
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM workspace.operations WHERE object_id=$1")
                .bind(workspace)
                .fetch_one(&pool)
                .await?;
        assert_eq!(count, 1);
        let error = accept(
            store,
            actor,
            project,
            workspace,
            key,
            json!({"different":true}),
        )
        .await
        .err()
        .ok_or("changed body was accepted")?;
        assert_eq!(error.code, "idempotency_conflict");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn rollback_keeps_neither_operation_nor_incomplete_receipt() -> support::TestResult {
    support::run(|pool| async move {
        let actor = actor().await?;
        let (project, workspace) = seed(&pool).await?;
        let store = Store { pool: pool.clone() };
        let key = Uuid::now_v7().to_string();
        let (mut tx, _) = store
            .begin(
                &actor,
                &key,
                "POST",
                "/api/v1/workspaces/{id}/start",
                &json!({"id":workspace}),
                &Value::Null,
            )
            .await?;
        let operation = Store::accept(
            &mut tx,
            &actor,
            workspace,
            Some(project),
            Some(project),
            "start",
            &[],
        )
        .await?;
        tx.rollback().await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM workspace.operations WHERE operation_id=$1")
                .bind(operation)
                .fetch_one(&pool)
                .await?;
        assert_eq!(count, 0);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM workspace.mutation_receipts WHERE idempotency_key=$1",
        )
        .bind(key)
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 0);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn logical_name_is_reserved_before_external_resource_creation() -> support::TestResult {
    support::run(|pool|async move{let actor=actor().await?;let (project,workspace)=seed(&pool).await?;let step=Step{name:"worker".into(),action:"create".into(),resource_id:None,request:json!({}),before:None};let mut tx=pool.begin().await?;let operation=Store::accept(&mut tx,&actor,workspace,Some(project),Some(project),"add_resource",std::slice::from_ref(&step)).await?;tx.commit().await?;let mut tx=pool.begin().await?;assert!(Store::accept(&mut tx,&actor,workspace,Some(project),Some(project),"add_resource",&[step]).await.is_err());tx.rollback().await?;let stored:Value=sqlx::query_scalar("SELECT scope FROM workspace.operations WHERE operation_id=$1").bind(operation).fetch_one(&pool).await?;assert_eq!(stored,json!(actor.scope));let status:String=sqlx::query_scalar("SELECT status FROM workspace.creation_progress WHERE workspace_id=$1 AND logical_name='worker'").bind(workspace).fetch_one(&pool).await?;assert_eq!(status,"accepted");Ok(())}).await
}
