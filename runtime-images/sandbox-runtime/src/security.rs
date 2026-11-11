use crate::protocol::Result;
use std::io;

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
    caps((1 << 0) | (1 << 5) | (1 << 6) | (1 << 7))?; // CHOWN,KILL,SETGID,SETUID
    no_new_privileges()
}

pub fn no_new_privileges() -> Result<()> {
    // SAFETY: fixed prctl argument.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn drop_user() -> Result<()> {
    no_new_privileges()?;
    // SAFETY: supplementary groups are cleared before dropping all saved IDs.
    if unsafe { libc::setgroups(0, std::ptr::null()) } != 0
        || unsafe { libc::setresgid(1000, 1000, 1000) } != 0
        || unsafe { libc::setresuid(1000, 1000, 1000) } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    caps(0)
}

pub fn chown(path: &str, uid: u32, gid: u32) -> Result<()> {
    let path = std::ffi::CString::new(path)?;
    // SAFETY: path is NUL terminated.
    if unsafe { libc::chown(path.as_ptr(), uid, gid) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
