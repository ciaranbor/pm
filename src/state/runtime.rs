//! Per-agent runtime files: what a spawn hands its harness (the composed
//! prompt, opencode's config) and what the harness leaves for pm (opencode's
//! stopped-loop marker, the waiting marker, the activity stamp).
//!
//! The **waiting marker** says what an agent between turns, or held up in
//! one, is at: idle (its turn ended and pm's waiter waits on its inbox), a
//! dialog waiting on the user, its prompt with nothing to wake it, or
//! background work that will. pm's hooks write and clear it, and every
//! spawn replaces it. An exited harness says more, so a stale marker never
//! hides it.
//!
//! The **waiter** file, the **breaker**, the **stopped-loop** file and the
//! **Stop hook log** are the waiter's own ([`waiter`]); the **subagent
//! set** says what background work it waits on ([`running_subagents`]).
//!
//! The **activity stamp** is a file whose mtime is the agent's last sign of
//! life: every pm hook invocation touches it.
//!
//! The **launched stamp**, the **start stamp** and the **launch stamp**,
//! what the last spawn launched with, are the spawn's ([`launch`]).
//!
//! The **end stamp** ([`mark_ended`]) names the harness process whose
//! session ended, and the **denial record** ([`Denial`]) a tool call the
//! harness's classifier refused.
//!
//! The **session paths** are what the current session reported at its
//! start: its transcript, for a harness that records an interrupt or a
//! failed turn only there
//! ([`Harness::turn_ended`](crate::harness::Harness::turn_ended)), and the
//! config dir its environment named, where its input settings are
//! read ([`Harness::config_dir_env`](crate::harness::Harness::config_dir_env)).
//! Every spawn forgets them until the new session starts, as it does the
//! **inbound channel** ([`Inbound`]). A turn's end read
//! from the transcript is claimed instead of cleared ([`turn_end`]).
//!
//! The **dialog record** is a dialog on the agent's screen: one that can
//! be answered remotely, or one only the terminal answers ([`DialogRecord`]).
//!
//! The **latest line** caches what the agent last said or did for the status views
//! ([`LatestRecord`]).
//!
//! The **restart-at-idle** file marks a stale agent a restart sweep passed
//! over as busy, for its waiter to restart at its next idle
//! ([`restart_at_idle`](crate::commands::restart_at_idle)). Every spawn
//! removes it.
//!
//! The **stop-pending** file holds an agent's wake while a command waits
//! to stop it ([`clean_stop`](crate::commands::clean_stop)): it names the
//! time after which it no longer counts, so one a crashed command left
//! lapses on its own. Every spawn removes it.
//!
//! They live in `<project>/.pm/runtime/<scope>/<agent>/` and last as long
//! as the agent's registry entry. Every spawn rewrites what it hands the
//! harness, so a deleted file is restored by the next spawn. The directory
//! ignores itself, keeping machine-specific files out of the `.pm/` state
//! repo.
//!
//! The **ready notice** files are the scope's own, not an agent's: they live
//! in `<project>/.pm/runtime/<scope>/` and go with the scope
//! ([`ready_notice`](crate::commands::ready_notice)).
//!
//! **Scheduled sends** are the project's own, in
//! `<project>/.pm/runtime/.scheduled/` ([`scheduled`]), as is the **PR poll
//! record** ([`pr_poll`]).

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::fs_utils::write_atomic;
use crate::state::paths;

mod denial;
mod dialog;
mod ended;
mod inbound;
mod latest;
pub mod pr_poll;
pub mod scheduled;
mod subagents;
pub use denial::*;
pub use dialog::*;
pub use ended::*;
pub use inbound::*;
pub use latest::*;
pub use subagents::*;
pub mod launch;
pub use launch::*;
pub mod turn_end;
pub use turn_end::*;
pub mod waiter;
pub use waiter::*;

const WAITING_FILE: &str = "waiting.json";
const ACTIVITY_FILE: &str = "activity";
const RESTART_AT_IDLE_FILE: &str = "restart-at-idle";
const STOP_PENDING_FILE: &str = "stop-pending";

fn root(project_root: &Path) -> PathBuf {
    paths::pm_dir(project_root).join("runtime")
}

fn scope_dir(project_root: &Path, scope: &str) -> PathBuf {
    root(project_root).join(scope)
}

/// The agent's runtime dir, created if missing.
pub fn agent_dir(project_root: &Path, scope: &str, agent: &str) -> Result<PathBuf> {
    created(scope_dir(project_root, scope).join(agent), project_root)
}

