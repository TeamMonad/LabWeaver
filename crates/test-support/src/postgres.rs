//! Real stage `PostgreSQL` cases cloned from the migrated, data-free test template.
use crate::TestResult;
use futures_util::FutureExt;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{future::Future, panic::AssertUnwindSafe, str::FromStr};
use uuid::Uuid;

/// Runs `test` against a private database created from `lw_test_template`
/// (`LABWEAVER_TEST_DATABASE_URL`, `LABWEAVER_TEST_DATABASE_TEMPLATE`) and drops it
/// afterwards, also when the test panics.
pub async fn run<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let url = crate::var("LABWEAVER_TEST_DATABASE_URL")?;
    let template = crate::var("LABWEAVER_TEST_DATABASE_TEMPLATE")?;
    if template != "lw_test_template" {
        return Err(
            "Tests require the isolated data-free lw_test_template, never a business database"
                .into(),
        );
    }
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let name = format!("lw_case_{}", Uuid::now_v7().simple());
    let create = format!("CREATE DATABASE {name} TEMPLATE lw_test_template");
    sqlx::query(sqlx::AssertSqlSafe(&*create))
        .execute(&admin)
        .await?;
    let options = PgConnectOptions::from_str(&url)?.database(&name);
    let pool = match PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
    {
        Ok(pool) => pool,
        Err(error) => {
            let drop = format!("DROP DATABASE {name}");
            sqlx::query(sqlx::AssertSqlSafe(&*drop))
                .execute(&admin)
                .await?;
            return Err(error.into());
        }
    };
    let result = AssertUnwindSafe(test(pool.clone())).catch_unwind().await;
    pool.close().await;
    let drop = format!("DROP DATABASE {name}");
    sqlx::query(sqlx::AssertSqlSafe(&*drop))
        .execute(&admin)
        .await?;
    admin.close().await;
    match result {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
