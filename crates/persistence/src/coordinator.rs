use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Sha256Digest;
use sha2::{Digest, Sha256};
use sqlx::{Acquire, PgConnection, PgPool, Row};

use crate::{Domain, MigrationCatalog, PersistenceError, SchemaStatus, SchemaVerifier};

/// Runtime identity supplied by immutable Job metadata, not by the checked-in catalog.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MigrationIdentity {
    /// Deployment cluster identity used to derive advisory locks.
    pub cluster_uuid: String,
    /// Release identity.
    pub release_id: String,
    /// Source Git commit.
    pub git_commit: String,
    /// Immutable build or image digest.
    pub build_digest: String,
    /// Migration Job identity.
    pub job_id: String,
    /// Unique execution attempt identity.
    pub attempt_id: String,
}

impl MigrationIdentity {
    /// Validates bounded, printable, non-secret identity fields.
    pub fn validate(&self) -> Result<(), PersistenceError> {
        for (name, value) in [
            ("cluster UUID", &self.cluster_uuid),
            ("release ID", &self.release_id),
            ("Git commit", &self.git_commit),
            ("build digest", &self.build_digest),
            ("Job ID", &self.job_id),
            ("attempt ID", &self.attempt_id),
        ] {
            if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
                return Err(PersistenceError::Configuration(format!(
                    "{name} is empty, oversized, or contains control characters"
                )));
            }
        }
        Ok(())
    }
}

/// Per-domain Migration result included in machine-readable evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomainMigrationReport {
    /// Domain identity.
    pub domain: Domain,
    /// Number of newly applied files.
    pub applied: u64,
    /// Final schema identity status.
    pub status: String,
}

/// Canonical report body. It does not contain its own hash.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MigrationReport {
    /// Report schema version.
    pub schema_version: u32,
    /// Catalog identity.
    pub catalog_sha256: Sha256Digest,
    /// Runtime execution identity.
    pub identity: MigrationIdentity,
    /// Final outcome.
    pub outcome: String,
    /// Ordered domain outcomes.
    pub domains: Vec<DomainMigrationReport>,
    /// Stable diagnostic on failure.
    pub diagnostic: Option<String>,
}

/// Self-verifying report envelope. The hash covers only `report` canonical JSON.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MigrationReportEnvelope {
    /// Canonical report body.
    pub report: MigrationReport,
    /// RFC 8785 canonical hash of `report`.
    pub report_sha256: Sha256Digest,
}

impl MigrationReportEnvelope {
    /// Creates a self-verifying envelope for a completed operation.
    pub fn success(
        catalog_sha256: Sha256Digest,
        identity: MigrationIdentity,
        domains: Vec<DomainMigrationReport>,
    ) -> Result<Self, PersistenceError> {
        Self::new(MigrationReport {
            schema_version: 1,
            catalog_sha256,
            identity,
            outcome: "succeeded".to_owned(),
            domains,
            diagnostic: None,
        })
    }

    /// Creates an evidence envelope for a failed operation.
    pub fn failure(
        catalog_sha256: Sha256Digest,
        identity: MigrationIdentity,
        domains: Vec<DomainMigrationReport>,
        diagnostic: &str,
    ) -> Result<Self, PersistenceError> {
        Self::new(MigrationReport {
            schema_version: 1,
            catalog_sha256,
            identity,
            outcome: "failed".to_owned(),
            domains,
            diagnostic: Some(diagnostic.to_owned()),
        })
    }

    fn new(report: MigrationReport) -> Result<Self, PersistenceError> {
        let report_sha256 = Sha256Digest::of_canonical(&report)
            .map_err(|error| PersistenceError::Report(error.to_string()))?;
        Ok(Self {
            report,
            report_sha256,
        })
    }

    /// Writes stable pretty JSON after recomputing the envelope hash.
    pub fn write(&self, path: &Path) -> Result<(), PersistenceError> {
        let expected = Sha256Digest::of_canonical(&self.report)
            .map_err(|error| PersistenceError::Report(error.to_string()))?;
        if expected != self.report_sha256 {
            return Err(PersistenceError::IdentityMismatch(
                "report envelope hash does not match its body".to_owned(),
            ));
        }
        let parent = path.parent().ok_or_else(|| {
            PersistenceError::Report("report path has no parent directory".to_owned())
        })?;
        fs::create_dir_all(parent).map_err(|error| {
            PersistenceError::Report(format!("cannot create report directory: {error}"))
        })?;
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| PersistenceError::Report(error.to_string()))?;
        bytes.push(b'\n');
        fs::write(path, bytes)
            .map_err(|error| PersistenceError::Report(format!("cannot write report: {error}")))
    }
}

