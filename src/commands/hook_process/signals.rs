//! SIGTERM, SIGHUP and SIGINT, caught while a [`Signals`] lives so a
//! blocking hook's wait can tell who sent a signal and act on it at once,
//! as the catcher of pm's one handler (`bounded/signals.rs`). A
//! handler may only do async-signal-safe work, so it writes the signal and
//! its sender's pid to a pipe the wait polls; a write of at most `PIPE_BUF`
//! bytes is atomic, so concurrent records never interleave.

use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

/// A caught signal and the pid that sent it (`si_pid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caught {
    pub signal: libc::c_int,
    pub sender: libc::pid_t,
}

impl std::fmt::Display for Caught {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.signal {
            libc::SIGTERM => "SIGTERM",
            libc::SIGHUP => "SIGHUP",
            _ => "SIGINT",
        };
        write!(f, "{name} from pid {}", self.sender)
    }
}

const RECORD: usize = 8;

pub(crate) struct Signals {
    read: libc::c_int,
    write: libc::c_int,
}

impl Drop for Signals {
    fn drop(&mut self) {
        crate::bounded::catch_signals(None);
        SIGNAL_PIPE.store(-1, Ordering::SeqCst);
        // SAFETY: closing the pipe this value opened.
        unsafe {
            libc::close(self.read);
            libc::close(self.write);
        }
    }
}

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    // SAFETY: the kernel passes a valid siginfo_t to an SA_SIGINFO handler.
    let sender = if info.is_null() {
        0
    } else {
        // libc exposes the field through an accessor on Linux.
        #[cfg(target_os = "linux")]
        let pid = unsafe { (*info).si_pid() };
        #[cfg(not(target_os = "linux"))]
        let pid = unsafe { (*info).si_pid };
        pid
    };
    let mut record = [0u8; RECORD];
    record[..4].copy_from_slice(&signal.to_ne_bytes());
    record[4..].copy_from_slice(&sender.to_ne_bytes());
    // SAFETY: write(2) is async-signal-safe; the buffer lives on this stack.
    unsafe { libc::write(fd, record.as_ptr().cast(), RECORD) };
}

impl Signals {
    /// `None` when the handlers can't be installed; the default actions
    /// then stay.
    pub fn install() -> Option<Self> {
        let mut fds = [0; 2];
        // SAFETY: fds has room for the two descriptors pipe() writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        let [read, write] = fds;
        // SAFETY: setting flags on descriptors this process just opened.
        unsafe {
            libc::fcntl(read, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(write, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(read, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(write, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        SIGNAL_PIPE.store(write, Ordering::SeqCst);
        crate::bounded::catch_signals(Some(on_signal));
        Some(Self { read, write })
    }

    /// Sleep up to `timeout`, or until a signal is caught. Every signal
    /// caught since the last call, oldest first.
    pub fn pause(&self, timeout: Duration) -> Vec<Caught> {
        let mut pfd = libc::pollfd {
            fd: self.read,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: one valid pollfd, count 1.
        unsafe { libc::poll(&mut pfd, 1, ms) };
        let mut caught = Vec::new();
        let mut record = [0u8; RECORD];
        // SAFETY: reading whole records into a buffer of that size from a
        // non-blocking pipe this value owns.
        while unsafe { libc::read(self.read, record.as_mut_ptr().cast(), RECORD) }
            == RECORD as isize
        {
            let [s0, s1, s2, s3, p0, p1, p2, p3] = record;
            caught.push(Caught {
                signal: libc::c_int::from_ne_bytes([s0, s1, s2, s3]),
                sender: libc::pid_t::from_ne_bytes([p0, p1, p2, p3]),
            });
        }
        caught
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounded::signals::tests::{in_child, spawn_child};
    use std::io::BufRead;
    use std::time::Instant;

    const READY: &str = "signals installed";

    #[test]
    #[ignore = "run by a_caught_signal_ends_the_pause_at_once_and_names_its_sender"]
    fn pause_for_parent() {
        if !in_child() {
            return;
        }
        let signals = Signals::install().unwrap();
        println!("{READY}");
        let start = Instant::now();
        let caught = signals.pause(Duration::from_secs(30));
        assert!(start.elapsed() < Duration::from_secs(5));
        // SAFETY: getppid() takes no arguments and cannot fail.
        let parent = unsafe { libc::getppid() };
        assert_eq!(
            caught,
            [Caught {
                signal: libc::SIGHUP,
                sender: parent,
            }]
        );
    }

    /// Dispositions are process-wide, so the handlers live in a process of
    /// their own, and the signal comes from this one, once they are up.
    #[test]
    fn a_caught_signal_ends_the_pause_at_once_and_names_its_sender() {
        let mut child = spawn_child("commands::hook_process::signals::tests::pause_for_parent");
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(
            lines
                .by_ref()
                .map_while(std::result::Result::ok)
                .any(|line| line.ends_with(READY))
        );
        // SAFETY: signalling the child just spawned.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGHUP) };
        let rest: Vec<String> = lines.map_while(std::result::Result::ok).collect();
        let status = child.wait().unwrap();
        assert!(status.success(), "{status:?}: {rest:?}");
        let caught = Caught {
            signal: libc::SIGHUP,
            sender: 42,
        };
        assert_eq!(caught.to_string(), "SIGHUP from pid 42");
    }
}
