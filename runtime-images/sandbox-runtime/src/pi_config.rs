//! The shared project filesystem is never a source of native Agent configuration.
use crate::{
    STATE, WORK,
    protocol::{PiCredentials, Result},
    security,
    user::{Context, UID},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};
use uuid::Uuid;

pub const PRIVATE: &str = "/var/lib/labweaver";
pub const CONFIG: &str = "/var/lib/labweaver/pi-config";
const SESSIONS: &str = "/var/lib/labweaver/pi-sessions";
pub const EXTENSION: &str = "/opt/pi/packages/pi-labweaver/dist/index.js";
pub const PI: &str = "/usr/local/bin/pi";

pub fn validate(context: &Context) -> Result<()> {
    if !context.no_new_privs() || !context.account.exists || context.account.gid != UID {
        return Err("native pi requires UID/GID 1000 without sudo or Docker".into());
    }
    if Path::new("/var/run/secrets/kubernetes.io/serviceaccount/token").try_exists()? {
        return Err("native pi must not mount service account credentials".into());
    }
    // A user-supplied image environment alone cannot opt an ordinary resource in.
    // Compare mount roots as well as devices: distinct bind mounts may share a device.
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let mount = |target: &str| {
        mounts.lines().find_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let device = fields.nth(2)?;
            let root = Path::new(fields.next()?);
            (fields.next()? == target).then_some((device, root))
        })
    };
    let (device, root) = mount(PRIVATE).ok_or("native pi requires the Agent private volume")?;
    for target in [WORK, STATE] {
        let (other, path) = mount(target).ok_or("native pi requires workspace and state mounts")?;
        if other == device && (root.starts_with(path) || path.starts_with(root)) {
            return Err("native pi private volume overlaps another mount".into());
        }
    }
    if !Path::new(EXTENSION).is_file() || !Path::new(PI).is_file() {
        return Err("native pi or the LabWeaver extension is missing".into());
    }
    Ok(())
}

// Only root owns the parents, so UID1000 cannot replace the config or session
// directory with a symlink. Never recursively chmod/chown user-controlled files.
fn directory(path: &Path, owner: u32, mode: u32) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_dir() {
                return Err("native pi requires a real private directory".into());
            }
            if meta.uid() == owner && meta.gid() == UID && meta.mode() & 0o7777 == mode {
                return Ok(());
            }
            security::chown(path, 0, 0)?;
        }
        Err(error) => return Err(error.into()),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    security::chown(path, owner, UID)
}

pub fn prepare() -> Result<()> {
    directory(Path::new(PRIVATE), 0, 0o750)?;
    directory(Path::new(SESSIONS), 0, 0o750)?;
    directory(Path::new(CONFIG), UID, 0o700)?;
    configure(None)
}

pub fn session(id: Uuid) -> Result<()> {
    directory(&Path::new(SESSIONS).join(id.to_string()), UID, 0o700)
}

pub fn configure(credentials: Option<&PiCredentials>) -> Result<()> {
    if let Some(value) = credentials
        && (!value.issuer.starts_with("https://")
            || !value.base_url.starts_with("https://")
            || value.client_id.is_empty()
            || value.client_secret.is_empty())
    {
        return Err("invalid_argument: pi credentials require HTTPS and a client identity".into());
    }
    // PID1 deliberately lacks DAC_OVERRIDE and cannot write a mode0700 user
    // directory. Use a short-lived UID1000 helper, with a pipe, never argv/env.
    let mut child = Command::new(std::env::current_exe()?)
        .arg("pi-config")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing pi configuration pipe")?;
    let sent = serde_json::to_writer(&mut input, &credentials);
    drop(input);
    let status = child.wait()?;
    sent?;
    if !status.success() {
        return Err("native pi private configuration failed".into());
    }
    Ok(())
}

pub fn install() -> Result<()> {
    security::drop_user(UID, true)?;
    let mut bytes = Vec::new();
    io::stdin().lock().take(65537).read_to_end(&mut bytes)?;
    let credentials: Option<PiCredentials> =
        serde_json::from_slice(&bytes).map_err(|_| "invalid pi configuration handoff")?;
    let root = Path::new(CONFIG);
    if credentials.is_some() {
        publish(root, "labweaver.json", &bytes, true)?;
    } else {
        for name in ["models.json", "settings.json"] {
            let path = root.join(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != UID {
                        return Err("invalid native pi private configuration file".into());
                    }
                    continue;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let defaults = fs::read(Path::new("/opt/pi/defaults").join(name))?;
            publish(root, name, &defaults, false)?;
        }
    }
    File::open(root)?.sync_all()?;
    Ok(())
}

fn publish(root: &Path, name: &str, bytes: &[u8], replace: bool) -> Result<()> {
    let temp = root.join(format!(".pi-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        let target = root.join(name);
        if replace {
            return fs::rename(&temp, target);
        }
        // No partially published default and no second link left after a crash.
        use std::ffi::CString;
        let from = CString::new(temp.as_os_str().as_encoded_bytes())?;
        let to = CString::new(target.as_os_str().as_encoded_bytes())?;
        // SAFETY: both paths are NUL-terminated and live throughout renameat2.
        if unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}
