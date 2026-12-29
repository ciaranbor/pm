use std::io::IsTerminal;
use std::path::Path;
use std::process::Command;

use crate::error::{PmError, Result};

pub mod clients;
pub mod keys;
pub mod options;
pub mod panes;
pub mod paste;
mod process;

pub use panes::{
    Pane, agent_panes, capture_pane, capture_visible, mark_agent_pane, pane_command, pane_processes,
};
pub use process::{Process, ProcessTable};

/// Single source of truth for the tmux session naming convention.
/// Returns `"{project_name}/{scope}"`.
pub fn session_name(project_name: &str, scope: &str) -> String {
    format!("{project_name}/{scope}")
}

/// `target` as a `-t` argument that names its session exactly. tmux
/// resolves a bare session name exactly, then as a prefix, then as a
/// pattern, so `proj/api` would find `proj/api-v2` once `proj/api` is gone.
/// `=` asks for the exact name; the `:` it needs after a session name holding
/// a `/` is added to one given alone. Ids (`%N`, `@N`, `$N`) and targets
/// already exact pass through.
fn exact(target: &str) -> String {
    if target.starts_with(['%', '@', '$', '=']) {
        target.to_string()
    } else if target.contains(':') {
        format!("={target}")
    } else {
        format!("={target}:")
    }
}

fn run_tmux(server: Option<&str>, args: &[&str]) -> Result<String> {
    run_tmux_untrimmed(server, args).map(|out| out.trim().to_string())
}

/// `tmux`, aimed at `server`. `-u` because a client that doesn't think its
/// terminal is UTF-8 — no UTF-8 locale and no `$TMUX`, as under launchd —
/// prints tabs and non-ASCII in its output as `_`.
fn tmux_command(server: Option<&str>) -> Command {
    let mut cmd = Command::new("tmux");
    cmd.arg("-u");
    // tmux gives a new window or pane the environment of the client that
    // asked for it.
    #[cfg(test)]
    cmd.env("PATH", crate::testing::window_path());
    if let Some(s) = server {
        cmd.args(["-L", s]);
    }
    cmd
}

/// [`run_tmux`]'s output as tmux printed it.
fn run_tmux_untrimmed(server: Option<&str>, args: &[&str]) -> Result<String> {
    let mut cmd = tmux_command(server);
    cmd.args(args);

    let output = cmd.output()?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if unreachable(&stderr) {
            Err(PmError::TmuxUnreachable(stderr))
        } else {
            Err(PmError::Tmux(stderr))
        }
    }
}

/// The installed tmux's `tmux -V` line, as `tmux 3.6a`.
pub fn version() -> Result<String> {
    run_tmux(None, &["-V"])
}

/// Create a new detached tmux session with the given name and start
/// directory, returning its first window's target (`session:index`, which
/// follows the user's `base-index`).
pub fn create_session(server: Option<&str>, name: &str, start_dir: &Path) -> Result<String> {
    run_tmux(
        server,
        &[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{session_name}:#{window_index}",
            "-s",
            name,
            "-c",
            &start_dir.to_string_lossy(),
        ],
    )
}

