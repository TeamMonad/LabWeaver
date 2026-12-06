use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
pub const RESERVE_BYTES: u64 = 32 * 1024 * 1024;
const CHUNK: u64 = 1024 * 1024;
const WAIT: Duration = Duration::from_secs(1);
#[must_use]
pub fn is_full(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}
#[derive(Clone)]
pub struct Space {
    reserve: PathBuf,
    wait: bool,
    #[cfg(test)]
    faults: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}
impl Space {
    #[must_use]
    pub fn new(root: &Path, wait: bool) -> Self {
        Self {
            reserve: root.join("reserve"),
            wait,
            #[cfg(test)]
            faults: std::sync::Arc::default(),
        }
    }
    #[must_use]
    pub fn fail_fast(&self) -> Self {
        Self {
            wait: false,
            ..self.clone()
        }
    }
    pub fn replenish(&self) -> io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.reserve)?;
        let mut length = file.metadata()?.len();
        while length < RESERVE_BYTES {
            let step = CHUNK.min(RESERVE_BYTES - length);
            // SAFETY: valid fd; mode 0 allocates blocks and extends the size.
            let result = unsafe {
                libc::fallocate(
                    file.as_raw_fd(),
                    0,
                    libc::off_t::try_from(length).map_err(io::Error::other)?,
                    libc::off_t::try_from(step).map_err(io::Error::other)?,
                )
            };
            if result != 0 {
                let error = io::Error::last_os_error();
                file.set_len(length)?;
                return if is_full(&error) { Ok(()) } else { Err(error) };
            }
            length += step;
        }
        Ok(())
    }
    fn release(&self) -> bool {
        let Ok(file) = OpenOptions::new().write(true).open(&self.reserve) else {
            return false;
        };
        match file.metadata() {
            Ok(metadata) if metadata.len() > 0 => {
                file.set_len(metadata.len().saturating_sub(CHUNK)).is_ok()
            }
            _ => false,
        }
    }
    #[cfg(not(test))]
    fn attempt<T>(&self, operation: &mut impl FnMut() -> io::Result<T>) -> io::Result<T> {
        operation()
    }
    #[cfg(test)]
    fn attempt<T>(&self, operation: &mut impl FnMut() -> io::Result<T>) -> io::Result<T> {
        use std::sync::atomic::Ordering;
        if self
            .faults
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        operation()
    }
    #[cfg(test)]
    pub fn inject_full(&self, count: usize) {
        self.faults
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn run<T>(&self, mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        loop {
            match self.attempt(&mut operation) {
                Err(error) if is_full(&error) => {
                    if self.release() {
                        continue;
                    }
                    if !self.wait {
                        return Err(error);
                    }
                    std::thread::sleep(WAIT);
                }
                result => return result,
            }
        }
    }
    pub fn append(&self, file: &File, bytes: &[u8]) -> io::Result<()> {
        let end = file.metadata()?.len();
        self.run(|| {
            let result = file
                .write_all_at(bytes, end)
                .and_then(|()| file.sync_data());
            if result.is_err() {
                let _ = file.set_len(end);
            }
            result
        })
    }
}
