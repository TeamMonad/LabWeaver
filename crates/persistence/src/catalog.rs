use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use serde::{Deserialize, Serialize};
use crate::Sha256Digest;
use crate::{Domain, PersistenceError};
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogMigration {
    pub id: u64,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Digest>,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogDomain {
    pub name: Domain,
    pub migrations: Vec<CatalogMigration>,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MigrationCatalog {
    pub catalog_version: u32,
    pub tool_version: String,
    pub bootstrap: CatalogMigration,
    pub domains: Vec<CatalogDomain>,
}
impl MigrationCatalog {
    pub fn load(path: &Path) -> Result<Self, PersistenceError> {
        let bytes = fs::read(path).map_err(|error| {
            PersistenceError::Catalog(format!("cannot read {}: {error}", path.display()))
        })?;
        let catalog: Self = serde_yaml::from_slice(&bytes)
            .map_err(|error| PersistenceError::Catalog(error.to_string()))?;
        let root = path.parent().ok_or_else(|| {
            PersistenceError::Catalog("catalog path has no parent directory".to_owned())
        })?;
        catalog.verify_files(root)?;
        Ok(catalog)
    }
    pub fn sha256(&self) -> Result<Sha256Digest, PersistenceError> {
        Sha256Digest::of_canonical(self)
            .map_err(|error| PersistenceError::Catalog(error.to_string()))
    }
    pub fn verify_files(&self, root: &Path) -> Result<(), PersistenceError> {
        self.validate(root)?;
        let registered = std::iter::once(&self.bootstrap)
            .chain(self.domains.iter().flat_map(|domain| &domain.migrations))
            .map(|migration| Path::new(&migration.file))
            .collect();
        Self::reject_unregistered_sql(root, root, &registered)
    }
    pub fn read_verified_sql(
        root: &Path,
        migration: &CatalogMigration,
    ) -> Result<String, PersistenceError> {
        let path = Self::migration_path(root, &migration.file)?;
        let bytes = fs::read(&path).map_err(|error| {
            PersistenceError::Catalog(format!("cannot read {}: {error}", path.display()))
        })?;
        let expected = migration.sha256.as_ref().ok_or_else(|| {
            PersistenceError::Catalog(format!(
                "{} is missing its required SHA-256",
                migration.file
            ))
        })?;
        let observed = Sha256Digest::of_bytes(&bytes);
        if &observed != expected {
            return Err(PersistenceError::IdentityMismatch(format!(
                "{} expected {} but observed {}",
                migration.file, expected, observed
            )));
        }
        let sql = String::from_utf8(bytes).map_err(|error| {
            PersistenceError::Catalog(format!("{} is not UTF-8: {error}", migration.file))
        })?;
        reject_non_transactional_sql(&migration.file, &sql)?;
        Ok(sql)
    }
    pub fn migration_path(root: &Path, file: &str) -> Result<PathBuf, PersistenceError> {
        let relative = Path::new(file);
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || relative.extension().and_then(|value| value.to_str()) != Some("sql")
        {
            return Err(PersistenceError::Catalog(format!(
                "unsafe Migration filename: {file}"
            )));
        }
        Ok(root.join(relative))
    }
    fn validate(&self, root: &Path) -> Result<(), PersistenceError> {
        if self.catalog_version != 1 || self.tool_version != env!("CARGO_PKG_VERSION") {
            return Err(PersistenceError::Catalog(
                "unsupported catalog or tool version".to_owned(),
            ));
        }
        if self.domains.len() != Domain::ALL.len()
            || self.domains.iter().map(|entry| entry.name).ne(Domain::ALL)
        {
            return Err(PersistenceError::Catalog(
                "domain order must be platform, resource, sandbox, workspace, experiment, access"
                    .to_owned(),
            ));
        }
        Self::verify_file(root, &self.bootstrap)?;
        for domain in &self.domains {
            Self::validate_contiguous_ids(domain)?;
            let mut ids = BTreeSet::new();
            let mut files = BTreeSet::new();
            if domain.migrations.is_empty() {
                return Err(PersistenceError::Catalog(format!(
                    "{} has no Migration",
                    domain.name
                )));
            }
            for migration in &domain.migrations {
                if migration.id == 0 || !ids.insert(migration.id) || !files.insert(&migration.file)
                {
                    return Err(PersistenceError::Catalog(format!(
                        "{} Migration IDs and files must be unique and ordered",
                        domain.name
                    )));
                }
                Self::verify_file(root, migration)?;
            }
        }
        Ok(())
    }
    fn validate_contiguous_ids(domain: &CatalogDomain) -> Result<(), PersistenceError> {
        for (index, migration) in domain.migrations.iter().enumerate() {
            let expected = u64::try_from(index + 1).map_err(|_| {
                PersistenceError::Catalog(format!("{} Migration index exceeds u64", domain.name))
            })?;
            if migration.id != expected {
                return Err(PersistenceError::Catalog(format!(
                    "{} Migration IDs must be contiguous starting at 1: expected {}, found {}",
                    domain.name, expected, migration.id
                )));
            }
        }
        Ok(())
    }
    fn reject_unregistered_sql(
        root: &Path,
        directory: &Path,
        registered: &BTreeSet<&Path>,
    ) -> Result<(), PersistenceError> {
        let entries = fs::read_dir(directory)
            .map_err(|error| PersistenceError::Catalog(error.to_string()))?;
        for entry in entries {
            let entry = entry.map_err(|error| PersistenceError::Catalog(error.to_string()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| PersistenceError::Catalog(error.to_string()))?;
            if file_type.is_dir() && path != root.join("legacy") {
                Self::reject_unregistered_sql(root, &path, registered)?;
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("sql") {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| PersistenceError::Catalog(error.to_string()))?;
                if !registered.contains(relative) {
                    return Err(PersistenceError::Catalog(format!(
                        "Migration SQL file is not registered in catalog: {}",
                        relative.display()
                    )));
                }
            }
        }
        Ok(())
    }
    fn verify_file(root: &Path, migration: &CatalogMigration) -> Result<(), PersistenceError> {
        Self::read_verified_sql(root, migration).map(|_| ())
    }
}
fn reject_non_transactional_sql(file: &str, sql: &str) -> Result<(), PersistenceError> {
    let normalized = sql.to_ascii_uppercase();
    for forbidden in [
        "BEGIN;",
        "COMMIT;",
        "ROLLBACK;",
        "CREATE INDEX CONCURRENTLY",
        "DROP INDEX CONCURRENTLY",
        "VACUUM ",
    ] {
        if normalized.contains(forbidden) {
            return Err(PersistenceError::Catalog(format!(
                "{file} contains unsupported non-transactional statement: {forbidden}"
            )));
        }
    }
    Ok(())
}
