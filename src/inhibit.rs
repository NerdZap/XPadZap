//! Sleep protection for the standalone Linux CLI. The GUI holds its own lock.
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

pub struct Lock(Child);

impl Drop for Lock {
    fn drop(&mut self) {
        // EOF ends cat, including if the updater exits unexpectedly.
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

pub fn acquire(sudo: bool) -> Result<Lock, String> {
    let mut cmd = if sudo {
        // Only the fixed lock helper runs with privileges. Never prompt mid-update.
        let mut c = Command::new("/usr/bin/sudo");
        c.args(["-n", "--", "/usr/bin/systemd-inhibit"]);
        c
    } else {
        Command::new("systemd-inhibit")
    };
    cmd.args(["--no-ask-password", "--what=sleep:idle", "--mode=block", "--who=XPadZap",
              "--why=Updating controller firmware", "/bin/cat"]);
    start(&mut cmd).map_err(|e| {
        let why = match e.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => "helper exited early, check permissions".to_string(),
            io::ErrorKind::NotFound => "sleep helper not found".to_string(),
            _ => e.to_string(),
        };
        format!("Could not block sleep ({why}). Nothing was written.")
    })
}

fn start(cmd: &mut Command) -> io::Result<Lock> {
    // Keep terminal signals away from the lock while the updater finishes a stage.
    let mut lock = Lock(cmd.process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?);
    // A successful spawn alone says nothing about logind permission. cat can
    // echo our byte only after systemd-inhibit has acquired the lock.
    lock.0.stdin.as_mut().unwrap().write_all(b"x")?;
    let stdout = lock.0.stdout.as_mut().unwrap();
    let mut poll = libc::pollfd { fd: stdout.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ready = unsafe { libc::poll(&mut poll, 1, 5000) };
    if ready <= 0 {
        let err = if ready == 0 { io::ErrorKind::TimedOut.into() } else { io::Error::last_os_error() };
        let _ = lock.0.kill();
        return Err(err);
    }
    let mut echo = [0];
    stdout.read_exact(&mut echo)?;
    if echo != *b"x" || lock.0.try_wait()?.is_some() {
        return Err(io::Error::other("sleep helper did not stay running"));
    }
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_denied_or_helper_missing_stops_the_update() {
        assert!(start(&mut Command::new("/bin/false")).is_err());
        assert!(start(&mut Command::new("/nonexistent/xpadzap-inhibit")).is_err());
    }

    #[test]
    fn the_helper_lives_until_the_lock_is_dropped() {
        let mut lock = start(&mut Command::new("/bin/cat")).unwrap();
        assert!(lock.0.try_wait().unwrap().is_none());
        let pid = lock.0.id() as libc::pid_t;
        drop(lock);
        assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }
}
