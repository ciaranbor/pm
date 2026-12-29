use std::path::Path;

use crate::error::{PmError, Result};
use crate::gh;
use crate::git;
use crate::state::feature::{FeatureState, FeatureStatus};
use crate::state::paths;

/// Mark a feature's PR as ready for review.
///
/// - Pushes the branch to its upstream's remote, else origin
/// - Calls `gh pr ready` to remove draft status
/// - Sets feature status to Review
pub fn feat_pr_ready(project_root: &Path, name: &str) -> Result<()> {
    let features_dir = paths::features_dir(project_root);
    let state = FeatureState::load(&features_dir, name)?;
    let worktree_path = project_root.join(&state.worktree);

    if state.pr.is_empty() {
        return Err(PmError::Gh(format!(
            "feature '{name}' has no PR — run `pm feat pr create` first"
        )));
    }

    let remote = git::push_remote(&worktree_path, &state.branch)?;
    git::push(&worktree_path, &remote, &state.branch)?;
    gh::mark_pr_ready(&worktree_path, &state.pr)?;

    FeatureState::update(&features_dir, name, |state| {
        state.status = FeatureStatus::Review;
        state.last_active = jiff::Timestamp::now();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    #[test]
    fn pr_ready_fails_for_nonexistent_feature() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());

        let result = feat_pr_ready(&project_path, "nonexistent");
        assert!(result.is_err());
    }

    #[test]
    fn pr_ready_fails_when_no_pr_linked() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        crate::commands::feat_new::feat_new(
            &crate::commands::feat_new::FeatNewParams::with_defaults(
                &project_path,
                &projects_dir,
                "login",
                server.name(),
            ),
        )
        .unwrap();

        let result = feat_pr_ready(&project_path, "login");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("no PR"));
    }

    #[test]
    fn readies_the_recorded_pr_after_pushing_to_the_branch_upstream_remote() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        let features_dir = paths::features_dir(&project_path);
        let mut state = FeatureState::load(&features_dir, "login").unwrap();
        state.pr = "42".into();
        state.save(&features_dir, "login").unwrap();
        let fork = dir.path().join("fork.git");
        git::init_bare(&fork).unwrap();
        let worktree = project_path.join("login");
        git::add_remote(&worktree, "fork", &fork.to_string_lossy()).unwrap();
        git::run_git(&worktree, &["config", "branch.login.remote", "fork"]).unwrap();
        let gh = gh::fake::install(|_| Ok(String::new()));

        feat_pr_ready(&project_path, "login").unwrap();

        assert!(git::branch_exists(&fork, "login").unwrap());
        assert_eq!(gh.calls(), [["pr", "ready", "42"]]);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.status, FeatureStatus::Review);
    }
}
