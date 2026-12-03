//! Test utilities shared across modules.
//!
//! Each test binary owns one `pm-test-<pid>` tmux server (hermetic: no tmux
//! config, `/bin/sh` windows, a `keepalive` session), servers of its tests'
//! own (`pm-test-<pid>-<suffix>`), and a `pm-test-home-<pid>` home. However
//! the binary ends, they go:
//!
//! - **Guardian**: the binary's first use of either spawns a `sh` holding a
//!   pipe from it, in its own process group and deaf to the terminal's
//!   signals. Whenever the binary dies (exit, panic, Ctrl-C, SIGTERM,
//!   SIGKILL), the pipe closes and the guardian kills those servers and
//!   removes the home. An atexit handler does the same on a normal exit, so
//!   that is done before the binary returns.
//! - **Run limit**: a binary still running past its limit
//!   (`PM_TEST_DEADLINE_SECS`, default in `guardian.rs`) has hung. It
//!   names the tests holding a [`TestServer`], kills its servers and exits
//!   101.
//! - **Sweep**: each binary reaps the servers and homes of binaries that are
//!   gone, by pid or by a pid reused since. A socket is unlinked only once no
//!   server listens on it: a server whose socket is deleted keeps running,
//!   unreachable. A `scripts/sandbox` named after a dead pid loses its
//!   server here, but processes it started outside tmux are
//!   `scripts/sandbox prune`'s.
//!
//! Every session consumes a pty, so [`TestServer::new`] aborts the run once
//! the system-wide count reaches a budget below the system's limit, and
//! `.cargo/config.toml` caps runs at 4 threads. A budget failure means leaked
//! sessions. To recover from a runaway run, kill its server with
//! `tmux -L pm-test-<pid> kill-server`, or every test server with
//! [`KILL_ALL_TEST_SERVERS`](system_ptys::KILL_ALL_TEST_SERVERS).
use std::sync::RwLock;

/// A tmux server no test starts: a command given it finds no windows, and
/// never reaches the default server.
pub const NO_SERVER: Option<&str> = Some("pm-test-none");

mod control_client;
mod entries;
mod fake_agents;
mod fake_app_server;
mod fake_harness;
mod fake_opencode_server;
mod fake_socket;
mod guardian;
mod home;
mod owner;
mod projects;
mod pty_budget;
mod reaper;
mod system_ptys;
mod tmux_server;

pub use control_client::ControlClient;
pub use entries::{agent_entry, feature_state, project_config, project_entry, register_project};
pub use fake_app_server::FakeAppServer;
pub(crate) use fake_harness::{HOLD_START, fake_claude, fake_harness_binary, window_path};
pub use fake_harness::{
    fake_opencode, fake_opencode_argv, fake_opencode_calls, fake_opencode_scripted,
    fake_opencode_sequence,
};
pub use fake_opencode_server::{FakeOpenCodeServer, OpenCodeRequest};
pub use fake_socket::FakeSocket;
pub use home::test_home;
pub use projects::bare_project;
pub use tmux_server::{OwnServer, TestServer, server_socket_exists};

/// The screen captured in `tests/fixtures/screens/<name>.txt`.
pub fn screen_fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/screens/{name}.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

/// Process-wide lock guarding the global current working directory.
///
/// CWD is process-global, but `cargo test` runs tests in parallel within a
/// single process. Tests that mutate CWD via `std::env::set_current_dir`
/// take the WRITE lock; tests that merely *read* CWD take a READ lock. The
/// chief reader is `git clone`, which reads CWD at startup and aborts with
/// "this operation must be run in a work tree" if CWD has been moved into a
/// directory that isn't a work tree. This serialises the CWD mutator(s)
/// against the clone readers without flattening parallelism among the
/// readers themselves.
///
/// If you add a test that calls `std::env::set_current_dir`, take the write
/// lock here. If you add a test that runs `git clone` (or otherwise depends
/// on CWD), take the read lock.
pub static CWD_LOCK: RwLock<()> = RwLock::new(());

/// Serialises tests that write the test home's `.codex/config.toml` (codex
/// directory trust): the write is read-modify-write, so two concurrent
/// tests could each drop the other's entry.
pub static CODEX_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A directory in `worktree` that neither git nor pm can delete, as a
/// locked file makes one; [`unlock`] lets the test's temp dir go.
pub fn lock_in(worktree: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let locked = worktree.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), "x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    locked
}

/// Write `contents` to `path` as an executable script. A child process
/// writes it: a write handle this process held would be inherited by a
/// child another test thread forks, until that child execs, and an exec of
/// the script meanwhile fails on Linux with "Text file busy".
pub fn write_executable(path: &std::path::Path, contents: &str) {
    use std::io::Write;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run sh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_bytes())
        .expect("write script");
    assert!(child.wait().unwrap().success(), "write {}", path.display());
}

pub fn unlock(locked: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The directory name Claude Code keeps the sessions of `path` under.
pub fn claude_key(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Check whether a pid refers to a live process. Uses `kill(pid, 0)` which
/// returns 0 for live processes and sets errno to ESRCH for dead ones.
fn pid_is_alive(pid: u32) -> bool {
    // Safety: kill with sig=0 performs permission/existence check only.
    let ret = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if ret == 0 {
        return true;
    }
    // EPERM means a live process we don't own — still alive. Only ESRCH
    // indicates the pid is truly gone.
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}
