mod export;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use task_io::oci::Rejected;
use task_io::{Completion, Download, Error, Receipt, Transfer, Upload};
use tokio::io::AsyncReadExt;
const MAX_VIRTUAL_SIZE: u64 = 2 << 40;
fn invalid() -> Error {
    std::io::Error::other("invalid task-io invocation or protocol failure").into()
}
async fn manifest<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, Error> {
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes).await?;
    if bytes.len() > 1_048_576 {
        return Err(invalid());
    }
    Ok(serde_json::from_slice(&bytes)?)
}
async fn report(receipts: &[Receipt]) -> Result<(), Error> {
    let encoded = serde_json::to_vec(receipts)?;
    if encoded.len() > 4000 {
        return Err(invalid());
    }
    tokio::fs::write("/dev/termination-log", &encoded).await?;
    println!("{}", String::from_utf8(encoded)?);
    Ok(())
}
async fn disk_receipt(path: &Path, virtual_size: u64) -> Result<Receipt, Error> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        size += u64::try_from(count)?;
    }
    Ok(Receipt {
        path: "disk.img".into(),
        size,
        sha256: format!("{:x}", hash.finalize()),
        virtual_size: Some(virtual_size),
    })
}
fn disk_header(header: &[u8], format: &str) -> Result<(), Error> {
    let be32 = |at: usize| {
        header
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let be64 = |at: usize| {
        header
            .get(at..at + 8)
            .map(|b| u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    };
    let qcow2 = header.starts_with(b"QFI\xfb");
    match format {
        "qcow2" => {
            let version = be32(4).ok_or(Rejected("truncated qcow2 header"))?;
            if !qcow2 || !(version == 2 || version == 3) {
                return Err(Rejected("not a qcow2 v2/v3 image").into());
            }
            if be64(8) != Some(0) {
                return Err(Rejected("qcow2 backing files are not allowed").into());
            }
            if be32(32) != Some(0) {
                return Err(Rejected("encrypted qcow2 images are not allowed").into());
            }
            if version == 3 && be64(72).is_none_or(|features| features & 0b100 != 0) {
                return Err(Rejected("qcow2 external data files are not allowed").into());
            }
        }
        "raw" => {
            let vdi = header
                .get(64..68)
                .is_some_and(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0xbeda_107f);
            if qcow2
                || vdi
                || [&b"KDMV"[..], b"vhdxfile", b"conectix"]
                    .iter()
                    .any(|magic| header.starts_with(magic))
            {
                return Err(Rejected("raw upload carries another disk format header").into());
            }
        }
        _ => return Err(Rejected("disk format must be raw or qcow2").into()),
    }
    Ok(())
}
async fn qemu_info(path: &str, format: &str) -> Result<u64, Error> {
    let mut header = Vec::with_capacity(512);
    tokio::fs::File::open(path)
        .await?
        .take(512)
        .read_to_end(&mut header)
        .await?;
    disk_header(&header, format)?;
    let output = tokio::process::Command::new("qemu-img")
        .args(["info", "--output=json", path])
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() || output.stdout.len() > 65536 {
        return Err(Rejected("qemu-img cannot read the disk").into());
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    if info["format"] != format {
        return Err(Rejected("probed disk format differs from the declared format").into());
    }
    if info.get("backing-filename").is_some()
        || info.get("full-backing-filename").is_some()
        || info.pointer("/format-specific/data/data-file").is_some()
        || info["encrypted"] == true
    {
        return Err(Rejected("disk references external files or is encrypted").into());
    }
    let virtual_size = info["virtual-size"].as_u64().unwrap_or(0);
    if virtual_size == 0 || virtual_size > MAX_VIRTUAL_SIZE || !virtual_size.is_multiple_of(512) {
        return Err(
            Rejected("disk virtual size must be a positive multiple of 512 up to 2 TiB").into(),
        );
    }
    if format == "raw" && tokio::fs::metadata(path).await?.len() != virtual_size {
        return Err(Rejected("raw disk size differs from its virtual size").into());
    }
    if format == "qcow2"
        && !tokio::process::Command::new("qemu-img")
            .args(["check", "-f", format, path])
            .kill_on_drop(true)
            .status()
            .await?
            .success()
    {
        return Err(Rejected("qcow2 consistency check failed").into());
    }
    Ok(virtual_size)
}
async fn run_command(root: &str, command: &[&str]) -> Result<i32, Error> {
    if nix::unistd::getpid().as_raw() != 1 {
        return Err(invalid());
    }
    let mut child = tokio::process::Command::new(command[0])
        .args(&command[1..])
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let status = child.wait().await?;
    let code = status.code().unwrap_or(1);
    let everyone = nix::unistd::Pid::from_raw(-1);
    let _ = nix::sys::signal::kill(everyone, nix::sys::signal::Signal::SIGTERM);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match nix::sys::wait::waitpid(everyone, Some(nix::sys::wait::WaitPidFlag::WNOHANG)) {
            Err(nix::errno::Errno::ECHILD) => break,
            Ok(nix::sys::wait::WaitStatus::StillAlive) => {
                if tokio::time::Instant::now() >= deadline {
                    let _ = nix::sys::signal::kill(everyone, nix::sys::signal::Signal::SIGKILL);
                }
                if tokio::time::Instant::now() >= deadline + std::time::Duration::from_secs(5) {
                    return Err(invalid());
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok(_) => {}
            Err(_) => return Err(invalid()),
        }
    }
    let marker = Completion {
        version: "1".into(),
        exit_code: code,
        completed_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)?,
    };
    let root = Path::new(root);
    let temporary = root.join(".lw-complete.partial");
    tokio::fs::write(&temporary, serde_json::to_vec(&marker)?).await?;
    tokio::fs::rename(temporary, root.join(".lw-grader-complete.json")).await?;
    Ok(code)
}
async fn run() -> Result<i32, Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["export", kind, limit] => export::run(kind, limit.parse()?)?,
        ["download", config, root] => {
            let entries: Vec<Download> = manifest(config).await?;
            let client = task_io::client()?;
            for entry in &entries {
                task_io::download(&client, Path::new(root), entry).await?;
            }
        }
        ["upload", config, root, timeout] => {
            let completion =
                task_io::wait_for_completion(Path::new(root), timeout.parse()?).await?;
            let entries: Vec<Upload> = manifest(config).await?;
            if completion.exit_code != 0 {
                return Ok(completion.exit_code);
            }
            let client = task_io::client()?;
            let mut receipts = Vec::new();
            for entry in &entries {
                receipts.push(task_io::upload(&client, Path::new(root), entry).await?);
            }
            report(&receipts).await?;
        }
        ["verify-disk", source, format] => {
            let virtual_size = qemu_info(source, format).await?;
            report(&[disk_receipt(Path::new(source), virtual_size).await?]).await?;
        }
        ["oci-from-rootfs", rootfs, sha256, output] => {
            let (rootfs, sha256, output) = (
                PathBuf::from(rootfs),
                (*sha256).to_owned(),
                PathBuf::from(output),
            );
            let receipts = tokio::task::spawn_blocking(move || {
                task_io::oci::from_rootfs(&rootfs, &sha256, &output)
            })
            .await??;
            report(&receipts).await?;
        }
        ["oci-check", archive, output] => {
            let (archive, output) = (PathBuf::from(archive), PathBuf::from(output));
            let receipts =
                tokio::task::spawn_blocking(move || task_io::oci::check(&archive, &output))
                    .await??;
            report(&receipts).await?;
        }
        ["convert", source, format, target] => {
            let virtual_size = qemu_info(source, format).await?;
            let temporary = PathBuf::from(format!("{target}.partial"));
            let status = tokio::process::Command::new("qemu-img")
                .args(["convert", "-f", format, "-O", "raw", source])
                .arg(&temporary)
                .kill_on_drop(true)
                .status()
                .await?;
            if !status.success() {
                return Err(invalid());
            }
            tokio::fs::File::open(&temporary).await?.sync_all().await?;
            tokio::fs::rename(&temporary, target).await?;
            report(&[disk_receipt(Path::new(target), virtual_size).await?]).await?;
        }
        ["install", destination] => {
            tokio::fs::copy(std::env::current_exe()?, destination).await?;
        }
        ["prepare-private", paths @ ..] if !paths.is_empty() => {
            use std::os::unix::fs::PermissionsExt;
            for path in paths {
                tokio::fs::create_dir_all(path).await?;
                tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await?;
            }
        }
        ["grade", timeout, "--", command @ ..] if !command.is_empty() => {
            use std::os::unix::process::CommandExt;
            let seconds: i64 = timeout.parse()?;
            if !(1..=86400).contains(&seconds) || std::process::id() != 1 {
                return Err(invalid());
            }
            // Kueue can suspend the Job indefinitely. Set the runtime clock at
            // launch, not at admission, and preserve PID 1 for its reaper.
            let expiry = time::OffsetDateTime::now_utc() + time::Duration::seconds(seconds);
            return Err(std::process::Command::new("/usr/local/bin/lw-runtime")
                .args(["grade", "--"])
                .args(command)
                .env("LW_MAX_EXPIRES_AT", expiry.format(&time::format_description::well_known::Rfc3339)?)
                .env("LW_MAX_TIMEOUT_SECONDS", timeout)
                .exec()
                .into());
        }
        ["run", root, "--", command @ ..] if !command.is_empty() => {
            return run_command(root, command).await;
        }
        _ => return Err(invalid()),
    }
    Ok(0)
}
fn describe(error: &Error) -> (&'static str, String) {
    if let Some(rejected) = error.downcast_ref::<Rejected>() {
        ("task_io_rejected", rejected.0.to_owned())
    } else if let Some(failed) = error.downcast_ref::<Transfer>() {
        let code = if failed.integrity {
            "task_io_integrity_failed"
        } else {
            "task_io_transfer_failed"
        };
        (code, failed.detail.clone())
    } else if let Some(io) = error.downcast_ref::<std::io::Error>() {
        ("task_io_failed", format!("filesystem or protocol: {io}"))
    } else if let Some(json) = error.downcast_ref::<serde_json::Error>() {
        (
            "task_io_failed",
            format!(
                "manifest/marker JSON {:?} error at line {} column {}",
                json.classify(),
                json.line(),
                json.column()
            ),
        )
    } else {
        (
            "task_io_failed",
            "transfer, integrity, disk or completion protocol failed".to_owned(),
        )
    }
}
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            let (code, detail) = describe(&error);
            eprintln!("{code}: {detail}");
            let message = serde_json::json!({"diagnosticCode":code,"detail":detail});
            let _ = std::fs::write("/dev/termination-log", message.to_string());
            ExitCode::FAILURE
        }
    }
}
