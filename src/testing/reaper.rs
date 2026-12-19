//! Killing the test servers of test binaries that died without cleaning up.

use super::owner::spawner_is_gone;
use super::tmux_server::{kill_server_at, socket_dir_in};
use crate::process::pid_alive;

/// Where `scripts/sandbox` puts each sandbox's own `TMUX_TMPDIR`,
/// `pm-test-tmux-<name>`.
pub(super) const SANDBOX_TMUX_BASE: &str = "/tmp";

/// The pid of the tmux server on `socket`.
fn server_pid(socket: &std::path::Path) -> Option<u32> {
    let out = std::process::Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .args(["display-message", "-p", "#{pid}"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Kill the server on every `pm-test-<pid>[-<suffix>]` socket in `dir`
/// whose test binary is gone, and unlink the socket once nothing listens
/// on it, and whether it unlinked any. Ignores the current process's own
/// sockets and other names.
pub(super) fn reap_dead_test_servers(dir: &std::path::Path) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return false,
    };
    let self_pid = std::process::id();
    let mut reaped = false;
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
        if spawner_is_gone(pid, || server_pid(&socket)) && kill_server_at(&socket) {
            reaped |= std::fs::remove_file(socket).is_ok();
        }
    }
    reaped
}

/// [`reap_dead_test_servers`] in the `TMUX_TMPDIR` of every sandbox in
/// `base` named after a pid, `pm-test-tmux-<pid>[-<suffix>]`, removing
/// the dir once it is empty and its run gone. A sandbox under another
/// name is `scripts/sandbox prune`'s.
pub(super) fn reap_dead_sandbox_servers(base: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(sandbox) = fname.to_str().and_then(|n| n.strip_prefix("pm-test-tmux-")) else {
            continue;
        };
        let Some(pid) = sandbox
            .split('-')
            .next()
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let sockets = socket_dir_in(&entry.path());
        // A live pid's sandbox may be mid-`up`, its dir made but not yet
        // its socket, so an empty dir goes only once its run is known gone.
        if reap_dead_test_servers(&sockets) || !pid_alive(pid) {
            let _ = std::fs::remove_dir(&sockets);
            let _ = std::fs::remove_dir(entry.path());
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
    use crate::testing::tmux_server::socket_dir_in;
    use std::process::Command;

    fn dead_pid() -> u32 {
        let child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        let _ = child.wait_with_output();
        // Very rare flakes possible if the pid is reused immediately.
        assert!(!pid_alive(pid), "pid {pid} unexpectedly alive");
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
        // Linux dates process starts in 10 ms ticks, and a start in the
        // server's own tick does not count as later.
        std::thread::sleep(std::time::Duration::from_millis(50));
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

    /// A sandbox's server in its own `TMUX_TMPDIR` under `base`, as
    /// `scripts/sandbox up` lays it out.
    fn sandbox_server(base: &std::path::Path, name: &str) -> PrivateServer {
        let sockets = socket_dir_in(&base.join(format!("pm-test-tmux-{name}")));
        std::fs::create_dir_all(&sockets).unwrap();
        PrivateServer::start(&sockets, &format!("pm-test-{name}"))
    }

    #[test]
    fn reaper_kills_a_dead_runs_sandbox_server_and_removes_its_dir() {
        let base = private_socket_dir();
        let pid = dead_pid();
        let leaked = sandbox_server(base.path(), &format!("{pid}-tmux-guard"));

        reap_dead_sandbox_servers(base.path());

        assert!(
            !leaked.running(),
            "reaper left the sandbox's server running"
        );
        let dir = base.path().join(format!("pm-test-tmux-{pid}-tmux-guard"));
        assert!(!dir.exists(), "reaper left the sandbox's tmux dir");
    }

    #[test]
    fn reaper_preserves_a_live_runs_sandbox_and_a_named_one() {
        let base = private_socket_dir();
        let guard = ChildGuard::sleep();
        let live = sandbox_server(base.path(), &guard.0.id().to_string());
        let named = sandbox_server(base.path(), "default");

        reap_dead_sandbox_servers(base.path());

        assert!(live.running(), "reaper killed a live run's sandbox server");
        assert!(named.running(), "reaper killed a named sandbox's server");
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
