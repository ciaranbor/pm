//! The clean stop every command that ends a live agent runs first: `pm
//! agent stop`, `restart`, `delete`, `pm close`, `pm feat delete` and
//! merge, `pm delete`, and the app's stop and restart.
//!
//! [`settle`] reads the agents' states, one window scan per poll for all of
//! them, across scopes and projects, under one deadline. An agent that is
//! not mid-turn ([`mid_turn`]) is ready at once. One busy or running
//! background work is waited for until its turn ends; one still so at the
//! deadline is left running. One asking is left at once: its dialog waits
//! on the user, not on time. An agent whose state can't be read is left
//! too: the wait fails closed. With `force` nothing is waited for or left.
//!
//! While it waits, each agent's wakes are held ([`runtime::stop_pending`]):
//! a turn that ends with mail unread would otherwise start the next at
//! once, and the agent might never be seen idle. Only registered agents
//! are marked. The marks of agents left running are cleared as each is
//! left, those of the rest when the [`Settled`] is
//! dropped, so the waiter delivers what stayed unread; a spawn clears it
//! too, and a mark a crashed command left lapses on its own.
//!
//! The caller decides which agent runs the command and leaves it out: it
//! is busy running it, and it stops last, ending the command.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::commands::agent_restart::callers_agent;
use crate::commands::attention::{AgentSnapshot, AgentState, scope_agents_in};
use crate::commands::running_agents::Windows;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::runtime::{self, WaitingKind};

/// How long a stop waits for busy agents by default.
pub const TIMEOUT: Duration = Duration::from_secs(60);

const POLL: Duration = Duration::from_millis(500);

/// How long past its deadline a hold mark still counts: the stops and
/// restarts that follow the wait run under it.
const MARK_GRACE: Duration = Duration::from_secs(300);

/// An agent of a scope of a project.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub root: PathBuf,
    pub scope: String,
    pub agent: String,
}

impl Target {
    pub fn new(root: &Path, scope: &str, agent: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            scope: scope.to_string(),
            agent: agent.to_string(),
        }
    }
}

/// What an agent ready to stop was doing when last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Was {
    /// Between turns, at its prompt, or at a startup dialog: nothing to
    /// carry on.
    Idle,
    /// Mid-turn, asking or running background work: only `force` stops it.
    MidTurn,
    /// Not running, or not read.
    Unknown,
}

/// What [`settle`] found.
#[derive(Debug, Default)]
pub struct Settled {
    pub ready: Vec<(Target, Was)>,
    /// The agents left running, each with why, in a clause naming no agent.
    pub left: Vec<(Target, String)>,
    /// The ready agents whose wakes are held until this is dropped.
    held: Vec<Target>,
}

impl Settled {
    /// What `target` was doing, if it is ready.
    pub fn ready(&self, target: &Target) -> Option<Was> {
        self.ready
            .iter()
            .find(|(t, _)| t == target)
            .map(|(_, w)| *w)
    }

    /// Why `target` is left running, if it is.
    pub fn left(&self, target: &Target) -> Option<&str> {
        self.left
            .iter()
            .find(|(t, _)| t == target)
            .map(|(_, why)| why.as_str())
    }
}

impl Drop for Settled {
    fn drop(&mut self) {
        for t in &self.held {
            let _ = runtime::clear_stop_pending(&t.root, &t.scope, &t.agent);
        }
    }
}

/// The active agents of `scope` of the project at `project_root`, but the
/// one this process runs in.
pub fn scope_targets(
    project_root: &Path,
    scope: &str,
    tmux_server: Option<&str>,
) -> crate::error::Result<Vec<Target>> {
    let registry = AgentRegistry::load(&paths::agents_dir(project_root), scope)?;
    let active: Vec<String> = registry
        .agents
        .iter()
        .filter(|(_, e)| e.active)
        .map(|(name, _)| name.clone())
        .collect();
    let caller = callers_agent(project_root, scope, &active, tmux_server);
    Ok(active
        .iter()
        .filter(|n| Some(*n) != caller)
        .map(|n| Target::new(project_root, scope, n))
        .collect())
}

/// Each agent of `settled` left running, as `scope: agent 'name' why`.
pub fn left_lines(settled: &Settled) -> Vec<String> {
    settled
        .left
        .iter()
        .map(|(t, why)| format!("{}: agent '{}': {why}", t.scope, t.agent))
        .collect()
}

/// The deadline `timeout` from now.
pub fn deadline(timeout: Duration) -> Instant {
    Instant::now() + timeout
}

