//! Consumer-level persistence behavior against stage `PostgreSQL`, never Docker.
use contracts::{OperationId, UtcTimestamp, platform::PagePosition};
use persistence::{
    Domain, MigrationCatalog, SchemaStatus, SchemaVerifier, Sha256Digest,
    mutation::{
        MutationDecision, MutationRequest, MutationResponse, MutationScope, complete_mutation,
        decode_position, encode_position, reserve_mutation,
    },
};
use serde_json::json;
use sqlx::PgPool;
use test_support::{TestResult, postgres};
use uuid::Uuid;

fn scope(subject: &str) -> MutationScope {
    MutationScope::User {
        issuer: "https://issuer.example/realms/lw-test".into(),
        client_id: "labweaver-cli".into(),
        subject: subject.into(),
    }
}
async fn receipt(
    pool: &PgPool,
    scope: &MutationScope,
    key: &str,
    digest: Sha256Digest,
) -> TestResult<MutationResponse> {
    let mut tx = pool.begin().await?;
    match reserve_mutation(&mut tx, Domain::Platform, scope, "create", key, digest).await? {
        MutationDecision::Reserved => {
            let id = OperationId::new();
            let object = Uuid::now_v7();
            sqlx::query("INSERT INTO platform.operations(operation_id,actor,client_id,object_id,action,status) VALUES($1,'actor','labweaver-cli',$2,'create','accepted')").bind(id.as_uuid()).bind(object).execute(&mut *tx).await?;
            let response = MutationResponse {
                status: 202,
                body: json!({"operationId":id,"status":"accepted","statusUrl":format!("/api/v1/projects/operations/{id}")}),
            };
            complete_mutation(
                &mut tx,
                Domain::Platform,
                scope,
                "create",
                key,
                object,
                id.as_uuid(),
                &response,
            )
            .await?;
            tx.commit().await?;
            Ok(response)
        }
        MutationDecision::Replay(response) => {
            tx.rollback().await?;
            Ok(response)
        }
        MutationDecision::Conflict => Err("unexpected conflict".into()),
    }
}
#[tokio::test]
async fn scoped_replay_conflict_concurrency_and_retention() -> TestResult {
    postgres::run(|pool| async move {
        let digest = Sha256Digest::of_bytes(b"request");
        let caller = scope("subject-a");
        let first = receipt(&pool, &caller, "same-key", digest).await?;
        assert_eq!(first.status, 202);
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let pool = pool.clone();
            let caller = caller.clone();
            tasks.spawn(async move { receipt(&pool, &caller, "same-key", digest).await });
        }
        while let Some(result) = tasks.join_next().await {
            let replay = result??;
            assert_eq!(replay.status, 202);
            assert_eq!(replay.body, first.body);
        }
        let other = receipt(&pool, &scope("subject-b"), "same-key", digest).await?;
        assert_ne!(other.body, first.body);
        let mut tx = pool.begin().await?;
        assert!(matches!(
            reserve_mutation(
                &mut tx,
                Domain::Platform,
                &caller,
                "create",
                "same-key",
                Sha256Digest::of_bytes(b"changed")
            )
            .await?,
            MutationDecision::Conflict
        ));
        tx.rollback().await?;
        assert!(
            sqlx::query("DELETE FROM platform.mutation_receipts")
                .execute(&pool)
                .await
                .is_err()
        );
        let mut tx = pool.begin().await?;
        assert!(matches!(
            reserve_mutation(
                &mut tx,
                Domain::Platform,
                &caller,
                "create",
                "uncommitted",
                digest
            )
            .await?,
            MutationDecision::Reserved
        ));
        assert!(
            tx.commit().await.is_err(),
            "response-less reservations cannot commit"
        );
        Ok(())
    })
    .await
}
#[tokio::test]
async fn catalog_readiness_and_owner_boundaries() -> TestResult {
    postgres::run(|pool|async move{
        let root=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let catalog=MigrationCatalog::load(&root.join("catalog.yaml"))?;
        for domain in &catalog.domains{
            assert_eq!(SchemaVerifier::classify(&pool,domain).await,SchemaStatus::Ready);
            let owner:String=sqlx::query_scalar("SELECT r.rolname::text FROM pg_namespace n JOIN pg_roles r ON r.oid=n.nspowner WHERE n.nspname=$1").bind(domain.name.schema()).fetch_one(&pool).await?;
            assert_eq!(owner,domain.name.owner_role());
        }
        let cross_write:bool=sqlx::query_scalar("SELECT has_table_privilege('lw_sandbox_runtime','platform.projects','INSERT')").fetch_one(&pool).await?;
        assert!(!cross_write);
        sqlx::query("UPDATE platform.schema_migrations SET sha256=repeat('0',64) WHERE migration_id=1").execute(&pool).await?;
        assert_eq!(SchemaVerifier::classify(&pool,&catalog.domains[0]).await,SchemaStatus::ChecksumMismatch);
        Ok(())
    }).await
}
#[test]
fn cursor_is_only_a_valid_canonical_position() -> TestResult {
    let now = time::OffsetDateTime::now_utc();
    let now = now.replace_nanosecond((now.nanosecond() / 1_000_000) * 1_000_000)?;
    let position = PagePosition {
        created_at: UtcTimestamp::from_utc(now)?,
        id: Uuid::now_v7(),
    };
    let encoded = encode_position(&position)?;
    assert_eq!(decode_position(&encoded)?, position);
    for invalid in ["", "not-json", "e30", "e30=", "../", &format!("{encoded}=")] {
        assert!(decode_position(invalid).is_err());
    }
    assert_eq!(contracts::platform::ListQuery::default().limit()?, 50);
    assert!(
        contracts::platform::ListQuery {
            cursor: None,
            limit: Some(201)
        }
        .limit()
        .is_err()
    );
    Ok(())
}
#[test]
fn digest_uses_jcs_and_all_http_identity_fields() -> TestResult {
    let a = json!({"b":2,"a":1});
    let b = json!({"a":1,"b":2});
    let path = json!({"id":Uuid::now_v7()});
    let request = MutationRequest {
        method: "PUT",
        route_template: "/api/v1/resources/{id}/files",
        path_parameters: &path,
        body: &a,
        byte_sha256: Some(Sha256Digest::of_bytes(b"file")),
    };
    let same = MutationRequest {
        body: &b,
        ..request
    };
    assert_eq!(same.digest()?, request.digest()?);
    let changed = MutationRequest {
        byte_sha256: Some(Sha256Digest::of_bytes(b"changed")),
        ..request
    };
    assert_ne!(changed.digest()?, request.digest()?);
    Ok(())
}
