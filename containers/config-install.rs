//! Copy projected configuration into process-owned 0600 files for strict secret readers.
use std::{fs, io, os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::Path};
fn main() -> io::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--supervisor-credentials")) {
        fs::DirBuilder::new().recursive(true).mode(0o700)
            .create("/var/lib/labweaver/supervisor-credentials")?;
    }
    let destination = Path::new("/etc/labweaver");
    for entry in fs::read_dir("/run/config-source")? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") || !entry.path().is_file() {
            continue;
        }
        let mut source = fs::File::open(entry.path())?;
        let mut output = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(destination.join(entry.file_name()))?;
        io::copy(&mut source, &mut output)?;
        output.sync_all()?;
    }
    Ok(())
}
