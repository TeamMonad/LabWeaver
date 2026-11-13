//! Toolbox installation (init container) and image capability self-test.
use crate::{
    protocol::Result,
    security,
    user::{self, Account, Context},
};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DOCKER_TOOLS: &[&str] = &[
    "dockerd",
    "dockerd-rootless.sh",
    "rootlesskit",
    "slirp4netns",
];

/// Copy `bin/{lw-runtime,bash,tmux}` and `share/terminfo` from the toolbox image root
/// (the parent of this executable's `bin`) into `destination`, root-owned.
pub fn install(destination: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("toolbox root not found")?;
    let bin = destination.join("bin");
    directory(destination)?;
    directory(&bin)?;
    for name in ["lw-runtime", "bash", "tmux"] {
        file(&root.join("bin").join(name), &bin.join(name), 0o755)?;
    }
    directory(&destination.join("share"))?;
    tree(
        &root.join("share/terminfo"),
        &destination.join("share/terminfo"),
    )
}

fn directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    security::chown(path, 0, 0)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn file(source: &Path, target: &Path, mode: u32) -> Result<()> {
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(format!("toolbox source {} is not a regular file", source.display()).into());
    }
    let name = target.file_name().ok_or("no file name")?.to_string_lossy();
    let partial = target.with_file_name(format!(".{name}.partial"));
    fs::copy(source, &partial)?;
    security::chown(&partial, 0, 0)?;
    fs::set_permissions(&partial, fs::Permissions::from_mode(mode))?;
    fs::File::open(&partial)?.sync_all()?;
    fs::rename(partial, target)?;
    Ok(())
}

fn tree(source: &Path, target: &Path) -> Result<()> {
    directory(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = target.join(entry.file_name());
        if kind.is_dir() {
            tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            file(&entry.path(), &to, 0o644)?;
        } else {
            return Err("toolbox terminfo contains a non-regular entry".into());
        }
    }
    Ok(())
}

fn search(path: &str, name: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|dir| dir.starts_with('/'))
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| {
            fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Docker is usable when the daemon/RootlessKit tools are on the child PATH and the ID
/// mappers carry file capabilities. Inside a Pod user namespace setuid-root mappers get
/// EPERM writing `uid_map`; `cap_setuid`/`cap_setgid` file capabilities work (dev S2).
pub fn docker_ok(context: &Context) -> bool {
    let path = format!("{}:/usr/local/sbin:/usr/sbin:/sbin", context.image_path());
    DOCKER_TOOLS
        .iter()
        .all(|tool| search(&path, tool).is_some())
        && [("newuidmap", 7), ("newgidmap", 6)]
            .iter()
            .all(|(tool, cap)| {
                search(&path, tool).is_some_and(|p| user::root_file_capability(&p, *cap))
            })
}

pub fn selftest() -> Result<()> {
    let context = Context::load()?;
    let Account { name, home, .. } = &context.account;
    let tmux = Command::new(user::TMUX)
        .arg("-V")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !tmux.success() {
        return Err("toolbox tmux is not executable".into());
    }
    let report = json!({
        "user": name,
        "uid": user::UID,
        "home": home,
        "shell": context.shell_source(),
        "sudo": if user::setuid_root(Path::new("/usr/bin/sudo")) { "ok" } else { "unavailable" },
        "docker": if docker_ok(&context) { "ok" } else { "unavailable" },
        "tmux": "ok",
    })
    .to_string();
    // The image-verification Pod reads the container termination message.
    if let Ok(mut log) = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open("/dev/termination-log")
    {
        log.write_all(report.as_bytes())?;
    }
    println!("{report}");
    Ok(())
}