/// Check if a tmux session exists. Errors with
/// [`PmError::TmuxUnreachable`] when that can't be told from here.
pub fn has_session(server: Option<&str>, name: &str) -> Result<bool> {
    let result = run_tmux(server, &["has-session", "-t", &exact(name)]);
    match result {
        Ok(_) => Ok(true),
        Err(PmError::Tmux(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// What tmux said, when its server's socket exists but this process may
/// not connect to it ([`unreachable`]).
pub fn unreachable_reason(server: Option<&str>) -> Option<String> {
    match run_tmux(server, &["display-message", "-p", ""]) {
        Err(PmError::TmuxUnreachable(msg)) => Some(msg),
        _ => None,
    }
}

/// Kill a tmux session.
pub fn kill_session(server: Option<&str>, name: &str) -> Result<()> {
    run_tmux(server, &["kill-session", "-t", &exact(name)])?;
    Ok(())
}

/// The session this process runs in ([`own_session`]), which a command
/// left for its caller to kill once it has reported, since the kill ends
/// this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnSession {
    pub name: String,
    /// Where its clients go, as [`clients::move_off`] takes it.
    pub preferred: Option<String>,
}

impl OwnSession {
    /// `own_session`, when it is `session`.
    pub fn is(server: Option<&str>, session: &str, preferred: Option<String>) -> Option<Self> {
        (own_session(server)? == session).then(|| Self {
            name: session.to_string(),
            preferred,
        })
    }

    /// Kill it. Its pane's SIGHUP is ignored, so this process outlives the
    /// kill and can still finish what follows it.
    pub fn kill(&self, server: Option<&str>) -> Result<()> {
        crate::bounded::ignore_hangup();
        clients::move_off(
            server,
            std::slice::from_ref(&self.name),
            self.preferred.as_deref(),
        )?;
        kill_session(server, &self.name)
    }
}

/// List all tmux session names.
pub fn list_sessions(server: Option<&str>) -> Result<Vec<String>> {
    let result = run_tmux(server, &["list-sessions", "-F", "#{session_name}"]);
    match result {
        Ok(output) => {
            if output.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(output.lines().map(|s| s.to_string()).collect())
            }
        }
        Err(PmError::Tmux(msg)) if no_server(&msg) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Switch the current tmux client to a session.
pub fn switch_client(server: Option<&str>, name: &str) -> Result<()> {
    run_tmux(server, &["switch-client", "-t", &exact(name)])?;
    Ok(())
}

/// Switch `client` to `target`, keeping its window zoom.
pub fn switch_client_of(server: Option<&str>, client: &str, target: &str) -> Result<()> {
    run_tmux(
        server,
        &["switch-client", "-c", client, "-Z", "-t", &exact(target)],
    )?;
    Ok(())
}

/// The server's socket, which names it whatever way it was reached; `None`
/// when no server is running, or one exiting answered nothing.
pub fn socket_path(server: Option<&str>) -> Result<Option<String>> {
    match run_tmux(server, &["display-message", "-p", "#{socket_path}"]) {
        Ok(path) if path.is_empty() => Ok(None),
        Ok(path) => Ok(Some(path)),
        Err(PmError::Tmux(msg)) if no_server(&msg) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `name` in the server's global environment, which the jobs it runs get;
/// `None` when it is unset there or no server is running.
pub fn global_environment(server: Option<&str>, name: &str) -> Result<Option<String>> {
    match run_tmux(server, &["show-environment", "-g", name]) {
        Ok(line) => Ok(line
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::to_string)),
        Err(PmError::Tmux(msg)) if no_server(&msg) || msg.contains("unknown variable") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Attach the current terminal to a tmux session. Inherits stdio so tmux takes
/// over the controlling terminal; returns when the user detaches. From a pane
/// of another server the client nests in that pane.
pub fn attach_session(server: Option<&str>, name: &str) -> Result<()> {
    let mut cmd = Command::new("tmux");
    if let Some(s) = server {
        cmd.args(["-L", s]);
    }
    cmd.args(["attach-session", "-t", &exact(name)])
        .env_remove("TMUX");
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(PmError::Tmux(format!("attach-session failed for {name}")))
    }
}

/// Connect the current terminal to `session`; whether it did. `tmux_env` is
/// the caller's `$TMUX`: a client of `server` is switched to it; anything
/// else, a pane of another server included, attaches a fresh client, which
/// needs a terminal on stdin and stdout, so without both nothing connects.
pub fn connect_session(
    server: Option<&str>,
    session: &str,
    tmux_env: Option<&str>,
) -> Result<bool> {
    match tmux_env {
        Some(env) if names_server(server, env) => switch_client(server, session).map(|()| true),
        _ if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) => Ok(false),
        _ => attach_session(server, session).map(|()| true),
    }
}

/// Whether `tmux_env` (a `$TMUX` value: `socket,pid,session`) names
/// `server`'s socket.
fn names_server(server: Option<&str>, tmux_env: &str) -> bool {
    let ours = tmux_env.split(',').next().unwrap_or_default();
    let Ok(Some(theirs)) = socket_path(server) else {
        return false;
    };
    let canonical = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    canonical(ours) == canonical(&theirs)
}

/// The session holding the pane this process runs in, when that pane is on
/// `server`.
pub fn own_session(server: Option<&str>) -> Option<String> {
    let pane = own_pane(server)?;
    run_tmux(
        server,
        &["display-message", "-p", "-t", &pane, "#{session_name}"],
    )
    .ok()
    .filter(|s| !s.is_empty())
}

/// The pane this process runs in, when that pane is on `server`: a pane id
/// names a pane only on its own server.
pub fn own_pane(server: Option<&str>) -> Option<String> {
    let tmux_env = std::env::var("TMUX").ok()?;
    let pane = std::env::var("TMUX_PANE").ok()?;
    pane_on(server, &tmux_env, &pane).then_some(pane)
}

/// Whether `pane` is a pane id on `server`, as `tmux_env` names it.
fn pane_on(server: Option<&str>, tmux_env: &str, pane: &str) -> bool {
    names_server(server, tmux_env) && pane.starts_with('%')
}

/// Create a new window in an existing tmux session. Returns the new window's target
/// (e.g. "session:1") for use with send_line.
/// When `detached` is true, the new window is created without switching to it.
pub fn new_window(
    server: Option<&str>,
    session: &str,
    start_dir: &Path,
    name: Option<&str>,
    detached: bool,
) -> Result<String> {
    let dir_lossy = start_dir.to_string_lossy();
    let session = exact(session);
    let mut args = vec!["new-window"];
    if detached {
        args.push("-d");
    }
    args.extend_from_slice(&[
        "-t",
        &session,
        "-P",
        "-F",
        "#{session_name}:#{window_index}",
        "-c",
        &dir_lossy,
    ]);
    if let Some(n) = name {
        args.push("-n");
        args.push(n);
    }
    run_tmux(server, &args)
}

/// The target (`session:index`) of `session`'s lowest-numbered window, which
/// follows the user's `base-index`.
pub fn first_window(server: Option<&str>, session: &str) -> Result<String> {
    run_tmux(
        server,
        &[
            "display-message",
            "-p",
            "-t",
            &format!("{}:^", exact(session)),
            "#{session_name}:#{window_index}",
        ],
    )
}

/// Count the number of windows in a tmux session.
pub fn list_windows(server: Option<&str>, session: &str) -> Result<usize> {
    let output = run_tmux(
        server,
        &[
            "list-windows",
            "-t",
            &exact(session),
            "-F",
            "#{window_index}",
        ],
    )?;
    Ok(output.lines().count())
}

/// Type `text` into `target` as literal keys, then press Enter: a command
/// line for a shell.
pub fn send_line(server: Option<&str>, target: &str, text: &str) -> Result<()> {
    send_literal(server, target, text)?;
    send_key(server, target, "Enter")
}

/// [`send_line`] for a harness's input box. The pause before Enter is what
/// makes it submit: codex takes an Enter arriving right after a burst of
/// keys as part of a paste, a newline.
pub fn send_text(server: Option<&str>, target: &str, text: &str) -> Result<()> {
    send_literal(server, target, text)?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    send_key(server, target, "Enter")
}

/// Press one key, by tmux's name for it (`Enter`, `C-c`), in `target`.
pub fn send_key(server: Option<&str>, target: &str, key: &str) -> Result<()> {
    run_tmux(server, &["send-keys", "-t", &exact(target), key])?;
    Ok(())
}

/// Type `text` into `target` as literal keys, pressing nothing after it.
pub fn send_literal(server: Option<&str>, target: &str, text: &str) -> Result<()> {
    run_tmux(
        server,
        &["send-keys", "-t", &exact(target), "-l", "--", text],
    )?;
    Ok(())
}

/// The visible screen of `target`'s pane, with the escape sequences that
/// style it.
pub fn capture_screen(server: Option<&str>, target: &str) -> Result<String> {
    run_tmux(server, &["capture-pane", "-p", "-e", "-t", &exact(target)])
}

/// Find a window by name in a session. Returns the window target (e.g. "session:1") if found;
/// `None` when the session or the server is gone too.
pub fn find_window(server: Option<&str>, session: &str, name: &str) -> Result<Option<String>> {
    let output = match run_tmux(
        server,
        &[
            "list-windows",
            "-t",
            &exact(session),
            "-F",
            "#{window_name}\t#{session_name}:#{window_index}",
        ],
    ) {
        Err(PmError::Tmux(msg)) if no_server(&msg) || no_session(&msg) => return Ok(None),
        output => output?,
    };
    for line in output.lines() {
        if let Some((wname, target)) = line.split_once('\t')
            && wname == name
        {
            return Ok(Some(target.to_string()));
        }
    }
    Ok(None)
}

/// Shell-quote a string for safe use in send_line (single-quote wrapping with escaping).
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Rename a window in a tmux session.
pub fn rename_window(server: Option<&str>, target: &str, new_name: &str) -> Result<()> {
    run_tmux(server, &["rename-window", "-t", &exact(target), new_name])?;
    Ok(())
}

/// Kill a specific tmux window.
pub fn kill_window(server: Option<&str>, target: &str) -> Result<()> {
    run_tmux(server, &["kill-window", "-t", &exact(target)])?;
    Ok(())
}

/// Whether a tmux error says there is no server to talk to: none was
/// running (the message varies by platform), or it exited mid-command.
fn no_server(msg: &str) -> bool {
    [
        "no server running",
        "error connecting",
        "server exited unexpectedly",
        "lost server",
    ]
    .iter()
    .any(|m| msg.contains(m))
}

/// Whether a tmux error says a server's socket exists but this process
/// may not connect to it, as from inside a harness's sandbox.
fn unreachable(msg: &str) -> bool {
    msg.contains("error connecting")
        && ["Operation not permitted", "Permission denied"]
            .iter()
            .any(|m| msg.contains(m))
}

/// Whether a tmux error says the targeted session doesn't exist.
fn no_session(msg: &str) -> bool {
    msg.contains("can't find session")
}

/// Select (focus) a specific window in a session.
pub fn select_window(server: Option<&str>, target: &str) -> Result<()> {
    run_tmux(server, &["select-window", "-t", &exact(target)])?;
    Ok(())
}

/// Return the name of the currently active window in a session, or `None`
/// if the session has no active window / does not exist.
pub fn active_window_name(server: Option<&str>, session: &str) -> Result<Option<String>> {
    let output = run_tmux(
        server,
        &[
            "list-windows",
            "-t",
            &exact(session),
            "-F",
            "#{window_active}\t#{window_name}",
        ],
    )?;
    for line in output.lines() {
        if let Some((active, name)) = line.split_once('\t')
            && active == "1"
        {
            return Ok(Some(name.to_string()));
        }
    }
    Ok(None)
}

/// Kill the entire tmux server (used in tests for cleanup).
pub fn kill_server(server: Option<&str>) -> Result<()> {
    let _ = run_tmux(server, &["kill-server"]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    #[test]
    fn create_session_is_visible_in_list() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("test-session");

        create_session(server.name(), &name, dir.path()).unwrap();

        let sessions = list_sessions(server.name()).unwrap();
        assert!(sessions.contains(&name));
    }

    #[test]
    fn has_session_returns_true_for_existing() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("exists-session");

        create_session(server.name(), &name, dir.path()).unwrap();

        assert!(has_session(server.name(), &name).unwrap());
    }

    #[test]
    fn has_session_returns_false_for_nonexistent() {
        let server = TestServer::new();

        assert!(!has_session(server.name(), &server.scope("no-such-session")).unwrap());
    }

    #[test]
    fn a_blocked_socket_is_unreachable_but_a_missing_server_is_not_running() {
        let none = format!("pm-test-{}-never", std::process::id());
        assert!(!has_session(Some(&none), "s").unwrap());
        assert_eq!(unreachable_reason(Some(&none)), None);
        assert!(list_sessions(Some(&none)).unwrap().is_empty());
        assert_eq!(socket_path(Some(&none)).unwrap(), None);

        let server = TestServer::own("blocked");
        let dir = tempdir().unwrap();
        let name = server.scope("blocked");
        create_session(server.name(), &name, dir.path()).unwrap();
        let _blocked = server.block_socket();
        let unreachable = |result: Result<()>| matches!(result, Err(PmError::TmuxUnreachable(_)));
        assert!(unreachable(has_session(server.name(), &name).map(drop)));
        assert!(unreachable(list_sessions(server.name()).map(drop)));
        assert!(unreachable(socket_path(server.name()).map(drop)));
        assert!(unreachable(
            find_window(server.name(), &name, "w").map(drop)
        ));
        assert!(unreachable(panes::agent_panes(server.name()).map(drop)));
        assert!(unreachable_reason(server.name()).is_some());
    }

    #[test]
    fn kill_session_removes_session() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("kill-me");

        create_session(server.name(), &name, dir.path()).unwrap();
        assert!(has_session(server.name(), &name).unwrap());

        kill_session(server.name(), &name).unwrap();
        assert!(!has_session(server.name(), &name).unwrap());
    }

    #[test]
    fn list_sessions_returns_all_sessions() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let a = server.scope("list-a");
        let b = server.scope("list-b");

        create_session(server.name(), &a, dir.path()).unwrap();
        create_session(server.name(), &b, dir.path()).unwrap();

        let sessions = list_sessions(server.name()).unwrap();
        assert!(sessions.contains(&a));
        assert!(sessions.contains(&b));
    }

    #[test]
    fn list_sessions_returns_empty_when_no_server() {
        // Use a PID-unique server name (not the shared test server) to exercise
        // the "no server running" code path.
        let name = format!("pm-test-{}-never", std::process::id());
        let sessions = list_sessions(Some(&name)).unwrap();
        assert!(sessions.is_empty());
    }

    #[test]
    fn find_window_is_none_when_no_server() {
        let name = format!("pm-test-{}-never", std::process::id());
        assert_eq!(
            find_window(Some(&name), "proj/main", "agent").unwrap(),
            None
        );
    }

    #[test]
    fn new_window_creates_second_window() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("win-test");

        create_session(server.name(), &name, dir.path()).unwrap();
        let target = new_window(server.name(), &name, dir.path(), None, false).unwrap();

        // Should return a target like "<name>:1"
        assert!(target.starts_with(&format!("{name}:")));

        // Session should still exist and now have 2 windows
        assert!(has_session(server.name(), &name).unwrap());
        let output = run_tmux(
            server.name(),
            &["list-windows", "-t", &name, "-F", "#{window_index}"],
        )
        .unwrap();
        assert_eq!(output.lines().count(), 2);
    }

    #[test]
    fn new_window_nonexistent_session_fails() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();

        let result = new_window(
            server.name(),
            &server.scope("no-such"),
            dir.path(),
            None,
            false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_session_is_found_only_by_its_exact_name() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let gone = server.scope("proj/api");
        let survivor = server.scope("proj/api-v2");
        create_session(server.name(), &survivor, dir.path()).unwrap();

        assert!(!has_session(server.name(), &gone).unwrap());
        assert!(kill_session(server.name(), &gone).is_err());
        assert!(send_line(server.name(), &format!("{gone}:0"), "true").is_err());
        assert!(has_session(server.name(), &survivor).unwrap());
    }

    #[test]
    fn list_windows_counts_windows() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("count-test");

        create_session(server.name(), &name, dir.path()).unwrap();
        assert_eq!(list_windows(server.name(), &name).unwrap(), 1);

        new_window(server.name(), &name, dir.path(), None, false).unwrap();
        assert_eq!(list_windows(server.name(), &name).unwrap(), 2);
    }

    #[test]
    fn list_windows_nonexistent_session_fails() {
        let server = TestServer::new();

        let result = list_windows(server.name(), &server.scope("no-such"));
        assert!(result.is_err());
    }

    #[test]
    fn switch_client_without_attached_client_returns_tmux_error() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("target");

        create_session(server.name(), &name, dir.path()).unwrap();

        let result = switch_client(server.name(), &name);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), PmError::Tmux(_)));
    }

    #[test]
    fn a_pane_is_ours_only_on_the_server_tmux_env_names() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("own");
        create_session(server.name(), &name, dir.path()).unwrap();
        let pane = server.pane_id(&format!("{name}:0"));
        let socket = socket_path(server.name()).unwrap().unwrap();

        let env = format!("{socket},1,0");
        assert!(pane_on(server.name(), &env, &pane));
        assert!(!pane_on(server.name(), &env, &format!("{name}:0")));
        let other = std::path::Path::new(&socket).with_file_name("pm-elsewhere");
        let env = format!("{},1,0", other.display());
        assert!(!pane_on(server.name(), &env, &pane));
    }

    #[test]
    fn a_line_that_names_a_key_or_a_flag_is_typed_as_text() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("literal");
        create_session(server.name(), &name, dir.path()).unwrap();

        send_line(server.name(), &name, "C-c").unwrap();
        send_line(server.name(), &name, "-N 2").unwrap();
        send_line(server.name(), &name, "echo typed-after").unwrap();

        server.wait_for_pane_text(&name, "typed-after\n");
        let text = capture_pane(server.name(), &name).unwrap();
        assert!(text.lines().any(|l| l.ends_with("C-c")), "{text}");
        assert!(text.lines().any(|l| l.ends_with("-N 2")), "{text}");
    }

    #[test]
    fn send_line_to_nonexistent_session_fails() {
        let server = TestServer::new();

        let result = send_line(server.name(), &server.scope("nonexistent"), "echo hello");
        assert!(result.is_err());
    }

    #[test]
    fn rename_window_changes_window_name() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("rename-win");

        create_session(server.name(), &name, dir.path()).unwrap();
        // Default window is at :0
        let target = format!("{name}:0");
        rename_window(server.name(), &target, "agent").unwrap();

        // The window should now be findable by the new name
        let found = find_window(server.name(), &name, "agent").unwrap();
        assert!(found.is_some());
    }

    #[test]
    fn kill_window_removes_window() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let name = server.scope("kill-win");

        create_session(server.name(), &name, dir.path()).unwrap();
        // Create a second window so killing one doesn't destroy the session
        let target = new_window(server.name(), &name, dir.path(), Some("doomed"), true).unwrap();

        assert_eq!(list_windows(server.name(), &name).unwrap(), 2);
        kill_window(server.name(), &target).unwrap();
        assert_eq!(list_windows(server.name(), &name).unwrap(), 1);
    }

    #[test]
    fn shell_quote_wraps_in_single_quotes() {
        assert_eq!(shell_quote("hello"), "'hello'");
    }

    #[test]
    fn shell_quote_handles_spaces() {
        assert_eq!(shell_quote("/path/to/my hook.sh"), "'/path/to/my hook.sh'");
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
