//! Repository workflow entry point for `LabWeaver`.

use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};

use clap::{Parser, Subcommand};

mod cluster;

#[derive(Debug, Parser)]
#[command(
    name = "cargo xtask",
    version,
    about = "LabWeaver repository workflow runner"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Format,
    Lint,
    Build,
    /// Run the contract verification commands.
    Test,
    #[command(subcommand)]
    Cluster(cluster::ClusterCommand),
    #[command(subcommand)]
    Contracts(ContractsCommand),
}

#[derive(Debug, Subcommand)]
enum ContractsCommand {
    Generate,
    Check,
}

#[derive(Debug)]
enum AppError {
    ExternalCommand {
        role: &'static str,
        code: Option<i32>,
        detail: Option<String>,
    },
    Io {
        role: &'static str,
        detail: String,
    },
    ContractDrift {
        path: String,
    },
}

impl AppError {
    const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::ExternalCommand { .. } => "XTASK_EXTERNAL_COMMAND_FAILED",
            Self::Io { .. } => "XTASK_IO_FAILED",
            Self::ContractDrift { .. } => "LW_CONTRACT_DRIFT",
        }
    }
}

impl Display for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExternalCommand { role, code, detail } => {
                write!(
                    formatter,
                    "{role} failed with process exit code {}",
                    code.map_or_else(|| "unknown".to_owned(), |value| value.to_string())
                )?;
                if let Some(detail) = detail {
                    write!(formatter, ": {detail}")?;
                }
                Ok(())
            }
            Self::Io { role, detail } => write!(formatter, "{role} failed: {detail}"),
            Self::ContractDrift { path } => {
                write!(formatter, "generated contract differs from {path}")
            }
        }
    }
}

