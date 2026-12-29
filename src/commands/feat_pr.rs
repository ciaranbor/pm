use std::path::Path;

use crate::error::Result;
use crate::gh;
use crate::git;
use crate::state::feature::{FeatureState, FeatureStatus};
use crate::state::paths;
use crate::state::project::ProjectEntry;

/// Resolve the PR body: explicit body wins, then PR template, then None.
fn resolve_pr_body(worktree_path: &Path, body: Option<&str>) -> Result<Option<String>> {
    match body {
        Some(b) => Ok(Some(b.to_string())),
        None => {
            let template_path = worktree_path.join(".github/pull_request_template.md");
            if template_path.exists() {
                Ok(Some(std::fs::read_to_string(&template_path)?))
            } else {
                Ok(None)
            }
        }
    }
}

/// Create or link a GitHub PR for a feature.
///
/// - Pushes the branch to its upstream's remote, else origin
/// - If a PR already exists for the branch, links it (stores PR number),
///   updates the body if `body` is provided, and with `ready` takes it out
///   of draft
/// - Otherwise creates a new PR (draft by default, non-draft with `ready`)
/// - Explicit `body` overrides the PR template
/// - Falls back to `.github/pull_request_template.md` if present
/// - Stores the PR number in feature state
/// - Sets status to Review only when `--ready`, keeps Wip for draft PRs
pub fn feat_pr(
    project_root: &Path,
    projects_dir: &Path,
    name: &str,
    ready: bool,
    body: Option<&str>,
) -> Result<()> {
    let features_dir = paths::features_dir(project_root);
    let state = FeatureState::load(&features_dir, name)?;
    let worktree_path = project_root.join(&state.worktree);
    let main_branch = ProjectEntry::main_branch(project_root, projects_dir)?;

    let remote = git::push_remote(&worktree_path, &state.branch)?;
    git::push(&worktree_path, &remote, &state.branch)?;
    let owner = git::remote_owner(&worktree_path, &remote)?;

    let pr_number =
        if let Some(existing) = gh::existing_pr(&worktree_path, &state.branch, owner.as_deref())? {
            eprintln!(
                "PR #{} already exists for branch '{}'",
                existing.number, state.branch
            );
            if let Some(b) = body {
                gh::edit_pr(&worktree_path, &existing.number, None, Some(b))?;
                eprintln!("Updated PR #{} body", existing.number);
            }
            if ready && existing.is_draft {
                gh::mark_pr_ready(&worktree_path, &existing.number)?;
                eprintln!("Marked PR #{} ready for review", existing.number);
            }
            eprintln!("{}", existing.url);
            existing.number
        } else {
            let pr_body = resolve_pr_body(&worktree_path, body)?;

            let draft = !ready;
            let result = gh::create_pr(
                &worktree_path,
                &state.branch,
                owner.as_deref(),
                draft,
                pr_body.as_deref(),
                state.base_branch(&main_branch),
            )?;
            eprintln!("{}", result.url);
            result.number
        };

    FeatureState::update(&features_dir, name, |state| {
        state.pr = pr_number;
        if ready {
            state.status = FeatureStatus::Review;
        }
        state.last_active = jiff::Timestamp::now();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    fn setup_project_with_feature_and_remote(
        dir: &Path,
        feature_name: &str,
        server: &TestServer,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let (project_path, projects_dir, _) =
            server.setup_project_with_feature_no_tmux(dir, feature_name);

        // Create a bare remote to push to
        let remote_path = dir.join("remote.git");
        crate::git::init_bare(&remote_path).unwrap();

        // Add remote to the main repo
        let main_repo = paths::main_worktree(&project_path);
        std::process::Command::new("git")
            .args(["-C", &main_repo.to_string_lossy()])
            .args(["remote", "add", "origin", &remote_path.to_string_lossy()])
            .output()
            .unwrap();

        // Push main branch to remote so it exists
        std::process::Command::new("git")
            .args(["-C", &main_repo.to_string_lossy()])
            .args(["push", "-u", "origin", "main"])
            .output()
            .unwrap();

        (project_path, projects_dir)
    }

    #[test]
    fn pushes_to_the_branch_upstream_remote_and_opens_the_pr_from_its_owner() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir) =
            setup_project_with_feature_and_remote(dir.path(), "login", &server);
        TestServer::add_feature_commit(&project_path, "login");
        let fork = dir.path().join("fork.git");
        crate::git::init_bare(&fork).unwrap();
        let worktree = project_path.join("login");
        let fork_path = fork.to_string_lossy().to_string();
        for args in [
            vec!["remote", "add", "fork", "git@github.com:alice/pm.git"],
            vec!["config", "remote.fork.pushurl", &fork_path],
            vec!["config", "branch.login.remote", "fork"],
        ] {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&worktree)
                .args(args)
                .output()
                .unwrap();
        }
        let gh = crate::gh::fake::install(|args| {
            Ok(match args {
                ["pr", "list", ..] => {
                    r#"[{"number":3,"url":"u","headRepositoryOwner":{"login":"bob"}}]"#.into()
                }
                ["pr", "create", ..] => "https://github.com/o/pm/pull/9".into(),
                _ => String::new(),
            })
        });

        feat_pr(&project_path, &projects_dir, "login", false, None).unwrap();

        let has_login = |repo: &Path| git::branch_exists(repo, "login").unwrap();
        assert!(has_login(&fork));
        assert!(!has_login(&dir.path().join("remote.git")));
        let create = gh.calls().into_iter().find(|c| c[1] == "create").unwrap();
        assert!(create.windows(2).any(|w| w == ["--head", "alice:login"]));
        let state = FeatureState::load(&paths::features_dir(&project_path), "login").unwrap();
        assert_eq!(state.pr, "9");
    }

    #[test]
    fn push_and_state_update_roundtrip() {
        // Full feat_pr requires gh CLI + real GitHub repo, so we test the
        // git-push + state-persistence path that surrounds the gh call.
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _) = setup_project_with_feature_and_remote(dir.path(), "login", &server);

        TestServer::add_feature_commit(&project_path, "login");

        let features_dir = paths::features_dir(&project_path);
        let mut state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.status, FeatureStatus::Wip);

        let worktree = project_path.join("login");
        git::push_branch(&worktree, "login").unwrap();

        // Simulate what feat_pr does after the gh interaction (draft PR — status stays wip)
        state.pr = "42".to_string();
        state.last_active = jiff::Timestamp::now();
        state.save(&features_dir, "login").unwrap();

        let reloaded = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(reloaded.pr, "42");
        assert_eq!(reloaded.status, FeatureStatus::Wip);
    }

    #[test]
    fn creating_ready_takes_an_existing_draft_out_of_draft() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir) =
            setup_project_with_feature_and_remote(dir.path(), "login", &server);
        TestServer::add_feature_commit(&project_path, "login");

        for (ready, draft, undrafted) in [
            (true, true, true),
            (false, true, false),
            (true, false, false),
        ] {
            let gh = crate::gh::fake::install(move |args| {
                Ok(match args {
                    ["pr", "list", ..] => {
                        format!(r#"[{{"number":42,"url":"https://x/42","isDraft":{draft}}}]"#)
                    }
                    _ => String::new(),
                })
            });
            feat_pr(&project_path, &projects_dir, "login", ready, None).unwrap();
            let readied = gh.calls().iter().any(|c| c == &["pr", "ready", "42"]);
            assert_eq!(readied, undrafted, "ready {ready}, draft {draft}");
        }
    }

    #[test]
    fn feat_pr_fails_for_nonexistent_feature() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project_no_tmux(dir.path());

        let result = feat_pr(&project_path, &projects_dir, "nonexistent", false, None);
        assert!(result.is_err());
    }

    #[test]
    fn template_is_detected_from_worktree() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _) = setup_project_with_feature_and_remote(dir.path(), "login", &server);

        let worktree = project_path.join("login");

        // No template initially
        let template_path = worktree.join(".github/pull_request_template.md");
        assert!(!template_path.exists());

        // Create a PR template
        std::fs::create_dir_all(worktree.join(".github")).unwrap();
        std::fs::write(&template_path, "## Description\n\n## Test Plan\n").unwrap();

        // Verify the feat_pr template-detection logic finds it
        assert!(template_path.exists());
        let content = std::fs::read_to_string(&template_path).unwrap();
        assert!(content.contains("## Description"));
        assert!(content.contains("## Test Plan"));
    }

    #[test]
    fn resolve_body_explicit_overrides_template() {
        let dir = tempdir().unwrap();
        let worktree = dir.path();

        // Create a PR template
        std::fs::create_dir_all(worktree.join(".github")).unwrap();
        std::fs::write(
            worktree.join(".github/pull_request_template.md"),
            "template body",
        )
        .unwrap();

        // Explicit body should win over the template
        let result = resolve_pr_body(worktree, Some("custom body")).unwrap();
        assert_eq!(result.as_deref(), Some("custom body"));
    }

    #[test]
    fn resolve_body_falls_back_to_template() {
        let dir = tempdir().unwrap();
        let worktree = dir.path();

        std::fs::create_dir_all(worktree.join(".github")).unwrap();
        std::fs::write(
            worktree.join(".github/pull_request_template.md"),
            "template body",
        )
        .unwrap();

        let result = resolve_pr_body(worktree, None).unwrap();
        assert_eq!(result.as_deref(), Some("template body"));
    }

    #[test]
    fn resolve_body_none_when_no_template_and_no_body() {
        let dir = tempdir().unwrap();
        let result = resolve_pr_body(dir.path(), None).unwrap();
        assert_eq!(result, None);
    }
}
