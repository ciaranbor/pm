//! What tears a test binary's tmux servers and test home down however the
//! binary ends, and what ends a run that outlives its time limit.

use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::tmux_server::{kill_server_at, tmux_socket_dir};

/// Waits for EOF on stdin, then kills every server on a `pm-test-<pid>`
/// or `pm-test-<pid>-*` socket in `$1`, unlinking a socket only once no
/// server listens on it, and removes the home `$3`. The messages matched
/// are tmux's for a socket nothing listens on. It sweeps again over the
/// next seconds: a tmux command the binary had in flight as it died starts
/// a new server on finding none.
const GUARDIAN_SCRIPT: &str = r#"trap '' HUP INT TERM
read _
for delay in 0 1 2 5; do
  sleep $delay
  for s in "$1/pm-test-$2" "$1/pm-test-$2"-*; do
    [ -e "$s" ] || continue
    if ! err=$(tmux -S "$s" kill-server 2>&1); then
      case $err in
        *"no server running"*|*"No such file"*|*"non-socket"*) ;;
        *) continue ;;
      esac
    fi
    rm -f "$s"
  done
  rm -rf "$3"
done
"#;

/// The guardian and the pipe it waits on; the write end is never written,
/// only closed, which happens when this process ends by any means.
struct Guardian {
    _child: Child,
    _stdin: ChildStdin,
}

static GUARDIAN: OnceLock<Guardian> = OnceLock::new();

/// Spawn a guardian that cleans up after the binary `pid` once `stdin`'s
/// write end closes. It runs in its own process group and ignores the
/// terminal's signals, so a Ctrl-C that kills the binary leaves it to act.
fn spawn_guardian(socket_dir: &Path, pid: u32, home: &Path) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    Command::new("/bin/sh")
        .arg("-c")
        .arg(GUARDIAN_SCRIPT)
        .arg("sh")
        .arg(socket_dir)
        .arg(pid.to_string())
        .arg(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

/// Start this binary's guardian and run-limit watchdog as it loads, so the
/// run limit counts from binary load. Both outlive every test. It spawns a
/// process and a thread before `main`, which std supports on the unix
/// targets pm builds for.
#[ctor::ctor(unsafe)]
fn guard_run() {
    GUARDIAN.get_or_init(|| {
        let mut child = spawn_guardian(
            &tmux_socket_dir(),
            std::process::id(),
            &super::home::test_home_path(),
        )
        .expect("spawn the test run's guardian");
        let stdin = child.stdin.take().expect("guardian stdin");
        start_watchdog();
        Guardian {
            _child: child,
            _stdin: stdin,
        }
    });
}

/// The env var that overrides [`DEFAULT_DEADLINE`], in seconds.
const DEADLINE_ENV: &str = "PM_TEST_DEADLINE_SECS";

/// How long a test binary may run before it aborts itself: the whole lib
/// suite takes a few minutes, so a run past this has hung.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(20 * 60);

fn start_watchdog() {
    let deadline = std::env::var(DEADLINE_ENV)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_DEADLINE);
    std::thread::Builder::new()
        .name("pm-test-watchdog".into())
        .spawn(move || {
            std::thread::sleep(deadline);
            abort_run(deadline);
        })
        .expect("spawn the test run's watchdog");
}

/// Tests holding a [`TestServer`](super::TestServer), by the server's
/// prefix: libtest names each test's thread after the test.
static RUNNING: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

pub(super) fn track_test(prefix: &str) {
    let test = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_string();
    lock_running().push((prefix.to_string(), test));
}

pub(super) fn untrack_test(prefix: &str) {
    lock_running().retain(|(p, _)| p != prefix);
}

fn lock_running() -> std::sync::MutexGuard<'static, Vec<(String, String)>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

fn abort_run(deadline: Duration) -> ! {
    let mut tests: Vec<String> = lock_running().iter().map(|(_, t)| t.clone()).collect();
    tests.sort();
    tests.dedup();
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "\npm test run exceeded {}s ({DEADLINE_ENV}); aborting. Tests holding a tmux server: {}",
        deadline.as_secs(),
        if tests.is_empty() {
            "none".to_string()
        } else {
            tests.join(", ")
        }
    );
    drop(stderr);
    kill_own_servers();
    std::process::exit(101);
}

/// Kill this binary's shared server and every server of its tests' own.
fn kill_own_servers() {
    let dir = tmux_socket_dir();
    let shared = format!("pm-test-{}", std::process::id());
    let own = format!("{shared}-");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if (name == shared || name.starts_with(&own)) && kill_server_at(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::reaper::test_support::{PrivateServer, private_socket_dir};
    use std::time::Instant;

    const OVERRUN: &str = "PM_TEST_OVERRUN";

    /// The test that overruns in
    /// [`the_run_limit_ends_a_run_whose_tests_never_touch_tmux`]: it sleeps
    /// past the limit, touching neither tmux nor the test home.
    #[test]
    #[ignore = "run by the_run_limit_ends_a_run_whose_tests_never_touch_tmux"]
    fn overrun() {
        if std::env::var_os(OVERRUN).is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    /// Catches: the run limit armed only by a test's first use of tmux or
    /// the home, so a run hung before either never ends.
    #[test]
    fn the_run_limit_ends_a_run_whose_tests_never_touch_tmux() {
        let start = Instant::now();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "testing::guardian::tests::overrun", "--ignored"])
            .env(OVERRUN, "1")
            .env(DEADLINE_ENV, "1")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(101), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("pm test run exceeded 1s"), "{stderr}");
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn guardian_cleans_up_once_its_pipe_closes() {
        let dir = private_socket_dir();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("state"), "x").unwrap();
        let shared = PrivateServer::start(dir.path(), "pm-test-4000001");
        let own = PrivateServer::start(dir.path(), "pm-test-4000001-attach");
        let other = PrivateServer::start(dir.path(), "pm-test-4000002");

        let mut guardian = spawn_guardian(dir.path(), 4000001, home.path()).unwrap();
        drop(guardian.stdin.take());

        let start = Instant::now();
        while home.path().exists() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = guardian.kill();
        let _ = guardian.wait();
        assert!(!home.path().exists(), "guardian left the test home");
        for server in [&shared, &own] {
            assert!(
                !server.running(),
                "guardian left {:?} running",
                server.socket
            );
            assert!(!server.socket.exists(), "guardian left {:?}", server.socket);
        }
        assert!(other.running(), "guardian killed another run's server");
    }
}
