//! tmux attachment with a PTY, actual-input activity and resize forwarding.
use crate::{protocol::Result, security, user};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
static RESIZED: AtomicBool = AtomicBool::new(true);
extern "C" fn resized(_: i32) {
    RESIZED.store(true, Ordering::Relaxed);
}

pub fn attach(id: uuid::Uuid) -> Result<()> {
    let context = user::Context::load()?;
    // The attach client never needs setuid helpers; the tmux server owns the shell.
    security::drop_user(context.account.gid, true)?;
    // O_NOCTTY keeps the proxy from stealing the caller's controlling terminal.
    let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut master = unsafe { File::from_raw_fd(fd) };
    if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut name = [0i8; 256];
    if unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let slave = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let slave = unsafe { File::from_raw_fd(slave) };
    let mut command = Command::new(user::TMUX);
    command.args([
        "-S",
        "/run/labweaver/activity/tmux.sock",
        "attach-session",
        "-t",
        &format!("t-{}", id.simple()),
    ]);
    command.env_clear().envs(context.env(true));
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
    let tty = unsafe { libc::tcgetattr(0, original.as_mut_ptr()) } == 0;
    let original = if tty {
        Some(unsafe { original.assume_init() })
    } else {
        None
    };
    if let Some(mut raw) = original {
        unsafe {
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
        }
    }
    struct Restore(Option<libc::termios>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(original) = self.0 {
                unsafe {
                    libc::tcsetattr(0, libc::TCSANOW, &original);
                }
            }
        }
    }
    let _restore = Restore(original);
    unsafe {
        libc::signal(libc::SIGWINCH, resized as *const () as libc::sighandler_t);
    }
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut bytes = [0; 16384];
    loop {
        if RESIZED.swap(false, Ordering::Relaxed) {
            let mut size = libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            unsafe {
                libc::ioctl(0, libc::TIOCGWINSZ, &mut size);
                libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size);
            }
        }
        let mut fds = [
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, 100) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error().into());
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let count = input.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            master.write_all(&bytes[..count])?;
            let mut activity = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open("/run/labweaver/activity/input")?;
            write!(activity, "{}", crate::protocol::now())?;
        }
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            match master.read(&mut bytes) {
                Ok(0) => break,
                Ok(count) => {
                    output.write_all(&bytes[..count])?;
                    output.flush()?;
                }
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => return Err(error.into()),
            }
        }
        if child.try_wait()?.is_some() {
            break;
        }
    }
    // Closing the PTY detaches the tmux client, not its persistent session.
    drop(master);
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}
