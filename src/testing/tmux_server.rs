//! The tmux servers tests run on: one shared hermetic server per test binary,
//! and a test's own when it attaches a client.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::fake_harness::window_path;
use super::pty_budget::enforce_soft_cap;
use super::reaper::{SANDBOX_TMUX_BASE, reap_dead_sandbox_servers, reap_dead_test_servers};
use super::system_ptys::enforce_system_pty_cap;

static TMUX_SERVER_COUNTER: AtomicU32 = AtomicU32::new(0);

static SHARED_SERVER_NAME: OnceLock<String> = OnceLock::new();

/// PID whose `pm-test-<pid>` server should be killed by the atexit handler.
/// Stored separately because `extern "C" fn` cannot capture state.
static ATEXIT_PID: AtomicU32 = AtomicU32::new(0);

/// Directory tmux uses for its unix sockets: `tmux-<uid>` under
/// `TMUX_TMPDIR` (matching tmux itself), or under `/tmp`.
pub(super) fn tmux_socket_dir() -> std::path::PathBuf {
    let base = std::env::var("TMUX_TMPDIR")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    socket_dir_in(std::path::Path::new(&base))
}

/// The socket dir tmux uses under `TMUX_TMPDIR` `base`.
pub(super) fn socket_dir_in(base: &std::path::Path) -> std::path::PathBuf {
    // Safety: getuid is always safe to call.
    let uid = unsafe { libc::getuid() };
    base.join(format!("tmux-{uid}"))
}

/// atexit handler: kill the shared test server owned by this process, so
/// it is gone by the time the binary has exited normally; the guardian
/// covers every other way the binary ends.
///
/// This runs after `main` returns while the C runtime and libstd are still
/// usable, so spawning a subprocess via `Command` is fine. It is NOT a
/// signal handler, so async-signal-safety rules do not apply.
extern "C" fn atexit_kill_shared_server() {
    let pid = ATEXIT_PID.load(Ordering::SeqCst);
    if pid == 0 {
        return;
    }
    kill_test_server(&format!("pm-test-{pid}"));
}

/// Kill the test server on socket `name` and unlink the socket, which tmux
/// leaves behind after `kill-server` (3.8 does even for a live server), so
/// it would list as a stale sandbox.
fn kill_test_server(name: &str) {
    let socket = tmux_socket_dir().join(name);
    if kill_server_at(&socket) {
        let _ = std::fs::remove_file(socket);
    }
}

/// Kill the tmux server on `socket`, if any, and whether none listens there
/// now. A socket is unlinked only then: a server whose socket is deleted
/// keeps running, unreachable. `-S` rather than `-L` so a socket dir other
/// than tmux's default works.
pub(super) fn kill_server_at(socket: &std::path::Path) -> bool {
    let killed = std::process::Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("kill-server")
        .output()
        .is_ok_and(|o| o.status.success());
    killed || no_server_at(socket)
}

fn no_server_at(socket: &std::path::Path) -> bool {
    use std::io::ErrorKind;
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(_) => false,
        Err(e) => {
            matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
                || e.raw_os_error() == Some(libc::ENOTSOCK)
        }
    }
}

/// The shell every window of the shared test server runs.
pub(super) const HERMETIC_SHELL: &str = "/bin/sh";