/// Audit record for an explicitly reviewed failed release attempt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolutionReport {
    /// Original failed attempt identity.
    pub attempt_id: String,
    /// Original release identity.
    pub release_id: String,
    /// Original source commit, never replaced with the resolving build.
    pub git_commit: String,
    /// Original immutable build digest.
    pub build_digest: String,
    /// Diagnostic recorded by the failed attempt.
    pub diagnostic: Option<String>,
    /// Operator's explicit review reason.
    pub reason: String,
    /// Resolving migration Job identity.
    pub resolved_by: String,
    /// Observed schema status for every catalog domain.
    pub domain_statuses: BTreeMap<Domain, String>,
}

/// Controlled release coordinator with explicit, identity-isolated pools.
pub struct MigrationCoordinator {
    coordinator: PgPool,
    domains: BTreeMap<Domain, PgPool>,
    identity: MigrationIdentity,
}

impl MigrationCoordinator {
    /// Bootstraps fixed roles and schemas through an explicitly supplied provisioner pool.
    #[expect(
        clippy::disallowed_methods,
        reason = "the acquired connection is fresh, not a nested transaction"
    )]
    pub async fn bootstrap(
        provisioner: &PgPool,
        catalog: &MigrationCatalog,
        catalog_root: &Path,
    ) -> Result<(), PersistenceError> {
        catalog.verify_files(catalog_root)?;
        let sql = MigrationCatalog::read_verified_sql(catalog_root, &catalog.bootstrap)?;
        let mut connection = provisioner.acquire().await?;
        let row = sqlx::query(
            "SELECT rolsuper OR rolcreaterole AS permitted FROM pg_roles WHERE rolname = current_user",
        )
        .fetch_one(&mut *connection)
        .await?;
        if !row.try_get::<bool, _>("permitted")? {
            return Err(PersistenceError::IdentityMismatch(
                "provisioner lacks the required role-creation capability".to_owned(),
            ));
        }
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(&*sql))
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Creates a coordinator only when every domain has one explicit pool.
    pub fn new(
        coordinator: PgPool,
        domains: BTreeMap<Domain, PgPool>,
        identity: MigrationIdentity,
    ) -> Result<Self, PersistenceError> {
        identity.validate()?;
        if domains.len() != Domain::ALL.len()
            || Domain::ALL
                .iter()
                .any(|domain| !domains.contains_key(domain))
        {
            return Err(PersistenceError::Configuration(
                "one explicit Migration pool is required for every domain".to_owned(),
            ));
        }
        Ok(Self {
            coordinator,
            domains,
            identity,
        })
    }

    /// Applies every pending catalog Migration while holding the global release lock.
    pub async fn apply(
        &self,
        catalog: &MigrationCatalog,
        catalog_root: &Path,
    ) -> Result<MigrationReportEnvelope, PersistenceError> {
        catalog.verify_files(catalog_root)?;
        let catalog_hash = catalog.sha256()?;
        let mut coordinator = self.coordinator.acquire().await?;
        require_connection_identity(&mut coordinator, "lw_release_coordinator", "platform_meta")
            .await?;
        let (global_a, global_b) =
            lock_keys(&self.identity.cluster_uuid, "labweaver:migration-release");
        sqlx::query("SELECT pg_advisory_lock($1, $2)")
            .bind(global_a)
            .bind(global_b)
            .execute(&mut *coordinator)
            .await?;
        self.prepare_attempt(&mut coordinator, catalog_hash).await?;

        let mut reports = Vec::new();
        for domain_catalog in &catalog.domains {
            self.set_current_domain(&mut coordinator, domain_catalog.name)
                .await?;
            match self
                .apply_domain(domain_catalog, catalog_root, catalog_hash)
                .await
            {
                Ok(applied) => reports.push(DomainMigrationReport {
                    domain: domain_catalog.name,
                    applied,
                    status: "ready".to_owned(),
                }),
                Err(error) => {
                    let envelope = MigrationReportEnvelope::failure(
                        catalog_hash,
                        self.identity.clone(),
                        reports,
                        error.diagnostic_code(),
                    )?;
                    self.finish_attempt(
                        &mut coordinator,
                        "failed",
                        error.diagnostic_code(),
                        Some(&envelope.report_sha256),
                    )
                    .await?;
                    sqlx::query("SELECT pg_advisory_unlock($1, $2)")
                        .bind(global_a)
                        .bind(global_b)
                        .execute(&mut *coordinator)
                        .await?;
                    return Err(error);
                }
            }
        }
        let envelope =
            MigrationReportEnvelope::success(catalog_hash, self.identity.clone(), reports)?;
        self.finish_attempt(
            &mut coordinator,
            "succeeded",
            "",
            Some(&envelope.report_sha256),
        )
        .await?;
        sqlx::query("SELECT pg_advisory_unlock($1, $2)")
            .bind(global_a)
            .bind(global_b)
            .execute(&mut *coordinator)
            .await?;
        Ok(envelope)
    }

    /// Resolves only the latest unresolved failure after checking every domain.
    ///
    /// This never repairs schemas or rewrites the failed attempt's provenance.
    /// Retain the returned JSON audit record in the migration Job log.
    #[expect(
        clippy::disallowed_methods,
        reason = "the acquired coordinator connection starts a fresh transaction"
    )]
    pub async fn resolve_failed_attempt(
        &self,
        catalog: &MigrationCatalog,
        attempt_id: &str,
        reason: &str,
    ) -> Result<ResolutionReport, PersistenceError> {
        validate_resolution_request(attempt_id, reason)?;
        let mut coordinator = self.coordinator.acquire().await?;
        require_connection_identity(&mut coordinator, "lw_release_coordinator", "platform_meta")
            .await?;
        let mut transaction = coordinator.begin().await?;
        let (global_a, global_b) =
            lock_keys(&self.identity.cluster_uuid, "labweaver:migration-release");
        // Same release lock as apply; transaction scope releases it on every exit.
        sqlx::query("SELECT pg_advisory_xact_lock($1, $2)")
            .bind(global_a)
            .bind(global_b)
            .execute(&mut *transaction)
            .await?;
        let attempt = sqlx::query(
            "SELECT release_id, git_commit, build_digest, diagnostic, state, resolved_at IS NOT NULL AS resolved \
             FROM platform_meta.release_attempts WHERE attempt_id = $1 FOR UPDATE",
        )
        .bind(attempt_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or_else(|| PersistenceError::Configuration("resolution attempt does not exist".to_owned()))?;
        if attempt.try_get::<String, _>("state")? != "failed" {
            return Err(PersistenceError::ReleaseBlocked(
                "resolution requires a failed attempt".to_owned(),
            ));
        }
        if attempt.try_get::<bool, _>("resolved")? {
            return Err(PersistenceError::ReleaseBlocked(
                "attempt is already resolved".to_owned(),
            ));
        }
        let latest: Option<String> = sqlx::query_scalar(
            "SELECT attempt_id FROM platform_meta.release_attempts \
             WHERE state = 'failed' AND resolved_at IS NULL \
             ORDER BY started_at DESC, attempt_id DESC LIMIT 1",
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if latest.as_deref() != Some(attempt_id) {
            return Err(PersistenceError::ReleaseBlocked(
                "only the most recent unresolved failed attempt can be resolved".to_owned(),
            ));
        }
        let domain_statuses = self.resolution_domain_statuses(catalog).await?;
        let report = ResolutionReport {
            attempt_id: attempt_id.to_owned(),
            release_id: attempt.try_get("release_id")?,
            git_commit: attempt.try_get("git_commit")?,
            build_digest: attempt.try_get("build_digest")?,
            diagnostic: attempt.try_get("diagnostic")?,
            reason: reason.to_owned(),
            resolved_by: self.identity.job_id.clone(),
            domain_statuses,
        };
        let updated = sqlx::query(
            "UPDATE platform_meta.release_attempts SET resolved_at = now() \
             WHERE attempt_id = $1 AND state = 'failed' AND resolved_at IS NULL",
        )
        .bind(attempt_id)
        .execute(&mut *transaction)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(PersistenceError::ReleaseBlocked(
                "failed attempt changed before resolution".to_owned(),
            ));
        }
        transaction.commit().await?;
        Ok(report)
    }

    async fn resolution_domain_statuses(
        &self,
        catalog: &MigrationCatalog,
    ) -> Result<BTreeMap<Domain, String>, PersistenceError> {
        let mut statuses = BTreeMap::new();
        let mut refusal = None;
        for domain in &catalog.domains {
            let pool = self.domains.get(&domain.name).ok_or_else(|| {
                PersistenceError::Configuration(format!("missing {} Migration pool", domain.name))
            })?;
            let status = match pool.acquire().await {
                Ok(mut connection) => {
                    require_connection_identity(
                        &mut connection,
                        domain.name.migration_role(),
                        domain.name.schema(),
                    )
                    .await?;
                    SchemaVerifier::classify(&mut *connection, domain).await
                }
                Err(_) => SchemaStatus::Unavailable,
            };
            let status_name = match status {
                SchemaStatus::Ready => "ready",
                SchemaStatus::Behind => "behind",
                SchemaStatus::Missing => "missing",
                _ => {
                    let diagnostic = status.diagnostic_code().unwrap_or("DB_SCHEMA_UNKNOWN");
                    refusal.get_or_insert_with(|| {
                        PersistenceError::ReleaseBlocked(format!("{}: {diagnostic}", domain.name))
                    });
                    diagnostic
                }
            };
            statuses.insert(domain.name, status_name.to_owned());
        }
        if let Some(error) = refusal {
            return Err(error);
        }
        Ok(statuses)
    }

    async fn prepare_attempt(
        &self,
        connection: &mut PgConnection,
        catalog_hash: Sha256Digest,
    ) -> Result<(), PersistenceError> {
        sqlx::query(
            "UPDATE platform_meta.release_attempts SET state = 'failed', finished_at = now(), \
             diagnostic = 'DB_MIGRATION_ABANDONED_ATTEMPT' WHERE state = 'running' AND attempt_id <> $1",
        )
        .bind(&self.identity.attempt_id)
        .execute(&mut *connection)
        .await?;
        let blocked = sqlx::query(
            "SELECT release_id, catalog_sha256, git_commit, build_digest FROM platform_meta.release_attempts \
             WHERE state = 'failed' AND resolved_at IS NULL ORDER BY started_at DESC LIMIT 1",
        )
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(row) = blocked {
            let same = row.try_get::<String, _>("release_id")? == self.identity.release_id
                && row.try_get::<String, _>("catalog_sha256")? == catalog_hash.to_string()
                && row.try_get::<String, _>("git_commit")? == self.identity.git_commit
                && row.try_get::<String, _>("build_digest")? == self.identity.build_digest;
            if !same {
                return Err(PersistenceError::ReleaseBlocked(
                    "an unresolved failed attempt has a different release identity".to_owned(),
                ));
            }
        }
        let existing = sqlx::query(
            "SELECT attempt_id FROM platform_meta.release_attempts WHERE attempt_id = $1 FOR UPDATE",
        ).bind(&self.identity.attempt_id).fetch_optional(&mut *connection).await?;
        if existing.is_some() {
            return Err(PersistenceError::AttemptReused);
        }
        let inserted = sqlx::query(
            "INSERT INTO platform_meta.release_attempts \
             (attempt_id, release_id, catalog_sha256, git_commit, build_digest, job_id, state) \
             VALUES ($1, $2, $3, $4, $5, $6, 'running')",
        )
        .bind(&self.identity.attempt_id)
        .bind(&self.identity.release_id)
        .bind(catalog_hash.to_string())
        .bind(&self.identity.git_commit)
        .bind(&self.identity.build_digest)
        .bind(&self.identity.job_id)
        .execute(&mut *connection)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(PersistenceError::AttemptReused);
        }
        Ok(())
    }

    async fn set_current_domain(
        &self,
        connection: &mut PgConnection,
        domain: Domain,
    ) -> Result<(), PersistenceError> {
        let updated = sqlx::query(
            "UPDATE platform_meta.release_attempts SET current_domain = $2 \
             WHERE attempt_id = $1 AND state = 'running'",
        )
        .bind(&self.identity.attempt_id)
        .bind(domain.to_string())
        .execute(connection)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(PersistenceError::AttemptReused);
        }
        Ok(())
    }

    async fn finish_attempt(
        &self,
        connection: &mut PgConnection,
        state: &str,
        diagnostic: &str,
        report_sha256: Option<&Sha256Digest>,
    ) -> Result<(), PersistenceError> {
        let updated = sqlx::query(
            "UPDATE platform_meta.release_attempts SET state = $2, finished_at = now(), diagnostic = NULLIF($3, ''), report_sha256 = $4 \
             WHERE attempt_id = $1 AND state = 'running'",
        )
        .bind(&self.identity.attempt_id)
        .bind(state)
        .bind(diagnostic)
        .bind(report_sha256.map(ToString::to_string))
        .execute(&mut *connection)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(PersistenceError::AttemptReused);
        }
        Ok(())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the acquired connection is fresh, not a nested transaction"
    )]
    async fn apply_domain(
        &self,
        catalog: &crate::CatalogDomain,
        root: &Path,
        catalog_hash: Sha256Digest,
    ) -> Result<u64, PersistenceError> {
        let pool = self.domains.get(&catalog.name).ok_or_else(|| {
            PersistenceError::Configuration(format!("missing {} Migration pool", catalog.name))
        })?;
        let mut connection = pool.acquire().await?;
        require_connection_identity(
            &mut connection,
            catalog.name.migration_role(),
            catalog.name.schema(),
        )
        .await?;
        let (lock_a, lock_b) = lock_keys(
            &self.identity.cluster_uuid,
            &format!("labweaver:migration-domain:{}", catalog.name),
        );
        sqlx::query("SELECT pg_advisory_lock($1, $2)")
            .bind(lock_a)
            .bind(lock_b)
            .execute(&mut *connection)
            .await?;
        let status = SchemaVerifier::classify(&mut *connection, catalog).await;
        if !matches!(status, SchemaStatus::Ready | SchemaStatus::Behind) {
            return Err(PersistenceError::IdentityMismatch(
                status
                    .diagnostic_code()
                    .unwrap_or("DB_SCHEMA_UNKNOWN")
                    .to_owned(),
            ));
        }
        let count_query = format!(
            "SELECT count(*)::bigint AS count FROM {}.schema_migrations",
            catalog.name.schema()
        );
        let applied_count: i64 = sqlx::query(sqlx::AssertSqlSafe(&*count_query))
            .fetch_one(&mut *connection)
            .await?
            .try_get("count")?;
        let start = usize::try_from(applied_count).map_err(|_| {
            PersistenceError::IdentityMismatch("negative Migration history count".to_owned())
        })?;
        let mut applied = 0_u64;
        for migration in catalog.migrations.iter().skip(start) {
            let sql = MigrationCatalog::read_verified_sql(root, migration)?;
            let mut transaction = connection.begin().await?;
            let set_role = format!("SET LOCAL ROLE {}", catalog.name.owner_role());
            sqlx::query(sqlx::AssertSqlSafe(&*set_role))
                .execute(&mut *transaction)
                .await?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(&*sql))
                .execute(&mut *transaction)
                .await?;
            sqlx::query("RESET ROLE").execute(&mut *transaction).await?;
            let history = format!(
                "INSERT INTO {}.schema_migrations \
                 (migration_id, filename, sha256, outcome, executor_identity, release_id, catalog_sha256) \
                 VALUES ($1, $2, $3, 'applied', $4, $5, $6)",
                catalog.name.schema()
            );
            let migration_id = i64::try_from(migration.id)
                .map_err(|_| PersistenceError::Catalog("Migration ID exceeds BIGINT".to_owned()))?;
            let observed_sha256 = migration.sha256.as_ref().map_or_else(
                || {
                    let path =
                        MigrationCatalog::migration_path(root, &migration.file).and_then(|p| {
                            std::fs::read(p).map_err(|e| PersistenceError::Catalog(e.to_string()))
                        });
                    path.map(|bytes| Sha256Digest::of_bytes(&bytes).to_string())
                },
                |h| Ok(h.to_string()),
            )?;
            sqlx::query(sqlx::AssertSqlSafe(&*history))
                .bind(migration_id)
                .bind(&migration.file)
                .bind(observed_sha256)
                .bind(&self.identity.job_id)
                .bind(&self.identity.release_id)
                .bind(catalog_hash.to_string())
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            applied = applied.saturating_add(1);
        }
        sqlx::query("SELECT pg_advisory_unlock($1, $2)")
            .bind(lock_a)
            .bind(lock_b)
            .execute(&mut *connection)
            .await?;
        Ok(applied)
    }
}

