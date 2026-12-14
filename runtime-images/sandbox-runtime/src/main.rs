mod desktop;
mod docker;
mod execution;
mod files;
mod grade;
mod pi;
mod pi_config;
mod pi_process;
use sandbox_runtime::protocol;
mod security;
mod space;
mod ssh;
mod terminal;
mod toolbox;
mod user;
use protocol::{Request, Result, failure, reply};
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
const SOCKET: &str = "/run/labweaver/control.sock";
const STATE: &str = "/var/lib/lw-runtime";
const WORK: &str = "/workspace";
fn main() {
    if let Err(error) = run() {
        eprintln!("lw-runtime: {error}");
        if let Some(diagnostic) = error.downcast_ref::<user::Diagnostic>() {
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
        Some("serve") => serve(args.get(2).is_some_and(|arg| arg == "--desktop")),
        Some("desktop-session") => desktop::session(false),
        Some("grade") => grade::run(args),
        Some("request") => {
            let socket = UnixStream::connect(SOCKET)?;
            let mut input = socket.try_clone()?;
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
        Some("pi-supervise") => pi_process::supervise(
            args.get(2).ok_or("missing sessionId")?.parse()?,
            args.get(3).ok_or("missing pi mode")?,
            args.get(4).ok_or("missing resume flag")?.parse()?,
            args.get(5).ok_or("missing incarnation")?.parse()?,
        ),
        Some("pi-config") => pi_config::install(),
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
#[derive(Clone)]
enum Backend {
    Sandbox(Arc<Mutex<execution::Engine>>),
    Agent(Arc<pi::Manager>),
}
fn serve(desktop: bool) -> Result<()> {
    if std::process::id() != 1 {
        return Err(
            "serve must be container PID1 (restart the container, not an in-container daemon)"
                .into(),
        );
    }
    let agent = pi::enabled();
    let context = if agent {
        security::agent_caps()?;
        let context = user::Context::load()?;
        pi_config::validate(&context)?;
        context
    } else {
        let context = user::prepare()?;
        security::root_caps()?;
        context
    };
    let gid = context.account.gid;
    private_dir(Path::new(STATE))?;
    private_dir(Path::new("/run/labweaver"))?;
    fs::set_permissions("/run/labweaver", fs::Permissions::from_mode(0o755))?;
    fs::create_dir_all(WORK)?;
    security::chown(Path::new(WORK), user::UID, gid)?;
    fs::create_dir_all("/run/labweaver/activity")?;
    security::chown(Path::new("/run/labweaver/activity"), user::UID, gid)?;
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
    let backend = if agent {
        Backend::Agent(pi::Manager::load(expiry)?)
    } else {
        let user_env = user::load_user_env()?;
        ssh::start(gid, context.no_new_privs())?;
        if desktop {
            desktop::start()?;
        }
        if context.docker != user::DockerMode::None {
            docker::start()?;
        }
        let mut engine =
            execution::Engine::load(PathBuf::from(STATE), expiry, timeout_cap, context, user_env)?;
        engine.recover()?;
        let engine = Arc::new(Mutex::new(engine));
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
        Backend::Sandbox(engine)
    };
    let uploads = Arc::new(Mutex::new(()));
    if Path::new(SOCKET).exists() {
        fs::remove_file(SOCKET)?;
    }
    let listener = UnixListener::bind(SOCKET)?;
    fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600))?;
    for socket in listener.incoming() {
        let socket = socket?;
        let backend = backend.clone();
        let uploads = Arc::clone(&uploads);
        std::thread::spawn(move || {
            if let Err(error) = connection(&socket, backend, uploads) {
                let _ = reply(&mut &socket, &failure(error.as_ref()));
            }
        });
    }
    Ok(())
}
fn connection(mut socket: &UnixStream, backend: Backend, uploads: Arc<Mutex<()>>) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(120)))?;
    let mut input = BufReader::new(socket);
    let mut line = Vec::new();
    (&mut input).take(65537).read_until(b'\n', &mut line)?;
    if line.len() > 65536 || line.last() != Some(&b'\n') {
        return Err("invalid_argument: JSON line too large or incomplete".into());
    }
    // Malformed credential values must never be echoed in a parser diagnostic.
    let request: Request =
        serde_json::from_slice(&line).map_err(|_| "invalid_argument: malformed runtime request")?;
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
            eprintln!("runtime file helper exited without a complete response: {status}");
        }
        return Ok(());
    }
    let value = match backend {
        Backend::Agent(manager) if request.is_pi() => manager.handle(request)?,
        Backend::Sandbox(engine) if !request.is_pi() => engine
            .lock()
            .map_err(|_| "engine lock poisoned")?
            .handle(request)?,
        _ => return Err("forbidden: operation is unavailable on this resource".into()),
    };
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
