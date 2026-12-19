//! The Stop hook on a harness that runs it inside the turn yet wakes by
//! posting ([`Harness::detaches_waiter`], agy): the hook starts the waiter
//! as a process of its own, in a process group of its own so ending the
//! hook does not end it, hands it the payload and the harness's pid, and
//! returns at once. The waiter then watches that pid where a hook watches
//! its parent ([`Caller::detached`]).
//!
//! The hook names the waiter in the agent's waiter file itself, before it
//! returns, and the waiter only checks it is still named
//! ([`wake::Claim::Handed`]): agy holds a typed prompt behind the hook, and
//! the prompt's release of the file must come after the handover, or a
//! waiter starting late would take the file over mid-turn.
//!
//! A turn end of a conversation other than the agent's recorded session —
//! a subagent's, whose hooks run with the agent's environment — is let
//! end at once, recording the subagent finished when it says so
//! ([`Harness::subagent_event`]).
//!
//! Until the session has an inbound channel to post to, the hook blocks
//! instead ([`super::blocking`]), and so it does should the waiter fail to
//! start.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::commands::attention::AgentState;
use crate::commands::hook_process::Caller;
use crate::commands::msg_scheduled::Sweeper;
use crate::commands::running_agents::AgentAt;
use crate::harness::Harness;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::runtime;

use super::{allow_decision, parse_busy, read_stdin, wake};

/// Set on the detached waiter: the pid of the harness whose hook started it.
const WAITER_FOR_ENV: &str = "PM_WAITER_FOR";

pub(super) fn run(
    harness: Harness,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    if let Some(caller) = std::env::var(WAITER_FOR_ENV)
        .ok()
        .and_then(|pid| pid.parse().ok())
        .and_then(Caller::detached)
    {
        return wake::run_on(harness, caller, &read_stdin(), true, sweeper, on_turn);
    }
    let Ok(agent) = std::env::var("PM_AGENT_NAME") else {
        print!("{}", allow_decision());
        return 0;
    };
    let payload = read_stdin();
    let Ok((project_root, scope)) = paths::agent_scope() else {
        print!("{}", allow_decision());
        return 0;
    };
    let session = recorded_session(&project_root, &scope, &agent);
    if !own_conversation(&session, harness, &payload) {
        let event = serde_json::from_str(&payload)
            .ok()
            .and_then(|raw| harness.subagent_event(&raw, &session));
        if let Some(event) = event
            && let Err(e) = runtime::record_subagent(&project_root, &scope, &agent, &event)
        {
            runtime::log_stop_hook(
                &project_root,
                &scope,
                &agent,
                &format!("could not record {event:?}: {e}"),
            );
        }
        print!("{}", allow_decision());
        return 0;
    }
    if runtime::read_inbound(&project_root, &scope, &agent).is_none() {
        runtime::log_stop_hook(
            &project_root,
            &scope,
            &agent,
            "no inbound channel yet: blocks inside the turn",
        );
        return super::blocking(Some(harness), sweeper, on_turn);
    }
    let at = AgentAt {
        harness,
        project_root: &project_root,
        scope: &scope,
        name: &agent,
    };
    match start(at, &payload) {
        Ok(()) => {
            print!("{}", allow_decision());
            0
        }
        Err(e) => {
            runtime::log_stop_hook(
                &project_root,
                &scope,
                &agent,
                &format!("could not start the waiter detached ({e}): blocks instead"),
            );
            super::blocking(Some(harness), sweeper, on_turn)
        }
    }
}

/// The session recorded for `agent`; empty before any is.
fn recorded_session(project_root: &Path, scope: &str, agent: &str) -> String {
    AgentRegistry::load(&paths::agents_dir(project_root), scope)
        .ok()
        .and_then(|r| r.get(agent).map(|e| e.session_id.clone()))
        .unwrap_or_default()
}

/// Whether `payload` is the turn end of `recorded`, the agent's session, or
/// of any conversation before one is: a subagent's runs the hook with the
/// agent's environment, and must neither wait nor take its waiter.
fn own_conversation(recorded: &str, harness: Harness, payload: &str) -> bool {
    let conversation = serde_json::from_str(payload)
        .ok()
        .map(|raw| harness.hook_payload(raw))
        .and_then(|p| p.get("session_id")?.as_str().map(str::to_string));
    match conversation {
        Some(conversation) => recorded.is_empty() || conversation == recorded,
        None => true,
    }
}

/// Start this hook again, detached, as the agent's waiter on `payload`,
/// and name it the agent's waiter before this hook returns.
fn start(at: AgentAt<'_>, payload: &str) -> crate::error::Result<()> {
    let harness = at.harness;
    let busy = serde_json::from_str(payload)
        .ok()
        .is_some_and(|raw| parse_busy(&harness.hook_payload(raw).to_string()));
    let busy = wake::waits_on_background(at, busy);
    let mut child = Command::new(std::env::current_exe()?)
        .args(["harness", "hooks", "stop", harness.as_str()])
        .env(WAITER_FOR_ENV, Caller::current().pid().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let since = busy.then(jiff::Timestamp::now);
    runtime::take_waiter(at.project_root, at.scope, at.name, child.id(), since)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::agent::AgentEntry;
    use crate::testing::agent_entry;

    #[test]
    fn only_the_agent_s_own_conversation_ends_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let register = |session: &str| {
            let mut registry = AgentRegistry::default();
            registry.register(
                "qa",
                AgentEntry {
                    harness: Harness::Antigravity,
                    session_id: session.into(),
                    ..agent_entry("qa")
                },
            );
            registry.save(&paths::agents_dir(root), "login").unwrap();
        };
        let own = |conversation: &str| {
            let payload = serde_json::json!({"conversationId": conversation}).to_string();
            let recorded = recorded_session(root, "login", "qa");
            own_conversation(&recorded, Harness::Antigravity, &payload)
        };
        register("c1");
        assert!(own("c1"));
        assert!(!own("subagent"), "a subagent's Stop takes no waiter");
        register("");
        assert!(
            own("c1"),
            "before the start is recorded, any is the agent's"
        );
    }
}
