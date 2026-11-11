//! Task transfer and disk conversion entrypoint; signed capabilities are never logged.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use task_io::{Completion, Download, Error, Receipt, Upload};
use tokio::io::AsyncReadExt;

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
    // Kubernetes termination messages are bounded. More outputs use a scoped
    // receipt PUT, not truncation that could pretend publication was complete.
    if encoded.len() > 4000 {
        return Err(invalid());
    }
    tokio::fs::write("/dev/termination-log", &encoded).await?;
    println!("{}", String::from_utf8(encoded)?);
    Ok(())
}
async fn disk_receipt(path: &Path) -> Result<Receipt, Error> {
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
    })
}
async fn qemu_info(path: &str, format: &str) -> Result<(), Error> {
    if !["raw", "qcow2"].contains(&format) {
        return Err(invalid());
    }
    let output = tokio::process::Command::new("qemu-img")
        .args(["info", "--output=json", "-f", format, path])
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() || output.stdout.len() > 65536 {
        return Err(invalid());
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    if info["format"] != format
        || info.get("backing-filename").is_some()
        || info.get("data-file").is_some()
        || info["virtual-size"].as_u64().is_none_or(|n| n == 0)
    {
        return Err(invalid());
    }
    if format == "qcow2"
        && !tokio::process::Command::new("qemu-img")
            .args(["check", "-f", format, path])
            .kill_on_drop(true)
            .status()
            .await?
            .success()
    {
        return Err(invalid());
    }
    Ok(())
}
async fn run() -> Result<i32, Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["download", config, root] => {
            let entries: Vec<Download> = manifest(config).await?;
            let client = task_io::client()?;
            for entry in &entries {
                task_io::download(&client, Path::new(root), entry).await?;
            }
        }
        ["upload", config, root, timeout] => {
            let entries: Vec<Upload> = manifest(config).await?;
            let completion =
                task_io::wait_for_completion(Path::new(root), timeout.parse()?).await?;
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
            qemu_info(source, format).await?;
            report(&[disk_receipt(Path::new(source)).await?]).await?;
        }
        ["convert", source, format, target] => {
            qemu_info(source, format).await?;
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
            report(&[disk_receipt(Path::new(target)).await?]).await?;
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
        ["run", root, "--", argv @ ..] if !argv.is_empty() => {
            // Ordinary task command, never trusted grading. The pod runs this
            // wrapper and its child as UID1000. Protected grading uses lw-runtime.
            // This mode is exclusively a container PID1; never signal a host
            // process namespace when invoked as a local CLI command.
            if nix::unistd::getpid().as_raw() != 1 {
                return Err(invalid());
            }
            let mut child = tokio::process::Command::new(argv[0])
                .args(&argv[1..])
                .process_group(0)
                .kill_on_drop(true)
                .spawn()?;
            let status = child.wait().await?;
            let code = status.code().unwrap_or(1);
            // PID1 adopts detached descendants too, including setsid children.
            // No other container shares this process namespace.
            let everyone = nix::unistd::Pid::from_raw(-1);
            let _ = nix::sys::signal::kill(everyone, nix::sys::signal::Signal::SIGTERM);
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match nix::sys::wait::waitpid(everyone, Some(nix::sys::wait::WaitPidFlag::WNOHANG))
                {
                    Err(nix::errno::Errno::ECHILD) => break,
                    Ok(nix::sys::wait::WaitStatus::StillAlive) => {
                        if tokio::time::Instant::now() >= deadline {
                            let _ =
                                nix::sys::signal::kill(everyone, nix::sys::signal::Signal::SIGKILL);
                        }
                        if tokio::time::Instant::now()
                            >= deadline + std::time::Duration::from_secs(5)
                        {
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
            return Ok(code);
        }
        _ => return Err(invalid()),
    }
    Ok(0)
}
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        // reqwest errors may contain signed URLs. Never print them.
        Err(_) => {
            eprintln!("task_io_failed: transfer, integrity, disk or completion protocol failed");
            ExitCode::FAILURE
        }
    }
}
