
mod catalog;
mod coordinator;
mod cursor;
pub use cursor::{CursorError, decode_cursor, encode_cursor};
pub mod http;
pub use http::{
    EmptyMutation, HttpError, MutationJson, idempotency_key, if_match, problem_details_fallback,
    revision,
};
pub mod mutation;
mod schema;
mod sha256;
pub mod wake;
pub use sha256::{Sha256Digest, Sha256Error, cursor_key_id};
pub use catalog::{CatalogDomain, CatalogMigration, MigrationCatalog};
pub use coordinator::{
    DomainMigrationReport, MigrationCoordinator, MigrationIdentity, MigrationReport,
    MigrationReportEnvelope, ResolutionReport,
};
pub use schema::{Domain, SchemaStatus, SchemaVerifier};
#[derive(Debug, thiserror::Error)]
pub enum PersistenceError {
    #[error("migration catalog is invalid: {0}")]
    Catalog(String),
    #[error("migration configuration is invalid: {0}")]
    Configuration(String),
    #[error("migration identity mismatch: {0}")]
    IdentityMismatch(String),
    #[error("migration attempt ID was reused")]
    AttemptReused,
    #[error("migration release is blocked: {0}")]
    ReleaseBlocked(String),
    #[error("database operation failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration report failed: {0}")]
    Report(String),
}
impl PersistenceError {
    #[must_use]
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::Catalog(_) => "DB_MIGRATION_CATALOG_INVALID",
            Self::Configuration(_) => "DB_MIGRATION_CONFIGURATION_INVALID",
            Self::IdentityMismatch(_) => "DB_MIGRATION_IDENTITY_MISMATCH",
            Self::AttemptReused => "DB_MIGRATION_ATTEMPT_REUSED",
            Self::ReleaseBlocked(_) => "DB_MIGRATION_RELEASE_BLOCKED",
            Self::Database(_) => "DB_MIGRATION_DATABASE_FAILED",
            Self::Report(_) => "DB_MIGRATION_REPORT_FAILED",
        }
    }
}
