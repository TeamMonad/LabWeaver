use crate::TestResult;
use futures_util::FutureExt;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{future::Future, panic::AssertUnwindSafe, str::FromStr};
use uuid::Uuid;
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
#[must_use]
pub fn is_loopback_url(database_url: &str) -> bool {
    url::Url::parse(database_url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]"))
}
pub async fn run_local<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let url = crate::var("LABWEAVER_LOCAL_DATABASE_URL")?;
    let allow_remote = std::env::var("LABWEAVER_LOCAL_DATABASE_ALLOW_REMOTE").as_deref() == Ok("1");
    if !allow_remote && !is_loopback_url(&url) {
        return Err(
            "LABWEAVER_LOCAL_DATABASE_URL must target a loopback host unless LABWEAVER_LOCAL_DATABASE_ALLOW_REMOTE=1"
                .into(),
        );
    }
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let name = format!("lw_local_{}", Uuid::now_v7().simple());
    let create = format!("CREATE DATABASE {name}");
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
            let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
            let _ = sqlx::query(sqlx::AssertSqlSafe(&*drop))
                .execute(&admin)
                .await;
            return Err(error.into());
        }
    };
    let result = AssertUnwindSafe(test(pool.clone())).catch_unwind().await;
    pool.close().await;
    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
    sqlx::query(sqlx::AssertSqlSafe(&*drop))
        .execute(&admin)
        .await?;
    admin.close().await;
    match result {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
#[cfg(test)]
mod tests {
    use super::is_loopback_url;
    #[test]
    fn loopback_guard_accepts_local_hosts_and_rejects_remote_hosts() {
        assert!(is_loopback_url(
            "postgres://postgres:postgres@127.0.0.1:5432/postgres"
        ));
        assert!(is_loopback_url("postgres://localhost/postgres"));
        assert!(is_loopback_url("postgres://[::1]:5432/postgres"));
        assert!(!is_loopback_url(
            "postgres://user:pass@10.0.0.5:5432/lw_dev"
        ));
        assert!(!is_loopback_url("not-a-url"));
    }
}
