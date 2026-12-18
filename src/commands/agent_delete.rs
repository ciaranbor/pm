use std::path::Path;
use std::time::Instant;

use crate::commands::agent_stop::{Ended, end_many};
use crate::error::Result;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::project::ProjectConfig;
use crate::tmux;

/// Delete an agent: remove its registry entry and inbox, then kill its
/// tmux window (if any). Unlike `agent stop`, this is terminal — the
/// entry is gone for good and the agent's queued messages, cursors, and
/// last-read metadata are wiped, so a future agent of the same name
/// starts from a clean slate. It does not wait: [`agent_delete_many`] does.
///
/// On-disk state (registry + inbox) is fully consistent before the tmux
/// window is torn down, so we never leave a registry entry or inbox
/// referring to a window that has been killed.
pub fn agent_delete(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    tmux_server: Option<&str>,
) -> Result<String> {
    let (line, window) = delete_entry(project_root, feature, agent_name, tmux_server)?;
    // Idempotent, and last, so on-disk state is consistent first.
    if let Some(target) = window {
        let _ = tmux::panes::end_agent(tmux_server, &target);
    }
    Ok(line)
}

/// Remove the agent's entry, inbox and runtime files; its report line, and
/// its window, left running.
fn delete_entry(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    tmux_server: Option<&str>,
) -> Result<(String, Option<String>)> {
    crate::messages::validate_name(agent_name, "agent")?;

    let pm_dir = paths::pm_dir(project_root);
    let agents_dir = paths::agents_dir(project_root);
    let messages_dir = paths::messages_dir(project_root);
    let config = ProjectConfig::load(&pm_dir)?;
    let session_name = tmux::session_name(&config.project.name, feature);

    let mut registry = AgentRegistry::load(&agents_dir, feature)?;

    registry.require(agent_name, feature)?;

    registry.remove(agent_name);
    registry.save(&agents_dir, feature)?;

    // Wipe the agent's inbox so a future agent of the same name doesn't
    // inherit queued messages, cursors, or last-read metadata.
    crate::messages::delete_inbox(&messages_dir, feature, agent_name)?;
    crate::state::runtime::remove_agent(project_root, feature, agent_name)?;

    let window = tmux::find_window(tmux_server, &session_name, agent_name)?;
    Ok((
        format!("Deleted agent '{agent_name}' from {feature}"),
        window,
    ))
}

/// Delete multiple agents, each once it is ready
/// ([`end_many`]).
pub fn agent_delete_many(
    project_root: &Path,
    feature: &str,
    names: &[String],
    force: bool,
    deadline: Instant,
    tmux_server: Option<&str>,
) -> Ended {
    end_many(
        project_root,
        feature,
        names,
        force,
        deadline,
        tmux_server,
        "delete",
        |name| delete_entry(project_root, feature, name, tmux_server),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_spawn::test_support::setup_project;
    use crate::testing::{TestServer, agent_entry};
    use tempfile::tempdir;

    fn register_agent(dir: &Path, feature: &str, name: &str) {
        let agents_dir = paths::agents_dir(dir);
        let mut registry = AgentRegistry::load(&agents_dir, feature).unwrap();
        registry.register(name, agent_entry(name));
        registry.save(&agents_dir, feature).unwrap();
    }

    #[test]
    fn delete_kills_window_and_removes_entry() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        // Create a window for the agent
        let worktree = dir.path().join(&feature);
        tmux::new_window(
            server.name(),
            &session_name,
            &worktree,
            Some("reviewer"),
            true,
        )
        .unwrap();
        register_agent(dir.path(), &feature, "reviewer");

        let msg = agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Deleted agent 'reviewer'"));

        // Window should be gone
        let window = tmux::find_window(server.name(), &session_name, "reviewer").unwrap();
        assert!(window.is_none());

        // Registry entry should be gone
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(registry.get("reviewer").is_none());
    }

    #[test]
    fn delete_idempotent_when_window_already_gone() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        // Register agent but don't create a window
        register_agent(dir.path(), &feature, "reviewer");

        let msg = agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Deleted agent 'reviewer'"));

        // Registry entry should be gone
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(registry.get("reviewer").is_none());
    }

    #[test]
    fn delete_succeeds_when_scope_session_is_gone() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);
        register_agent(dir.path(), &feature, "reviewer");
        tmux::kill_session(server.name(), &session_name).unwrap();

        let msg = agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Deleted agent 'reviewer'"));
    }

    #[test]
    fn delete_errors_for_unknown_agent() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        let err = agent_delete(dir.path(), &feature, "nonexistent", server.name())
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            format!("No agent 'nonexistent' is registered in scope '{feature}'")
        );
    }

    #[test]
    fn delete_rejects_invalid_name() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        let result = agent_delete(dir.path(), &feature, "../evil", server.name());
        assert!(result.is_err());
    }

    #[test]
    fn delete_wipes_inbox() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        register_agent(dir.path(), &feature, "reviewer");

        // Send a message to the agent and persist last_read metadata
        let messages_dir = paths::messages_dir(dir.path());
        crate::messages::send(&messages_dir, &feature, "reviewer", "implementer", "hi").unwrap();
        let lr = crate::messages::LastRead {
            sender: "implementer".to_string(),
            sender_scope: None,
            sender_project: None,
            from_outside: false,
            from_shell: false,
            index: 0,
        };
        crate::messages::save_last_read(&messages_dir, &feature, "reviewer", &lr).unwrap();

        let inbox = messages_dir.join(&feature).join("reviewer");
        assert!(inbox.exists(), "inbox should exist before delete");
        let runtime = crate::state::runtime::agent_dir(dir.path(), &feature, "reviewer").unwrap();

        agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();

        assert!(!inbox.exists(), "inbox should be wiped after delete");
        assert!(!runtime.exists(), "runtime files should go with the agent");
        // Feature messages directory itself is preserved
        assert!(messages_dir.join(&feature).exists());
    }

    #[test]
    fn delete_does_not_touch_other_agents_inboxes() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        register_agent(dir.path(), &feature, "reviewer");
        register_agent(dir.path(), &feature, "implementer");

        let messages_dir = paths::messages_dir(dir.path());
        crate::messages::send(&messages_dir, &feature, "reviewer", "user", "for-rev").unwrap();
        crate::messages::send(&messages_dir, &feature, "implementer", "user", "for-impl").unwrap();

        agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();

        assert!(!messages_dir.join(&feature).join("reviewer").exists());
        assert!(messages_dir.join(&feature).join("implementer").exists());
    }

    #[test]
    fn delete_leaves_other_agents_intact() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        register_agent(dir.path(), &feature, "reviewer");
        register_agent(dir.path(), &feature, "implementer");

        agent_delete(dir.path(), &feature, "reviewer", server.name()).unwrap();

        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(registry.get("reviewer").is_none());
        assert!(registry.get("implementer").is_some());
    }

    #[test]
    fn delete_many_continues_on_error() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        register_agent(dir.path(), &feature, "reviewer");
        // "nonexistent" is not registered

        let results = agent_delete_many(
            dir.path(),
            &feature,
            &["reviewer".to_string(), "nonexistent".to_string()],
            false,
            Instant::now(),
            server.name(),
        )
        .results;
        assert_eq!(results.len(), 2);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());

        // reviewer should be gone, even though the second delete failed
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(registry.get("reviewer").is_none());
    }
}
