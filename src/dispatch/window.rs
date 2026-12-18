//! The tmux side of a command: its server, its agent's window, and the
//! background refresh of pm's tmux options.

use std::process::Stdio;

use pm::commands::attention::AgentState;
use pm::commands::tmux_push::AgentWindow;
use pm::tmux;

/// The agent this command runs in, if any.
pub(super) fn running_agent() -> Option<String> {
    std::env::var("PM_AGENT_NAME")
        .ok()
        .filter(|a| !a.is_empty())
}

/// The tmux server every command in this process targets: `PM_TMUX_SERVER`
/// as a `-L` socket name, or the default server when unset or empty.
pub(super) fn tmux_server_from_env() -> Option<String> {
    std::env::var("PM_TMUX_SERVER")
        .ok()
        .filter(|s| !s.is_empty())
}

/// Leave the user in `session` rather than detached; whether it did. With
/// no terminal to attach (a script or an agent's tool call) it quietly
/// doesn't.
pub(super) fn connect(server: Option<&str>, session: &str) -> bool {
    let tmux_env = std::env::var("TMUX").ok();
    match tmux::connect_session(server, session, tmux_env.as_deref()) {
        Ok(connected) => connected,
        Err(e) => {
            eprintln!("warning: could not connect to {session}: {e}");
            false
        }
    }
}

/// Push the tmux refresh, killing first the session this process runs in
/// when the command left it to be killed last (`own`).
pub(super) fn finish_in_own_session(
    server: Option<&str>,
    own: Option<tmux::OwnSession>,
) -> pm::error::Result<()> {
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let killed = own.map_or(Ok(()), |own| own.kill(server));
    push();
    killed
}

/// Bring pm's tmux options up to date with a change this command made, in
/// a background `pm tmux push` the command neither waits for nor fails on,
/// orphaned ([`pm::orphan`]) so a harness's exit can't end it mid-refresh.
pub(super) fn push() {
    let Ok(pm) = std::env::current_exe() else {
        return;
    };
    let _ = pm::orphan::spawn(
        std::process::Command::new(pm)
            .args(["tmux", "push"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
}

/// Start `pm harness hooks restart-at-idle` for `agent` of `scope`, in a
/// session of its own and orphaned: the restart kills the agent's pane,
/// and with it every process of the pane's session, and the harness's exit
/// kills its hooks' descendants. It runs without `PM_AGENT_NAME`, so
/// the restart does not take it for the agent restarting itself.
pub(super) fn restart_at_idle(project_root: &std::path::Path, scope: &str, agent: &str) {
    spawn_detached(
        project_root,
        &[
            "harness",
            "hooks",
            "restart-at-idle",
            agent,
            "--scope",
            scope,
        ],
    );
}

/// How often a waiter checks whether its project is due a PR poll.
const PR_POLL_CHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// Start the project's PR poll if it is due and none runs, in a detached
/// `pm harness hooks pr-poll` ([`pr_poll`](pm::commands::pr_poll)).
pub(super) fn pr_poll(project_root: &std::path::Path) {
    static CHECKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    {
        let Ok(mut checked) = CHECKED.lock() else {
            return;
        };
        if checked.is_some_and(|at| at.elapsed() < PR_POLL_CHECK) {
            return;
        }
        *checked = Some(std::time::Instant::now());
    }
    if pm::commands::pr_poll::should_start(project_root, jiff::Timestamp::now()) {
        spawn_detached(project_root, &["harness", "hooks", "pr-poll"]);
    }
}

/// Run `pm <args>` from `project_root` as an orphan in a session of its own
/// ([`pm::orphan`]), outside any agent (no `PM_AGENT_NAME` or
/// `PM_AGENT_WORKTREE`, so `project_root` is the project it acts on), with no stdio;
/// neither waited for nor failed on.
fn spawn_detached(project_root: &std::path::Path, args: &[&str]) {
    let Ok(pm) = std::env::current_exe() else {
        return;
    };
    let _ = pm::orphan::spawn(
        std::process::Command::new(pm)
            .args(args)
            .current_dir(project_root)
            .env_remove("PM_AGENT_NAME")
            .env_remove(pm::state::paths::AGENT_WORKTREE_ENV)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
}

/// The window of `agent`, run in the pane this command runs in.
pub(super) fn agent_window(server: Option<&str>, agent: &str) -> Option<AgentWindow> {
    let pane = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty())?;
    Some(AgentWindow::new(server, &pane, agent))
}

/// Write this agent's own window options now, as a hook changing its state
/// does, ahead of the push that refreshes the rest.
pub(super) fn publish(state: AgentState, unread: u32) {
    if let Some(mut window) =
        running_agent().and_then(|agent| agent_window(tmux_server_from_env().as_deref(), &agent))
    {
        window.publish(state, unread);
    }
}
