//! Records an agent's inbound channel from the environment of a `pm`
//! command its own tool runs, for a harness that gives the channel only
//! there ([`Harness::inbound_from_tool_env`], agy). Any `pm` command an
//! agent runs records it, so the first `pm msg read` arms the agent's
//! wake by post.
//!
//! It is written only for a registered agent on that harness whose
//! recorded session is the conversation the environment names (a
//! subagent's tool names its own), and only when it changed. Every spawn
//! forgets it, since each harness process has a channel of its own.

use std::path::Path;

use crate::error::Result;
use crate::harness::Harness;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::runtime::{self, Inbound};

/// Record the inbound channel the process environment names, if any.
/// Best-effort: a failure is the next command's to retry.
pub fn record() {
    let Ok(agent) = std::env::var("PM_AGENT_NAME") else {
        return;
    };
    let found = Harness::SUPPORTED.iter().find_map(|h| {
        h.inbound_from_tool_env(|name| std::env::var(name).ok())
            .map(|inbound| (*h, inbound))
    });
    let Some((harness, inbound)) = found else {
        return;
    };
    if let Ok((project_root, scope)) = paths::agent_scope() {
        let _ = record_in(&project_root, &scope, &agent, harness, &inbound);
    }
}

/// [`record`] for `agent`, whose harness `harness` named `inbound`.
/// Returns whether it was written.
fn record_in(
    project_root: &Path,
    scope: &str,
    agent: &str,
    harness: Harness,
    inbound: &Inbound,
) -> Result<bool> {
    if runtime::read_inbound(project_root, scope, agent).as_ref() == Some(inbound) {
        return Ok(false);
    }
    let registry = AgentRegistry::load(&paths::agents_dir(project_root), scope)?;
    let ours = registry.get(agent).is_some_and(|entry| {
        entry.active
            && entry.harness == harness
            && inbound.thread.as_deref() == Some(entry.session_id.as_str())
    });
    if ours {
        runtime::write_inbound(project_root, scope, agent, Some(inbound))?;
    }
    Ok(ours)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::agent::AgentEntry;
    use crate::state::runtime::Endpoint;
    use crate::testing::agent_entry;

    fn inbound(conversation: &str) -> Inbound {
        Inbound {
            endpoint: Endpoint::Address("localhost:1".into()),
            token: Some("t".into()),
            thread: Some(conversation.into()),
        }
    }

    #[test]
    fn only_the_agent_s_own_conversation_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".pm/features")).unwrap();
        let mut registry = AgentRegistry::default();
        registry.register(
            "qa",
            AgentEntry {
                harness: Harness::Antigravity,
                session_id: "c1".into(),
                ..agent_entry("qa")
            },
        );
        registry.save(&paths::agents_dir(root), "login").unwrap();
        let record = |inbound: &Inbound| {
            record_in(root, "login", "qa", Harness::Antigravity, inbound).unwrap()
        };

        assert!(!record(&inbound("subagent")));
        assert_eq!(runtime::read_inbound(root, "login", "qa"), None);
        assert!(record(&inbound("c1")));
        assert_eq!(
            runtime::read_inbound(root, "login", "qa"),
            Some(inbound("c1"))
        );
        assert!(!record(&inbound("c1")), "unchanged: not written again");
        let elsewhere = Inbound {
            token: Some("other".into()),
            ..inbound("c1")
        };
        assert!(!record_in(root, "login", "qa", Harness::Codex, &elsewhere).unwrap());
        assert_eq!(
            runtime::read_inbound(root, "login", "qa"),
            Some(inbound("c1"))
        );
    }
}
