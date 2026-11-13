//! Durable FIFO admission, per-execution subreaper and immutable receipts.
use crate::{
    protocol::{
        self, CancelReason, ExecutionRecord as Record, Generation, ProcessIdentity as Identity,
        Request, Result,
    },
    security,
    user::{self, Context},
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

const OUTPUT_CAP: u64 = 64 * 1024 * 1024;
const CHUNK: usize = 16384;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupted(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}
/// Set by the grade lifecycle before it signals every process in the namespace; the
/// scheduler must then leave supervisor exits to that cleanup instead of exiting PID1.
pub static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", Uuid::now_v7()));
    let mut file = File::create(&temp)?;
    serde_json::to_writer(&mut file, value)?;
    file.sync_all()?;
    fs::rename(&temp, path)?;
    File::open(path.parent().ok_or("no parent")?)?.sync_all()?;
    Ok(())
}
fn load(dir: &Path) -> Result<Record> {
    let receipt = dir.join("receipt.json");
    Ok(serde_json::from_reader(File::open(if receipt.exists() {
        receipt
    } else {
        dir.join("record.json")
    })?)?)
}
fn save(dir: &Path, record: &Record) -> Result<()> {
    atomic(&dir.join("record.json"), record)
}
fn finish(dir: &Path, record: &mut Record, state: &str) -> Result<()> {
    record.state = state.into();
    record.finished_at = Some(protocol::now());
    // Only one supervisor owns this execution; receipt uses create_new and is never overwritten.
    let temp = dir.join(format!("receipt-{}.pending", Uuid::now_v7()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    serde_json::to_writer(&mut file, record)?;
    file.sync_all()?;
    fs::hard_link(&temp, dir.join("receipt.json"))?;
    File::open(dir)?.sync_all()?;
    fs::remove_file(temp)?;
    record_event(dir, "result", record)?;
    Ok(())
}
fn stat(pid: i32) -> Option<(i32, i32, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<_> = text.rsplit_once(") ")?.1.split_whitespace().collect();
    Some((
        fields.get(1)?.parse().ok()?,
        fields.get(2)?.parse().ok()?,
        fields.get(19)?.parse().ok()?,
    ))
}
fn identity(pid: i32) -> Result<Identity> {
    Ok(Identity {
        pid,
        start_ticks: stat(pid).ok_or("process identity unavailable")?.2,
    })
}
fn alive(id: &Identity) -> bool {
    stat(id.pid).is_some_and(|s| s.2 == id.start_ticks)
}
fn signal(id: &Identity, signal: i32) {
    if alive(id) {
        unsafe {
            libc::kill(id.pid, signal);
        }
    }
}
fn descendants(parent: i32) -> Result<Vec<Identity>> {
    let mut processes = BTreeMap::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>()
            && let Some((ppid, _, ticks)) = stat(pid)
        {
            processes.insert(pid, (ppid, ticks));
        }
    }
    let mut parents = vec![parent];
    let mut found = Vec::new();
    while let Some(ppid) = parents.pop() {
        for (&pid, &(p, ticks)) in &processes {
            if p == ppid {
                parents.push(pid);
                found.push(Identity {
                    pid,
                    start_ticks: ticks,
                });
            }
        }
    }
    Ok(found)
}
fn record_event(dir: &Path, kind: &str, record: &Record) -> Result<()> {
    let mut last = 0;
    for line in BufReader::new(File::open(dir.join("events.jsonl"))?).lines() {
        let event: Event = serde_json::from_str(&line?)?;
        last = event.id;
    }
    let mut file = OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))?;
    let payload = json!({"state":record.state,"exitCode":record.exit_code,"diagnosticCode":record.diagnostic_code,"cancelReason":record.cancel_reason});
    serde_json::to_writer(
        &mut file,
        &Event {
            id: last + 1,
            kind: kind.into(),
            offset: 0,
            length: 0,
            payload: Some(payload),
        },
    )?;
    file.write_all(b"\n")?;
    file.sync_data()?;
    Ok(())
}

