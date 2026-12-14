use std::path::Path;

use jiff::Timestamp;

use crate::commands::bundled_disable::Disabled;
use crate::commands::feat_common::{self, InitStateFields};
use crate::commands::{agent_spawn, feat_new, seed};
use crate::error::{PmError, Result};
use crate::gh::PrDetails;
use crate::hooks;
use crate::state::feature::{FeatureState, FeatureStatus};
use crate::state::paths;
use crate::state::project::ProjectConfig;
use crate::state::scope;
use crate::state::workflow;
use crate::{gh, git, tmux};

/// The workflow every review feature is tagged with.
pub const REVIEW_WORKFLOW: &str = "pr-review";

/// Check out a PR for review: fetch PR commits, create worktree + tmux session, enqueue PR context.
///
/// The tmux `server` parameter allows tests to use an isolated tmux server.
/// In production, pass `None` to use the default server.
pub fn feat_review(project_root: &Path, pr_arg: &str, tmux_server: Option<&str>) -> Result<String> {
    let main_worktree = paths::main_worktree(project_root);

    // Every review runs this workflow and `reviewer`; refuse before fetching
    // when `[bundled.disable]` lists the workflow or the agent doesn't resolve.
    let disabled = Disabled::load();
    if disabled.workflow(REVIEW_WORKFLOW) && !workflow::exists(project_root, REVIEW_WORKFLOW) {
        return Err(disabled.explain(
            project_root,
            PmError::WorkflowNotFound(REVIEW_WORKFLOW.into()),
        ));
    }
    agent_spawn::validate_definition_resolves(project_root, "reviewer")?;

    // Fetch PR details from GitHub (gh pr view accepts both numbers and URLs)
    let details = gh::pr_details(&main_worktree, pr_arg)?;

    let feature_name = derive_feature_name(&details);

    // Fetch PR commits into a local branch via GitHub's pull/<n>/head ref.
    // This works for both same-repo and fork PRs.
    git::fetch_pr(&main_worktree, &details.number, &feature_name)?;

    setup_review(project_root, &details, &feature_name, tmux_server)
}

/// Derive a feature name from PR details: use the branch name (sanitized),
/// falling back to `review-<number>` if the branch is empty or invalid.
fn derive_feature_name(details: &PrDetails) -> String {
    if details.head_ref.is_empty() {
        return format!("review-{}", details.number);
    }
    feat_new::sanitize_feature_name(&details.head_ref, None)
        .unwrap_or_else(|_| format!("review-{}", details.number))
}

