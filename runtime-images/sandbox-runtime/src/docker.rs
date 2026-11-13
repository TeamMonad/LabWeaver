//! Supervised Docker daemon for `LW_DOCKER_MODE=rootless|privileged`.
//!
//! `docker-supervise` is a dedicated subreaper so containerd shims orphaned by a dockerd
//! restart are reaped there, never by PID1 (whose waits belong to the execution engine).
use crate::{
    protocol::Result,
    security,
    user::{self, Context, DockerMode},
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LOG: &str = "/var/lib/lw-runtime/dockerd.log";
const LOG_ROTATE_BYTES: u64 = 16 * 1024 * 1024;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// PID1: keep one `docker-supervise` child alive for the container lifetime.
pub fn start() -> Result<()> {
    let exe = std::env::current_exe()?;
    std::thread::spawn(move || {
        loop {
            match Command::new(&exe)
                .arg("docker-supervise")
                .stdin(Stdio::null())
                .spawn()
            {
                Ok(mut child) => match child.wait() {
                    Ok(status) => eprintln!("docker supervisor exited: {status}"),
                    Err(error) => eprintln!("docker supervisor wait failed: {error}"),
                },
                Err(error) => eprintln!("docker supervisor spawn failed: {error}"),
            }
            std::thread::sleep(BACKOFF_MIN);
        }
    });
    Ok(())
}

/// Next restart delay: exponential from 1s to 30s, reset after a run of at least 30s.
pub fn next_delay(previous: Duration, ran: Duration) -> Duration {
    if ran >= BACKOFF_MAX {
        BACKOFF_MIN
    } else {
        (previous * 2).clamp(BACKOFF_MIN, BACKOFF_MAX)
    }
}

pub fn supervise() -> Result<()> {
    security::root_caps()?;
    let context = Context::load()?;
    if context.docker == DockerMode::None {
        return Err("docker-supervise requires LW_DOCKER_MODE".into());
    }
    // SAFETY: fixed prctl arguments.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut delay = BACKOFF_MIN / 2;
    loop {
        let log = open_log()?;
        let started = Instant::now();
        let status = match dockerd(&context)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
        {
            Ok(child) => wait_for(child.id() as i32),
            Err(error) => format!("spawn failed: {error}"),
        };
        delay = next_delay(delay, started.elapsed());
        let _ = writeln!(
            &log,
            "lw-runtime: dockerd {status}; restarting in {}s",
            delay.as_secs()
        );
        drop(log);
        std::thread::sleep(delay);
    }
}

/// Reap every adopted descendant until the daemon itself exits.
fn wait_for(pid: i32) -> String {
    loop {
        let mut status = 0;
        // SAFETY: status points to a valid integer.
        let reaped = unsafe { libc::waitpid(-1, &mut status, 0) };
        if reaped < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return "wait failed".into();
        }
        if reaped == pid {
            return if libc::WIFEXITED(status) {
                format!("exited with status {}", libc::WEXITSTATUS(status))
            } else {
                format!("killed by signal {}", libc::WTERMSIG(status))
            };
        }
    }
}

fn open_log() -> Result<File> {
    if fs::metadata(LOG).is_ok_and(|meta| meta.len() > LOG_ROTATE_BYTES) {
        fs::rename(LOG, format!("{LOG}.1"))?;
    }
    Ok(OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(LOG)?)
}

fn daemon_args(context: &Context) -> Vec<String> {
    let mut args = vec!["--data-root".into(), user::DOCKER_DATA.into()];
    if let Some(mirror) = &context.mirror {
        args.extend([
            "--registry-mirror".into(),
            format!("http://{mirror}"),
            "--insecure-registry".into(),
            mirror.clone(),
        ]);
    }
    args
}

fn dockerd(context: &Context) -> Command {
    // Daemons need iptables and friends from sbin even when the image PATH omits it.
    let path = format!("{}:/usr/local/sbin:/usr/sbin:/sbin", context.image_path());
    let mut command;
    if context.docker == DockerMode::Rootless {
        command = Command::new("dockerd-rootless.sh");
        command
            .env_clear()
            .env("PATH", &path)
            .env("HOME", &context.account.home)
            .env("USER", &context.account.name)
            .env("LOGNAME", &context.account.name)
            .env("XDG_RUNTIME_DIR", "/run/user/1000")
            .env("DOCKERD_ROOTLESS_ROOTLESSKIT_NET", "slirp4netns")
            .env("DOCKERD_ROOTLESS_ROOTLESSKIT_PORT_DRIVER", "builtin")
            .args(daemon_args(context));
        let gid = context.account.gid;
        // SAFETY: drop_user only issues async-signal-safe syscalls. RootlessKit needs the
        // setuid newuidmap/newgidmap helpers, so no_new_privs stays off.
        unsafe {
            command.pre_exec(move || {
                security::drop_user(gid, false).map_err(|e| io::Error::other(e.to_string()))
            });
        }
    } else {
        command = Command::new("dockerd");
        command
            .env_clear()
            .env("PATH", &path)
            .arg("--group")
            .arg(context.account.gid.to_string())
            .args(daemon_args(context));
    }
    command.current_dir(Path::new("/"));
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_thirty_seconds_and_resets_after_stable_run() {
        let short = Duration::from_millis(10);
        let mut delay = BACKOFF_MIN / 2;
        let mut seen = Vec::new();
        for _ in 0..7 {
            delay = next_delay(delay, short);
            seen.push(delay.as_secs());
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(next_delay(delay, Duration::from_secs(45)), BACKOFF_MIN);
    }
}
