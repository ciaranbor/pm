use std::path::Path;

use crate::error::Result;
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::term::{Line, Role, Span, Text};

/// List all agents for a feature from the agent registry.
pub fn agent_list(project_root: &Path, feature: &str, active_only: bool) -> Result<Text> {
    let agents_dir = paths::agents_dir(project_root);
    let messages_dir = paths::messages_dir(project_root);
    let registry = AgentRegistry::load(&agents_dir, feature)?;

    if registry.agents.is_empty() {
        return Ok(Text::from_iter([Line::from("No agents")]));
    }

    let mut text = Text::from_iter([Line::from(
        Role::Header.span(format!("Agents in '{feature}':")),
    )]);

    for (name, entry) in &registry.agents {
        if active_only && !entry.active {
            continue;
        }

        let status = if entry.active {
            Role::Good.span("active")
        } else {
            Role::Dim.span("inactive")
        };
        // Surface aliases so users can see at a glance which display
        // names map to which claude agent definitions. Omitted when the
        // display name doubles as the definition (the common case).
        let alias_str = entry
            .agent_definition
            .as_deref()
            .filter(|def| *def != name)
            .map(|def| format!(", definition {def}"))
            .unwrap_or_default();
        let summaries = messages::check(&messages_dir, feature, name)?;
        let unread: u32 = summaries.iter().map(|s| s.count).sum();

        let mut line = vec![
            Span::plain("  "),
            Role::Name.span(name),
            Span::plain(" ("),
            status,
            Span::plain(format!(", {}{alias_str}", entry.harness)),
        ];
        if unread > 0 {
            line.push(Span::plain(", "));
            line.push(Role::Warn.span(format!("{unread} unread")));
        }
        line.push(Span::plain(")"));
        text.push(line);
    }

    if text.len() == 1 {
        let msg = if active_only {
            "No active agents"
        } else {
            "No agents"
        };
        return Ok(Text::from_iter([Line::from(msg)]));
    }

    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages;
    use crate::state::agent::AgentEntry;
    use crate::testing::{agent_entry, bare_project};
    use tempfile::tempdir;

    #[test]
    fn list_no_agents_returns_no_agents() {
        let dir = tempdir().unwrap();
        bare_project(dir.path());

        let lines = agent_list(dir.path(), "login", false)
            .unwrap()
            .plain_lines();
        assert_eq!(lines, vec!["No agents"]);
    }

    #[test]
    fn list_from_registry_shows_status() {
        let dir = tempdir().unwrap();
        bare_project(dir.path());

        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        // reviewer: active
        registry.register("reviewer", agent_entry("reviewer"));
        // tester: inactive
        registry.register(
            "tester",
            AgentEntry {
                active: false,
                ..agent_entry("tester")
            },
        );
        registry.save(&agents_dir, "login").unwrap();

        let lines = agent_list(dir.path(), "login", false)
            .unwrap()
            .plain_lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("reviewer") && l.contains("active"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("tester") && l.contains("inactive"))
        );
    }

    #[test]
    fn list_shows_alias_for_aliased_agents() {
        let dir = tempdir().unwrap();
        bare_project(dir.path());

        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        // Aliased: frontend-dev -> implementer
        registry.register(
            "frontend-dev",
            AgentEntry {
                agent_definition: Some("implementer".to_string()),
                ..agent_entry("frontend-dev")
            },
        );
        // Non-aliased
        registry.register("reviewer", agent_entry("reviewer"));
        registry.save(&agents_dir, "login").unwrap();

        let lines = agent_list(dir.path(), "login", false)
            .unwrap()
            .plain_lines();
        let frontend_line = lines
            .iter()
            .find(|l| l.contains("frontend-dev"))
            .expect("frontend-dev line missing");
        assert!(
            frontend_line.contains("definition implementer"),
            "expected 'definition implementer' segment, got: {frontend_line}"
        );

        let reviewer_line = lines
            .iter()
            .find(|l| l.contains("reviewer"))
            .expect("reviewer line missing");
        assert!(
            !reviewer_line.contains("definition"),
            "non-aliased entries should not show their definition, got: {reviewer_line}"
        );
    }

    #[test]
    fn list_shows_harness() {
        let dir = tempdir().unwrap();
        bare_project(dir.path());

        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", agent_entry("reviewer"));
        registry.save(&agents_dir, "login").unwrap();

        let lines = agent_list(dir.path(), "login", false)
            .unwrap()
            .plain_lines();
        assert_eq!(lines[1], "  reviewer (active, claude-code)");
    }

    #[test]
    fn list_shows_unread_counts() {
        let dir = tempdir().unwrap();
        bare_project(dir.path());

        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", agent_entry("reviewer"));
        registry.save(&agents_dir, "login").unwrap();

        let mdir = paths::messages_dir(dir.path());
        messages::send(&mdir, "login", "reviewer", "implementer", "msg 1").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "msg 2").unwrap();

        let lines = agent_list(dir.path(), "login", false)
            .unwrap()
            .plain_lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("reviewer") && l.contains("2 unread"))
        );
    }
}