pub struct Engine {
    root: PathBuf,
    queue: VecDeque<Uuid>,
    active: Option<(Uuid, Option<Child>)>,
    expiry: i64,
    cap: u64,
    generation: Generation,
    expired: bool,
    context: Context,
    /// Mounted env.json, read once by PID1. Passed to supervisors over a pipe, never argv.
    user_env: BTreeMap<String, String>,
}
impl Engine {
    pub fn load(
        root: PathBuf,
        expiry: i64,
        cap: u64,
        context: Context,
        user_env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let generation = Generation {
            pod_uid: std::env::var("LW_POD_UID")?,
            container_id: std::env::var("LW_CONTAINER_ID").ok(),
            container_start_ticks: stat(1).ok_or("PID1 identity unavailable")?.2,
            runtime_id: Uuid::now_v7(),
        };
        Ok(Self {
            root,
            queue: VecDeque::new(),
            active: None,
            expiry,
            cap,
            generation,
            expired: false,
            context,
            user_env,
        })
    }
    pub fn recover(&mut self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if entry.file_name().to_string_lossy().parse::<Uuid>().is_err() {
                continue;
            }
            let mut record = load(&entry.path())?;
            if record.terminal() {
                continue;
            }
            // serve is PID1: restarting it replaces the PID namespace, so no previous
            // execution can still be alive. Never replay an unreceipted launch/queue.
            finish(&entry.path(), &mut record, "interrupted")?;
        }
        Ok(())
    }
    pub fn tick(&mut self) -> Result<()> {
        if protocol::epoch() >= self.expiry && !self.expired {
            self.expired = true;
            for id in self.queue.drain(..) {
                let dir = self.root.join(id.to_string());
                let mut record = load(&dir)?;
                if !record.terminal() {
                    record.cancel_requested = true;
                    record.cancel_reason = Some(CancelReason::MaxLifetime);
                    finish(&dir, &mut record, "cancelled")?;
                }
            }
            if let Some((id, _)) = &self.active {
                atomic(
                    &self.root.join(id.to_string()).join("cancel.json"),
                    &Some(CancelReason::MaxLifetime),
                )?;
            }
            // All tmux sessions are in the one dedicated socket for this resource.
            let mut command = self.user_command(user::TMUX);
            command
                .args(["-S", "/run/labweaver/activity/tmux.sock", "kill-server"])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = command.status();
        }
        if let Some((id, child)) = &mut self.active {
            let dir = self.root.join(id.to_string());
            let record = load(&dir)?;
            if record.terminal() {
                if let Some(child) = child {
                    let _ = child.wait();
                }
                self.active = None;
            } else if !SHUTTING_DOWN.load(Ordering::SeqCst)
                && child
                    .as_mut()
                    .is_some_and(|child| child.try_wait().ok().flatten().is_some())
            {
                // Without its subreaper we cannot prove the tree is gone. Exiting PID1
                // kills the entire namespace; the container restart reconciles interrupted.
                eprintln!("execution supervisor lost before receipt; restarting runtime");
                std::process::exit(1);
            }
        }
        if self.active.is_none() && protocol::epoch() < self.expiry {
            while let Some(id) = self.queue.pop_front() {
                let dir = self.root.join(id.to_string());
                let record = load(&dir)?;
                if record.terminal() {
                    continue;
                }
                let mut child = Command::new(std::env::current_exe()?)
                    .arg("supervise")
                    .arg(&dir)
                    .env("LW_RUNTIME_PARENT", std::process::id().to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()?;
                let mut stdin = child.stdin.take().ok_or("missing supervisor stdin")?;
                // A failed handoff is detected by tick() as a supervisor lost before receipt.
                if let Err(error) = serde_json::to_writer(&mut stdin, &self.user_env) {
                    eprintln!("execution environment handoff failed: {error}");
                }
                drop(stdin);
                self.active = Some((id, Some(child)));
                break;
            }
        }
        Ok(())
    }
    pub fn handle(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Start { execution } => {
                let dir = self.root.join(execution.execution_id.to_string());
                if dir.exists() {
                    let existing = load(&dir)?;
                    if existing.request != execution {
                        return Err("conflict: executionId already has another request".into());
                    }
                    return public_record(&dir, &existing);
                }
                if protocol::epoch() >= self.expiry {
                    return Err("conflict: maxLifetime reached".into());
                }
                if execution.argv.is_some() == execution.shell.is_some()
                    || execution.argv.as_ref().is_some_and(Vec::is_empty)
                    || execution.timeout_seconds == 0
                    || execution.timeout_seconds > self.cap
                {
                    return Err("invalid argv/shell or timeout".into());
                }
                // Syntactic validation is repeated as UID1000 on the actual fd at launch.
                if !Path::new(&execution.cwd).starts_with(crate::WORK)
                    || Path::new(&execution.cwd)
                        .components()
                        .any(|p| p == std::path::Component::ParentDir)
                {
                    return Err("path_outside_workspace: cwd".into());
                }
                let staging = self
                    .root
                    .join(format!(".accept-{}", execution.execution_id));
                fs::create_dir(&staging)?;
                let record = Record {
                    request: execution.clone(),
                    generation: self.generation.clone(),
                    accepted_at: protocol::now(),
                    state: "queued".into(),
                    started_at: None,
                    finished_at: None,
                    process_group: None,
                    supervisor: None,
                    exit_code: None,
                    cancel_requested: false,
                    cancel_reason: None,
                    diagnostic_code: None,
                    max_expires_at: self.expiry,
                };
                File::create(staging.join("stdout"))?;
                File::create(staging.join("stderr"))?;
                File::create(staging.join("events.jsonl"))?;
                save(&staging, &record)?;
                record_event(&staging, "state", &record)?;
                fs::rename(&staging, &dir)?;
                File::open(&self.root)?.sync_all()?;
                self.queue.push_back(execution.execution_id);
                public_record(&dir, &record)
            }
            Request::Status { execution_id } => {
                let dir = self.root.join(execution_id.to_string());
                public_record(&dir, &load(&dir)?)
            }
            Request::Cancel {
                execution_id,
                cancel_reason,
            } => {
                let dir = self.root.join(execution_id.to_string());
                let mut record = load(&dir)?;
                if !record.terminal() {
                    atomic(&dir.join("cancel.json"), &cancel_reason)?;
                    record.cancel_requested = true;
                    record.cancel_reason = cancel_reason;
                    if self
                        .active
                        .as_ref()
                        .is_none_or(|(id, _)| *id != execution_id)
                    {
                        self.queue.retain(|id| *id != execution_id);
                        finish(&dir, &mut record, "cancelled")?;
                    }
                }
                public_record(&dir, &record)
            }
            Request::Output {
                execution_id,
                after,
                limit,
            } => output(&self.root.join(execution_id.to_string()), after, limit),
            Request::TerminalOpen { terminal_id } => {
                if protocol::epoch() >= self.expiry {
                    return Err("conflict: maxLifetime reached".into());
                }
                let name = format!("t-{}", terminal_id.simple());
                let mut command = self.user_command(user::TMUX);
                let exists = command
                    .args([
                        "-S",
                        "/run/labweaver/activity/tmux.sock",
                        "has-session",
                        "-t",
                        &name,
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()?
                    .success();
                if !exists {
                    let status = self
                        .user_command(user::TMUX)
                        .args([
                            "-S",
                            "/run/labweaver/activity/tmux.sock",
                            "new-session",
                            "-d",
                            "-s",
                            &name,
                            "-c",
                            crate::WORK,
                            self.context.shell,
                        ])
                        .status()?;
                    if !status.success() {
                        return Err("tmux session creation failed".into());
                    }
                }
                Ok(
                    json!({"terminalId":terminal_id,"session":name,"socketPath":"/run/labweaver/activity/tmux.sock","attachArgv":[user::RUNTIME,"terminal-attach",terminal_id.to_string()],"activityPath":"/run/labweaver/activity/input"}),
                )
            }
            _ => Err("invalid engine operation".into()),
        }
    }
    /// UID1000 process with the user environment and the platform variables on top.
    fn user_command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .envs(&self.user_env)
            .envs(self.context.env(true));
        let gid = self.context.account.gid;
        let no_new_privs = self.context.no_new_privs();
        // SAFETY: drop_user only issues async-signal-safe syscalls.
        unsafe {
            command.pre_exec(move || {
                security::drop_user(gid, no_new_privs)
                    .map_err(|error| io::Error::other(error.to_string()))
            });
        }
        command
    }
}
fn preview(dir: &Path, stream: &str) -> Result<Value> {
    let mut file = File::open(dir.join(stream))?;
    let length = file.metadata()?.len();
    let mut bytes = Vec::with_capacity(65536);
    (&mut file).take(65536).read_to_end(&mut bytes)?;
    Ok(json!({"text":String::from_utf8_lossy(&bytes),"nextOffset":length,"truncated":length>65536}))
}
fn public_record(dir: &Path, record: &Record) -> Result<Value> {
    let mut value = serde_json::to_value(record)?;
    value["executionId"] = json!(record.request.execution_id);
    value["stdout"] = preview(dir, "stdout")?;
    value["stderr"] = preview(dir, "stderr")?;
    if dir.join("cancel.json").exists() && !record.terminal() {
        value["cancelRequested"] = json!(true);
    }
    Ok(value)
}

