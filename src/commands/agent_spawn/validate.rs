//! The pre-spawn check that an agent definition resolves.

use std::path::{Path, PathBuf};

use crate::commands::bundled_disable::Disabled;
use crate::error::{PmError, Result};
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::project::{Presence, ProjectEntry, WILDCARD_AGENT};
use crate::state::workflow;

/// Pre-spawn check that the agent definition resolves to a real file, so a
/// typo'd or nonexistent definition fails loudly instead of printing
/// "Spawned …" over a tmux window whose harness errors out immediately — the
/// spawn is fire-and-forget, so that failure is invisible.
///
/// The `_with_home` split exists so resolution can be unit-tested against an
/// explicit home rather than the process's `$HOME`.
pub(crate) fn validate_definition_resolves(project_root: &Path, definition: &str) -> Result<()> {
    validate_definition_resolves_with_home(
        project_root,
        definition,
        paths::home_dir().ok().as_deref(),
        &Disabled::load(),
    )
}

fn validate_definition_resolves_with_home(
    project_root: &Path,
    definition: &str,
    home: Option<&Path>,
    disabled: &Disabled,
) -> Result<()> {
    // The reserved vanilla name spawns with no definition — no file to check.
    if workflow::is_vanilla(definition) {
        return Ok(());
    }
    if workflow::definition_exists(project_root, definition, home) {
        return Ok(());
    }
    Err(disabled.explain(
        project_root,
        PmError::AgentDefinitionMissing {
            agent: definition.to_string(),
            searched: workflow::definition_paths(project_root, definition, home),
        },
    ))
}

/// The key of an `[agents.*]` row that names no agent definition, so the
/// row applies to no agent.
#[derive(Debug, PartialEq)]
pub(crate) struct UnmatchedRowKey {
    pub key: String,
    /// The definition an agent registered under `key` was spawned from: the
    /// key the row was likely meant for.
    pub spawned_from: Option<String>,
}

impl std::fmt::Display for UnmatchedRowKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = &self.key;
        write!(
            f,
            "'{key}' names no agent definition, so its [agents.*] rows apply to no agent"
        )?;
        if let Some(definition) = &self.spawned_from {
            write!(
                f,
                " ('{key}' is the name of an agent spawned from '{definition}': key its rows on \
                 '{definition}')"
            )?;
        }
        Ok(())
    }
}

/// `key` as an [`UnmatchedRowKey`] when neither the global store nor the
/// store of any project in `roots` holds a definition of that name. Agents
/// registered in `alias_root` say which definition it may stand for.
pub(crate) fn unmatched_row_key(
    key: &str,
    roots: &[PathBuf],
    alias_root: Option<&Path>,
) -> Option<UnmatchedRowKey> {
    if key == WILDCARD_AGENT || workflow::is_vanilla(key) {
        return None;
    }
    let home = paths::home_dir().ok();
    let in_global = home
        .as_deref()
        .is_some_and(|home| workflow::global_definition_path(home, key).exists());
    if in_global
        || roots
            .iter()
            .any(|root| workflow::definition_exists(root, key, None))
    {
        return None;
    }
    Some(UnmatchedRowKey {
        key: key.to_string(),
        spawned_from: alias_root
            .and_then(|root| AgentRegistry::aliased_definition(&paths::agents_dir(root), key)),
    })
}

/// Whether a global `[agents.*]` row keyed `key` reaches an agent of
/// `project_root`: a definition of that name resolves there.
pub(crate) fn row_reaches(key: &str, project_root: &Path) -> bool {
    unmatched_row_key(key, &[project_root.to_path_buf()], None).is_none()
}

/// The roots of the registered projects on this machine: the projects a
/// global `[agents.*]` row reaches.
pub(crate) fn present_project_roots(projects_dir: &Path) -> Vec<PathBuf> {
    ProjectEntry::scan(projects_dir)
        .map(|registry| registry.projects)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, entry)| entry.root_path())
        .filter(|root| Presence::of(root).is_here())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn validate_definition_resolves_with_home_pass_and_fail() {
        let dir = tempdir().unwrap();
        let project_root = dir.path();
        let home = tempdir().unwrap();

        // Missing everywhere; present only in the global agents dir; present
        // only in the main worktree (home = None) — each must resolve correctly.
        assert!(matches!(
            validate_definition_resolves_with_home(
                project_root,
                "impl",
                Some(home.path()),
                &Disabled::default()
            )
            .unwrap_err(),
            PmError::AgentDefinitionMissing { .. }
        ));

        let global = home.path().join(".agents/agents");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(global.join("impl.md"), "# stub").unwrap();
        validate_definition_resolves_with_home(
            project_root,
            "impl",
            Some(home.path()),
            &Disabled::default(),
        )
        .unwrap();

        let main = paths::main_worktree(project_root).join(".agents/agents");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(main.join("other.md"), "# stub").unwrap();
        validate_definition_resolves_with_home(project_root, "other", None, &Disabled::default())
            .unwrap();
    }

    #[test]
    fn a_disabled_bundled_definition_is_refused_unless_a_project_custom_resolves() {
        let dir = tempdir().unwrap();
        let project_root = dir.path();
        let home = tempdir().unwrap();
        let disabled = Disabled::from_config(toml::from_str("agents = [\"qa\"]").unwrap());

        let err = validate_definition_resolves_with_home(
            project_root,
            "qa",
            Some(home.path()),
            &disabled,
        )
        .unwrap_err();
        assert!(matches!(err, PmError::BundledDisabled { .. }), "{err}");

        let main = paths::main_worktree(project_root).join(".agents/agents");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(main.join("qa.md"), "# my qa").unwrap();
        validate_definition_resolves_with_home(project_root, "qa", Some(home.path()), &disabled)
            .unwrap();
    }

    #[test]
    fn vanilla_agent_skips_definition_validation() {
        // `pm agent spawn plain` must work with no def anywhere.
        let tmp = tempfile::tempdir().unwrap();
        validate_definition_resolves_with_home(tmp.path(), "plain", None, &Disabled::default())
            .unwrap();
    }
}
