//! Where a new feature's branch starts: its base (stacked on the branch
//! the caller stands on unless told otherwise) and, under `fresh`, the
//! base's just-fetched remote copy.

use std::path::Path;

use crate::error::{PmError, Result};
use crate::git;
use crate::state::paths;

/// A new feature's base branch, and the ref its branch is created from
/// instead of the base when that is a fresh remote copy.
pub(super) struct Start {
    pub base: String,
    pub fresh: Option<String>,
}

/// Resolve a new feature's [`Start`] from the explicit `base`, `fresh`
/// (`Some(true)` implies the main branch as base) and the caller's `cwd`.
pub(super) fn resolve(
    project_root: &Path,
    main_branch: &str,
    base: Option<&str>,
    fresh: Option<bool>,
    cwd: &Path,
) -> Result<Start> {
    let base = match fresh {
        Some(true) => Some(main_branch),
        _ => base,
    };
    let base = resolve_base(project_root, main_branch, base, cwd)?;
    let fresh = fresh_start(project_root, main_branch, &base, fresh)?;
    Ok(Start { base, fresh })
}

/// Resolve the base branch for a new feature: the explicit `base`, else the
/// branch checked out at `cwd` (the main worktree when `cwd` is outside the
/// project), else `main_branch` when HEAD there is detached or not a repo.
pub fn resolve_base(
    project_root: &Path,
    main_branch: &str,
    base: Option<&str>,
    cwd: &Path,
) -> Result<String> {
    if let Some(b) = base {
        return Ok(b.to_string());
    }
    let main_worktree = paths::main_worktree(project_root);
    let detect_from = if cwd.starts_with(project_root) {
        cwd
    } else {
        main_worktree.as_path()
    };
    Ok(git::head_branch(detect_from).unwrap_or_else(|_| main_branch.to_string()))
}

/// The remote-tracking ref a new feature's branch starts from instead of
/// `base`, fetched now, or `None` to start from `base`. `fresh` unset means
/// fresh when `base` is the main branch and the `fresh_base` config says so;
/// a fetch that fails then warns and keeps the local `base`, where an
/// explicit `fresh` fails.
fn fresh_start(
    project_root: &Path,
    main_branch: &str,
    base: &str,
    fresh: Option<bool>,
) -> Result<Option<String>> {
    let wanted = fresh
        .unwrap_or_else(|| base == main_branch && crate::state::project::fresh_base(project_root));
    if !wanted {
        return Ok(None);
    }
    let main_worktree = paths::main_worktree(project_root);
    let remote = git::branch_remote(&main_worktree, base)?.unwrap_or_else(|| "origin".to_string());
    let fetched = git::fetch_branch(&main_worktree, &remote, base).map_err(|e| match e {
        PmError::Git(said) => said,
        other => other.to_string(),
    });
    match fetched {
        Ok(()) => Ok(Some(format!("{remote}/{base}"))),
        Err(e) if fresh == Some(true) => Err(PmError::Git(format!(
            "--fresh could not fetch '{base}' from '{remote}': {e}"
        ))),
        Err(e) => {
            eprintln!(
                "warning: fresh_base: could not fetch '{base}' from '{remote}', \
                 starting from the local '{base}': {e}"
            );
            Ok(None)
        }
    }
}
