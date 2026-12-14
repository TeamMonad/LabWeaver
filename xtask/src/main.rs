
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};
use clap::{Parser, Subcommand};
mod cluster;
mod seed;
#[derive(Debug, Parser)]
#[command(name = "cargo xtask", version, about = "LabWeaver workflow runner")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Debug, Subcommand)]
enum Command {
    Build,
    #[command(subcommand)]
    Cluster(cluster::ClusterCommand),
    #[command(subcommand)]
    Contracts(ContractsCommand),
    /// Publish platform templates or an optional sample course through the portal API.
    #[command(subcommand)]
    Seed(seed::SeedCommand),
}
#[derive(Debug, Subcommand)]
enum ContractsCommand {
    Generate,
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
}
impl AppError {
    const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::ExternalCommand { .. } => "XTASK_EXTERNAL_COMMAND_FAILED",
            Self::Io { .. } => "XTASK_IO_FAILED",
        }
    }
}
impl Display for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExternalCommand { role, code, detail } => {
                write!(
                    formatter,
                    "{role} failed with exit code {}",
                    code.map_or_else(|| "unknown".to_owned(), |v| v.to_string())
                )?;
                if let Some(detail) = detail {
                    write!(formatter, ": {detail}")?;
                }
                Ok(())
            }
            Self::Io { role, detail } => write!(formatter, "{role} failed: {detail}"),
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
                } => ExitCode::from(u8::try_from(code).ok().filter(|c| *c != 0).unwrap_or(1)),
                _ => ExitCode::FAILURE,
            }
        }
    }
}
fn run(cli: Cli) -> Result<(), AppError> {
    match cli.command {
        Command::Build => run_cargo("build", ["build", "--workspace", "--exclude", "xtask"]),
        Command::Cluster(command) => cluster::run(command),
        Command::Seed(command) => seed::run(command),
        Command::Contracts(ContractsCommand::Generate) => {
            write_contract_artifacts(&repository_root())
        }
    }
}
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}
fn write_contract_artifacts(root: &Path) -> Result<(), AppError> {
    for mut artifact in contracts::schema::generate_all().map_err(|error| AppError::Io {
        role: "generate contracts",
        detail: error.to_string(),
    })? {
        if artifact.relative_path.starts_with("schemas/openapi/") {
            let typed: utoipa::openapi::OpenApi =
                serde_json::from_slice(&artifact.bytes).map_err(|error| AppError::Io {
                    role: "validate openapi",
                    detail: error.to_string(),
                })?;
            let mut normalized = serde_json::to_vec_pretty(&typed).map_err(|error| AppError::Io {
                role: "serialize validated openapi",
                detail: error.to_string(),
            })?;
            normalized.push(b'\n');
            artifact.bytes = normalized;
        }
        let destination = root.join(&artifact.relative_path);
        if fs::read(&destination).ok().as_deref() == Some(artifact.bytes.as_slice()) {
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| AppError::Io {
                role: "create contract output directory",
                detail: error.to_string(),
            })?;
        }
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
