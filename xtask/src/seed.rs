use crate::{AppError, cluster::Stage, repository_root};
use clap::{Args, Subcommand, ValueEnum};
use std::process::Command;
use uuid::Uuid;

const AUTH: &str = "Set LABWEAVER_BOOTSTRAP_VARS to the protected site file, LABWEAVER_BASE_URL to the exact stage HTTPS portal, and LABWEAVER_SEED_TOKEN_FILE to a private (0600) file outside the repository containing the platform administrator's portal PAT. No passwords or tokens on the command line.";

#[derive(Debug, Args)]
pub(crate) struct Options {
    #[arg(long, value_enum)]
    stage: Stage,
    /// Check installed content and prerequisites without publishing anything.
    #[arg(long)]
    check: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SeedCommand {
    /// Publish reusable Workspace templates, without starting any resources.
    #[command(after_help = AUTH)]
    Builtin {
        #[command(flatten)]
        options: Options,
        /// Opt in to ordinary VM templates only after verifying this public Ubuntu 24.04 disk
        /// boots via BIOS/cloud-init and supports SSH and virtiofs. No VM disk is auto-selected.
        #[arg(long)]
        vm_image: Option<Uuid>,
        /// Confirm real V100 passthrough and guest driver operation on the chosen V100 disk
        /// in this group. Uses --vm-image unless a separate --v100-image is provided.
        #[arg(long, requires = "vm_image")]
        verified_v100_group: Option<String>,
        /// Public, tested Ubuntu disk with a matching V100 driver. Only the GPU template uses it.
        #[arg(long, requires = "verified_v100_group")]
        v100_image: Option<Uuid>,
        /// Only reserve the three-node template ID for this approved teaching disk (64 lowercase hex digits).
        #[arg(long, conflicts_with = "vm_image")]
        routing_image_sha256: Option<String>,
    },
    /// Publish C/C++ and available xv6 samples, or only the approved routing exercise.
    #[command(after_help = AUTH)]
    Samples {
        #[command(flatten)]
        options: Options,
        /// Existing organization course with its own approved hidden payer and funded course pool.
        /// Requires the protected routingSample grant. Never changes quotas or enrollment.
        #[arg(long)]
        routing_course: Option<Uuid>,
    },
}

pub(crate) fn run(command: SeedCommand) -> Result<(), AppError> {
    let mut process = Command::new("python3");
    process
        .current_dir(repository_root())
        .args(["-I", "-B", "deploy/cluster_seed.py"]);
    let options = match command {
        SeedCommand::Builtin {
            options,
            vm_image,
            verified_v100_group,
            v100_image,
            routing_image_sha256,
        } => {
            process.arg("builtin");
            if let Some(image) = vm_image {
                process.arg("--vm-image").arg(image.to_string());
            }
            if let Some(group) = verified_v100_group {
                process.arg("--verified-v100-group").arg(group);
            }
            if let Some(image) = v100_image {
                process.arg("--v100-image").arg(image.to_string());
            }
            if let Some(digest) = routing_image_sha256 {
                process.arg("--routing-image-sha256").arg(digest);
            }
            options
        }
        SeedCommand::Samples { options, routing_course } => {
            process.arg("samples");
            if let Some(course) = routing_course {
                process.arg("--routing-course").arg(course.to_string());
            }
            options
        }
    };
    let stage = options
        .stage
        .to_possible_value()
        .expect("all stages are CLI values");
    process.args(["--stage", stage.get_name()]);
    if options.check {
        process.arg("--check");
    }
    let status = process.status().map_err(|error| AppError::Io {
        role: "start Python seed client",
        detail: error.to_string(),
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(AppError::ExternalCommand {
            role: "seed",
            code: status.code(),
            detail: None,
        })
    }
}