/// Set up the review feature given an already-available local branch.
/// Separated from the fetch logic so tests can call this directly with a local branch.
fn setup_review(
    project_root: &Path,
    details: &PrDetails,
    feature_name: &str,
    tmux_server: Option<&str>,
) -> Result<String> {
    let features_dir = paths::features_dir(project_root);
    let pm_dir = paths::pm_dir(project_root);
    let main_worktree = paths::main_worktree(project_root);

    // Check for duplicate
    if FeatureState::exists(&features_dir, feature_name) {
        return Err(PmError::FeatureAlreadyExists(feature_name.to_string()));
    }

    // Load project config for session naming
    let config = ProjectConfig::load(&pm_dir)?;
    let project_name = &config.project.name;

    // Build PR-review context from PR details
    let context = format!(
        "Review PR #{}: {}\n{}\n\n{}",
        details.number, details.title, details.url, details.body
    );

    // Step 1: Write state with status = initializing. Always tag the
    // feature with the bundled `pr-review` workflow so the reviewer's
    // `pm workflow show` returns the right routing prose.
    let mut state = feat_common::write_initializing_state(
        &features_dir,
        feature_name,
        InitStateFields {
            branch: feature_name,
            worktree: feature_name,
            base: "",
            pr: &details.number,
            context: &context,
            workflow: Some(REVIEW_WORKFLOW),
        },
    )?;

    // Steps 2+: Create resources, rolling back on failure.
    // The local branch was created by `git::fetch_pr` in the caller, so we
    // own it and rollback is free to delete it.
    let worktree_path = project_root.join(feature_name);
    let session_name = tmux::session_name(project_name, feature_name);
    let hook_path = project_root.join(hooks::POST_CREATE_PATH);

    let result: Result<()> = (|| {
        // Step 2: Create git worktree
        git::add_worktree(&main_worktree, &worktree_path, feature_name)?;

        // Step 2.5: Seed harness assets and settings from main worktree
        seed::seed_feature_assets(project_root, &worktree_path)?;
        super::worktree_include::copy_and_report(project_root, &worktree_path)?;

        // Step 2.7: Enqueue PR-review context to the reviewer agent's inbox.
        // pm's waiter wakes the reviewer with it once its session starts.
        let messages_dir = paths::messages_dir(project_root);
        let sender = crate::messages::default_user_name();
        let shell = crate::messages::from_shell();
        crate::messages::send_by(
            &messages_dir,
            feature_name,
            "reviewer",
            &sender,
            shell,
            &context,
        )?;

        // Step 3: Create tmux session
        tmux::create_session(tmux_server, &session_name, &worktree_path)?;

        // Step 3.5: Spawn the reviewer agent with no prompt; the Stop hook
        // blocks until the PR-review context queued above is available.
        // Reuse window :0 so the reviewer takes over the default shell.
        let reuse_target = format!("{session_name}:0");
        let spawned = agent_spawn::spawn_session(&agent_spawn::SpawnParams {
            project_root,
            feature: feature_name,
            agent_name: "reviewer",
            // The reviewer flow always uses the `reviewer` definition; no
            // alias support needed here.
            agent_definition: None,
            prompt: None,
            resume_session: None,
            fork_session: false,
            reuse_window: Some(&reuse_target),
            idle: false,
            tmux_server,
        })?;
        for note in &spawned.notes {
            eprintln!("note: reviewer: {note}");
        }

        // Step 3.6: Run post-create hook
        hooks::run_hook(
            tmux_server,
            &hooks::HookContext::scope(project_root, project_name, feature_name),
            &hook_path,
        );

        // Step 4: Update status to review
        state.status = FeatureStatus::Review;
        state.last_active = Timestamp::now();
        state.save(&features_dir, feature_name)?;

        Ok(())
    })();

    if let Err(e) = result {
        feat_common::rollback_creation(&feat_common::RollbackParams {
            project_root,
            feature_name,
            branch: feature_name,
            project_name,
            tmux_server,
            delete_branch: true, // fetch_pr created the local branch, so we own it
            base_scope: scope::MAIN,
        });
        return Err(e);
    }

    Ok(feature_name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    fn sample_details() -> PrDetails {
        PrDetails {
            number: "42".to_string(),
            title: "Add login page".to_string(),
            body: "Implements the login page per spec.".to_string(),
            url: "https://github.com/owner/repo/pull/42".to_string(),
            head_ref: "feat-login".to_string(),
        }
    }

    /// Create the local branch that setup_review expects to exist.
    /// In production, git::fetch_pr creates this; in tests we simulate it.
    fn simulate_fetched_pr(project_path: &Path, branch: &str) {
        let main_wt = paths::main_worktree(project_path);
        git::create_branch(&main_wt, branch).unwrap();
    }

    #[test]
    fn review_creates_state_file_with_review_status() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "review-42").unwrap();
        assert_eq!(state.status, FeatureStatus::Review);
        assert_eq!(state.pr, "42");
        assert_eq!(state.branch, "review-42");
        assert_eq!(state.worktree, "review-42");
    }

    #[test]
    fn review_creates_worktree() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let worktree_path = project_path.join("review-42");
        assert!(worktree_path.exists());
        assert!(worktree_path.is_dir());
    }

    #[test]
    fn review_creates_tmux_session() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        assert!(
            tmux::has_session(
                server.name(),
                &tmux::session_name(&project_name, "review-42")
            )
            .unwrap()
        );
    }

    #[test]
    fn review_enqueues_pr_context_to_reviewer() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        // No TASK.md any more.
        assert!(!project_path.join("review-42").join("TASK.md").exists());

        // Context is queued to the reviewer inbox.
        let messages_dir = paths::messages_dir(&project_path);
        let summaries =
            crate::messages::list(&messages_dir, "review-42", "reviewer", None).unwrap();
        assert_eq!(summaries.len(), 1);
        let msg = crate::messages::read_at(
            &messages_dir,
            "review-42",
            "reviewer",
            &summaries[0].sender,
            summaries[0].index,
        )
        .unwrap()
        .unwrap();
        assert!(msg.body.contains("Review PR #42: Add login page"));
        assert!(msg.body.contains("https://github.com/owner/repo/pull/42"));
        assert!(msg.body.contains("Implements the login page per spec."));
    }

    #[test]
    fn review_creates_claude_and_hook_windows() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        // 2 windows: reused window :0 (now reviewer) + hook
        let windows = tmux::list_windows(
            server.name(),
            &tmux::session_name(&project_name, "review-42"),
        )
        .unwrap();
        assert_eq!(windows, 2);
    }

    #[test]
    fn review_duplicate_fails() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let result = setup_review(&project_path, &details, "review-42", server.name());
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            PmError::FeatureAlreadyExists(_)
        ));
    }

    #[test]
    fn review_sets_timestamps() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");
        let before = Timestamp::now();

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "review-42").unwrap();
        assert!(state.created >= before);
        assert!(state.last_active >= state.created);
    }

    #[test]
    fn review_tmux_failure_cleans_up() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        // Pre-create the tmux session to force a conflict
        tmux::create_session(
            server.name(),
            &tmux::session_name(&project_name, "review-42"),
            dir.path(),
        )
        .unwrap();

        let result = setup_review(&project_path, &details, "review-42", server.name());
        assert!(result.is_err());

        // State file should be cleaned up
        let features_dir = paths::features_dir(&project_path);
        assert!(!FeatureState::exists(&features_dir, "review-42"));

        // Worktree should be cleaned up
        assert!(!project_path.join("review-42").exists());

        // Branch should be cleaned up
        let main_wt = paths::main_worktree(&project_path);
        assert!(!git::branch_exists(&main_wt, "review-42").unwrap());
    }

    #[test]
    fn review_stores_context_in_state() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "review-42").unwrap();
        assert!(state.context.contains("Review PR #42"));
    }

    #[test]
    fn derive_feature_name_uses_head_ref() {
        let details = sample_details();
        assert_eq!(derive_feature_name(&details), "feat-login");
    }

    #[test]
    fn derive_feature_name_sanitizes_slashes() {
        let details = PrDetails {
            head_ref: "ciaran/login".to_string(),
            ..sample_details()
        };
        assert_eq!(derive_feature_name(&details), "ciaran-login");
    }

    #[test]
    fn derive_feature_name_falls_back_when_empty() {
        let details = PrDetails {
            head_ref: String::new(),
            ..sample_details()
        };
        assert_eq!(derive_feature_name(&details), "review-42");
    }

    #[test]
    fn review_registers_reviewer_agent() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        // The reviewer agent should be registered
        let agents_dir = paths::agents_dir(&project_path);
        let registry = crate::state::agent::AgentRegistry::load(&agents_dir, "review-42").unwrap();
        assert!(registry.get("reviewer").is_some());
    }

    #[test]
    fn review_sets_pr_review_workflow_in_state() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());
        let details = sample_details();
        simulate_fetched_pr(&project_path, "review-42");

        setup_review(&project_path, &details, "review-42", server.name()).unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "review-42").unwrap();
        assert_eq!(state.workflow.as_deref(), Some("pr-review"));
    }
}
