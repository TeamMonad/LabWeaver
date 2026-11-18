//! Cluster-only: egress policy deletion against Sandbox profile references, on a private
//! migrated stage `PostgreSQL` database (`sandbox.egress_policy_references`).
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use http::StatusCode;
use serde_json::json;
use sqlx::PgPool;
use support::TestResult;
use uuid::Uuid;

async fn policy(pool: &PgPool, name: &str) -> TestResult {
    sqlx::query("INSERT INTO resource.egress_policies(name,mode,tcp_ports,description) VALUES($1,'none','{}','egress reference case')")
        .bind(name)
        .execute(pool)
        .await?;
    Ok(())
}
async fn revision(pool: &PgPool, profile: &str, revision: i64, policy: &str) -> TestResult {
    let snapshot =
        json!({"name":profile,"revision":revision,"imageId":Uuid::now_v7(),"egressPolicy":policy});
    if revision == 1 {
        sqlx::query(
            "INSERT INTO sandbox.profiles(name,current_revision,enabled,id) VALUES($1,1,true,$2)",
        )
        .bind(profile)
        .bind(Uuid::now_v7())
        .execute(pool)
        .await?;
    }
    sqlx::query("INSERT INTO sandbox.profile_versions(name,revision,snapshot) VALUES($1,$2,$3)")
        .bind(profile)
        .bind(revision)
        .bind(snapshot)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE sandbox.profiles SET current_revision=$2 WHERE name=$1")
        .bind(profile)
        .bind(revision)
        .execute(pool)
        .await?;
    Ok(())
}
async fn exists(pool: &PgPool, name: &str) -> TestResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.egress_policies WHERE name=$1)")
            .bind(name)
            .fetch_one(pool)
            .await?,
    )
}

/// Only the current revision of a profile that is not deleted blocks deletion, and
/// Resource's runtime role can read the cross-domain view.
#[tokio::test]
async fn profile_referenced_policy_is_in_use_until_unreferenced() -> TestResult {
    support::run(|pool| async move {
        let readable: bool = sqlx::query_scalar("SELECT has_schema_privilege('lw_resource_runtime','sandbox','USAGE') AND has_table_privilege('lw_resource_runtime','sandbox.egress_policy_references','SELECT')")
            .fetch_one(&pool)
            .await?;
        assert!(readable);
        policy(&pool, "lab-current").await?;
        revision(&pool, "ref-current", 1, "lab-current").await?;
        let error = resource_service::egress::delete(&pool, "lab-current")
            .await
            .err()
            .ok_or("expected policy_in_use")?;
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "policy_in_use");
        assert_eq!(
            error
                .violations
                .iter()
                .map(|v| (v.field.as_str(), v.message.as_str()))
                .collect::<Vec<_>>(),
            vec![("sandboxProfile", "ref-current")]
        );
        assert!(exists(&pool, "lab-current").await?);
        // A newer revision that names another policy releases the old one.
        revision(&pool, "ref-current", 2, "offline").await?;
        resource_service::egress::delete(&pool, "lab-current").await?;
        assert!(!exists(&pool, "lab-current").await?);
        // A soft-deleted profile no longer references its policy.
        policy(&pool, "lab-deleted").await?;
        revision(&pool, "ref-deleted", 1, "lab-deleted").await?;
        assert!(
            resource_service::egress::delete(&pool, "lab-deleted")
                .await
                .is_err()
        );
        sqlx::query("UPDATE sandbox.profiles SET deleted_at=now(),enabled=false WHERE name=$1")
            .bind("ref-deleted")
            .execute(&pool)
            .await?;
        resource_service::egress::delete(&pool, "lab-deleted").await?;
        assert!(!exists(&pool, "lab-deleted").await?);
        Ok(())
    })
    .await
}
