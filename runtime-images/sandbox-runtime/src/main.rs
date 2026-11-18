//! Root-owned execution and file transport for the sandbox data plane.
mod docker;
mod execution;
mod files;
mod grade;
use sandbox_runtime::protocol;
mod security;
mod space;
mod terminal;
mod toolbox;
mod user;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use protocol::{Request, Result, failure, reply};

const SOCKET: &str = "/run/labweaver/control.sock";
const STATE: &str = "/var/lib/lw-runtime";
const WORK: &str = "/workspace";

fn main() {
    if let Err(error) = run() {
        eprintln!("lw-runtime: {error}");
        if let Some(diagnostic) = error.downcast_ref::<user::Diagnostic>() {
            // Resource reads the terminated container message; no values are included.
            let _ = fs::write(
                "/dev/termination-log",
                serde_json::json!({"diagnosticCode": diagnostic.code}).to_string(),
            );
        }
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("serve") => serve(),
        Some("grade") => grade::run(args),
        Some("request") => {
            let socket = UnixStream::connect(SOCKET)?;
            let mut input = socket.try_clone()?;
            // stdin is a JSON line followed by raw fileWrite bytes, never a JSON byte array.
            let sender = std::thread::spawn(move || -> io::Result<()> {
                io::copy(&mut io::stdin().lock(), &mut input)?;
                input.shutdown(Shutdown::Write)
            });
            io::copy(&mut &socket, &mut io::stdout().lock())?;
            sender
                .join()
                .map_err(|_| io::Error::other("stdin thread failed"))??;
            Ok(())
        }
        Some("supervise") => {
            execution::supervise(Path::new(args.get(2).ok_or("missing directory")?))
        }
        Some("docker-supervise") => docker::supervise(),
        Some("install-toolbox") => {
            toolbox::install(Path::new(args.get(2).ok_or("missing destination")?))
        }
        Some("selftest") => toolbox::selftest(),
        Some("file-helper") => {
            security::drop_user(user::Account::resolve()?.gid, true)?;
            let request: Request = serde_json::from_str(args.get(2).ok_or("missing request")?)?;
            let mut input = io::stdin().lock();
            let mut output = ResponseWriter {
                inner: io::stdout().lock(),
                started: false,
            };
            if let Err(error) = files::handle(request, &mut input, &mut output) {
                if output.started {
                    return Err(error);
                }
                reply(&mut output, &failure(error.as_ref()))?;
            }
            Ok(())
        }
        Some("terminal-attach") => {
            terminal::attach(args.get(2).ok_or("missing terminalId")?.parse()?)
        }
        _ => Err(
            "usage: lw-runtime serve|request|install-toolbox <dest>|selftest|grade -- <argv>"
                .into(),
        ),
    }
}

fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: name is a valid NUL-terminated pathname.
    if unsafe { libc::chown(name.as_ptr(), 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn serve() -> Result<()> {
    if std::process::id() != 1 {
        return Err(
            "serve must be container PID1 (restart the container, not an in-container daemon)"
                .into(),
        );
    }
    // Account, sudoers and Docker prerequisites are written before capabilities shrink.
    let context = user::prepare()?;
    let gid = context.account.gid;
    // The Secret is read exactly once and kept in memory; values are never logged.
    let user_env = user::load_user_env()?;
    security::root_caps()?;
    private_dir(Path::new(STATE))?;
    private_dir(Path::new("/run/labweaver"))?;
    // Public traversal is needed for the UID1000 tmux socket; control.sock stays 0600.
    fs::set_permissions("/run/labweaver", fs::Permissions::from_mode(0o755))?;
    fs::create_dir_all(WORK)?;
    security::chown(Path::new(WORK), user::UID, gid)?;
    fs::create_dir_all("/run/labweaver/activity")?;
    security::chown(Path::new("/run/labweaver/activity"), user::UID, gid)?;
    if context.docker != user::DockerMode::None {
        docker::start()?;
    }
    let expiry = std::env::var("LW_MAX_EXPIRES_AT")?;
    let expiry = protocol::timestamp(&expiry)?;
    let timeout_cap = std::env::var("LW_MAX_TIMEOUT_SECONDS")
        .unwrap_or_else(|_| "3600".into())
        .parse::<u64>()?;
    if timeout_cap == 0 {
        return Err("timeout cap must be positive".into());
    }
    let lock = File::create(Path::new(STATE).join("serve.lock"))?;
    use std::os::fd::AsRawFd;
    // SAFETY: valid fd, flock retained until serve exits.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another runtime owns state".into());
    }
    let mut engine =
        execution::Engine::load(PathBuf::from(STATE), expiry, timeout_cap, context, user_env)?;
    engine.recover()?;
    let engine = Arc::new(Mutex::new(engine));
    // Separate from the scheduler lock: a large upload must not delay deadlines.
    let uploads = Arc::new(Mutex::new(()));
    let scheduler = Arc::clone(&engine);
    std::thread::spawn(move || {
        loop {
            if let Ok(mut engine) = scheduler.lock()
                && let Err(error) = engine.tick()
            {
                eprintln!("runtime scheduler: {error}");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    if Path::new(SOCKET).exists() {
        fs::remove_file(SOCKET)?;
    }
    let listener = UnixListener::bind(SOCKET)?;
    fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600))?;
    for socket in listener.incoming() {
        let socket = socket?;
        let engine = Arc::clone(&engine);
        let uploads = Arc::clone(&uploads);
        std::thread::spawn(move || {
            if let Err(error) = connection(&socket, engine, uploads) {
                let _ = reply(&mut &socket, &failure(error.as_ref()));
            }
        });
    }
    Ok(())
}

fn connection(
    mut socket: &UnixStream,
    engine: Arc<Mutex<execution::Engine>>,
    uploads: Arc<Mutex<()>>,
) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(120)))?;
    let mut input = BufReader::new(socket);
    let mut line = Vec::new();
    (&mut input).take(65537).read_until(b'\n', &mut line)?;
    if line.len() > 65536 || line.last() != Some(&b'\n') {
        return Err("invalid_argument: JSON line too large or incomplete".into());
    }
    let request: Request = serde_json::from_slice(&line)?;
    if request.is_file() {
        let _upload = if matches!(request, Request::FileWrite { .. }) {
            Some(uploads.lock().map_err(|_| "upload lock poisoned")?)
        } else {
            None
        };
        let mut helper = Command::new(std::env::current_exe()?);
        helper
            .arg("file-helper")
            .arg(serde_json::to_string(&request)?);
        // A pipe preserves any payload bytes buffered by the JSON line reader.
        let out: OwnedFd = socket.try_clone()?.into();
        let mut child = helper
            .stdin(Stdio::piped())
            .stdout(Stdio::from(out))
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("missing helper stdin")?;
        let _ = io::copy(&mut input, &mut stdin);
        drop(stdin);
        let status = child.wait()?;
        if !status.success() {
            // A helper may already have emitted a length-delimited binary header.
            // Close on failure; never append JSON into its raw byte payload.
            eprintln!("runtime file helper exited without a complete response: {status}");
        }
        return Ok(());
    }
    let value = engine
        .lock()
        .map_err(|_| "engine lock poisoned")?
        .handle(request)?;
    reply(&mut socket, &serde_json::json!({"ok":true,"result":value}))
}

struct ResponseWriter<W> {
    inner: W,
    started: bool,
}
impl<W: std::io::Write> std::io::Write for ResponseWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.started |= count != 0;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
