//! FD-relative, no-symlink file access. This module runs only in the dropped-UID helper.
use crate::protocol::{Request, Result, reply};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Component, Path};

const WRITE_CAP: u64 = 1024 * 1024 * 1024;
const TEXT_CAP: u64 = 1024 * 1024;

fn components(path: &str) -> Result<Vec<&str>> {
    if Path::new(path)
        .components()
        .any(|v| !matches!(v, Component::Normal(_) | Component::CurDir))
        || path.split('/').any(|v| v == "..")
        || path.contains('\0')
    {
        return Err("path_outside_workspace: relative paths without '..' required".into());
    }
    Ok(path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect())
}
fn open_at(dir: &File, name: &str, flags: i32, mode: u32) -> Result<File> {
    let name = CString::new(name)?;
    // SAFETY: dir owns a live fd; name is NUL terminated; return value checked before owning.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn root() -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(crate::WORK)?)
}
fn directory(parts: &[&str], create: bool) -> Result<File> {
    let mut dir = root()?;
    for part in parts {
        if create {
            let name = CString::new(*part)?;
            // SAFETY: fd and name are valid, errors other than existing entry propagate.
            if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EEXIST) {
                    return Err(error.into());
                }
            }
        }
        dir = open_at(&dir, part, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    }
    Ok(dir)
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
fn confined_open(path: &str, is_dir: bool) -> Result<File> {
    let parts = components(path)?;
    let root = root()?;
    if parts.is_empty() {
        return if is_dir {
            Ok(root)
        } else {
            Err("conflict: expected a file".into())
        };
    }
    let relative = CString::new(parts.join("/"))?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if is_dir { libc::O_DIRECTORY } else { 0 };
    let how = OpenHow {
        flags: flags as u64,
        mode: 0,
        resolve: 0x08 | 0x04,
    }; // BENEATH | NO_SYMLINKS
    // SAFETY: Linux openat2 ABI; no data is accessed before kernel resolution.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            relative.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd >= 0 {
        return Ok(unsafe { File::from_raw_fd(fd as i32) });
    }
    let error = io::Error::last_os_error();
    if !matches!(
        error.raw_os_error(),
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
    ) {
        return Err(error.into());
    }
    // Older kernels/runsc: each intermediate directory and the leaf is opened NOFOLLOW.
    let parent = directory(&parts[..parts.len() - 1], false)?;
    open_at(&parent, parts[parts.len() - 1], flags, 0)
}
fn regular(file: &File) -> Result<()> {
    if !file.metadata()?.is_file() {
        return Err("conflict: not a regular file".into());
    }
    Ok(())
}
fn hash(file: &mut File) -> Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn metadata(dir: &File, name: &str) -> Result<libc::stat> {
    let name = CString::new(name)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: stat buffer is initialized by successful fstatat.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(unsafe { stat.assume_init() })
}
fn list(path: &str, cursor: Option<String>, limit: usize) -> Result<Value> {
    if !(1..=200).contains(&limit) {
        return Err("limit must be 1..200".into());
    }
    let cursor = cursor
        .map(|value| -> Result<String> {
            use base64::Engine;
            Ok(String::from_utf8(
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(value)?,
            )?)
        })
        .transpose()?;
    let dir = confined_open(path, true)?;
    // dup fd ownership passes to fdopendir; closed by guard.
    let fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        unsafe {
            libc::close(fd);
        }
        return Err(io::Error::last_os_error().into());
    }
    struct Guard(*mut libc::DIR);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let guard = Guard(stream);
    let mut entries = BTreeMap::new();
    loop {
        unsafe {
            *libc::__errno_location() = 0;
        }
        let entry = unsafe { libc::readdir(guard.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(0) {
                return Err(error.into());
            }
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }
            .to_str()?
            .to_owned();
        if name == "." || name == ".." || cursor.as_ref().is_some_and(|c| name <= *c) {
            continue;
        }
        let stat = match metadata(&dir, &name) {
            Ok(stat) => stat,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.raw_os_error() == Some(libc::ENOENT)) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let kind = match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => "file",
            libc::S_IFDIR => "directory",
            libc::S_IFLNK => "symlink",
            _ => "other",
        };
        let modified = time::OffsetDateTime::from_unix_timestamp(stat.st_mtime)?
            .format(&time::format_description::well_known::Rfc3339)?;
        let full = if path.is_empty() || path == "." {
            name.clone()
        } else {
            format!("{}/{name}", path.trim_end_matches('/'))
        };
        entries.insert(
            name.clone(),
            json!({"path":full,"name":name,"type":kind,"size":stat.st_size,"modifiedAt":modified}),
        );
        if entries.len() > limit + 1 {
            entries.pop_last();
        }
    }
    let more = entries.len() > limit;
    if more {
        entries.pop_last();
    }
    use base64::Engine;
    let next = if more {
        entries
            .last_key_value()
            .map(|(key, _)| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key))
    } else {
        None
    };
    Ok(json!({"entries":entries.into_values().collect::<Vec<_>>(),"nextCursor":next}))
}

