use crate::protocol::Result;
use std::io;
use std::path::Path;
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}
#[repr(C)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}
fn caps(mask: u32) -> Result<()> {
    let header = CapHeader {
        version: 0x2008_0522,
        pid: 0,
    };
    let data = [
        CapData {
            effective: mask,
            permitted: mask,
            inheritable: 0,
        },
        CapData {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    // SAFETY: Linux capset ABI structures contain two version-3 words.
    if unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn root_caps() -> Result<()> {
    // SAFETY: these syscalls accept no pointers.
    if unsafe { libc::geteuid() } != 0 {
        return Err("serve requires UID0".into());
    }
    // DAC_OVERRIDE/FOWNER keep root-style fs operations working after the
    // capability narrowing: workspace/PVC directories may belong to UID 1000.
    caps((1 << 0) | (1 << 1) | (1 << 3) | (1 << 5) | (1 << 6) | (1 << 7))
    // CHOWN,DAC_OVERRIDE,FOWNER,KILL,SETGID,SETUID
}
pub fn agent_caps() -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("native pi supervision requires UID0".into());
    }
    no_new_privileges()?;
    caps((1 << 0) | (1 << 5) | (1 << 6) | (1 << 7)) // CHOWN,KILL,SETGID,SETUID
}
fn no_new_privileges() -> Result<()> {
    // SAFETY: fixed prctl argument.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn drop_user(gid: u32, no_new_privs: bool) -> Result<()> {
    if no_new_privs {
        no_new_privileges()?;
    }
    let groups = [gid];
    // SAFETY: groups outlives the call; all saved IDs are replaced.
    if unsafe { libc::setgroups(1, groups.as_ptr()) } != 0
        || unsafe { libc::setresgid(gid, gid, gid) } != 0
        || unsafe { libc::setresuid(crate::user::UID, crate::user::UID, crate::user::UID) } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    caps(0)
}
pub fn chown(path: &Path, uid: u32, gid: u32) -> Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: path is NUL terminated.
    if unsafe { libc::chown(path.as_ptr(), uid, gid) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