#[derive(Serialize, Deserialize)]
struct Event {
    id: u64,
    kind: String,
    offset: u64,
    length: usize,
    payload: Option<Value>,
}
struct Capture {
    events: File,
    stdout: File,
    stderr: File,
    next: u64,
    total: u64,
    offsets: [u64; 2],
    overflow: bool,
}
impl Capture {
    fn event(&mut self, kind: &str, offset: u64, length: usize) -> Result<()> {
        self.next += 1;
        serde_json::to_writer(
            &mut self.events,
            &Event {
                id: self.next,
                kind: kind.into(),
                offset,
                length,
                payload: None,
            },
        )?;
        self.events.write_all(b"\n")?;
        self.events.sync_data()?;
        Ok(())
    }
    fn bytes(&mut self, stream: usize, bytes: &[u8]) -> Result<()> {
        let keep = (OUTPUT_CAP - self.total).min(bytes.len() as u64) as usize;
        let file = if stream == 0 {
            &mut self.stdout
        } else {
            &mut self.stderr
        };
        file.write_all(&bytes[..keep])?;
        file.sync_data()?;
        if keep > 0 {
            self.event(
                if stream == 0 { "stdout" } else { "stderr" },
                self.offsets[stream],
                keep,
            )?;
        }
        self.offsets[stream] += keep as u64;
        self.total += keep as u64;
        if keep < bytes.len() {
            self.overflow = true;
        }
        Ok(())
    }
}
fn output(dir: &Path, after: Option<String>, limit: usize) -> Result<Value> {
    if !(1..=10).contains(&limit) {
        return Err("output limit must be 1..10 (bounded to 256 KiB)".into());
    }
    let after = after.map(|v| v.parse::<u64>()).transpose()?.unwrap_or(0);
    let record = load(dir)?;
    let mut items = Vec::new();
    let mut next = after;
    let mut lines = BufReader::new(File::open(dir.join("events.jsonl"))?);
    let mut line = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line)? == 0 {
            break;
        }
        if !line.ends_with('\n') {
            break;
        } // writer has not committed this event yet
        let event: Event = serde_json::from_str(&line)?;
        if event.id <= after {
            continue;
        }
        if items.len() == limit {
            break;
        }
        next = event.id;
        let value = if event.kind == "stdout" || event.kind == "stderr" {
            let mut file = File::open(dir.join(&event.kind))?;
            file.seek(SeekFrom::Start(event.offset))?;
            let mut bytes = vec![0; event.length];
            file.read_exact(&mut bytes)?;
            json!({"id":event.id.to_string(),"type":event.kind,"offset":event.offset,"data":base64::engine::general_purpose::STANDARD.encode(bytes)})
        } else {
            let mut value = event.payload.unwrap_or_else(|| json!({}));
            value["id"] = json!(event.id.to_string());
            value["type"] = json!(event.kind);
            value
        };
        items.push(value);
    }
    Ok(json!({"events":items,"nextEventId":next.to_string(),"state":record.state}))
}