/// The path of a scope's own runtime file `name`, its dir created if
/// missing. `name` starts with a dot, which no agent's name does.
pub fn scope_file(project_root: &Path, scope: &str, name: &str) -> Result<PathBuf> {
    debug_assert!(name.starts_with('.'));
    Ok(created(scope_dir(project_root, scope), project_root)?.join(name))
}

fn created(dir: PathBuf, project_root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(&dir)?;
    let ignore = root(project_root).join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, "*\n")?;
    }
    Ok(dir)
}

/// What an agent between turns, or held up in one, is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitingKind {
    /// Its turn ended and pm's waiter waits on its inbox; unarmed once the
    /// waiter is gone.
    Idle,
    /// A question to the user.
    Question,
    /// A tool-permission prompt.
    Permission,
    /// A plan waiting for approval.
    Plan,
    /// Any other dialog the harness shows.
    Dialog,
    /// An MCP server's request for input, which only the terminal answers.
    Elicitation,
    /// Set at spawn, cleared when the session starts: a dialog that comes
    /// before the session (folder trust, hook trust, login).
    Startup,
    /// The user interrupted the turn.
    Interrupted,
    /// The Stop hook was killed, or failed.
    HookEnded,
    /// An API error ended the turn.
    Error,
    /// The harness reports it is at its prompt.
    Prompt,
    /// The never-idle loop stopped itself.
    Tripped,
    /// The turn ended for background work, whose completion wakes it.
    Background,
}

/// Which state a [`WaitingKind`] puts an agent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingClass {
    /// A dialog waits on the user.
    Asking,
    /// At its prompt; a message won't wake it.
    Unarmed,
    /// Background work will wake it.
    Background,
}

impl WaitingKind {
    pub fn class(self) -> WaitingClass {
        match self {
            Self::Question
            | Self::Permission
            | Self::Plan
            | Self::Dialog
            | Self::Elicitation
            | Self::Startup => WaitingClass::Asking,
            Self::Idle
            | Self::Interrupted
            | Self::HookEnded
            | Self::Error
            | Self::Prompt
            | Self::Tripped => WaitingClass::Unarmed,
            Self::Background => WaitingClass::Background,
        }
    }

    /// What the kind says when the marker carries no detail.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "its waiter is gone",
            Self::Question => "question",
            Self::Permission => "permission prompt",
            Self::Plan => "plan approval",
            Self::Dialog => "dialog",
            Self::Elicitation => "MCP server request",
            Self::Startup => "startup dialog",
            Self::Interrupted => "interrupted",
            Self::HookEnded => "Stop hook ended",
            Self::Error => "turn failed",
            Self::Prompt => "at its prompt",
            Self::Tripped => "never-idle loop stopped",
            Self::Background => "background work",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub kind: WaitingKind,
    /// What the harness said about it: the question, the command.
    pub detail: Option<String>,
    pub since: Timestamp,
    /// The harness's id for the subagent whose dialog it is; `None` for the
    /// agent's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// Whether the agent's turn has ended: the waiter wrote the marker, or
    /// a dialog's replaced one it wrote. A subagent's dialog closing then
    /// puts back the waiter's marker, not a busy agent's none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub between_turns: bool,
    /// For a turn end read from the transcript, the id of the entry that
    /// records it, which a claim on it names ([`claim_turn_end`]).
    #[serde(skip)]
    pub entry: Option<String>,
}

impl Waiting {
    pub fn now(kind: WaitingKind, detail: Option<String>) -> Self {
        Self {
            kind,
            detail: detail.filter(|d| !d.trim().is_empty()),
            since: Timestamp::now(),
            subagent: None,
            between_turns: false,
            entry: None,
        }
    }

    /// The detail, else the kind's label.
    pub fn describe(&self) -> String {
        self.detail
            .clone()
            .unwrap_or_else(|| self.kind.label().to_string())
    }
}

fn agent_file(project_root: &Path, scope: &str, agent: &str, name: &str) -> PathBuf {
    scope_dir(project_root, scope).join(agent).join(name)
}

pub fn write_waiting(
    project_root: &Path,
    scope: &str,
    agent: &str,
    waiting: &Waiting,
) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(WAITING_FILE);
    write_atomic(&file, serde_json::to_string(waiting)?.as_bytes())
}