/// Whether stopping `agent` would cut short what it is doing. A startup
/// dialog comes before the session, so there is no turn to cut short.
pub fn mid_turn(agent: &AgentSnapshot) -> bool {
    matches!(
        agent.state,
        AgentState::Busy | AgentState::Asking | AgentState::Background
    ) && !at_startup(agent)
}

fn at_startup(agent: &AgentSnapshot) -> bool {
    agent
        .waiting
        .as_ref()
        .is_some_and(|w| w.kind == WaitingKind::Startup)
}

fn was(agent: &AgentSnapshot) -> Was {
    if mid_turn(agent) {
        Was::MidTurn
    } else if matches!(agent.state, AgentState::Idle | AgentState::Unarmed) || at_startup(agent) {
        Was::Idle
    } else {
        Was::Unknown
    }
}

/// Why stopping an agent in `state` would cut its turn short, `waited`
/// having passed in vain.
pub fn busy_reason(state: AgentState, waited: Duration) -> String {
    let what = match state {
        AgentState::Asking => return "a dialog waits on the user".to_string(),
        AgentState::Background => "waiting on background work",
        _ => "mid-turn",
    };
    match waited.as_secs() {
        0 => format!("it is {what}"),
        secs => format!("it is still {what} after {secs}s"),
    }
}

/// Wait until each of `targets` is ready to stop, or `deadline` passes
/// (module docs).
pub fn settle(
    targets: &[Target],
    force: bool,
    deadline: Instant,
    tmux_server: Option<&str>,
) -> Settled {
    let started = Instant::now();
    let mut settled = Settled::default();
    let mut pending: Vec<Target> = Vec::new();
    for t in targets {
        if !pending.contains(t) {
            pending.push(t.clone());
        }
    }
    if !force {
        let until =
            jiff::Timestamp::now() + deadline.saturating_duration_since(started) + MARK_GRACE;
        // A name the command will refuse gets no runtime dir.
        let known = |t: &Target| {
            crate::messages::validate_name(&t.agent, "agent").is_ok()
                && runtime::registered(&t.root, &t.scope, &t.agent)
        };
        for t in pending.iter().filter(|t| known(t)) {
            if runtime::mark_stop_pending(&t.root, &t.scope, &t.agent, until).is_ok() {
                settled.held.push(t.clone());
            }
        }
    }
    while !pending.is_empty() {
        let read = read_states(&pending, tmux_server);
        let past = Instant::now() >= deadline;
        // What was waited for, as the caller set it: the deadline, rounded.
        let waited = Duration::from_secs(
            (deadline.saturating_duration_since(started).as_millis() as u64 + 500) / 1000,
        );
        pending.retain(|t| {
            let verdict = match read.get(t) {
                Some(Err(e)) if !force => {
                    Some(Err(format!("could not tell whether it is mid-turn ({e})")))
                }
                Some(Err(_)) | None => Some(Ok(Was::Unknown)),
                Some(Ok(agent)) if force || !mid_turn(agent) => Some(Ok(was(agent))),
                Some(Ok(agent)) if agent.state == AgentState::Asking || past => {
                    Some(Err(busy_reason(agent.state, waited)))
                }
                Some(Ok(_)) => None,
            };
            match verdict {
                Some(Ok(was)) => settled.ready.push((t.clone(), was)),
                Some(Err(why)) => {
                    settled.held.retain(|h| h != t);
                    let _ = runtime::clear_stop_pending(&t.root, &t.scope, &t.agent);
                    settled.left.push((t.clone(), why));
                }
                None => return true,
            }
            false
        });
        if !pending.is_empty() {
            std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
    settled
}

/// Each of `targets`' snapshot, from one scan of the windows; an error for
/// each whose scope could not be read, none for one not registered.
fn read_states(
    targets: &[Target],
    tmux_server: Option<&str>,
) -> HashMap<Target, Result<AgentSnapshot, String>> {
    let windows = Windows::read(tmux_server).map_err(|e| e.to_string());
    let mut scopes: HashMap<(&Path, &str), Result<Vec<AgentSnapshot>, String>> = HashMap::new();
    let mut read = HashMap::new();
    for t in targets {
        let agents = scopes
            .entry((t.root.as_path(), t.scope.as_str()))
            .or_insert_with(|| match &windows {
                Ok(windows) => {
                    scope_agents_in(&t.root, &t.scope, windows).map_err(|e| e.to_string())
                }
                Err(e) => Err(e.clone()),
            });
        match agents {
            Ok(agents) => {
                if let Some(agent) = agents.iter().find(|a| a.name == t.agent) {
                    read.insert(t.clone(), Ok(agent.clone()));
                }
            }
            Err(e) => {
                read.insert(t.clone(), Err(e.clone()));
            }
        }
    }
    read
}

#[cfg(test)]
mod tests;