async fn require_connection_identity(
    connection: &mut PgConnection,
    expected: &str,
    schema: &str,
) -> Result<(), PersistenceError> {
    let observed: String = sqlx::query("SELECT current_user::text AS current_user")
        .fetch_one(&mut *connection)
        .await?
        .try_get("current_user")?;
    if observed != expected {
        return Err(PersistenceError::IdentityMismatch(format!(
            "expected database role {expected}, observed {observed}"
        )));
    }
    let observed_path: String = sqlx::query("SHOW search_path")
        .fetch_one(&mut *connection)
        .await?
        .try_get("search_path")?;
    let expected_path = format!("{schema}, pg_catalog");
    if observed_path.replace(' ', "") != expected_path.replace(' ', "") {
        return Err(PersistenceError::IdentityMismatch(format!(
            "expected search_path {expected_path}, observed {observed_path}"
        )));
    }
    Ok(())
}

fn validate_resolution_request(attempt_id: &str, reason: &str) -> Result<(), PersistenceError> {
    if attempt_id.is_empty()
        || attempt_id.trim() != attempt_id
        || attempt_id.len() > 256
        || attempt_id.chars().any(char::is_control)
    {
        return Err(PersistenceError::Configuration(
            "resolution attempt ID must be non-empty, trimmed, printable and at most 256 bytes"
                .to_owned(),
        ));
    }
    if reason.is_empty() || reason.trim() != reason || reason.chars().count() > 500 {
        return Err(PersistenceError::Configuration(
            "resolution reason must be non-empty, trimmed and at most 500 characters".to_owned(),
        ));
    }
    Ok(())
}