/// Start a tmux server on socket `name` for tests to type commands into.
///
/// Under the developer's tmux config and interactive shell, a window's rc
/// files can take over 10s to load under a loaded suite, and can drop keys
/// typed before the prompt; so the server reads no config and every window
/// runs `sh` with no startup files. tmux starts a window as
/// `$default-shell -c <default-command>`, and takes `default-shell` from
/// `SHELL`, so both are set; with `ENV` unset the interactive `sh` reads
/// nothing. The command `exec`s the shell: dash (Debian's `/bin/sh`) would
/// otherwise stay as its parent, so the pane's own process would not be the
/// shell whose prompt [`running_agents`](crate::commands::running_agents)
/// reads. Its windows find the [`fake_harness_path`] stand-ins first
/// ([`window_path`]). The keepalive session keeps the server up: without it the
/// server shuts down each time a test cleans up its sessions.
fn start_hermetic_server(name: &str) -> bool {
    // A socket left under `name` by a dead run whose pid ours reuses would
    // stop tmux from starting a server on it.
    kill_test_server(name);
    std::process::Command::new("tmux")
        .env("SHELL", HERMETIC_SHELL)
        .env("PATH", window_path())
        .env_remove("ENV")
        .args(["-L", name, "-f", "/dev/null"])
        .args([
            "new-session",
            "-d",
            "-s",
            "keepalive",
            "-c",
            "/tmp",
            HERMETIC_SHELL,
        ])
        .args([";", "set-option", "-g", "default-shell", HERMETIC_SHELL])
        .args([
            ";",
            "set-option",
            "-g",
            "default-command",
            &format!("exec {HERMETIC_SHELL}"),
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A tmux server of one test's own, `pm-test-<pid>-<suffix>`, killed on
/// drop (and reaped with the shared server's if the run dies). For a test
/// that attaches a client: on the shared server it would be the client
/// other tests' `switch-client` and `#{client_session}` find, and tmux
/// before 3.8 can crash notifying a control client that is exiting of
/// another test's session closing.
pub struct OwnServer(String);

impl OwnServer {
    pub fn start(suffix: &str) -> Self {
        if let Err(msg) = enforce_system_pty_cap() {
            panic!("{msg}");
        }
        let name = format!("pm-test-{}-{suffix}", std::process::id());
        assert!(start_hermetic_server(&name), "start tmux server {name}");
        Self(name)
    }

    pub fn name(&self) -> Option<&str> {
        Some(&self.0)
    }

    pub fn tmux_stdout(&self, args: &[&str]) -> String {
        tmux_stdout(self.name(), args)
    }
}

/// `tmux args` on `server`, which must succeed, and its trimmed stdout.
fn tmux_stdout(server: Option<&str>, args: &[&str]) -> String {
    let output = std::process::Command::new("tmux")
        .args(["-L", server.unwrap()])
        .args(args)
        .output()
        .expect("run tmux");
    assert!(output.status.success(), "tmux {args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

impl Drop for OwnServer {
    fn drop(&mut self) {
        kill_test_server(&self.0);
    }
}

/// Whether a server listens, or once listened, on socket `name`.
pub fn server_socket_exists(name: &str) -> bool {
    tmux_socket_dir().join(name).exists()
}

fn shared_server_name() -> &'static str {
    SHARED_SERVER_NAME.get_or_init(|| {
        super::guardian::guard_run();
        reap_dead_test_servers(&tmux_socket_dir());
        reap_dead_sandbox_servers(std::path::Path::new(SANDBOX_TMUX_BASE));

        let pid = std::process::id();
        let name = format!("pm-test-{pid}");

        start_hermetic_server(&name);

        // Register the atexit cleanup exactly once. Store the pid first
        // because the extern "C" fn cannot capture.
        ATEXIT_PID.store(pid, Ordering::SeqCst);
        // Safety: `libc::atexit` is always safe to call. The handler runs
        // after `main` returns while libstd is still usable (it is not a
        // signal handler), so invoking `Command` from inside it is fine.
        unsafe {
            libc::atexit(atexit_kill_shared_server);
        }
        name
    })
}

/// When [`enforce_pty_budget`] last passed.
static BUDGET_PASSED: Mutex<Option<Instant>> = Mutex::new(None);

/// How long a passed budget check stands. Leaks build up over many tests
/// and the budget holds two fifths of the system's ptys in reserve, so a
/// second's delay in noticing one is safe, and it spares most tests the
/// `/dev` scan and tmux call.
const BUDGET_RECHECK: Duration = Duration::from_secs(1);

/// Abort before a test creates sessions once the system's ptys near its
/// limit, or once the shared server holds more sessions than any run
/// should, which means they leaked; each panic names the recovery command.
fn enforce_pty_budget() {
    let mut passed = BUDGET_PASSED.lock().unwrap_or_else(|e| e.into_inner());
    if passed.is_some_and(|at| at.elapsed() < BUDGET_RECHECK) {
        return;
    }
    if let Err(msg) = enforce_system_pty_cap() {
        panic!("{msg}");
    }
    let count = crate::tmux::list_sessions(Some(shared_server_name()))
        .map(|s| s.len())
        .unwrap_or(0);
    if let Err(msg) = enforce_soft_cap(count, std::process::id()) {
        panic!("{msg}");
    }
    *passed = Some(Instant::now());
}

/// RAII guard for a shared tmux test server. All tests share a single tmux
/// server process (one per cargo-test binary) to minimise pty usage. Each
/// `TestServer` instance gets a unique prefix so session names don't collide
/// across parallel tests. On drop, only sessions belonging to this instance
/// are killed — the shared server stays alive for other tests.
pub struct TestServer {
    pub(super) prefix: String,
    own: Option<OwnServer>,
}

impl Default for TestServer {
    fn default() -> Self {
        Self::new()
    }
}

impl TestServer {
    pub fn new() -> Self {
        enforce_pty_budget();
        let id = TMUX_SERVER_COUNTER.fetch_add(1, Ordering::SeqCst);
        let prefix = format!("t{id}");
        super::guardian::track_test(&prefix);
        Self { prefix, own: None }
    }

    /// A [`TestServer`] on an [`OwnServer`], for a test that attaches a
    /// client.
    pub fn own(suffix: &str) -> Self {
        let own = OwnServer::start(suffix);
        let mut server = Self::new();
        server.own = Some(own);
        server
    }

    /// The server's name to pass to tmux functions as `Some(&str)`.
    pub fn name(&self) -> Option<&str> {
        match &self.own {
            Some(own) => own.name(),
            None => Some(shared_server_name()),
        }
    }

    /// Refuse connections to the server's socket, as a harness's sandbox
    /// does, until the guard drops. Only for an [`own`](Self::own) server:
    /// the shared one's other tests would be cut off too. The guard
    /// borrows the server, so it drops first and the server can be killed.
    pub fn block_socket(&self) -> BlockedSocket<'_> {
        assert!(self.own.is_some(), "block_socket needs TestServer::own");
        let path = crate::tmux::socket_path(self.name())
            .unwrap()
            .expect("a running server");
        let socket = BlockedSocket(std::path::PathBuf::from(path), std::marker::PhantomData);
        socket.set_mode(0o000);
        socket
    }

    /// Return a name scoped to this test instance. Use this for project names
    /// and direct session names to avoid collisions with other parallel tests.
    pub fn scope(&self, name: &str) -> String {
        format!("{}-{}", self.prefix, name)
    }

    /// Set a variable every new window of `session` inherits, as when the
    /// session was created from a shell that had it.
    pub fn set_session_env(&self, session: &str, key: &str, value: &str) {
        let mut command = std::process::Command::new("tmux");
        if let Some(name) = self.name() {
            command.args(["-L", name]);
        }
        let status = command
            .args(["set-environment", "-t", session, key, value])
            .status()
            .expect("run tmux");
        assert!(status.success(), "tmux set-environment {key}");
    }

    /// The id (`%N`) of the pane `target` names; a window names its active
    /// pane.
    pub fn pane_id(&self, target: &str) -> String {
        self.tmux_stdout(&["display-message", "-p", "-t", target, "#{pane_id}"])
    }

    /// Split a new pane, running a shell, in front of `window`'s first pane,
    /// so it becomes pane 0 and the active pane, as a user splitting an
    /// agent's window might. Returns its id.
    pub fn split_before(&self, window: &str) -> String {
        let first = format!("{window}.0");
        self.tmux_stdout(&["split-window", "-b", "-P", "-F", "#{pane_id}", "-t", &first])
    }

    pub fn tmux_stdout(&self, args: &[&str]) -> String {
        tmux_stdout(self.name(), args)
    }

    /// `session`'s window names, in index order.
    pub fn window_names(&self, session: &str) -> Vec<String> {
        self.tmux_stdout(&["list-windows", "-t", session, "-F", "#{window_name}"])
            .lines()
            .map(String::from)
            .collect()
    }

    /// Poll until `session` has no window named `name`. Panics with its
    /// windows on timeout.
    pub fn wait_for_window_gone(&self, session: &str, name: &str) {
        for _ in 0..500 {
            if !self.window_names(session).iter().any(|w| w == name) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "wait_for_window_gone: '{name}' still in {session}: {:?}",
            self.window_names(session)
        );
    }

    /// Poll a window's agent pane's scrollback until `needle` appears (the shell echoes
    /// typed commands, so this observes what a spawn actually launched).
    /// Panics with the captured text on timeout.
    pub fn wait_for_pane_text(&self, target: &str, needle: &str) {
        let mut last = String::new();
        for _ in 0..500 {
            if let Ok(text) = crate::tmux::capture_pane(self.name(), target) {
                if text.contains(needle) {
                    return;
                }
                last = text;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "wait_for_pane_text: '{needle}' never appeared in window '{target}'; last capture:\n{last}"
        );
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        super::guardian::untrack_test(&self.prefix);
        // Kill only sessions whose name starts with our prefix
        let prefix = format!("{}-", self.prefix);
        if let Ok(sessions) = crate::tmux::list_sessions(self.name()) {
            for s in sessions {
                if s.starts_with(&prefix) {
                    let _ = crate::tmux::kill_session(self.name(), &s);
                }
            }
        }
    }
}

/// A socket [`TestServer::block_socket`] closed, reopened on drop.
pub struct BlockedSocket<'a>(std::path::PathBuf, std::marker::PhantomData<&'a TestServer>);

impl BlockedSocket<'_> {
    fn set_mode(&self, bits: u32) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(bits));
    }
}

impl Drop for BlockedSocket<'_> {
    fn drop(&mut self) {
        self.set_mode(0o700);
    }
}
