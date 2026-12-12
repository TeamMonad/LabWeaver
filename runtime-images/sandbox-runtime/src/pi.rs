//! Runtime-owned native pi sessions. Only PID1 can access the transport journal.
use crate::{
    execution, pi_config, pi_process,
    protocol::{self, PiMode, ProcessIdentity, Request, Result},
    user,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const LOGS: &str = "/var/lib/lw-runtime/pi";
const RECORD_CAP: u64 = 1024 * 1024;
const OUTPUT_CAP: u64 = 64 * RECORD_CAP;
const LEASE: Duration = Duration::from_secs(30);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
extern "C" fn shutdown(_: i32) {
    SHUTDOWN.store(true, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    std::env::var("LW_PI_AGENT").as_deref() == Ok("true")
}

pub fn dir(id: Uuid) -> PathBuf {
    Path::new(LOGS).join(id.to_string())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    session_id: Uuid,
    mode: PiMode,
    status: String,
    terminal_id: Option<Uuid>,
    next_offset: u64,
    incarnation: Uuid,
    session: Option<String>,
    socket_path: Option<String>,
    attach_argv: Option<Vec<String>>,
}

impl Record {
    fn persist(&self) -> Result<()> {
        save(&dir(self.session_id).join("state.json"), self)
    }

    fn recover(&mut self, path: &Path) -> Result<()> {
        // Discard an incomplete tail if PID1 died between append and commit.
        let output = OpenOptions::new()
            .write(true)
            .open(path.join("stdout.jsonl"))?;
        match output.metadata()?.len().cmp(&self.next_offset) {
            std::cmp::Ordering::Less => return Err("truncated native pi journal".into()),
            std::cmp::Ordering::Greater => output.set_len(self.next_offset)?,
            std::cmp::Ordering::Equal => {}
        }
        if matches!(self.status.as_str(), "running" | "stopping") {
            self.status = if self.status == "stopping"
                && pi_process::receipt(self.session_id, self.incarnation).is_file()
            {
                "stopped"
            } else {
                "interrupted"
            }
            .into();
            self.persist()?;
        }
        Ok(())
    }
}

struct Session {
    record: Record,
    supervisor: Option<ProcessIdentity>,
    input: Option<ChildStdin>,
    writer: Option<(Uuid, Instant)>,
}
impl Session {
    fn owns(&self, writer: Uuid) -> bool {
        self.record.status == "running"
            && self
                .writer
                .is_some_and(|(owner, since)| owner == writer && since.elapsed() < LEASE)
    }

    fn stop(&mut self) -> Result<()> {
        if self.record.status == "running" {
            if let Some(supervisor) = &self.supervisor {
                execution::signal(supervisor, libc::SIGTERM);
            }
            self.input = None;
            self.writer = None;
            self.record.status = "stopping".into();
            self.record.persist()?;
        }
        Ok(())
    }
}

pub struct Manager {
    expiry: i64,
    sessions: Mutex<BTreeMap<Uuid, Session>>,
}

impl Manager {
    pub fn load(expiry: i64) -> Result<Arc<Self>> {
        pi_config::prepare()?;
        crate::private_dir(Path::new(LOGS))?;
        let mut sessions = BTreeMap::new();
        for entry in fs::read_dir(LOGS)? {
            let path = entry?.path();
            let state = path.join("state.json");
            if !state.try_exists()? {
                continue;
            }
            let mut record: Record = serde_json::from_reader(File::open(state)?)?;
            if dir(record.session_id) != path {
                return Err("pi journal session identity mismatch".into());
            }
            record.recover(&path)?;
            sessions.insert(
                record.session_id,
                Session {
                    record,
                    supervisor: None,
                    input: None,
                    writer: None,
                },
            );
        }
        let manager = Arc::new(Self {
            expiry,
            sessions: Mutex::new(sessions),
        });
        unsafe {
            libc::signal(libc::SIGTERM, shutdown as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, shutdown as *const () as libc::sighandler_t);
        }
        let scheduler = Arc::clone(&manager);
        std::thread::spawn(move || {
            loop {
                if scheduler.expired() {
                    let mut sessions = scheduler.sessions.lock().unwrap_or_else(|_| fatal());
                    for session in sessions.values_mut() {
                        if let Err(error) = session.stop() {
                            eprintln!("pi lifetime enforcement: {error}");
                        }
                    }
                    if SHUTDOWN.load(Ordering::Relaxed)
                        && sessions
                            .values()
                            .all(|session| session.supervisor.is_none())
                    {
                        std::process::exit(0);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Ok(manager)
    }

    fn expired(&self) -> bool {
        SHUTDOWN.load(Ordering::Relaxed) || protocol::epoch() >= self.expiry
    }

    pub fn handle(self: &Arc<Self>, request: Request) -> Result<Value> {
        if let Request::PiCredentials { credentials } = &request {
            if self.expired() {
                return Err("conflict: maxLifetime reached".into());
            }
            pi_config::configure(Some(credentials))?;
            return Ok(json!({"configured": true}));
        }
        let (id, delivery) = match &request {
            Request::PiStart {
                session_id,
                delivery_id,
                ..
            }
            | Request::PiStop {
                session_id,
                delivery_id,
            }
            | Request::PiWriterAcquire {
                session_id,
                delivery_id,
                ..
            }
            | Request::PiWriterRelease {
                session_id,
                delivery_id,
                ..
            } => (*session_id, *delivery_id),
            Request::PiInput {
                session_id,
                delivery_id,
                ..
            } => (*session_id, Some(*delivery_id)),
            Request::PiStatus { session_id }
            | Request::PiOutput { session_id, .. }
            | Request::PiWriterRenew { session_id, .. } => (*session_id, None),
            _ => return Err("forbidden: not a native pi operation".into()),
        };
        let mut sessions = self.sessions.lock().map_err(|_| "pi lock poisoned")?;
        // Mark a mutation pending durably before exposing any side effect. A
        // caller retrying an uncertain delivery must never write a second LF.
        let receipt = if let Some(delivery) = delivery {
            let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&request)?));
            let receipts = dir(id).join("deliveries");
            let path = receipts.join(format!("{delivery}.json"));
            if path.try_exists()? {
                return replay(&path, &digest);
            }
            if !receipts.try_exists()? {
                fs::create_dir_all(&receipts)?;
                File::open(dir(id))?.sync_all()?;
                File::open(LOGS)?.sync_all()?;
            }
            save(&path, &json!({"requestSha256":digest,"state":"pending"}))?;
            Some((path, digest))
        } else {
            None
        };
        let result = if self.expired()
            && !matches!(
                request,
                Request::PiStatus { .. }
                    | Request::PiOutput { .. }
                    | Request::PiStop { .. }
                    | Request::PiWriterRelease { .. }
            ) {
            Err("conflict: maxLifetime reached".into())
        } else if let Request::PiInput {
            writer_id, record, ..
        } = request
        {
            self.input(sessions, id, writer_id, &record)
        } else {
            self.control(&mut sessions, id, request)
        };
        if let Some((path, digest)) = receipt {
            let value = match &result {
                Ok(response) => {
                    json!({"requestSha256":digest,"state":"delivered","response":response})
                }
                Err(error) => {
                    json!({"requestSha256":digest,"state":"failed","error":error.to_string()})
                }
            };
            save(&path, &value)?;
        }
        result
    }

    fn control(
        self: &Arc<Self>,
        sessions: &mut BTreeMap<Uuid, Session>,
        id: Uuid,
        request: Request,
    ) -> Result<Value> {
        if let Request::PiStart { mode, resume, .. } = request {
            return self.start(sessions, id, mode, resume);
        }
        let session = sessions.get_mut(&id).ok_or("not_found: pi session")?;
        match request {
            Request::PiStatus { .. } => {}
            Request::PiStop { .. } => session.stop()?,
            Request::PiWriterAcquire { writer_id, .. } => {
                if session.record.mode != PiMode::Rpc || session.record.status != "running" {
                    return Err("conflict: rpc session is not running".into());
                }
                if session.input.is_none()
                    || session
                        .writer
                        .is_some_and(|(owner, since)| owner != writer_id && since.elapsed() < LEASE)
                {
                    return Err("conflict: pi rpc already has a writer".into());
                }
                session.writer = Some((writer_id, Instant::now()));
            }
            Request::PiWriterRenew { writer_id, .. } => {
                if !session.owns(writer_id) {
                    return Err(
                        "conflict: pi writer lease expired or belongs to another connection".into(),
                    );
                }
                session.writer = Some((writer_id, Instant::now()));
            }
            Request::PiWriterRelease { writer_id, .. } => {
                if session.writer.is_some_and(|(owner, _)| owner != writer_id) {
                    return Err("conflict: writer owner differs".into());
                }
                session.writer = None;
            }
            Request::PiOutput { after, limit, .. } => return output(&session.record, after, limit),
            _ => return Err("invalid_argument: not a pi control".into()),
        }
        Ok(serde_json::to_value(&session.record)?)
    }

    fn input(
        &self,
        mut sessions: std::sync::MutexGuard<'_, BTreeMap<Uuid, Session>>,
        id: Uuid,
        writer: Uuid,
        record: &Value,
    ) -> Result<Value> {
        if !record.is_object() {
            return Err("invalid_argument: rpc record must be a JSON object".into());
        }
        let mut bytes = serde_json::to_vec(record)?;
        bytes.push(b'\n');
        let session = sessions.get_mut(&id).ok_or("not_found: pi session")?;
        if !session.owns(writer) {
            return Err("conflict: acquire rpc writer first".into());
        }
        let mut input = session
            .input
            .take()
            .ok_or("conflict: another command is being written")?;
        let incarnation = session.record.incarnation;
        session.writer = Some((writer, Instant::now()));
        // Backpressure must not block output draining, stop, or other sessions.
        drop(sessions);
        let written = write_command(&mut input, &bytes);
        let mut sessions = self.sessions.lock().map_err(|_| "pi lock poisoned")?;
        let session = sessions.get_mut(&id).ok_or("not_found: pi session")?;
        if session.record.incarnation != incarnation {
            return Err("delivery_interrupted: native pi restarted during delivery".into());
        }
        if written.is_err() {
            session.stop()?;
            return Err("delivery_interrupted: native pi input may be incomplete; do not automatically resend".into());
        }
        if session.record.status == "running" {
            session.input = Some(input);
        }
        Ok(serde_json::to_value(&session.record)?)
    }

    fn start(
        self: &Arc<Self>,
        sessions: &mut BTreeMap<Uuid, Session>,
        id: Uuid,
        mode: PiMode,
        resume: bool,
    ) -> Result<Value> {
        if let Some(session) = sessions.get(&id) {
            if session.record.mode != mode {
                return Err("conflict: pi mode is immutable".into());
            }
            if !resume {
                return Ok(serde_json::to_value(&session.record)?);
            }
            if session.supervisor.is_some() {
                return Err("conflict: pi must fully exit before resume".into());
            }
        } else if resume {
            return Err("not_found: cannot resume unknown pi session".into());
        }
        pi_config::session(id)?;
        crate::private_dir(&dir(id))?;
        File::open(LOGS)?.sync_all()?;
        let output = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir(id).join("stdout.jsonl"))?;
        let terminal_id = (mode == PiMode::Interactive).then_some(id);
        let incarnation = Uuid::now_v7();
        let mut record = Record {
            session_id: id,
            mode,
            status: "running".into(),
            terminal_id,
            next_offset: output.metadata()?.len(),
            incarnation,
            session: terminal_id.map(|id| format!("t-{}", id.simple())),
            socket_path: terminal_id.map(pi_process::socket),
            attach_argv: terminal_id.map(|id| {
                vec![
                    user::RUNTIME.into(),
                    "terminal-attach".into(),
                    id.to_string(),
                ]
            }),
        };
        let (mut ready, sender) = UnixStream::pair()?;
        ready.set_read_timeout(Some(Duration::from_secs(8)))?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "pi-supervise",
                &id.to_string(),
                if mode == PiMode::Rpc {
                    "rpc"
                } else {
                    "interactive"
                },
                if resume { "true" } else { "false" },
                &incarnation.to_string(),
            ])
            .env_clear()
            .env("LW_PI_AGENT", "true")
            .current_dir("/")
            .stdin(if mode == PiMode::Rpc {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::from(OwnedFd::from(sender)));
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        drop(command);
        let supervisor =
            execution::identity(i32::try_from(child.id())?).unwrap_or_else(|_| fatal());
        let mut ack = [0];
        let started = ready.read_exact(&mut ack).is_ok() && ack == [b'+'];
        if !started {
            record.status = "failed".into();
            execution::signal(&supervisor, libc::SIGTERM);
        }
        record.persist().unwrap_or_else(|_| fatal());
        let result = serde_json::to_value(&record)?;
        sessions.insert(
            id,
            Session {
                record,
                supervisor: Some(supervisor),
                input: child.stdin.take(),
                writer: None,
            },
        );
        let manager = Arc::clone(self);
        std::thread::spawn(move || manager.monitor(id, incarnation, child, output));
        if !started {
            return Err("native pi startup failed".into());
        }
        Ok(result)
    }

    fn monitor(self: Arc<Self>, id: Uuid, incarnation: Uuid, mut child: Child, output: File) {
        let stdout = child.stdout.take().unwrap_or_else(|| fatal());
        let manager = Arc::clone(&self);
        let drain = std::thread::spawn(move || {
            let result = manager.pump(id, stdout, output);
            if result.is_err() {
                let sessions = manager.sessions.lock().unwrap_or_else(|_| fatal());
                if let Some(supervisor) = &sessions[&id].supervisor {
                    execution::signal(supervisor, libc::SIGTERM);
                }
            }
            result
        });
        // Wait independently of stdout: a lost supervisor can leave a detached
        // child holding the pipe open. Never report that such a tree was reaped.
        let status = child.wait().unwrap_or_else(|_| fatal());
        if !pi_process::receipt(id, incarnation).is_file() {
            fatal();
        }
        let drained = drain.join().is_ok_and(|result| result.is_ok());
        let mut sessions = self.sessions.lock().unwrap_or_else(|_| fatal());
        let session = sessions.get_mut(&id).unwrap_or_else(|| fatal());
        session.record.status = if session.record.status == "stopping" {
            "stopped"
        } else if !drained {
            "protocol_failed"
        } else if status.success() {
            "exited"
        } else {
            "failed"
        }
        .into();
        session.input = None;
        session.writer = None;
        session.supervisor = None;
        if let Err(error) = session.record.persist() {
            eprintln!("pi state persistence: {error}");
        }
    }

    fn pump(&self, id: Uuid, stdout: impl Read, mut log: File) -> Result<()> {
        let mut reader = BufReader::new(stdout);
        let mut bytes = Vec::new();
        while let Some((count, _)) = frame(&mut reader, &mut bytes)? {
            let mut sessions = self.sessions.lock().map_err(|_| "pi lock poisoned")?;
            let session = sessions.get_mut(&id).ok_or("pi session missing")?;
            let offset = session.record.next_offset;
            if offset + count > OUTPUT_CAP {
                return Err("output_limit_exceeded".into());
            }
            if let Err(error) = log.write_all(&bytes).and_then(|_| log.sync_data()) {
                log.set_len(offset)?;
                return Err(error.into());
            }
            session.record.next_offset += count;
            session.record.persist()?;
        }
        Ok(())
    }
}

fn fatal() -> ! {
    eprintln!("native pi lost process ownership or cleanup evidence; stopping PID1");
    std::process::exit(70)
}

fn write_command(input: &mut ChildStdin, bytes: &[u8]) -> io::Result<()> {
    let fd = input.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let deadline = Instant::now() + LEASE;
    let mut remaining = bytes;
    while !remaining.is_empty() {
        match input.write(remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => remaining = &remaining[count..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut poll, 1, 100) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let temp = path.with_extension(format!("{}.pending", Uuid::now_v7()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> Result<()> {
        serde_json::to_writer(&mut file, value)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        File::open(path.parent().ok_or("missing pi journal parent")?)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn replay(path: &Path, digest: &str) -> Result<Value> {
    let mut receipt: Value = serde_json::from_reader(File::open(path)?)
        .map_err(|_| "delivery_interrupted: incomplete native pi receipt")?;
    if receipt["requestSha256"].as_str() != Some(digest) {
        return Err("conflict: deliveryId belongs to another native pi request".into());
    }
    match receipt["state"].as_str() {
        Some("delivered") => Ok(receipt["response"].take()),
        Some("failed") => Err(receipt["error"].as_str()
            .ok_or("delivery_interrupted: incomplete failed delivery")?.to_owned().into()),
        _ => Err("delivery_interrupted: native pi acknowledgement is uncertain; do not automatically resend".into()),
    }
}

fn frame(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> Result<Option<(u64, Value)>> {
    bytes.clear();
    let count = reader.take(RECORD_CAP + 1).read_until(b'\n', bytes)? as u64;
    if count == 0 {
        return Ok(None);
    }
    if count > RECORD_CAP || bytes.last() != Some(&b'\n') {
        return Err("invalid pi JSONL framing".into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "invalid pi JSONL record")?;
    if !value.is_object() {
        return Err("pi record must be an object".into());
    }
    Ok(Some((count, value)))
}

fn output(record: &Record, after: u64, limit: u32) -> Result<Value> {
    if !(1..=100).contains(&limit) || after > record.next_offset {
        return Err("invalid_argument: invalid pi output offset or limit".into());
    }
    let mut file = BufReader::new(File::open(dir(record.session_id).join("stdout.jsonl"))?);
    if after > 0 {
        file.seek(SeekFrom::Start(after - 1))?;
        let mut byte = [0];
        file.read_exact(&mut byte)?;
        if byte[0] != b'\n' {
            return Err("invalid_argument: offset is not a record boundary".into());
        }
    }
    let mut records = Vec::new();
    let mut offset = after;
    let mut bytes = Vec::new();
    for _ in 0..limit {
        // Leave room for framing below Resource's 8 MiB response limit.
        if offset == record.next_offset || offset - after >= 4 * RECORD_CAP {
            break;
        }
        let (count, value) = frame(&mut file, &mut bytes)?.ok_or("truncated native pi output")?;
        let next = offset + count;
        records.push(json!({"offset":offset,"nextOffset":next,"record":value}));
        offset = next;
    }
    Ok(json!({"records":records,"nextOffset":offset,"status":record.status}))
}