fn lock_keys(cluster_uuid: &str, purpose: &str) -> (i32, i32) {
    let mut digest = Sha256::new();
    digest.update(cluster_uuid.as_bytes());
    digest.update(purpose.as_bytes());
    let bytes = digest.finalize();
    (
        i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
    )
}

#[cfg(test)]
mod tests {
    use super::{MigrationIdentity, MigrationReport, MigrationReportEnvelope};
    use crate::{Sha256Digest, Sha256Error};

    #[test]
    fn resolution_request_validation() -> Result<(), crate::PersistenceError> {
        super::validate_resolution_request("attempt", "Reviewed schema state")?;
        super::validate_resolution_request("attempt", &"界".repeat(500))?;
        for reason in ["", " ", " leading", "trailing ", &"x".repeat(501)] {
            assert!(matches!(
                super::validate_resolution_request("attempt", reason),
                Err(crate::PersistenceError::Configuration(_))
            ));
        }
        for attempt in [
            "",
            " ",
            " leading",
            "trailing ",
            "bad\nidentity",
            &"x".repeat(257),
        ] {
            assert!(matches!(
                super::validate_resolution_request(attempt, "reviewed"),
                Err(crate::PersistenceError::Configuration(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn report_hash_excludes_the_envelope() -> Result<(), Box<dyn std::error::Error>> {
        let report = MigrationReport {
            schema_version: 1,
            catalog_sha256: "00".repeat(32).parse::<Sha256Digest>()?,
            identity: MigrationIdentity {
                cluster_uuid: "cluster".to_owned(),
                release_id: "release".to_owned(),
                git_commit: "commit".to_owned(),
                build_digest: "sha256:build".to_owned(),
                job_id: "job".to_owned(),
                attempt_id: "attempt".to_owned(),
            },
            outcome: "succeeded".to_owned(),
            domains: Vec::new(),
            diagnostic: None,
        };
        let envelope = MigrationReportEnvelope::new(report)?;
        assert_eq!(
            envelope.report_sha256,
            Sha256Digest::of_canonical(&envelope.report).map_err(|error: Sha256Error| error)?
        );
        Ok(())
    }
}
