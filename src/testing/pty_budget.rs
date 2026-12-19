//! Every test tmux session consumes a pty: the caps that abort a run before
//! leaked sessions exhaust the system's.

/// Hard ceiling on concurrent live sessions in the shared test server.
/// Exceeding this indicates a leak — the test that trips it panics with a
/// recovery command instead of silently exhausting the system pty budget.
pub(super) const MAX_TEST_SESSIONS: usize = 200;

/// Check the soft cap on live sessions. Returns `Err(message)` when the
/// caller should panic; the message is the exact recovery hint shown to
/// the user. Pure function so it can be unit-tested directly.
pub(super) fn enforce_soft_cap(count: usize, pid: u32) -> Result<(), String> {
    if count > MAX_TEST_SESSIONS {
        Err(format!(
            "pty budget exceeded ({count} sessions in pm-test-{pid}). \
             This usually indicates leaked test sessions. \
             Recover with: tmux -L pm-test-{pid} kill-server"
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::reaper::test_support::{PrivateServer, private_socket_dir};
    use crate::testing::system_ptys::{KILL_ALL_TEST_SERVERS, check_system_ptys, system_ptys};
    use std::os::unix::fs::PermissionsExt;

    /// Catches: the recovery command unlinking the socket of a server it
    /// failed to kill, leaving that server running, unreachable.
    #[test]
    fn the_recovery_command_keeps_the_socket_of_a_server_it_cannot_kill() {
        let dir = private_socket_dir();
        let unkillable = PrivateServer::start(dir.path(), "pm-test-4000001");
        let killable = PrivateServer::start(dir.path(), "pm-test-4000002");
        let dead = dir.path().join("pm-test-4000003");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        let not_a_socket = dir.path().join("pm-test-4000004");
        std::fs::write(&not_a_socket, "").unwrap();
        let perms = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&unkillable.socket, perms(0o000)).unwrap();
        // Aimed at the private dir alone: the real globs reach live runs.
        let dir_str = dir.path().to_str().unwrap();
        let sandboxes = "/tmp/pm-test-tmux-*/tmux-$(id -u)/pm-test-*";
        let tests = "/tmp/tmux-$(id -u)/pm-test-*";
        assert!(KILL_ALL_TEST_SERVERS.contains(sandboxes) && KILL_ALL_TEST_SERVERS.contains(tests));
        let script = KILL_ALL_TEST_SERVERS
            .replace(sandboxes, &format!("{dir_str}/none-*"))
            .replace(tests, &format!("{dir_str}/pm-test-*"));

        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        std::fs::set_permissions(&unkillable.socket, perms(0o700)).unwrap();

        assert!(unkillable.running(), "the server it could not reach died");
        assert!(
            unkillable.socket.exists(),
            "unlinked a live server's socket"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("kept"),
            "{out:?}"
        );
        assert!(!killable.running() && !killable.socket.exists());
        assert!(!dead.exists(), "kept a socket nothing listens on");
        assert!(!not_a_socket.exists(), "kept a file that is no socket");
    }

    #[test]
    fn the_system_pty_count_and_limit_are_readable() {
        let (limit, _) = system_ptys().expect("read the system's ptys");
        assert!(limit > 0);
    }

    #[test]
    fn the_system_cap_trips_at_its_share_of_the_limit() {
        assert!(check_system_ptys(511, 305).is_ok());
        assert!(check_system_ptys(511, 306).is_err());
        assert!(check_system_ptys(4096, 2000).is_ok());
    }

    #[test]
    fn soft_cap_helper_allows_counts_at_or_below_max() {
        // Boundary: exactly MAX_TEST_SESSIONS must NOT trip the cap.
        assert!(enforce_soft_cap(MAX_TEST_SESSIONS, 123).is_ok());
        assert!(enforce_soft_cap(0, 123).is_ok());
        assert!(enforce_soft_cap(1, 123).is_ok());
    }

    #[test]
    fn soft_cap_helper_rejects_counts_above_max_with_recovery_hint() {
        let pid = 4242;
        let err = enforce_soft_cap(MAX_TEST_SESSIONS + 1, pid).expect_err("cap should trip");
        assert!(
            err.contains("pty budget exceeded"),
            "message missing header: {err}"
        );
        assert!(
            err.contains(&format!("tmux -L pm-test-{pid} kill-server")),
            "message missing recovery command: {err}"
        );
        assert!(
            err.contains(&format!("{} sessions", MAX_TEST_SESSIONS + 1)),
            "message missing count: {err}"
        );
    }

    #[test]
    fn soft_cap_panics_when_exceeded() {
        // End-to-end: the production path in TestServer::new() panics when
        // the helper returns Err. We can't realistically push the shared
        // server past 200 sessions inside a unit test, so exercise the
        // panic path indirectly by invoking the same code TestServer::new()
        // does and asserting it panics with the right message.
        let result = std::panic::catch_unwind(|| {
            if let Err(msg) = enforce_soft_cap(MAX_TEST_SESSIONS + 1, std::process::id()) {
                panic!("{msg}");
            }
        });
        let err = result.expect_err("soft cap did not panic");
        let msg = err
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| err.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        assert!(
            msg.contains("kill-server"),
            "panic message missing recovery hint: {msg}"
        );
    }
}
