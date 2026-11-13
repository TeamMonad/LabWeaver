//! Workload account, Pod-selected privilege modes, toolbox paths and child environment.
//!
//! PID1 resolves (and if needed creates) the UID1000 account once; helpers spawned later
//! read the same `/etc/passwd` and container environment without mutating anything.
use crate::{protocol::Result, security};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const UID: u32 = 1000;
pub const RUNTIME: &str = "/opt/labweaver/bin/lw-runtime";
pub const TMUX: &str = "/opt/labweaver/bin/tmux";
const TOOLBOX_BIN: &str = "/opt/labweaver/bin";
const TOOLBOX_BASH: &str = "/opt/labweaver/bin/bash";
const IMAGE_BASH: &str = "/bin/bash";
const TERMINFO: &str = "/opt/labweaver/share/terminfo";
const ENV_FILE: &str = "/run/labweaver/env/env.json";
const ENV_LIMIT: u64 = 256 * 1024;
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const SUDO: &str = "/usr/bin/sudo";
const SUDOERS: &str = "/etc/sudoers.d/labweaver";
pub const DOCKER_DATA: &str = "/var/lib/lw-docker";
const ROOTLESS_RUNTIME_DIR: &str = "/run/user/1000";
const RESERVED_ENV: &[&str] = &["PATH", "HOME", "USER"];
const RESERVED_ENV_PREFIXES: &[&str] = &["LW_", "LABWEAVER_", "LD_"];

/// Startup failure with a stable diagnostic code for the termination message.
#[derive(Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub detail: &'static str,
}
impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}
impl std::error::Error for Diagnostic {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockerMode {
    None,
    Rootless,
    Privileged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub gid: u32,
    pub home: String,
    /// False when the image has no UID1000 entry and PID1 must append `sandbox`.
    pub exists: bool,
}
impl Account {
    pub fn resolve() -> Result<Self> {
        parse_account(&fs::read_to_string("/etc/passwd")?)
    }
}

fn parse_account(passwd: &str) -> Result<Account> {
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() != 7 || fields[2].parse::<u32>().ok() != Some(UID) {
            continue;
        }
        let account = Account {
            name: fields[0].into(),
            gid: fields[3].parse()?,
            home: fields[5].into(),
            exists: true,
        };
        // The name is written into sudoers and subid files; the home is chowned.
        if account.name.is_empty()
            || !account
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || !account.home.starts_with('/')
            || account.home == "/"
        {
            return Err("image UID1000 account has an unusable name or home".into());
        }
        return Ok(account);
    }
    Ok(Account {
        name: "sandbox".into(),
        gid: UID,
        home: "/home/sandbox".into(),
        exists: false,
    })
}