impl std::error::Error for AppError {}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[{}] {error}", error.diagnostic_code());
            match error {
                AppError::ExternalCommand {
                    code: Some(code), ..
                } => ExitCode::from(
                    u8::try_from(code)
                        .ok()
                        .filter(|code| *code != 0)
                        .unwrap_or(1),
                ),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the workflow command dispatch is the single public xtask boundary"
)]
fn run(cli: Cli) -> Result<(), AppError> {
    match cli.command {
        Command::Format => run_cargo("format", ["fmt", "--all", "--", "--check"]),
        Command::Lint => run_cargo(
            "lint",
            [
                "clippy",
                "--workspace",
                "--exclude",
                "xtask",
                "--all-targets",
                "--all-features",
                "--",
                "-D",
                "warnings",
            ],
        ),
        Command::Build => run_cargo("build", ["build", "--workspace", "--exclude", "xtask"]),
        Command::Test => contract_test_suite(),
        Command::Cluster(command) => cluster::run(command),
        Command::Contracts(ContractsCommand::Generate) => contracts_generate(),
        Command::Contracts(ContractsCommand::Check) => contracts_check(),
    }
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn contracts_generate() -> Result<(), AppError> {
    write_contract_artifacts(&repository_root())
}

fn contracts_check() -> Result<(), AppError> {
    let root = repository_root();
    require_internal_schema(
        &root.join("schemas/contracts/v1/internal/labweaver-log-v1.schema.json"),
    )?;
    let artifacts = contracts::schema::generate_all().map_err(|error| AppError::Io {
        role: "generate contracts",
        detail: error.to_string(),
    })?;
    let generated_paths = artifacts
        .iter()
        .map(|artifact| artifact.relative_path.as_str())
        .collect::<BTreeSet<_>>();
    for artifact in &artifacts {
        let checked_in =
            fs::read(root.join(&artifact.relative_path)).map_err(|error| AppError::Io {
                role: "read checked-in contract",
                detail: format!("{}: {error}", artifact.relative_path),
            })?;
        if checked_in != artifact.bytes {
            return Err(AppError::ContractDrift {
                path: artifact.relative_path.clone(),
            });
        }
    }
    for generated_root in ["schemas/contracts", "schemas/openapi"] {
        for path in repository_files(&root.join(generated_root))? {
            let relative = path
                .strip_prefix(&root)
                .map_err(|error| AppError::Io {
                    role: "resolve checked-in contract path",
                    detail: error.to_string(),
                })?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if !is_registered_generated_path(relative.as_str(), &generated_paths) {
                return Err(AppError::ContractDrift { path: relative });
            }
        }
    }
    Ok(())
}

fn require_internal_schema(path: &Path) -> Result<(), AppError> {
    if path.is_file() {
        Ok(())
    } else {
        Err(AppError::Io {
            role: "read required telemetry contract",
            detail: format!("{} is missing", path.display()),
        })
    }
}

fn is_registered_generated_path(relative: &str, generated_paths: &BTreeSet<&str>) -> bool {
    relative == "schemas/contracts/v1/internal/labweaver-log-v1.schema.json"
        || generated_paths.contains(relative)
}

fn repository_files(root: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut files = Vec::new();
    let entries = fs::read_dir(root).map_err(|error| AppError::Io {
        role: "read generated contract directory",
        detail: format!("{}: {error}", root.display()),
    })?;
    for entry in entries {
        let path = entry
            .map_err(|error| AppError::Io {
                role: "read generated contract entry",
                detail: error.to_string(),
            })?
            .path();
        if path.is_dir() {
            files.extend(repository_files(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

fn contract_test_suite() -> Result<(), AppError> {
    contracts_check()?;
    run_cargo(
        "contract tests",
        ["test", "-p", "contracts", "--all-targets", "--all-features"],
    )?;
    let status = ProcessCommand::new("pnpm")
        .arg("contracts:check")
        .current_dir(repository_root().join("web"))
        .status()
        .map_err(|error| AppError::ExternalCommand {
            role: "web contract drift check",
            code: None,
            detail: Some(error.to_string()),
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(AppError::ExternalCommand {
            role: "web contract drift check",
            code: status.code(),
            detail: None,
        })
    }
}

fn write_contract_artifacts(root: &Path) -> Result<(), AppError> {
    for artifact in contracts::schema::generate_all().map_err(|error| AppError::Io {
        role: "generate contracts",
        detail: error.to_string(),
    })? {
        let destination = root.join(&artifact.relative_path);
        let parent = destination.parent().ok_or_else(|| AppError::Io {
            role: "resolve contract output",
            detail: artifact.relative_path.clone(),
        })?;
        fs::create_dir_all(parent).map_err(|error| AppError::Io {
            role: "create contract output directory",
            detail: error.to_string(),
        })?;
        fs::write(destination, artifact.bytes).map_err(|error| AppError::Io {
            role: "write contract output",
            detail: error.to_string(),
        })?;
    }
    Ok(())
}

fn run_cargo<const N: usize>(role: &'static str, arguments: [&str; N]) -> Result<(), AppError> {
    let status = ProcessCommand::new("cargo")
        .args(arguments)
        .status()
        .map_err(|error| AppError::ExternalCommand {
            role,
            code: None,
            detail: Some(error.to_string()),
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(AppError::ExternalCommand {
            role,
            code: status.code(),
            detail: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::is_registered_generated_path;
    #[test]
    fn unregistered_internal_contract_is_an_orphan() {
        let registered = std::collections::BTreeSet::new();
        assert!(is_registered_generated_path(
            "schemas/contracts/v1/internal/labweaver-log-v1.schema.json",
            &registered,
        ));
        assert!(!is_registered_generated_path(
            "schemas/contracts/v1/internal/other.schema.json",
            &registered,
        ));
    }
    #[test]
    fn required_telemetry_schema_accepts_existing_file() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("labweaver-log-v1.schema.json");
        std::fs::write(&path, b"{}").map_err(|error| error.to_string())?;
        super::require_internal_schema(&path).map_err(|error| error.to_string())
    }

    #[test]
    fn required_telemetry_schema_rejects_missing_file() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("labweaver-log-v1.schema.json");
        let error = super::require_internal_schema(&path)
            .expect_err("missing telemetry schema must fail closed");
        if !error.to_string().contains("missing") {
            return Err("missing telemetry schema diagnostic is not readable".into());
        }
        Ok(())
    }
}
