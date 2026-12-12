//! A root subreaper per native session owns even detached, reparented tools.
use crate::{execution, pi, pi_config, protocol::Result, security, user};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::{
        fs::OpenOptionsExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

pub fn socket(id: Uuid) -> String {
    format!("/run/labweaver/activity/pi-{}.sock", id.simple())
}

pub fn receipt(id: Uuid, incarnation: Uuid) -> PathBuf {
    pi::dir(id).join(format!("process-{incarnation}.done"))
}

fn user_command(program: &str, stderr: &File) -> Result<Command> {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(user::Context::load()?.env(true))
        .env("PI_CODING_AGENT_DIR", pi_config::CONFIG)
        .env("PI_OFFLINE", "1")
        .env("PI_SKIP_VERSION_CHECK", "1")
        .stderr(stderr.try_clone()?)
        // pi 1.5.2 runs migrations and reads project settings *before* trust
        // resolution. Start under the root-owned private anchor, not shared NFS.
        .current_dir(pi_config::PRIVATE);
    // SAFETY: session, umask and credential syscalls only between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::umask(0o077);
            security::drop_user(user::UID, true).map_err(|_| io::Error::last_os_error())
        });
    }
    Ok(command)
}

fn native_args(command: &mut Command, id: Uuid, resume: bool) -> Result<()> {
    // Without configured authentication pi otherwise ignores the saved default
    // and may select another provider. Pin the image's reviewed model, not a key.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Defaults {
        default_provider: String,
        default_model: String,
    }
    let model: Defaults = serde_json::from_reader(File::open("/opt/pi/defaults/settings.json")?)?;
    command.args([
        "--provider",
        &model.default_provider,
        "--model",
        &model.default_model,
        "--no-approve",
        "--no-context-files",
        "--extension",
        pi_config::EXTENSION,
        "--session-dir",
        &format!("{}/pi-sessions/{id}", pi_config::PRIVATE),
        "--append-system-prompt",
        "Use /workspace as the project directory. Keep private Agent configuration and credentials outside project files and tool output.",
    ]);
    if resume {
        command.arg("--continue");
    }
    Ok(())
}

fn launch(id: Uuid, mode: &str, resume: bool, stderr: &File) -> Result<(Child, bool)> {
    if mode == "rpc" {
        let mut command = user_command(pi_config::PI, stderr)?;
        native_args(&mut command, id, resume)?;
        command.args(["--mode", "rpc"]);
        return Ok((command.spawn()?, true));
    }
    if mode != "interactive" {
        return Err("invalid pi process mode".into());
    }
    let socket = socket(id);
    let mut server = user_command(user::TMUX, stderr)?;
    server
        .args(["-D", "-f", "/dev/null", "-S", &socket])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let mut create = user_command(user::TMUX, stderr)?;
    create
        .args([
            "-N",
            "-S",
            &socket,
            "new-session",
            "-d",
            "-s",
            &format!("t-{}", id.simple()),
            "-c",
            pi_config::PRIVATE,
            pi_config::PI,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    native_args(&mut create, id, resume)?;
    // -D keeps the server a direct child and disables exit-empty on startup.
    create.args([";", "set-option", "-s", "exit-empty", "on"]);
    let child = server.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !Path::new(&socket).exists() {
        // Only reap() consumes wait statuses, including failed tmux startup.
        if Instant::now() >= deadline || STOP.load(Ordering::Relaxed) {
            return Ok((child, false));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok((child, create.status().is_ok_and(|status| status.success())))
}

pub fn supervise(id: Uuid, mode: &str, resume: bool, incarnation: Uuid) -> Result<()> {
    security::agent_caps()?;
    // Only the Agent PID1 can start a supervisor or produce cleanup receipts.
    if !pi::enabled() || unsafe { libc::getppid() } != 1 {
        return Err("forbidden: pi supervisor requires Agent PID1".into());
    }
    unsafe {
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
    }
    let stderr = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(pi::dir(id).join("stderr.log"))?;
    let launched = launch(id, mode, resume, &stderr);
    let outcome = match launched {
        Ok((child, started)) => {
            // Only this supervisor can write the readiness byte; native stderr
            // has its own private file. A stop after piStart cannot race signal setup.
            let ready = started && io::stderr().write_all(b"+").is_ok();
            let status = reap(child, ready)?;
            ready && (STOP.load(Ordering::Relaxed) || status.success())
        }
        Err(_) => false,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(receipt(id, incarnation))?;
    file.sync_all()?;
    File::open(pi::dir(id))?.sync_all()?;
    if !outcome {
        return Err("native pi launch or process failed".into());
    }
    Ok(())
}

fn reap(child: Child, ready: bool) -> Result<ExitStatus> {
    let root = i32::try_from(std::process::id())?;
    let main = i32::try_from(child.id())?;
    let mut status = None;
    let mut stopping = None;
    let mut signalled = BTreeSet::new();
    loop {
        // Reap adopted tools throughout the session, not only at shutdown.
        // ECHILD, not an inherently racy /proc snapshot, proves the tree is gone.
        loop {
            let mut raw = 0;
            let pid = unsafe { libc::waitpid(-1, &mut raw, libc::WNOHANG) };
            if pid < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => {
                        return status.ok_or_else(|| "missing pi exit status".into());
                    }
                    _ => return Err(error.into()),
                }
            }
            if pid == 0 {
                break;
            }
            if pid == main {
                status = Some(ExitStatus::from_raw(raw));
            }
        }
        if !ready || STOP.load(Ordering::Relaxed) || status.is_some() {
            let since = stopping.get_or_insert_with(Instant::now);
            let force = since.elapsed() >= Duration::from_secs(4);
            for process in execution::descendants(root)? {
                if force || signalled.insert((process.pid, process.start_ticks)) {
                    execution::signal(&process, if force { libc::SIGKILL } else { libc::SIGTERM });
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
