//! Controlled migration Job executable. No runtime service applies migrations.
use persistence::{Domain, MigrationCatalog, MigrationCoordinator, MigrationIdentity};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeMap, path::PathBuf};
fn required(name: &str) -> Result<String, Box<dyn std::error::Error>> {
    Ok(std::env::var(name)
        .map_err(|_| format!("Required environment variable {name} is absent"))?)
}
async fn connect(name: &str) -> Result<PgPool, Box<dyn std::error::Error>> {
    // Connection strings are credentials; never include them in diagnostics.
    PgPoolOptions::new()
        .max_connections(1)
        .connect(&required(name)?)
        .await
        .map_err(|_| format!("Database connection for {name} failed").into())
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(required("LABWEAVER_MIGRATIONS_ROOT")?);
    let catalog = MigrationCatalog::load(&root.join("catalog.yaml"))?;
    match std::env::args().nth(1).as_deref() {
        Some("bootstrap") => {
            let provisioner = connect("LABWEAVER_PROVISIONER_DATABASE_URL").await?;
            MigrationCoordinator::bootstrap(&provisioner, &catalog, &root).await?;
            println!("{{\"status\":\"bootstrapped\"}}");
        }
        Some("apply") => {
            let coordinator = connect("LABWEAVER_COORDINATOR_DATABASE_URL").await?;
            let mut domains = BTreeMap::new();
            for domain in Domain::ALL {
                let name = format!(
                    "LABWEAVER_{}_MIGRATION_DATABASE_URL",
                    domain.schema().to_ascii_uppercase()
                );
                domains.insert(domain, connect(&name).await?);
            }
            let identity = MigrationIdentity {
                cluster_uuid: required("LABWEAVER_CLUSTER_UID")?,
                release_id: required("LABWEAVER_RELEASE_ID")?,
                git_commit: required("LABWEAVER_GIT_COMMIT")?,
                build_digest: required("LABWEAVER_BUILD_DIGEST")?,
                job_id: required("LABWEAVER_JOB_ID")?,
                attempt_id: required("LABWEAVER_ATTEMPT_ID")?,
            };
            let report = MigrationCoordinator::new(coordinator, domains, identity)?
                .apply(&catalog, &root)
                .await?;
            println!("{}", serde_json::to_string(&report)?);
        }
        _ => return Err("Usage: lw-migrate bootstrap|apply".into()),
    }
    Ok(())
}
