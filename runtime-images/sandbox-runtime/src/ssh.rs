//! Built-in sshd for containers.
//!
//! The project Secret `lw-ssh-keys` is mounted read-only; this supervisor keeps
//! the root-owned file sshd reads and restarts sshd with a bounded backoff.
//! The host key lives on the persistent lw-runtime volume so restarts keep the
//! same host identity. sshd runs as the image's UID 1000 account: as a
//! non-root sshd it can only ever authenticate that user, and the Pod sets
//! `net.ipv4.ip_unprivileged_port_start=0` so port 22 binds without privilege.
use crate::{protocol::Result, security, user};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;
const SSHD: &str = "/usr/sbin/sshd";
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
/// Host key on the PVC: root-owned, survives Pod restarts.
const HOST_KEY: &str = "/var/lib/lw-runtime/ssh/ssh_host_ed25519_key";
/// sshd state recreated on every start: its files must be readable by UID 1000,
/// so they are copied out of the root-only runtime state directory.
const RUNTIME_DIR: &str = "/run/labweaver/ssh";
const RUNTIME_HOST_KEY: &str = "/run/labweaver/ssh/ssh_host_ed25519_key";
const CONFIG: &str = "/run/labweaver/ssh/sshd_config";
const AUTHORIZED_KEYS: &str = "/run/labweaver/ssh/authorized_keys";
/// The Secret mount holding the project's authorized keys.
const SOURCE_KEYS: &str = "/var/lib/lw-runtime/ssh-keys/authorized_keys";
const REFRESH: Duration = Duration::from_secs(15);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const CONFIGURATION: &str = "\
Port 22
ListenAddress 0.0.0.0
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitEmptyPasswords no
PermitRootLogin no
PubkeyAuthentication yes
AuthorizedKeysFile /run/labweaver/ssh/authorized_keys
HostKey /run/labweaver/ssh/ssh_host_ed25519_key
PidFile /run/labweaver/ssh/sshd.pid
UsePAM no
StrictModes yes
LogLevel INFO
";
pub fn start(gid: u32, no_new_privs: bool) -> Result<()> {
    if !Path::new(SSHD).is_file() || !Path::new(SSH_KEYGEN).is_file() {
        // Workload images opt into the built-in sshd by shipping openssh; the
        // exec/file APIs still work without it.
        eprintln!("lw-runtime: image has no openssh; container ssh disabled");
        return Ok(());
    }
    prepare(gid)?;
    thread::spawn(move || supervise(gid, no_new_privs));
    Ok(())
}
fn prepare(gid: u32) -> Result<()> {
    let source = Path::new(HOST_KEY)
        .parent()
        .ok_or("host key path has no directory")?;
    fs::create_dir_all(source)?;
    fs::set_permissions(source, fs::Permissions::from_mode(0o700))?;
    security::chown(source, 0, 0)?;
    if !Path::new(HOST_KEY).is_file() {
        let status = Command::new(SSH_KEYGEN)
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "labweaver-container",
                "-f",
                HOST_KEY,
            ])
            .env_clear()
            .status()?;
        if !status.success() {
            return Err("ssh-keygen could not create the container host key".into());
        }
    }
    let runtime = Path::new(RUNTIME_DIR);
    fs::create_dir_all(runtime)?;
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o755))?;
    security::chown(runtime, user::UID, gid)?;
    fs::copy(HOST_KEY, RUNTIME_HOST_KEY)?;
    fs::set_permissions(RUNTIME_HOST_KEY, fs::Permissions::from_mode(0o600))?;
    security::chown(Path::new(RUNTIME_HOST_KEY), user::UID, gid)?;
    fs::write(CONFIG, CONFIGURATION)?;
    fs::set_permissions(CONFIG, fs::Permissions::from_mode(0o644))?;
    refresh()?;
    Ok(())
}
/// Copies the Secret mount into the file sshd reads. A missing mount means the
/// project has no keys: the copy is emptied so a removed key stops
/// authenticating immediately.
fn refresh() -> Result<()> {
    let keys = match fs::read(SOURCE_KEYS) {
        Ok(keys) => keys,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    write_atomic(Path::new(AUTHORIZED_KEYS), &keys)?;
    Ok(())
}
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o644)
        .open(&temporary)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}
fn supervise(gid: u32, no_new_privs: bool) {
    let mut backoff = BACKOFF_MIN;
    loop {
        match spawn(gid, no_new_privs) {
            Ok(mut child) => {
                backoff = BACKOFF_MIN;
                loop {
                    thread::sleep(REFRESH);
                    if let Err(error) = refresh() {
                        eprintln!("lw-runtime ssh keys: {error}");
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            eprintln!("lw-runtime sshd exited: {status}");
                            break;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            eprintln!("lw-runtime sshd wait failed: {error}");
                            let _ = child.kill();
                            break;
                        }
                    }
                }
            }
            Err(error) => eprintln!("lw-runtime sshd spawn failed: {error}"),
        }
        thread::sleep(backoff);
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}
fn spawn(gid: u32, no_new_privs: bool) -> Result<Child> {
    let mut command = Command::new(SSHD);
    command
        .args(["-D", "-e", "-f", CONFIG])
        .env_clear()
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .current_dir(Path::new("/"))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    // SAFETY: drop_user only issues async-signal-safe syscalls.
    unsafe {
        command.pre_exec(move || {
            security::drop_user(gid, no_new_privs)
                .map_err(|error| io::Error::other(error.to_string()))
        });
    }
    Ok(command.spawn()?)
}