/// The agent's marker; `None` when it has none or it can't be read.
pub fn read_waiting(project_root: &Path, scope: &str, agent: &str) -> Option<Waiting> {
    let text =
        std::fs::read_to_string(agent_file(project_root, scope, agent, WAITING_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Remove the agent's marker. Returns whether it had one.
pub fn clear_waiting(project_root: &Path, scope: &str, agent: &str) -> Result<bool> {
    match std::fs::remove_file(agent_file(project_root, scope, agent, WAITING_FILE)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Remove the agent's marker if it is of `kind`, leaving any other a hook
/// wrote since. Returns whether it removed one.
pub fn clear_waiting_if(
    project_root: &Path,
    scope: &str,
    agent: &str,
    kind: WaitingKind,
) -> Result<bool> {
    if read_waiting(project_root, scope, agent).is_some_and(|w| w.kind == kind) {
        clear_waiting(project_root, scope, agent)
    } else {
        Ok(false)
    }
}

/// Replace the agent's marker with `new` if it is still `expected`, leaving
/// any other a hook wrote since. Returns whether it replaced it.
pub fn replace_waiting_if(
    project_root: &Path,
    scope: &str,
    agent: &str,
    expected: &Waiting,
    new: &Waiting,
) -> Result<bool> {
    if read_waiting(project_root, scope, agent).as_ref() != Some(expected) {
        return Ok(false);
    }
    write_waiting(project_root, scope, agent, new)?;
    Ok(true)
}

/// Mark the agent for a restart at its next idle.
pub fn mark_restart_at_idle(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(RESTART_AT_IDLE_FILE);
    write_atomic(&file, b"")
}

pub fn restart_at_idle_marked(project_root: &Path, scope: &str, agent: &str) -> bool {
    agent_file(project_root, scope, agent, RESTART_AT_IDLE_FILE).exists()
}

pub fn clear_restart_at_idle(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    match std::fs::remove_file(agent_file(project_root, scope, agent, RESTART_AT_IDLE_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Hold the agent's wakes until `until`, or until the mark is cleared.
pub fn mark_stop_pending(
    project_root: &Path,
    scope: &str,
    agent: &str,
    until: Timestamp,
) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(STOP_PENDING_FILE);
    write_atomic(&file, until.to_string().as_bytes())
}

/// Whether a stop pending holds the agent's wakes now.
pub fn stop_pending(project_root: &Path, scope: &str, agent: &str) -> bool {
    std::fs::read_to_string(agent_file(project_root, scope, agent, STOP_PENDING_FILE))
        .ok()
        .and_then(|until| until.trim().parse::<Timestamp>().ok())
        .is_some_and(|until| Timestamp::now() < until)
}

pub fn clear_stop_pending(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    match std::fs::remove_file(agent_file(project_root, scope, agent, STOP_PENDING_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Whether `agent` is still in its scope's registry. A feature's or
/// project's delete removes the entry before it kills the agent's session,
/// so a hook that session's end signals checks this before it writes: a
/// write would bring back state the delete removed.
pub fn registered(project_root: &Path, scope: &str, agent: &str) -> bool {
    crate::state::agent::AgentRegistry::load(&paths::agents_dir(project_root), scope)
        .is_ok_and(|registry| registry.get(agent).is_some())
}

/// A path the agent's current session reported at its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPath {
    /// The session's transcript.
    Transcript,
    /// The harness's config dir, as the agent's environment named it.
    ConfigDir,
}

impl SessionPath {
    fn file(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::ConfigDir => "config-dir",
        }
    }
}

/// Record `path` as the agent's current session's, or forget it (`None`).
pub fn write_session_path(
    project_root: &Path,
    scope: &str,
    agent: &str,
    which: SessionPath,
    path: Option<&Path>,
) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(which.file());
    match path {
        Some(path) => write_atomic(&file, path.to_string_lossy().as_bytes()),
        None => match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
    }
}

/// The agent's current session's `which`, once the session has started
/// and reported one.
pub fn read_session_path(
    project_root: &Path,
    scope: &str,
    agent: &str,
    which: SessionPath,
) -> Option<PathBuf> {
    let text =
        std::fs::read_to_string(agent_file(project_root, scope, agent, which.file())).ok()?;
    Some(PathBuf::from(text))
}

/// Stamp the agent as active now.
pub fn touch_activity(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(ACTIVITY_FILE);
    std::fs::File::options()
        .create(true)
        .append(true)
        .open(file)?
        .set_modified(std::time::SystemTime::now())?;
    Ok(())
}

/// Stamp the agent as last active at `when`.
#[cfg(test)]
pub(crate) fn set_activity(project_root: &Path, scope: &str, agent: &str, when: Timestamp) {
    touch_activity(project_root, scope, agent).unwrap();
    std::fs::File::options()
        .append(true)
        .open(agent_file(project_root, scope, agent, ACTIVITY_FILE))
        .unwrap()
        .set_modified(when.try_into().unwrap())
        .unwrap();
}

/// When the agent was last stamped active; `None` if it never was.
pub fn last_activity(project_root: &Path, scope: &str, agent: &str) -> Option<Timestamp> {
    let file = agent_file(project_root, scope, agent, ACTIVITY_FILE);
    Timestamp::try_from(std::fs::metadata(file).ok()?.modified().ok()?).ok()
}

/// The latest activity of any agent in the scope.
pub fn scope_last_activity(project_root: &Path, scope: &str) -> Option<Timestamp> {
    std::fs::read_dir(scope_dir(project_root, scope))
        .ok()?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            last_activity(project_root, scope, name.to_str()?)
        })
        .max()
}

/// Remove one agent's runtime files.
pub fn remove_agent(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    remove(&scope_dir(project_root, scope).join(agent))
}

/// Remove the runtime files of every agent in a scope.
pub fn remove_scope(project_root: &Path, scope: &str) -> Result<()> {
    remove(&scope_dir(project_root, scope))
}

fn remove(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_stop_mark_holds_only_until_its_time() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let at = |secs: i64| Timestamp::now() + jiff::SignedDuration::from_secs(secs);
        mark_stop_pending(root, "login", "implementer", at(60)).unwrap();
        assert!(stop_pending(root, "login", "implementer"));
        mark_stop_pending(root, "login", "implementer", at(-1)).unwrap();
        assert!(!stop_pending(root, "login", "implementer"));
    }

    #[test]
    fn runtime_files_stay_out_of_the_state_repo() {
        let dir = tempdir().unwrap();
        let pm_dir = paths::pm_dir(dir.path());
        std::fs::create_dir_all(&pm_dir).unwrap();
        crate::git::run_git(&pm_dir, &["init"]).unwrap();

        let agent = agent_dir(dir.path(), "login", "reviewer").unwrap();
        std::fs::write(agent.join("prompt.md"), "x").unwrap();

        let status =
            crate::git::run_git(&pm_dir, &["status", "--porcelain", "--untracked-files=all"])
                .unwrap();
        assert_eq!(status, "");
    }

    #[test]
    fn removal_is_scoped_to_the_agent_or_scope() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let reviewer = agent_dir(root, "login", "reviewer").unwrap();
        let implementer = agent_dir(root, "login", "implementer").unwrap();
        let other = agent_dir(root, "signup", "reviewer").unwrap();

        remove_agent(root, "login", "reviewer").unwrap();
        assert!(!reviewer.exists());
        assert!(implementer.exists());

        remove_scope(root, "login").unwrap();
        assert!(!implementer.exists());
        assert!(other.exists());

        // Removing what is already gone is not an error.
        remove_scope(root, "login").unwrap();
    }

    #[test]
    fn a_waiting_marker_round_trips_and_clearing_says_whether_there_was_one() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert_eq!(read_waiting(root, "login", "reviewer"), None);
        assert!(!clear_waiting(root, "login", "reviewer").unwrap());

        let waiting = Waiting::now(WaitingKind::HookEnded, Some("SIGTERM".into()));
        write_waiting(root, "login", "reviewer", &waiting).unwrap();
        assert_eq!(read_waiting(root, "login", "reviewer"), Some(waiting));

        assert!(clear_waiting(root, "login", "reviewer").unwrap());
        assert_eq!(read_waiting(root, "login", "reviewer"), None);
    }

    #[test]
    fn a_scope_is_as_recently_active_as_its_latest_agent() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert_eq!(scope_last_activity(root, "login"), None);
        agent_dir(root, "login", "qa").unwrap();
        set_activity(
            root,
            "login",
            "reviewer",
            Timestamp::now() - jiff::SignedDuration::from_hours(1),
        );
        touch_activity(root, "login", "implementer").unwrap();

        let reviewer = last_activity(root, "login", "reviewer").unwrap();
        let implementer = last_activity(root, "login", "implementer").unwrap();
        assert!(Timestamp::now() - reviewer > jiff::SignedDuration::from_mins(59));
        assert!(Timestamp::now() - implementer < jiff::SignedDuration::from_mins(1));
        assert_eq!(scope_last_activity(root, "login"), Some(implementer));
    }
}