/// Resolved workload identity plus the Pod's `LW_SUDO`/`LW_DOCKER_MODE` contract.
#[derive(Clone, Debug)]
pub struct Context {
    pub account: Account,
    pub shell: &'static str,
    pub sudo: bool,
    pub docker: DockerMode,
    pub mirror: Option<String>,
    image_path: String,
}
impl Context {
    pub fn load() -> Result<Self> {
        let sudo = match std::env::var("LW_SUDO").as_deref() {
            Err(_) | Ok("false") => false,
            Ok("true") => true,
            Ok(_) => return Err("LW_SUDO must be true or false".into()),
        };
        let docker = match std::env::var("LW_DOCKER_MODE").as_deref() {
            Err(_) | Ok("none") => DockerMode::None,
            Ok("rootless") => DockerMode::Rootless,
            Ok("privileged") => DockerMode::Privileged,
            Ok(_) => return Err("LW_DOCKER_MODE must be none, rootless or privileged".into()),
        };
        let mirror = match std::env::var("LW_DOCKER_MIRROR") {
            Ok(value) if !value.is_empty() => {
                if !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
                {
                    return Err("LW_DOCKER_MIRROR must be host[:port]".into());
                }
                Some(value)
            }
            _ => None,
        };
        Ok(Self {
            account: Account::resolve()?,
            shell: if Path::new(IMAGE_BASH).is_file() {
                IMAGE_BASH
            } else {
                TOOLBOX_BASH
            },
            sudo,
            docker,
            mirror,
            image_path: image_path(std::env::var("PATH").ok()),
        })
    }
    /// Setuid helpers (sudo, newuidmap) must remain usable when either feature is enabled.
    pub fn no_new_privs(&self) -> bool {
        !self.sudo && self.docker == DockerMode::None
    }
    /// The image's own PATH (PID1 environment) without the toolbox suffix.
    pub fn image_path(&self) -> &str {
        &self.image_path
    }
    pub fn shell_source(&self) -> &'static str {
        if self.shell == IMAGE_BASH {
            "image"
        } else {
            "toolbox"
        }
    }
    pub fn docker_host(&self) -> Option<&'static str> {
        match self.docker {
            DockerMode::None => None,
            DockerMode::Rootless => Some("unix:///run/user/1000/docker.sock"),
            DockerMode::Privileged => Some("unix:///var/run/docker.sock"),
        }
    }
    /// Platform variables for user processes. Callers apply these after the user's own
    /// environment so the account, PATH rule and Docker socket cannot be overridden.
    pub fn env(&self, terminal: bool) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("PATH", format!("{}:{TOOLBOX_BIN}", self.image_path)),
            ("HOME", self.account.home.clone()),
            ("USER", self.account.name.clone()),
            ("LOGNAME", self.account.name.clone()),
            ("SHELL", self.shell.into()),
            ("LANG", "C.UTF-8".into()),
        ];
        if let Some(host) = self.docker_host() {
            env.push(("DOCKER_HOST", host.into()));
        }
        if terminal {
            env.push(("TERM", "xterm-256color".into()));
            env.push(("TERMINFO_DIRS", TERMINFO.into()));
        }
        env
    }
}

fn image_path(path: Option<String>) -> String {
    path.filter(|p| !p.is_empty())
        .unwrap_or_else(|| DEFAULT_PATH.into())
}

