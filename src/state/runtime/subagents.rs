//! The **subagent set**: the conversation ids of the agent's subagents
//! still running, for a harness whose hooks report each subagent's start
//! and end ([`Harness::subagent_event`]). The waiter ends its background
//! marker once the set is empty. A subagent whose end never fires would
//! hold it for good, so the agent's next prompt (on agy, only a typed turn
//! reports one) and every spawn forget the set.
//!
//! Each running subagent is an empty file named by its id in the agent's
//! `subagents/` dir: parallel subagents' hooks run concurrently, and a
//! create or remove of a file of its own cannot lose another's update.
//!
//! [`Harness::subagent_event`]: crate::harness::Harness::subagent_event

use std::collections::BTreeSet;
use std::path::{Component, Path};

use super::{agent_dir, agent_file};
use crate::error::Result;
use crate::harness::SubagentEvent;

const SUBAGENTS_DIR: &str = "subagents";

/// The ids of the agent's subagents still running.
pub fn running_subagents(project_root: &Path, scope: &str, agent: &str) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(agent_file(project_root, scope, agent, SUBAGENTS_DIR))
    else {
        return BTreeSet::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect()
}

/// Apply `event` to the agent's subagent set. An id that is not a plain
/// file name is ignored: it comes from a hook's payload.
pub fn record_subagent(
    project_root: &Path,
    scope: &str,
    agent: &str,
    event: &SubagentEvent,
) -> Result<()> {
    let (SubagentEvent::Running(id) | SubagentEvent::Finished(id)) = event;
    if !plain_name(id) {
        return Ok(());
    }
    let dir = agent_dir(project_root, scope, agent)?.join(SUBAGENTS_DIR);
    let result = match event {
        SubagentEvent::Running(_) => std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::File::create(dir.join(id)).map(drop)),
        SubagentEvent::Finished(_) => std::fs::remove_file(dir.join(id)),
    };
    match result {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Forget the agent's subagent set.
pub fn clear_subagents(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    match std::fs::remove_dir_all(agent_file(project_root, scope, agent, SUBAGENTS_DIR)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Whether `id` names a file in a dir, and nothing outside it.
fn plain_name(id: &str) -> bool {
    let mut parts = Path::new(id).components();
    matches!(parts.next(), Some(Component::Normal(_)))
        && parts.next().is_none()
        && !id.contains(['/', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Harness;
    use serde_json::json;

    fn running(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn agy_s_hooks_keep_a_subagent_running_until_its_fully_idle_stop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hook = |payload: serde_json::Value| {
            if let Some(event) = Harness::Antigravity.subagent_event(&payload, "c1") {
                record_subagent(root, "login", "qa", &event).unwrap();
            }
            running_subagents(root, "login", "qa")
        };
        let call = |event: &str, id: &str, root: &str, fully_idle: bool| {
            json!({"hookEventName": event, "conversationId": id,
                "rootConversationId": root, "fullyIdle": fully_idle})
        };

        assert_eq!(
            hook(call("PreInvocation", "sub", "c1", false)),
            running(&["sub"])
        );
        assert_eq!(
            hook(call("Stop", "c1", "c1", false)),
            running(&["sub"]),
            "the agent's own turn end is no subagent's"
        );
        assert_eq!(
            hook(call("Stop", "sub", "c1", false)),
            running(&["sub"]),
            "a mid-life Stop"
        );
        assert_eq!(
            hook(call("PreInvocation", "other", "c2", false)),
            running(&["sub"]),
            "another root's subagent"
        );
        assert_eq!(
            hook(call("PreInvocation", "second", "c1", false)),
            running(&["second", "sub"])
        );
        assert_eq!(hook(call("Stop", "sub", "c1", true)), running(&["second"]));
        assert_eq!(hook(call("Stop", "second", "c1", true)), running(&[]));
    }

    #[test]
    fn a_cleared_set_is_empty_and_an_unsafe_id_is_never_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let record = |event| record_subagent(root, "login", "qa", &event).unwrap();
        record(SubagentEvent::Running("sub".into()));
        clear_subagents(root, "login", "qa").unwrap();
        assert_eq!(running_subagents(root, "login", "qa"), running(&[]));

        for id in ["", ".", "..", "../escape", "a/b", "/abs", "nul\0"] {
            record(SubagentEvent::Running(id.into()));
        }
        assert_eq!(running_subagents(root, "login", "qa"), running(&[]));
        assert!(!root.join(".pm/runtime/login/escape").exists());
    }
}
