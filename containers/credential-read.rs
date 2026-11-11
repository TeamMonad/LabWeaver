//! Operator-only reader for a completed Supervisor credential receipt in its private mount.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;

fn read_receipt() -> io::Result<()> {
    let argument = std::env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("receipt path required"))?;
    let root = Path::new("/var/lib/labweaver/supervisor-credentials").canonicalize()?;
    let path = Path::new(&argument).canonicalize()?;
    if path == root || !path.starts_with(&root) {
        return Err(io::Error::other("receipt outside private directory"));
    }
    // Linux O_NOFOLLOW. The parent directory is private to this service UID.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(0o400000)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.len() > 16_384
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.uid() != fs::metadata("/proc/self")?.uid()
    {
        return Err(io::Error::other(
            "receipt ownership, permissions or size invalid",
        ));
    }
    let mut out = io::stdout().lock();
    io::copy(&mut file, &mut out)?;
    out.flush()
}

fn main() -> ExitCode {
    if read_receipt().is_ok() {
        ExitCode::SUCCESS
    } else {
        eprintln!("private credential receipt unavailable");
        ExitCode::FAILURE
    }
}