/// PID1 only: create the account if absent, private home, sudo and Docker prerequisites.
pub fn prepare() -> Result<Context> {
    let mut context = Context::load()?;
    if !context.account.exists {
        append_account(&context.account)?;
        context.account.exists = true;
    }
    let home = Path::new(&context.account.home);
    match fs::symlink_metadata(home) {
        Ok(meta) if !meta.is_dir() => return Err("UID1000 home is not a directory".into()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(home)?,
        Err(error) => return Err(error.into()),
    }
    owned_dir(home, UID, context.account.gid, 0o700)?;
    configure_sudo(&context)?;
    match context.docker {
        DockerMode::None => {}
        DockerMode::Rootless => {
            for file in ["/etc/subuid", "/etc/subgid"] {
                let existing = match fs::read_to_string(file) {
                    Ok(text) => text,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
                    Err(error) => return Err(error.into()),
                };
                replace(
                    Path::new(file),
                    subids(&existing, &context.account.name).as_bytes(),
                    0o644,
                )?;
            }
            fs::create_dir_all("/run/user")?;
            fs::set_permissions("/run/user", fs::Permissions::from_mode(0o755))?;
            fs::create_dir_all(ROOTLESS_RUNTIME_DIR)?;
            owned_dir(
                Path::new(ROOTLESS_RUNTIME_DIR),
                UID,
                context.account.gid,
                0o700,
            )?;
            fs::create_dir_all(DOCKER_DATA)?;
            owned_dir(Path::new(DOCKER_DATA), UID, context.account.gid, 0o700)?;
        }
        DockerMode::Privileged => {
            fs::create_dir_all(DOCKER_DATA)?;
            owned_dir(Path::new(DOCKER_DATA), 0, 0, 0o700)?;
        }
    }
    Ok(context)
}

fn append_account(account: &Account) -> Result<()> {
    append_line(
        Path::new("/etc/passwd"),
        &format!("{}:x:{UID}:{UID}::{}:/bin/sh", account.name, account.home),
    )?;
    let groups = fs::read_to_string("/etc/group")?;
    if !groups
        .lines()
        .any(|line| line.split(':').nth(2).and_then(|g| g.parse::<u32>().ok()) == Some(UID))
    {
        append_line(Path::new("/etc/group"), &format!("sandbox:x:{UID}:"))?;
    }
    Ok(())
}

fn append_line(path: &Path, line: &str) -> Result<()> {
    let existing = fs::read(path)?;
    let mut file = OpenOptions::new().append(true).open(path)?;
    if existing.last().is_some_and(|b| *b != b'\n') {
        file.write_all(b"\n")?;
    }
    writeln!(file, "{line}")?;
    file.sync_all()?;
    Ok(())
}

/// Chown/chmod using only CAP_CHOWN: become root-owned, set mode, then hand over.
fn owned_dir(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
    security::chown(path, 0, 0)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    security::chown(path, uid, gid)
}

/// Write a sibling temporary file and rename it; works for read-only existing modes.
fn replace(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let name = path.file_name().ok_or("no file name")?.to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.lw-partial"));
    match fs::remove_file(&temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
    fs::rename(&temp, path)?;
    Ok(())
}

fn configure_sudo(context: &Context) -> Result<()> {
    if !context.sudo {
        return match fs::remove_file(SUDOERS) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    if !setuid_root(Path::new(SUDO)) {
        return Err(Diagnostic {
            code: "sudo_unavailable",
            detail: "/usr/bin/sudo must exist, be owned by root and carry the setuid bit",
        }
        .into());
    }
    fs::create_dir_all("/etc/sudoers.d")?;
    replace(
        Path::new(SUDOERS),
        format!("{} ALL=(ALL) NOPASSWD:ALL\n", context.account.name).as_bytes(),
        0o440,
    )
}

pub fn setuid_root(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.mode() & 0o4000 != 0)
}

/// Root-owned, not group/other-writable file whose `security.capability` xattr grants
/// `cap` in permitted with the effective flag set (VFS cap v2 or v3 layout).
pub fn root_file_capability(path: &Path, cap: u32) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 || cap >= 32 {
        return false;
    }
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut buffer = [0_u8; 24];
    // SAFETY: both pointers are valid for the given lengths for the duration of the call.
    let size = unsafe {
        libc::getxattr(
            name.as_ptr(),
            c"security.capability".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    file_capability_grants(
        buffer
            .get(..usize::try_from(size).unwrap_or(0))
            .unwrap_or(&[]),
        cap,
    )
}

fn file_capability_grants(raw: &[u8], cap: u32) -> bool {
    let word = |at: usize| {
        raw.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (Some(magic), Some(permitted)) = (word(0), word(4)) else {
        return false;
    };
    let revision = magic & 0xff00_0000;
    let valid_len = match revision {
        0x0200_0000 => raw.len() == 20,
        0x0300_0000 => raw.len() == 24,
        _ => false,
    };
    valid_len && magic & 1 == 1 && permitted & (1 << cap) != 0
}

#[cfg(test)]
mod capability_tests {
    use super::file_capability_grants;
    fn raw(magic: u32, permitted: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0_u8; len];
        bytes[..4].copy_from_slice(&magic.to_le_bytes());
        bytes[4..8].copy_from_slice(&permitted.to_le_bytes());
        bytes
    }
    #[test]
    fn effective_permitted_capability_is_required() {
        assert!(file_capability_grants(&raw(0x0200_0001, 1 << 7, 20), 7));
        assert!(file_capability_grants(&raw(0x0300_0001, 1 << 6, 24), 6));
        assert!(
            !file_capability_grants(&raw(0x0200_0000, 1 << 7, 20), 7),
            "no effective flag"
        );
        assert!(
            !file_capability_grants(&raw(0x0200_0001, 1 << 6, 20), 7),
            "other capability"
        );
        assert!(
            !file_capability_grants(&raw(0x0200_0001, 1 << 7, 24), 7),
            "v2 with v3 length"
        );
        assert!(!file_capability_grants(&[], 7));
    }
}

/// Rootless Docker maps every Pod-namespace ID except container root and the user itself.
fn subids(existing: &str, name: &str) -> String {
    let mut text: String = existing
        .lines()
        .filter(|line| !line.is_empty() && line.split(':').next() != Some(name))
        .map(|line| format!("{line}\n"))
        .collect();
    text.push_str(&format!("{name}:1:999\n{name}:1001:64535\n"));
    text
}

/// PID1 reads the mounted Secret once; values are never logged or written elsewhere.
pub fn load_user_env() -> Result<BTreeMap<String, String>> {
    let file = match File::open(ENV_FILE) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(ENV_LIMIT + 1).read_to_end(&mut bytes)?;
    parse_user_env(&bytes)
}

pub fn parse_user_env(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    if bytes.len() as u64 > ENV_LIMIT {
        return Err("user environment exceeds 256 KiB".into());
    }
    // serde errors can quote input; report a fixed message instead.
    let env: BTreeMap<String, String> = serde_json::from_slice(bytes)
        .map_err(|_| "user environment must be a JSON object of string values")?;
    for (name, value) in &env {
        let mut chars = name.chars();
        let valid = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name.len() <= 64
            && !RESERVED_ENV.contains(&name.as_str())
            && !RESERVED_ENV_PREFIXES.iter().any(|p| name.starts_with(p));
        if !valid || value.contains('\0') {
            return Err(format!("invalid user environment entry {name:?}").into());
        }
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_uses_image_uid1000_or_appends_sandbox() {
        let image = parse_account(
            "root:x:0:0:root:/root:/bin/bash\nubuntu:x:1000:1001:Ubuntu:/home/ubuntu:/bin/bash\n",
        )
        .unwrap();
        assert_eq!(
            image,
            Account {
                name: "ubuntu".into(),
                gid: 1001,
                home: "/home/ubuntu".into(),
                exists: true
            }
        );
        let fresh = parse_account("root:x:0:0:root:/root:/bin/sh\n").unwrap();
        assert_eq!(
            (fresh.name.as_str(), fresh.gid, fresh.exists),
            ("sandbox", 1000, false)
        );
        assert!(parse_account("bad name:x:1000:1000::/home/x:/bin/sh\n").is_err());
        assert!(parse_account("x:x:1000:1000::/:/bin/sh\n").is_err());
    }

    #[test]
    fn subids_replace_only_the_workload_user() {
        let text = subids("ubuntu:100000:65536\nother:5:5\n", "ubuntu");
        assert_eq!(text, "other:5:5\nubuntu:1:999\nubuntu:1001:64535\n");
    }

    #[test]
    fn user_env_rejects_reserved_and_malformed_entries() {
        let env = parse_user_env(br#"{"A":"1","TOKEN":"s3cr3t"}"#).unwrap();
        assert_eq!(env["TOKEN"], "s3cr3t");
        for bad in [
            &br#"{"PATH":"x"}"#[..],
            br#"{"LD_PRELOAD":"x"}"#,
            br#"{"LW_SUDO":"x"}"#,
            br#"{"1A":"x"}"#,
            br#"{"A":1}"#,
            br#"{"A":"a\u0000b"}"#,
        ] {
            let error = parse_user_env(bad).unwrap_err().to_string();
            assert!(!error.contains("s3cr3t"));
        }
        let error = parse_user_env(br#"{"A":5}"#).unwrap_err().to_string();
        assert!(!error.contains('5'), "{error}");
    }

    #[test]
    fn child_env_appends_toolbox_and_cannot_be_overridden() {
        let context = Context {
            account: Account {
                name: "ubuntu".into(),
                gid: 1000,
                home: "/home/ubuntu".into(),
                exists: true,
            },
            shell: IMAGE_BASH,
            sudo: false,
            docker: DockerMode::Rootless,
            mirror: None,
            image_path: image_path(Some(String::new())),
        };
        let env: BTreeMap<_, _> = context.env(true).into_iter().collect();
        assert_eq!(
            env["PATH"],
            "/usr/local/bin:/usr/bin:/bin:/opt/labweaver/bin"
        );
        assert_eq!(env["HOME"], "/home/ubuntu");
        assert_eq!(env["DOCKER_HOST"], "unix:///run/user/1000/docker.sock");
        assert_eq!(env["TERMINFO_DIRS"], "/opt/labweaver/share/terminfo");
        assert!(!context.no_new_privs());
        assert!(!context.env(false).iter().any(|(k, _)| *k == "TERM"));
    }
}
