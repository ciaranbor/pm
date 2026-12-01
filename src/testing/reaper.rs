//! Killing the test servers of test binaries that died without cleaning up.

use super::owner_is_gone;
use super::tmux_server::kill_server_at;

/// When the tmux server on `socket` started, in Unix seconds.
fn server_start_secs(socket: &std::path::Path) -> Option<u64> {
    let out = std::process::Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .args(["display-message", "-p", "#{start_time}"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Kill the server on every `pm-test-<pid>[-<suffix>]` socket in `dir`
/// whose test binary is gone, and unlink the socket once nothing listens
/// on it. Ignores the current process's own sockets and other names.
pub(super) fn reap_dead_test_servers(dir: &std::path::Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let fname = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };
        let pid_str = match fname.strip_prefix("pm-test-") {
            Some(s) => s,
            None => continue,
        };
        let pid: u32 = match pid_str.split('-').next().unwrap_or_default().parse() {
            Ok(p) => p,
            Err(_) => continue,
        };
        // A stale server under our own pid is killed as ours starts
        // (`start_hermetic_server`), never here, where it may be live.
        if pid == self_pid {
            continue;
        }
        let socket = entry.path();
        if owner_is_gone(pid, || server_start_secs(&socket)) && kill_server_at(&socket) {
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// Test servers no other test binary's reaper or guardian can reach.
#[cfg(test)]
pub(super) mod test_support {
    use crate::testing::tmux_server::{HERMETIC_SHELL, kill_server_at};
    use std::process::Command;

    /// A tmux server on a socket in a private dir, which no other test
    /// binary's reaper scans. Killed on drop, before its dir is removed:
    /// a server whose socket is deleted keeps running, unreachable.
    pub(crate) struct PrivateServer {
        pub(crate) socket: std::path::PathBuf,
    }

    impl PrivateServer {
        pub(crate) fn start(dir: &std::path::Path, name: &str) -> Self {
            let socket = dir.join(name);
            let out = Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .args([
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                    "-s",
                    "x",
                    "-c",
                    "/tmp",
                ])
                .arg(HERMETIC_SHELL)
                .output()
                .unwrap();
            assert!(out.status.success(), "start tmux on {socket:?}: {out:?}");
            Self { socket }
        }

        pub(crate) fn running(&self) -> bool {
            Command::new("tmux")
                .arg("-S")
                .arg(&self.socket)
                .arg("has-session")
                .output()
                .is_ok_and(|o| o.status.success())
        }
    }

    impl Drop for PrivateServer {
        fn drop(&mut self) {
            kill_server_at(&self.socket);
        }
    }

    /// A socket dir under `/tmp`: `$TMPDIR` on macOS is long enough to push
    /// a socket path past the 104-byte `sun_path` limit.
    pub(crate) fn private_socket_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("pm-reap-")
            .tempdir_in("/tmp")
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{PrivateServer, private_socket_dir};
    use super::*;
    use crate::testing::pid_is_alive;
    use std::process::Command;

    fn dead_pid() -> u32 {
        let child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        let _ = child.wait_with_output();
        // Very rare flakes possible if the pid is reused immediately.
        assert!(!pid_is_alive(pid), "pid {pid} unexpectedly alive");
        pid
    }

    #[test]
    fn reaper_kills_dead_pid_server() {
        let dir = private_socket_dir();
        let leaked = PrivateServer::start(dir.path(), &format!("pm-test-{}", dead_pid()));

        reap_dead_test_servers(dir.path());

        assert!(!leaked.running(), "reaper left the dead-pid server running");
        assert!(!leaked.socket.exists(), "reaper left the dead-pid socket");
    }

    /// A live process, killed on drop so a failing assertion can't leak it.
    struct ChildGuard(std::process::Child);

    impl ChildGuard {
        fn sleep() -> Self {
            Self(Command::new("sleep").arg("30").spawn().unwrap())
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn reaper_kills_server_whose_pid_was_reused() {
        let dir = private_socket_dir();
        // Name the server after a pid we spawn later, as a dead run's pid
        // might be taken by a process started after its server.
        let staging = PrivateServer::start(dir.path(), "staging");
        // Past the margin a reuse must clear.
        std::thread::sleep(std::time::Duration::from_secs(
            crate::testing::REUSE_MARGIN_SECS + 1,
        ));
        let reuser = ChildGuard::sleep();
        let socket = dir.path().join(format!("pm-test-{}", reuser.0.id()));
        std::fs::rename(&staging.socket, &socket).unwrap();
        let leaked = PrivateServer {
            socket: socket.clone(),
        };
        std::mem::forget(staging);

        reap_dead_test_servers(dir.path());

        assert!(
            !leaked.running(),
            "reaper kept a server whose pid was reused"
        );
        assert!(!socket.exists(), "reaper left the reused-pid socket");
    }

    #[test]
    fn reaper_preserves_live_pid_server() {
        let dir = private_socket_dir();
        let guard = ChildGuard::sleep();
        let live = PrivateServer::start(dir.path(), &format!("pm-test-{}", guard.0.id()));

        reap_dead_test_servers(dir.path());

        assert!(live.running(), "reaper killed a live-pid server");
    }

    #[test]
    fn reaper_ignores_unrelated_sockets() {
        let dir = private_socket_dir();
        // A file whose pid segment does not parse as an integer. Must be
        // untouched by the reaper (and the reaper must not panic).
        let bogus = dir.path().join("pm-test-notanumber");
        std::fs::File::create(&bogus).unwrap();

        reap_dead_test_servers(dir.path());

        assert!(bogus.exists(), "reaper removed an unparseable filename");
    }
}
