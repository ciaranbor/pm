//! Whether the test binary that left something behind is gone, for the
//! sweep's reuse check (`mod.rs` describes the sweep).

use crate::process::{pid_alive, start_ticks};

/// Whether the test binary `pid` that made something at `made()` (in Unix
/// seconds, when known) is gone: its pid is dead, or now names a process
/// started well after it, so a reused pid does not keep a dead run's
/// leftovers. `made` is read only for a live pid.
pub(super) fn owner_is_gone(pid: u32, made: impl FnOnce() -> Option<u64>) -> bool {
    if !pid_alive(pid) {
        return true;
    }
    matches!((made(), process_start_secs(pid)), (Some(made), Some(started)) if started > made + REUSE_MARGIN_SECS)
}

/// Whether the test binary `pid` that started the process `spawned()` (a
/// tmux server's pid) is gone: its pid is dead, or now names a process
/// started after that one. A binary starts before the servers it spawns,
/// and a pid is reused only after its binary died, so any later start is a
/// reuse. Both starts are read from the same boot-relative clock, so no
/// margin is needed. `spawned` is read only for a live pid.
pub(super) fn spawner_is_gone(pid: u32, spawned: impl FnOnce() -> Option<u32>) -> bool {
    if !pid_alive(pid) {
        return true;
    }
    let Some(spawned) = spawned() else {
        return false;
    };
    matches!((start_ticks(pid), start_ticks(spawned)), (Some(started), Some(spawned)) if started > spawned)
}

/// How much later than its leftovers a live pid's process must have started
/// to count as a reuse, for leftovers dated only by the wall clock, which
/// may have stepped since; a margin keeps a live run's leftovers from being
/// reaped.
const REUSE_MARGIN_SECS: u64 = 3;

/// When process `pid` started, in Unix seconds.
#[cfg(target_os = "macos")]
fn process_start_secs(pid: u32) -> Option<u64> {
    // SAFETY: an all-zero `proc_bsdinfo` is valid, and the call writes at
    // most `size` bytes into it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    (read == size).then_some(info.pbi_start_tvsec)
}

/// When process `pid` started, in Unix seconds.
#[cfg(not(target_os = "macos"))]
fn process_start_secs(pid: u32) -> Option<u64> {
    let boot: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: sysconf has no preconditions.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    Some(boot + start_ticks(pid)? / hz.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn a_live_pid_started_long_after_its_leftovers_is_a_reuse() {
        assert!(owner_is_gone(std::process::id(), || Some(0)));
    }

    #[test]
    fn a_live_pid_started_before_its_leftovers_still_owns_them() {
        assert!(!owner_is_gone(std::process::id(), || Some(now_secs())));
    }
}