pub fn supervise(dir: &Path) -> Result<()> {
    security::root_caps()?;
    // PID1 writes the in-memory user environment to stdin, then closes it.
    let mut handoff = Vec::new();
    io::stdin()
        .lock()
        .take(1024 * 1024)
        .read_to_end(&mut handoff)?;
    let user_env: BTreeMap<String, String> =
        serde_json::from_slice(&handoff).map_err(|_| "invalid execution environment handoff")?;
    drop(handoff);
    let context = Context::load()?;
    // A dedicated subreaper keeps escaped sessions and leaderless pipelines in this execution.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    unsafe {
        libc::signal(
            libc::SIGTERM,
            interrupted as *const () as libc::sighandler_t,
        );
    }
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let parent = std::env::var("LW_RUNTIME_PARENT")?.parse::<i32>()?;
    if unsafe { libc::getppid() } != parent {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }
    let mut record = load(dir)?;
    if record.terminal() {
        return Ok(());
    }
    record.supervisor = Some(identity(std::process::id() as i32)?);
    save(dir, &record)?;
    if dir.join("cancel.json").exists() || protocol::epoch() >= record.max_expires_at {
        record.cancel_requested = true;
        if protocol::epoch() >= record.max_expires_at {
            record.cancel_reason = Some(CancelReason::MaxLifetime);
        }
        finish(dir, &mut record, "cancelled")?;
        return Ok(());
    }
    // A private supervisor is single threaded until after pre_exec's privilege drop.
    let mut command = if let Some(argv) = &record.request.argv {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        command
    } else {
        let mut command = Command::new(context.shell);
        // Non-login: a login profile could replace the image/toolbox PATH contract.
        command.args([
            "-c",
            record.request.shell.as_deref().ok_or("missing shell")?,
        ]);
        command
    };
    command.env_clear().envs(&user_env).envs(context.env(false));
    let cwd = record.request.cwd.clone();
    let gid = context.account.gid;
    let no_new_privs = context.no_new_privs();
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            security::drop_user(gid, no_new_privs).map_err(|e| io::Error::other(e.to_string()))?;
            let directory = crate::files::cwd(&cwd).map_err(|e| io::Error::other(e.to_string()))?;
            if libc::fchdir(directory.as_raw_fd()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(_) => {
            record.diagnostic_code = Some("execution_start_failed".into());
            finish(dir, &mut record, "failed")?;
            return Ok(());
        }
    };
    let pid = child.id() as i32;
    let started = Instant::now();
    record.process_group = identity(pid).ok();
    record.started_at = Some(protocol::now());
    record.state = "running".into();
    save(dir, &record)?;
    record_event(dir, "state", &record)?;
    let last = BufReader::new(File::open(dir.join("events.jsonl"))?)
        .lines()
        .last()
        .transpose()?
        .map(|line| serde_json::from_str::<Event>(&line))
        .transpose()?
        .map_or(0, |event| event.id);
    let capture = Arc::new(Mutex::new(Capture {
        events: OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))?,
        stdout: OpenOptions::new().append(true).open(dir.join("stdout"))?,
        stderr: OpenOptions::new().append(true).open(dir.join("stderr"))?,
        next: last,
        total: 0,
        offsets: [0, 0],
        overflow: false,
    }));
    let out = child.stdout.take().ok_or("stdout missing")?;
    let err = child.stderr.take().ok_or("stderr missing")?;
    let threads = [
        capture_thread(out, 0, Arc::clone(&capture)),
        capture_thread(err, 1, Arc::clone(&capture)),
    ];
    let mut stopping: Option<(Instant, String)> = None;
    let mut exit = None;
    loop {
        // Reap all adopted descendants, not just the original group leader.
        loop {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped <= 0 {
                break;
            }
            if reaped == pid {
                exit = Some(if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    128 + libc::WTERMSIG(status)
                });
            }
        }
        let children = descendants(std::process::id() as i32)?;
        if stopping.is_none() {
            let overflow = capture.lock().map_err(|_| "capture lock")?.overflow;
            let state =
                if INTERRUPTED.load(Ordering::Relaxed) || dir.join("interrupt.json").exists() {
                    Some("interrupted")
                } else if protocol::epoch() >= record.max_expires_at {
                    record.cancel_reason = Some(CancelReason::MaxLifetime);
                    Some("cancelled")
                } else if dir.join("cancel.json").exists() {
                    record.cancel_reason =
                        serde_json::from_reader(File::open(dir.join("cancel.json"))?)?;
                    Some("cancelled")
                } else if overflow {
                    record.diagnostic_code = Some("output_limit_exceeded".into());
                    Some("failed")
                } else if started.elapsed() >= Duration::from_secs(record.request.timeout_seconds) {
                    Some("timed_out")
                } else {
                    None
                };
            if let Some(state) = state {
                record.cancel_requested = true;
                save(dir, &record)?;
                if let Some(group) = &record.process_group
                    && children.iter().any(|child| {
                        stat(child.pid)
                            .is_some_and(|s| s.1 == group.pid && s.2 == child.start_ticks)
                    })
                {
                    unsafe {
                        libc::kill(-group.pid, libc::SIGTERM);
                    }
                }
                for child in &children {
                    signal(child, libc::SIGTERM);
                }
                stopping = Some((Instant::now(), state.into()));
            }
        }
        if let Some((when, _)) = &stopping {
            let sig = if when.elapsed() >= Duration::from_secs(5) {
                libc::SIGKILL
            } else {
                libc::SIGTERM
            };
            for child in &children {
                signal(child, sig);
            }
        }
        if children.is_empty() && exit.is_some() {
            let mut status = 0;
            let remaining = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if remaining < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // All writers are gone; collector drains to EOF before immutable completion.
    for thread in threads {
        thread.join().map_err(|_| "collector panicked")??;
    }
    let capture = capture.lock().map_err(|_| "capture lock")?;
    record.exit_code = exit;
    let state = if capture.overflow {
        record.diagnostic_code = Some("output_limit_exceeded".into());
        "failed"
    } else if let Some((_, state)) = &stopping {
        state.as_str()
    } else if exit == Some(0) {
        "succeeded"
    } else {
        "failed"
    };
    finish(dir, &mut record, state)?;
    Ok(())
}
fn capture_thread(
    mut input: impl Read + Send + 'static,
    stream: usize,
    capture: Arc<Mutex<Capture>>,
) -> std::thread::JoinHandle<Result<()>> {
    std::thread::spawn(move || {
        let mut bytes = [0; CHUNK];
        loop {
            let count = input.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            capture
                .lock()
                .map_err(|_| "capture lock")?
                .bytes(stream, &bytes[..count])?;
        }
        Ok(())
    })
}
