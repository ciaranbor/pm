//! Whether a process named by pid still runs. Once a process exits its pid
//! can be given to a later, unrelated one, so a pid kept past the moment
//! it was read — written to a file, or held through a long wait — is paired
//! with the process's start time ([`Process`]): a live pid whose process
//! started at another time is someone else.

/// A process, as it was when its pid was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// When it started ([`start_ticks`]); `None` when that could not be
    /// read, which leaves only the pid to go on.
    pub started: Option<u64>,
}

impl Process {
    /// This process.
    pub fn current() -> Self {
        Self::of(std::process::id())
    }

    /// Whichever process `pid` names now.
    pub fn of(pid: u32) -> Self {
        Self {
            pid,
            started: start_ticks(pid),
        }
    }

    /// Whether it still runs: its pid is live and names a process that
    /// started when it did.
    pub fn alive(&self) -> bool {
        pid_alive(self.pid)
            && self
                .started
                .is_none_or(|started| start_ticks(self.pid) == Some(started))
    }
}

/// Whether `pid` names a process, whichever it is.
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 delivers nothing; it only checks the pid. Pid 0
    // would check the caller's process group instead.
    // EPERM is a live process owned by someone else.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH))
}

/// When process `pid` started, in mach absolute time units: comparable
/// between processes, unaffected by wall-clock changes. `None` for a
/// process this user may not inspect.
#[cfg(target_os = "macos")]
pub fn start_ticks(pid: u32) -> Option<u64> {
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: an all-zero `rusage_info_v0` is valid, and the V0 flavor
    // writes exactly that struct.
    let mut info: libc::rusage_info_v0 = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, (&raw mut info).cast()) };
    (ret == 0).then_some(info.ri_proc_start_abstime)
}

/// When process `pid` started, in clock ticks since boot (`stat`'s 22nd
/// field, the 20th after the command).
#[cfg(not(target_os = "macos"))]
pub fn start_ticks(pid: u32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()?
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pid_naming_a_process_started_at_another_time_is_not_alive() {
        let me = Process::current();
        assert!(me.started.is_some());
        assert!(me.alive());
        assert!(
            Process {
                started: None,
                ..me
            }
            .alive(),
            "a live pid with no start time is taken as alive"
        );
        let reused = Process {
            started: me.started.map(|s| s + 1),
            ..me
        };
        assert!(!reused.alive());
    }

    #[test]
    fn an_exited_process_is_not_alive() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let process = Process::of(child.id());
        child.wait().unwrap();
        assert!(!process.alive());
        assert!(!pid_alive(process.pid));
        assert!(!pid_alive(0));
    }
}
