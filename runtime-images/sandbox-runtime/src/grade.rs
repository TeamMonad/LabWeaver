//! Trusted batch grader lifecycle around the existing UID1000 runtime transport.
use crate::protocol::Result;
use std::{
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stopped(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}
pub fn run(mut args: Vec<String>) -> Result<()> {
    if std::process::id() != 1 {
        return Err("grade must be container PID1".into());
    }
    args.drain(..2);
    if args.first().is_some_and(|arg| arg == "--") {
        args.remove(0);
    }
    if args.is_empty() {
        return Err("usage: lw-runtime grade -- <trusted grader argv>".into());
    }
    crate::security::root_caps()?;
    crate::private_dir(Path::new("/grader/private"))?;
    crate::private_dir(Path::new("/grader/results"))?;
    // SAFETY: handlers only perform an atomic store and the process is PID1.
    unsafe {
        libc::signal(libc::SIGTERM, stopped as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stopped as *const () as libc::sighandler_t);
    }
    let argv = args;
    std::thread::spawn(move || {
        let status = supervise(&argv).unwrap_or_else(|e| {
            eprintln!("trusted grader lifecycle failed: {e}");
            1
        });
        // Stop the scheduler from treating the supervisor's death below as a crash.
        crate::execution::SHUTTING_DOWN.store(true, Ordering::SeqCst);
        // Only this PID namespace is targeted. PID1 is excluded by kill(-1).
        // Student children may have reparented or changed process groups; neither avoids cleanup.
        unsafe {
            libc::kill(-1, libc::SIGTERM);
        }
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if reap() {
                finish(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe {
            libc::kill(-1, libc::SIGKILL);
        }
        // Reap until no descendants remain. Never report completion before they have exited.
        while !reap() {
            unsafe {
                libc::kill(-1, libc::SIGKILL);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        finish(status);
    });
    crate::serve()
}
fn supervise(argv: &[String]) -> Result<i32> {
    let until = Instant::now() + Duration::from_secs(30);
    while !Path::new("/run/labweaver/control.sock").exists() {
        if STOP.load(Ordering::Relaxed) || Instant::now() >= until {
            return Err("runtime socket not ready".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut grader = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir("/grader/private")
        .spawn()?;
    loop {
        if STOP.load(Ordering::Relaxed) {
            return Ok(143);
        }
        if let Some(status) = grader.try_wait()? {
            use std::os::unix::process::ExitStatusExt;
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn reap() -> bool {
    loop {
        let mut status = 0;
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid > 0 {
            continue;
        }
        return pid < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
    }
}

fn finish(status: i32) -> ! {
    let result = (|| -> Result<()> {
        use std::{
            fs::{File, OpenOptions},
            io::Write,
            os::unix::fs::OpenOptionsExt,
        };
        let directory = Path::new("/grader/results");
        let temporary = directory.join(format!(".lw-grader-complete-{}.tmp", uuid::Uuid::now_v7()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        serde_json::to_writer(
            &mut file,
            &serde_json::json!({"version":"1","exitCode":status,"completedAt":crate::protocol::now()}),
        )?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(temporary, directory.join(".lw-grader-complete.json"))?;
        File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("grader completion marker failed: {error}");
        std::process::exit(1);
    }
    std::process::exit(status);
}
