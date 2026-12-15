use crate::{protocol::Result, security, user};
use std::{
    io::Read,
    net::{Ipv4Addr, TcpStream},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// Use a separate process so dropping all privileges precedes any image code,
// and the runtime's other threads retain their original credentials.
pub fn start() -> Result<()> {
    let mut child = Command::new(user::RUNTIME)
        .arg("desktop-session")
        .stdin(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let status = child.wait();
        eprintln!("desktop exited: {status:?}");
        // PID 1 exiting tears down the whole session and Kubernetes restarts it.
        std::process::exit(1);
    });
    Ok(())
}

struct Service(Child);
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Service {
    fn running(&mut self) -> Result<()> {
        if let Some(status) = self.0.try_wait()? {
            return Err(format!("desktop service exited: {status}").into());
        }
        Ok(())
    }
}

fn command(path: &str, account: &user::Account) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("HOME", &account.home)
        .env("USER", &account.name)
        .env("LOGNAME", &account.name)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("DISPLAY", ":0")
        .env("XDG_CURRENT_DESKTOP", "XFCE")
        .env("XDG_RUNTIME_DIR", "/tmp/lw-desktop")
        .current_dir(&account.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    cmd
}

fn rfb_ready() -> bool {
    let timeout = Duration::from_millis(500);
    let Ok(mut stream) = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, 5900).into(), timeout) else {
        return false;
    };
    let mut banner = [0; 4];
    stream.set_read_timeout(Some(timeout)).is_ok()
        && stream.read_exact(&mut banner).is_ok() && banner == *b"RFB "
}

pub fn session(probe: bool) -> Result<()> {
    let account = user::Account::resolve()?;
    if !probe {
        security::drop_user(account.gid, true)?;
    }
    // SAFETY: geteuid has no preconditions. Selftests already run as UID 1000.
    if unsafe { libc::geteuid() } != user::UID {
        return Err("desktop requires UID 1000".into());
    }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create("/tmp/lw-desktop")?;
    let mut x = Service(command("/usr/bin/Xtigervnc", &account)
        .args([":0", "-geometry", "1440x900", "-depth", "24", "-rfbport", "5900",
            "-localhost=1", "-interface", "127.0.0.1", "-SecurityTypes", "None",
            "-nolisten", "tcp"])
        .spawn()?);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !rfb_ready() {
        x.running()?;
        if Instant::now() >= deadline {
            return Err("Xvnc did not serve RFB".into());
        }
        thread::sleep(Duration::from_millis(200));
    }
    let mut xfce = Service(command("/usr/bin/dbus-run-session", &account)
        .arg("/usr/bin/xfce4-session").spawn()?);
    let mut ready = false;
    loop {
        x.running()?;
        xfce.running()?;
        if !ready {
            let wm = command("/usr/bin/xprop", &account)
                .args(["-root", "_NET_SUPPORTING_WM_CHECK"])
                .stdout(Stdio::piped())
                .output()?;
            ready = wm.status.success() && String::from_utf8_lossy(&wm.stdout).contains("window id # 0x");
            if ready && probe {
                return Ok(());
            }
            if !ready && Instant::now() >= deadline {
                return Err("XFCE window manager did not start".into());
            }
        }
        thread::sleep(Duration::from_millis(if ready { 1000 } else { 250 }));
    }
}
