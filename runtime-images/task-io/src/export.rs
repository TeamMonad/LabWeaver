use crate::{Error, invalid};
use flate2::{Compression, write::GzEncoder};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::MetadataExt,
    path::Path,
    process::Command,
};

// The only input is a frozen, read-only subPath. Never emit links, devices,
// ownership, xattrs or setid bits from a tenant-controlled filesystem.
fn archive(root: &Path, out: impl Write, limit: u64) -> Result<(), Error> {
    let mut tar = tar::Builder::new(GzEncoder::new(out, Compression::fast()));
    let mut remaining = limit;
    let mut count = 0;
    let mut stack = vec![fs::read_dir(root)?];
    while let Some(entries) = stack.last_mut() {
        let Some(entry) = entries.next() else {
            stack.pop();
            continue;
        };
        count += 1;
        let path = entry?.path();
        let name = path.strip_prefix(root)?;
        let text = name.to_str().ok_or_else(invalid)?;
        if count > 100_000
            || stack.len() > 64
            || text.len() > 4096
            || text.contains(['\\', ':'])
            || text.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        let meta = fs::symlink_metadata(&path)?;
        let mut header = tar::Header::new_gnu();
        if meta.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            tar.append_data(&mut header, name, std::io::empty())?;
            stack.push(fs::read_dir(path)?);
        } else if meta.is_file() && meta.nlink() == 1 {
            remaining = remaining.checked_sub(meta.len()).ok_or_else(invalid)?;
            header.set_mode(if meta.mode() & 0o111 == 0 {
                0o644
            } else {
                0o755
            });
            header.set_size(meta.len());
            tar.append_data(&mut header, name, File::open(&path)?)?;
        } else {
            return Err(invalid());
        }
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

pub(super) fn run(kind: &str, limit: u64) -> Result<(), Error> {
    if !(1..=50 << 30).contains(&limit) {
        return Err(invalid());
    }
    let output = match kind {
        "workspace" => {
            let output = "/workspace/workspace.tar.gz";
            archive(Path::new("/source"), File::create_new(output)?, limit)?;
            output
        }
        "system" => {
            let disk = "/source/disk.img";
            let output = "/workspace/system.qcow2";
            let meta = fs::symlink_metadata(disk)?;
            // CDI filesystem disks are raw. Never probe an attacker-controlled
            // header (backing chains and external data files are not allowed).
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.len() == 0
                || !meta.len().is_multiple_of(512)
                || meta.len() > 50 << 30
                || !Command::new("/usr/bin/qemu-img")
                    .env_clear()
                    .args(["convert", "-f", "raw", "-O", "qcow2", disk, output])
                    .status()?
                    .success()
            {
                return Err(invalid());
            }
            output
        }
        _ => return Err(invalid()),
    };
    if !(1..=limit).contains(&fs::metadata(output)?.len()) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_only_regular_workspace_content() -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("workspace");
        fs::create_dir(&root)?;
        fs::write(root.join("file"), b"hello")?;
        fs::write(tmp.path().join("private"), b"secret")?;
        let mut bytes = Vec::new();
        archive(&root, &mut bytes, 5)?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        let mut entries = tar.entries()?;
        let mut first = entries.next().unwrap()?;
        assert_eq!(first.path()?.as_ref(), Path::new("file"));
        assert_eq!(std::io::read_to_string(&mut first)?, "hello");
        assert!(entries.next().is_none());
        assert!(archive(&root, Vec::new(), 4).is_err());
        let link = root.join("link");
        std::os::unix::fs::symlink("../private", &link)?;
        assert!(archive(&root, Vec::new(), 100).is_err());
        fs::remove_file(&link)?;
        fs::hard_link(tmp.path().join("private"), link)?;
        assert!(archive(&root, Vec::new(), 100).is_err());
        Ok(())
    }
}
