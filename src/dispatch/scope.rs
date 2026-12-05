//! Which project and scope a command acts on.

use pm::error::{PmError, Result};
use pm::state::project::ProjectEntry;
use pm::state::{paths, scope};
use std::path::{Path, PathBuf};

pub(super) fn resolve_feature_name(name: Option<String>, project_root: &Path) -> Result<String> {
    name.or_else(|| current_feature(project_root))
        .ok_or(PmError::NotInFeatureWorktree)
}

/// The feature [`resolve_scope`] finds, if it is one.
pub(super) fn current_feature(project_root: &Path) -> Option<String> {
    resolve_scope(project_root)
        .ok()
        .filter(|s| s != scope::MAIN)
}

/// The scope this command acts on ([`paths::command_scope`]): the agent's
/// own when an agent of `project_root` runs it, else the cwd's.
pub(super) fn resolve_scope(project_root: &Path) -> Result<String> {
    paths::command_scope(
        project_root,
        paths::current_dir().ok().as_deref(),
        paths::agent_worktree().as_deref(),
    )
}

/// Resolve scope with an optional override flag. If `scope_flag` is Some,
/// validates it and returns it; otherwise [`resolve_scope`].
pub(super) fn resolve_scope_with_flag(
    project_root: &Path,
    scope_flag: Option<String>,
) -> Result<String> {
    match scope_flag {
        Some(s) => {
            scope::check(project_root, &s)?;
            Ok(s)
        }
        None => resolve_scope(project_root),
    }
}

/// The root of the project named `project`, or else [`caller_project_root`].
/// A named project that isn't on this machine is refused.
pub(super) fn project_root(projects_dir: &Path, project: Option<&str>) -> Result<PathBuf> {
    match project {
        Some(name) => Ok(ProjectEntry::load_here(projects_dir, name)?.1),
        None => caller_project_root(),
    }
}

/// The root of the caller's project: the agent's when an agent runs it, so
/// a shell that `cd`'d elsewhere still acts on its own project, else the
/// cwd's ([`paths::find_project_root`]).
pub(super) fn caller_project_root() -> Result<PathBuf> {
    if let Some(root) = paths::agent_worktree().and_then(|dir| paths::find_project_root(&dir).ok())
    {
        return Ok(root);
    }
    paths::find_project_root(&paths::current_dir()?)
}

/// The scope of the agent this process runs for, if that agent is of the
/// project at `project_root` — not of another project `--project` named.
pub(super) fn own_scope(project_root: &Path) -> Option<String> {
    let (root, scope) = paths::agent_scope().ok()?;
    paths::same_root(&root, project_root).then_some(scope)
}

/// [`paths::agent_scope`], or `None` when the caller isn't inside a project.
/// Only that case is swallowed.
pub(super) fn optional_agent_scope() -> Result<Option<(PathBuf, String)>> {
    match paths::agent_scope() {
        Ok(found) => Ok(Some(found)),
        Err(PmError::NotInProject) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The current project root, or `None` when the caller isn't inside a
/// project — used by commands that also work outside one. Only that case is
/// swallowed; a genuine I/O failure still propagates.
pub(super) fn optional_project_root() -> Result<Option<PathBuf>> {
    match caller_project_root() {
        Ok(root) => Ok(Some(root)),
        Err(PmError::NotInProject) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn create_feature_state(root: &Path, name: &str) {
        let feat_dir = root.join(".pm").join("features");
        std::fs::create_dir_all(&feat_dir).unwrap();
        std::fs::write(feat_dir.join(format!("{name}.toml")), "").unwrap();
    }

    #[test]
    fn resolve_scope_with_flag_uses_override() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        create_feature_state(root, "login");

        let scope = resolve_scope_with_flag(root, Some("login".to_string())).unwrap();
        assert_eq!(scope, "login");
    }

    #[test]
    fn resolve_scope_with_flag_rejects_invalid_scope() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".pm")).unwrap();

        let result = resolve_scope_with_flag(root, Some("bogus".to_string()));
        assert!(result.is_err());
    }
}
