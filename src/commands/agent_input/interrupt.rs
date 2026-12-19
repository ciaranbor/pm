//! Interrupting an agent's turn with the keys its harness reads as an
//! interrupt ([`Harness::interrupt_keys`](crate::harness::Harness::interrupt_keys)),
//! read off its screen, the next skipped once the agent reads as stopped.
//! An agent already at its prompt is sent nothing: there a further Escape
//! opens a harness's own menu (see each harness's interrupt keys). So is
//! one at a dialog between turns, a subagent's: there is no turn to end.
//!
//! A dialog that takes the keys without ending the turn
//! ([`Harness::interrupt_held_by`](crate::harness::Harness::interrupt_held_by))
//! is closed first, each in turn, once its harness records it closed, so
//! interrupting a turn cancels any such request open over it.
//!
//! Stopped latches at the first sighting within [`CONFIRM_WITHIN`] of the
//! agent idle, dead, or at its prompt: a waiter with an unread message
//! wakes the agent again at once, so a later look can find it busy on the
//! next turn.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::error::Result;
use crate::state::runtime::{self, Waiting, WaitingClass};
use crate::tmux;

use super::{Liveness, Refusal, find, target};

/// How long an interrupted agent is watched for stopping.
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);
/// The pause between two keys of an interrupt, so the harness reads each
/// as a press of its own: sent together, two keys can arrive as one key
/// sequence.
const KEY_GAP: Duration = Duration::from_millis(120);
const POLL: Duration = Duration::from_millis(100);

/// Interrupt `agent`'s turn; whether it was seen stopped.
pub fn interrupt(
    project_root: &Path,
    scope: &str,
    agent: &str,
    tmux_server: Option<&str>,
) -> Result<std::result::Result<bool, Refusal>> {
    interrupt_within(
        project_root,
        scope,
        agent,
        tmux_server,
        CONFIRM_WITHIN,
        KEY_GAP,
    )
}

pub(super) fn interrupt_within(
    project_root: &Path,
    scope: &str,
    agent: &str,
    tmux_server: Option<&str>,
    within: Duration,
    gap: Duration,
) -> Result<std::result::Result<bool, Refusal>> {
    let target = match target(project_root, scope, agent, tmux_server)? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if stopped(target.liveness, target.at.as_ref()) {
        return Ok(Ok(true));
    }
    let stopped_now = || -> Result<bool> {
        Ok(match find(project_root, scope, agent, tmux_server)? {
            Ok(found) => stopped(found.liveness, found.at.as_ref()),
            Err(_) => true,
        })
    };
    let held = || {
        runtime::read_dialogs(project_root, scope, agent)
            .into_iter()
            .filter_map(|record| {
                let key = target.harness.interrupt_held_by(record.dialog.kind)?;
                Some((record.dialog.id, key))
            })
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + within;
    let mut cancelled = false;
    while let Some((id, key)) = held().into_iter().next() {
        if Instant::now() >= deadline {
            return Ok(Ok(false));
        }
        tmux::send_key(tmux_server, &target.pane, key)?;
        cancelled = true;
        loop {
            if stopped_now()? {
                return Ok(Ok(true));
            }
            if !held().iter().any(|(open, _)| *open == id) {
                break;
            }
            if Instant::now() >= deadline {
                return Ok(Ok(false));
            }
            std::thread::sleep(POLL);
        }
        std::thread::sleep(gap);
    }
    if cancelled && stopped_now()? {
        return Ok(Ok(true));
    }
    let screen = tmux::capture_screen(tmux_server, &target.pane)?;
    for (i, key) in target.harness.interrupt_keys(&screen).iter().enumerate() {
        if i > 0 {
            std::thread::sleep(gap);
            if stopped_now()? {
                return Ok(Ok(true));
            }
        }
        tmux::send_key(tmux_server, &target.pane, key)?;
    }
    loop {
        if stopped_now()? {
            return Ok(Ok(true));
        }
        if Instant::now() >= deadline {
            return Ok(Ok(false));
        }
        std::thread::sleep(POLL);
    }
}

/// Whether an agent doing `liveness`, at `at`, runs no turn.
fn stopped(liveness: Liveness, at: Option<&Waiting>) -> bool {
    match liveness {
        Liveness::Idle | Liveness::Dead => true,
        Liveness::Busy => {
            at.is_some_and(|w| w.between_turns || w.kind.class() != WaitingClass::Asking)
        }
    }
}
