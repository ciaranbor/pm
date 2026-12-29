//! What a send tells its sender about the recipient: the state the message
//! found it in, as `pm status` reads it, and so when it will be read.
//! Read before the message is queued, since an idle recipient's waiter may
//! wake it at once.

use std::path::Path;

use crate::commands::attention::{self, AgentSnapshot, AgentState};
use crate::state::runtime::{self, Waiting, WaitingKind};

/// The recipient as a send finds it.
pub(super) struct Found {
    pub snapshot: AgentSnapshot,
    /// Its waiting marker, which says whose dialog an asking agent's is.
    pub marker: Option<Waiting>,
    /// Whether its waiter, which wakes it between turns, is alive.
    pub waiter_alive: bool,
}

/// The recipient's state in the scope's snapshot; `None` when it can't be
/// read, which only costs the sender this line.
pub(super) fn read(
    project_root: &Path,
    scope: &str,
    agent: &str,
    tmux_server: Option<&str>,
) -> Option<Found> {
    let snapshot = attention::scope_agents(project_root, scope, tmux_server)
        .ok()?
        .into_iter()
        .find(|a| a.name == agent)?;
    Some(Found {
        snapshot,
        marker: runtime::read_waiting(project_root, scope, agent),
        waiter_alive: runtime::read_waiter(project_root, scope, agent)
            .is_some_and(crate::process::pid_alive),
    })
}

/// The line saying what becomes of the message `agent` was sent as
/// `found`, when no heal or re-arm acted on it. A subagent's dialog holds
/// only the subagent: the agent reads the message as it would without it.
pub(super) fn describe(agent: &str, found: &Found) -> String {
    let Found {
        snapshot: found,
        marker,
        waiter_alive,
    } = found;
    let detail = || {
        found
            .waiting
            .as_ref()
            .map(|w| format!(" ({})", crate::text::one_line(&w.detail)))
            .unwrap_or_default()
    };
    match found.state {
        AgentState::Idle => format!("'{agent}' is idle: pm wakes it to read this now"),
        AgentState::Busy => format!("'{agent}' is busy: it reads this when its turn ends"),
        AgentState::Background => {
            let detail = detail();
            let shown = if detail == format!(" ({})", WaitingKind::Background.label()) {
                ""
            } else {
                &detail
            };
            format!("'{agent}' is waiting on background work{shown}: pm wakes it to read this now")
        }
        AgentState::Asking => match marker.as_ref().filter(|m| m.subagent.is_some()) {
            Some(m) if m.between_turns && *waiter_alive => format!(
                "'{agent}' is idle, a subagent of its asking the user{}: pm wakes it to read \
                 this now",
                detail()
            ),
            Some(m) if m.between_turns => format!(
                "'{agent}' is unarmed, a subagent of its asking the user{}: nothing wakes it \
                 to read this until it is prompted",
                detail()
            ),
            Some(_) => format!(
                "'{agent}' is busy, a subagent of its asking the user{}: it reads this when \
                 its turn ends",
                detail()
            ),
            None => format!(
                "'{agent}' is asking the user{}: it reads this once that is answered",
                detail()
            ),
        },
        AgentState::Unarmed => format!(
            "'{agent}' is unarmed{}: nothing wakes it to read this until it is prompted",
            detail()
        ),
        AgentState::Dead | AgentState::Stopped | AgentState::Closed => format!(
            "'{agent}' is {}: it reads this when it next runs",
            found.state
        ),
    }
}
