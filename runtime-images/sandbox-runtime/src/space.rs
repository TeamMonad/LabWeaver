//! Runtime-owned headroom on the shared data volume.
//!
//! `/var/lib/lw-runtime` is a root-only subPath of the same PVC as `/workspace`, so a user
//! can fill the filesystem the runtime persists receipts and output on. Receipts and output
//! must survive Pod restarts, so they cannot move to an emptyDir. Instead PID1 keeps a
//! preallocated `reserve` file there that only the runtime can shrink: a runtime write that
//! fails with ENOSPC/EDQUOT returns one chunk to the filesystem and retries.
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

/// Runtime-state writes on the data volume and what happens once the reserve is spent.
#[derive(Clone)]
pub struct Space {
    reserve: PathBuf,
    /// PID1 request paths fail with ENOSPC (reported as `quota_exceeded`) instead of holding
    /// the engine lock. Execution supervisors wait for space: their receipt and output are
    /// never dropped or misreported, and the user can still free space through the file API
    /// or a terminal, which do not queue behind executions.
    wait: bool,
    /// Test-only: the next N attempts fail with ENOSPC before reaching the filesystem.
    #[cfg(test)]
    faults: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Space {
    /// `root` is the runtime state directory; the reserve lives directly inside it.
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

    /// Grow the reserve back to `RESERVE_BYTES` in chunks; stops quietly when the volume is full.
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
                // A failed fallocate may leave allocated blocks beyond the size; drop them.
                file.set_len(length)?;
                return if is_full(&error) { Ok(()) } else { Err(error) };
            }
            length += step;
        }
        Ok(())
    }

    /// Return one chunk of the reserve to the filesystem; false when nothing is left.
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
    /// Test-only: make the next `count` write attempts fail with ENOSPC.
    #[cfg(test)]
    pub fn inject_full(&self, count: usize) {
        self.faults
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Run an idempotent runtime-state write, spending the reserve on ENOSPC/EDQUOT.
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

    /// Append `bytes` at the current end of `file` and sync. A failed attempt is truncated
    /// back, so a retry never duplicates bytes or leaves a partial JSON line behind.
    pub fn append(&self, file: &File, bytes: &[u8]) -> io::Result<()> {
        let end = file.metadata()?.len();
        self.run(|| {
            let result = file
                .write_all_at(bytes, end)
                .and_then(|()| file.sync_data());
            if result.is_err() {
                // Best effort: the retry rewrites the same offset either way.
                let _ = file.set_len(end);
            }
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("lw-runtime-space-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&dir)?;
        Ok(dir)
    }
    fn reserved(dir: &Path) -> io::Result<u64> {
        Ok(std::fs::metadata(dir.join("reserve"))?.len())
    }

    #[test]
    fn enospc_spends_reserve_chunks_then_reports_full() -> io::Result<()> {
        let dir = scratch()?;
        let space = Space::new(&dir, false);
        space.replenish()?;
        assert_eq!(reserved(&dir)?, RESERVE_BYTES);
        space.inject_full(2);
        assert_eq!(space.run(|| Ok(7))?, 7);
        assert_eq!(reserved(&dir)?, RESERVE_BYTES - 2 * CHUNK);
        // Persistently full: the whole reserve is returned, then PID1 paths see ENOSPC.
        space.inject_full(usize::MAX);
        let error = space.run(|| Ok(())).err();
        assert!(error.as_ref().is_some_and(is_full), "{error:?}");
        assert_eq!(reserved(&dir)?, 0);
        space.inject_full(0);
        // Replenishing restores the reserve once space is free again.
        space.replenish()?;
        assert_eq!(reserved(&dir)?, RESERVE_BYTES);
        // Other errors are never retried and never spend the reserve.
        let mut calls = 0;
        let error = space
            .run(|| {
                calls += 1;
                Err::<(), _>(io::Error::from_raw_os_error(libc::EIO))
            })
            .err();
        assert_eq!(error.and_then(|e| e.raw_os_error()), Some(libc::EIO));
        assert_eq!(calls, 1);
        assert_eq!(reserved(&dir)?, RESERVE_BYTES);
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn waiting_writer_survives_an_exhausted_reserve() -> io::Result<()> {
        let dir = scratch()?;
        // No reserve at all: a supervisor write waits for space instead of failing.
        let space = Space::new(&dir, true);
        space.inject_full(2);
        let mut attempts = 0;
        space.run(|| {
            attempts += 1;
            Ok(())
        })?;
        assert_eq!(
            attempts, 1,
            "the write reaches the filesystem once space is back"
        );
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn append_retries_are_idempotent() -> io::Result<()> {
        let dir = scratch()?;
        let path = dir.join("events.jsonl");
        std::fs::write(&path, b"{\"id\":1}\n")?;
        let file = OpenOptions::new().write(true).open(&path)?;
        let space = Space::new(&dir, false);
        space.replenish()?;
        space.inject_full(3);
        space.append(&file, b"{\"id\":2}\n")?;
        assert_eq!(std::fs::read(&path)?, b"{\"id\":1}\n{\"id\":2}\n");
        std::fs::remove_dir_all(dir)
    }
}
