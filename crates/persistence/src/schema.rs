use std::fmt::{Display, Formatter};
use std::str::FromStr;
use serde::{Deserialize, Serialize};
use crate::Sha256Digest;
use sqlx::{Executor, Postgres, Row};
use crate::{CatalogDomain, PersistenceError};
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Access,
    Resource,
    Platform,
    Sandbox,
    Workspace,
    Experiment,
}
impl Domain {
    pub const ALL: [Self; 6] = [
        Self::Platform,
        Self::Resource,
        Self::Sandbox,
        Self::Workspace,
        Self::Experiment,
        Self::Access,
    ];
    #[must_use]
    pub const fn schema(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Resource => "resource",
            Self::Platform => "platform",
            Self::Sandbox => "sandbox",
            Self::Workspace => "workspace",
            Self::Experiment => "experiment",
        }
    }
    #[must_use]
    pub const fn migration_role(self) -> &'static str {
        match self {
            Self::Access => "lw_access_migration",
            Self::Resource => "lw_resource_migration",
            Self::Platform => "lw_platform_migration",
            Self::Sandbox => "lw_sandbox_migration",
            Self::Workspace => "lw_workspace_migration",
            Self::Experiment => "lw_experiment_migration",
        }
    }
    #[must_use]
    pub const fn owner_role(self) -> &'static str {
        match self {
            Self::Access => "lw_access_owner",
            Self::Resource => "lw_resource_owner",
            Self::Platform => "lw_platform_owner",
            Self::Sandbox => "lw_sandbox_owner",
            Self::Workspace => "lw_workspace_owner",
            Self::Experiment => "lw_experiment_owner",
        }
    }
    #[must_use]
    pub const fn runtime_role(self) -> &'static str {
        match self {
            Self::Access => "lw_access_runtime",
            Self::Resource => "lw_resource_runtime",
            Self::Platform => "lw_platform_runtime",
            Self::Sandbox => "lw_sandbox_runtime",
            Self::Workspace => "lw_workspace_runtime",
            Self::Experiment => "lw_experiment_runtime",
        }
    }
}
impl Display for Domain {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.schema())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaStatus {
    Ready,
    Missing,
    Unknown,
    Ahead,
    Behind,
    Incomplete,
    ChecksumMismatch,
    Unavailable,
}
impl SchemaStatus {
    #[must_use]
    pub const fn diagnostic_code(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::Missing => Some("DB_SCHEMA_MISSING"),
            Self::Unknown => Some("DB_SCHEMA_UNKNOWN"),
            Self::Ahead => Some("DB_SCHEMA_AHEAD"),
            Self::Behind => Some("DB_SCHEMA_BEHIND"),
            Self::Incomplete => Some("DB_SCHEMA_INCOMPLETE"),
            Self::ChecksumMismatch => Some("DB_SCHEMA_CHECKSUM_MISMATCH"),
            Self::Unavailable => Some("DB_SCHEMA_UNAVAILABLE"),
        }
    }
}
pub struct SchemaVerifier;
impl SchemaVerifier {
    pub async fn classify<'e, E>(executor: E, expected: &CatalogDomain) -> SchemaStatus
    where
        E: Executor<'e, Database = Postgres>,
    {
        let query = format!(
            "SELECT migration_id, sha256, outcome FROM {}.schema_migrations ORDER BY migration_id",
            expected.name.schema()
        );
        let rows = match sqlx::query(sqlx::AssertSqlSafe(&*query))
            .fetch_all(executor)
            .await
        {
            Ok(rows) => rows,
            Err(error) if is_missing_schema(&error) => return SchemaStatus::Missing,
            Err(_) => return SchemaStatus::Unavailable,
        };
        if rows.len() > expected.migrations.len() {
            return SchemaStatus::Ahead;
        }
        for (index, row) in rows.iter().enumerate() {
            let Ok(id) = row.try_get::<i64, _>("migration_id") else {
                return SchemaStatus::Unknown;
            };
            let Ok(hash) = row.try_get::<String, _>("sha256") else {
                return SchemaStatus::Unknown;
            };
            let Ok(outcome) = row.try_get::<String, _>("outcome") else {
                return SchemaStatus::Unknown;
            };
            let Some(migration) = expected.migrations.get(index) else {
                return SchemaStatus::Ahead;
            };
            if u64::try_from(id).ok() != Some(migration.id) {
                return if id > i64::try_from(migration.id).unwrap_or(i64::MAX) {
                    SchemaStatus::Ahead
                } else {
                    SchemaStatus::Unknown
                };
            }
            if let Some(expected) = &migration.sha256
                && Sha256Digest::from_str(&hash).ok().as_ref() != Some(expected)
            {
                return SchemaStatus::ChecksumMismatch;
            }
            if outcome != "applied" {
                return SchemaStatus::Incomplete;
            }
        }
        if rows.len() < expected.migrations.len() {
            SchemaStatus::Behind
        } else {
            SchemaStatus::Ready
        }
    }
    pub async fn require_ready<'e, E>(
        executor: E,
        expected: &CatalogDomain,
    ) -> Result<(), PersistenceError>
    where
        E: Executor<'e, Database = Postgres>,
    {
        let status = Self::classify(executor, expected).await;
        if status == SchemaStatus::Ready {
            Ok(())
        } else {
            Err(PersistenceError::IdentityMismatch(
                status
                    .diagnostic_code()
                    .unwrap_or("DB_SCHEMA_UNKNOWN")
                    .to_owned(),
            ))
        }
    }
}
fn is_missing_schema(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == "42P01" || code == "3F000")
}
