//! Controlled migration Job executable. No runtime service applies migrations.
//! `lw-migrate resolve --attempt <id> --reason <text>` retains an audit JSON report
//! in stdout; it uses the same database credentials and Job identity as `apply`.
use persistence::{Domain, MigrationCatalog, MigrationCoordinator, MigrationIdentity};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeMap, path::PathBuf};

const USAGE: &str = "Usage: lw-migrate bootstrap|apply|resolve --attempt <id> --reason <text>";

#[derive(Debug, Eq, PartialEq)]
enum Command {
    Bootstrap,
    Apply,
    Resolve { attempt: String, reason: String },
}

fn parse_command(mut args: impl Iterator<Item = String>) -> Result<Command, &'static str> {
    let command = args.next().ok_or(USAGE)?;
    if command == "bootstrap" || command == "apply" {
        if args.next().is_some() {
            return Err(USAGE);
        }
        return Ok(if command == "bootstrap" {
            Command::Bootstrap
        } else {
            Command::Apply
        });
    }
    if command != "resolve" {
        return Err(USAGE);
    }
    let mut attempt = None;
    let mut reason = None;
    while let Some(flag) = args.next() {
        let target = match flag.as_str() {
            "--attempt" => &mut attempt,
            "--reason" => &mut reason,
            _ => return Err(USAGE),
        };
        if target.is_some() {
            return Err("Resolution arguments must not be repeated");
        }
        let value = args.next().ok_or("Resolution argument requires a value")?;
        if value.trim().is_empty() || value.starts_with("--") {
            return Err("Resolution argument requires a non-empty value");
        }
        *target = Some(value);
    }
    Ok(Command::Resolve {
        attempt: attempt.ok_or("Resolution requires --attempt <id>")?,
        reason: reason.ok_or("Resolution requires --reason <text>")?,
    })
}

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

async fn coordinator_from_env() -> Result<MigrationCoordinator, Box<dyn std::error::Error>> {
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
    Ok(MigrationCoordinator::new(coordinator, domains, identity)?)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let command = parse_command(std::env::args().skip(1))?;
    let root = PathBuf::from(required("LABWEAVER_MIGRATIONS_ROOT")?);
    let catalog = MigrationCatalog::load(&root.join("catalog.yaml"))?;
    match command {
        Command::Bootstrap => {
            let provisioner = connect("LABWEAVER_PROVISIONER_DATABASE_URL").await?;
            MigrationCoordinator::bootstrap(&provisioner, &catalog, &root).await?;
            println!("{{\"status\":\"bootstrapped\"}}");
        }
        Command::Apply => {
            let report = coordinator_from_env().await?.apply(&catalog, &root).await?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::Resolve { attempt, reason } => {
            catalog.verify_files(&root)?;
            let report = coordinator_from_env()
                .await?
                .resolve_failed_attempt(&catalog, &attempt, &reason)
                .await?;
            println!("{}", serde_json::to_string(&report)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Command, parse_command};

    #[test]
    fn accepts_resolution_arguments_in_either_order() {
        for args in [
            [
                "resolve",
                "--attempt",
                "attempt",
                "--reason",
                "Reviewed schemas",
            ],
            [
                "resolve",
                "--reason",
                "Reviewed schemas",
                "--attempt",
                "attempt",
            ],
        ] {
            assert_eq!(
                parse_command(args.into_iter().map(str::to_owned)),
                Ok(Command::Resolve {
                    attempt: "attempt".to_owned(),
                    reason: "Reviewed schemas".to_owned(),
                })
            );
        }
        assert_eq!(
            parse_command(["apply".to_owned()].into_iter()),
            Ok(Command::Apply)
        );
        assert_eq!(
            parse_command(["bootstrap".to_owned()].into_iter()),
            Ok(Command::Bootstrap)
        );
    }

    #[test]
    fn rejects_missing_duplicate_and_unknown_arguments() {
        for args in [
            vec![],
            vec!["unknown"],
            vec!["apply", "extra"],
            vec!["bootstrap", "--attempt", "id"],
            vec!["resolve"],
            vec!["resolve", "--attempt"],
            vec!["resolve", "--attempt", "id"],
            vec!["resolve", "--reason", "reviewed"],
            vec!["resolve", "--attempt", "--reason", "reviewed"],
            vec!["resolve", "--attempt", "id", "--reason", " "],
            vec![
                "resolve",
                "--attempt",
                "id",
                "--reason",
                "reviewed",
                "extra",
            ],
            vec![
                "resolve",
                "--attempt",
                "a",
                "--attempt",
                "b",
                "--reason",
                "reviewed",
            ],
            vec![
                "resolve",
                "--attempt",
                "a",
                "--reason",
                "first",
                "--reason",
                "second",
            ],
        ] {
            assert!(parse_command(args.into_iter().map(str::to_owned)).is_err());
        }
    }
}