pub fn handle(request: Request, input: &mut impl Read, output: &mut impl Write) -> Result<()> {
    match request {
        Request::FileList {
            path,
            cursor,
            limit,
        } => reply(
            output,
            &json!({"ok":true,"result":list(&path,cursor,limit)?}),
        ),
        Request::FileRead { path, view } => {
            let mut file = confined_open(&path, false)?;
            regular(&file)?;
            match view.as_str() {
                "text" => {
                    let mut bytes = Vec::new();
                    (&mut file).take(TEXT_CAP + 1).read_to_end(&mut bytes)?;
                    if bytes.len() as u64 > TEXT_CAP {
                        return Err("text exceeds 1 MiB".into());
                    }
                    let digest = format!("{:x}", Sha256::digest(&bytes));
                    let text = String::from_utf8(bytes)?;
                    reply(
                        output,
                        &json!({"ok":true,"result":{"path":path,"text":text,"sha256":digest}}),
                    )
                }
                "content" => {
                    let size = file.metadata()?.len();
                    reply(
                        output,
                        &json!({"ok":true,"result":{"path":path,"contentLength":size}}),
                    )?;
                    // Framing is length-delimited even if a user grows the file concurrently.
                    let copied = io::copy(&mut file.take(size), output)?;
                    if copied != size {
                        return Err("file changed during read".into());
                    }
                    Ok(())
                }
                _ => Err("view must be content or text".into()),
            }
        }
        Request::FileWrite {
            path,
            content_length,
            if_match,
        } => {
            if content_length > WRITE_CAP {
                return Err("file exceeds 1 GiB".into());
            }
            let parts = components(&path)?;
            let leaf = parts.last().ok_or("conflict: expected file path")?;
            let parent = directory(&parts[..parts.len() - 1], true)?;
            // Serializes all cooperating upload/CAS transactions in this directory.
            if unsafe { libc::flock(parent.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
            let old = match open_at(&parent, leaf, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
                Ok(file) => {
                    regular(&file)?;
                    Some(file)
                }
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.raw_os_error() == Some(libc::ENOENT)) =>
                {
                    None
                }
                Err(error) => return Err(error),
            };
            if let Some(expected) = if_match {
                let mut old = old.ok_or("conflict: If-Match target missing")?;
                if hash(&mut old)? != expected {
                    return Err("conflict: If-Match mismatch".into());
                }
            }
            let temporary = format!(".lw-upload-{}", uuid::Uuid::now_v7());
            let mut file = open_at(
                &parent,
                &temporary,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o644,
            )?;
            let outcome = (|| -> Result<Value> {
                let mut digest = Sha256::new();
                let mut remaining = content_length;
                let mut buffer = [0; 65536];
                while remaining > 0 {
                    let length = remaining.min(buffer.len() as u64) as usize;
                    let count = input.read(&mut buffer[..length])?;
                    if count == 0 {
                        return Err("incomplete upload".into());
                    }
                    file.write_all(&buffer[..count])?;
                    digest.update(&buffer[..count]);
                    remaining -= count as u64;
                }
                let mut extra = [0];
                if input.read(&mut extra)? != 0 {
                    return Err("upload exceeds contentLength".into());
                }
                file.sync_all()?;
                // Reject a concurrent symlink/directory replacement before atomic rename.
                if let Ok(stat) = metadata(&parent, leaf)
                    && stat.st_mode & libc::S_IFMT != libc::S_IFREG
                {
                    return Err("conflict: target is not regular".into());
                }
                let temporary = CString::new(temporary.as_str())?;
                let leaf = CString::new(*leaf)?;
                if unsafe {
                    libc::renameat(
                        parent.as_raw_fd(),
                        temporary.as_ptr(),
                        parent.as_raw_fd(),
                        leaf.as_ptr(),
                    )
                } != 0
                {
                    return Err(io::Error::last_os_error().into());
                }
                parent.sync_all()?;
                Ok(
                    json!({"path":path,"size":content_length,"sha256":format!("{:x}",digest.finalize())}),
                )
            })();
            if outcome.is_err() {
                let name = CString::new(temporary)?;
                unsafe {
                    libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0);
                }
            }
            reply(output, &json!({"ok":true,"result":outcome?}))
        }
        _ => Err("invalid file operation".into()),
    }
}

pub fn cwd(path: &str) -> Result<File> {
    // Absolute cwd is permitted only as a path-component descendant of /workspace.
    let relative = Path::new(path)
        .strip_prefix(crate::WORK)
        .map_err(|_| "path_outside_workspace: cwd")?;
    confined_open(relative.to_str().ok_or("invalid cwd")?, true)
}
