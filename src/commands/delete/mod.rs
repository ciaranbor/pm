//! `pm delete`: remove a project from pm. Every feature is safety-checked
//! before anything is removed, then the features, the registry entry, and
//! `.pm/` go. Without `--force`, every worktree directory is left in place:
//! `main` holds the repository the feature worktrees link into, so it stays
//! with them. With `--force`, features, `main`, and the then-empty project
//! root are removed from disk; a symlinked `main` (from `pm register`
//! without `--move`) loses only the link. A project not on this machine is
//! deleted by name (`absent`).

use std::path::Path;
use std::time::Duration;

use crate::error::{PmError, Result};
use crate::state::agent::AgentRegistry;
use crate::state::feature::FeatureState;
use crate::state::project::{ProjectConfig, ProjectEntry};
use crate::state::{paths, scope};
use crate::{git, messages, tmux};

use super::clean_stop;
use super::feat_delete::{
    CleanupParams, base_scope, check_safety, cleanup_feature, merged_pr_head, unshipped,
};

mod absent;

pub use absent::delete_named;

/// Collect safety problems across all features. Returns a list of blocking messages.
fn check_all_features_safety(
    project_root: &Path,
    features: &[(String, FeatureState)],
    main_branch: &str,
) -> Result<Vec<String>> {
    let main_repo = paths::main_worktree(project_root);
    let mut blockers = Vec::new();

    for (name, state) in features {
        let worktree_path = project_root.join(&state.worktree);
        if !worktree_path.exists() {
            continue;
        }

        let live = git::is_worktree(&main_repo, &worktree_path)?;
        let report = check_safety(
            live.then_some(worktree_path.as_path()),
            &main_repo,
            &state.branch,
            main_branch,
        )?;

        let merged_head = merged_pr_head(&main_repo, &state.pr, state.base_branch(main_branch));
        let pr_merged = merged_head.is_some();

        if report.has_uncommitted_changes {
            blockers.push(format!("feature '{name}' has uncommitted changes"));
        }
        if let Some(head) = &merged_head
            && let Some(loss) = unshipped(&main_repo, &state.branch, &state.pr, head, "")?
        {
            blockers.push(format!("feature '{name}': {loss}"));
            continue;
        }

        if !report.is_merged && !pr_merged {
            blockers.push(format!(
                "feature '{name}' has commits not merged into {main_branch}"
            ));
        } else if report.has_unpushed_commits && !pr_merged {
            // Only check unpushed when the branch is merged — an unmerged branch
            // already implies the commits aren't where they need to be.
            blockers.push(format!("feature '{name}' has unpushed commits"));
        }
    }

    Ok(blockers)
}

/// What a delete is about to remove, for its confirmation.
pub struct Pending<'a> {
    pub project: &'a str,
    pub features: usize,
    /// The main checkout, which only `--force` removes; `None` for a
    /// project that isn't on this machine.
    pub main: Option<&'a Path>,
    /// What the CLI warns of before it asks: untracked files in feature
    /// worktrees, and with `--force`, what only `main` holds.
    pub warnings: &'a [String],
}

/// What [`delete`] did.
pub struct Deleted {
    pub project: String,
    /// What of a `--force` teardown could not be removed.
    pub warnings: Vec<String>,
    /// The session this process runs in, when it was one of the project's.
    pub own: Option<tmux::OwnSession>,
}

/// Delete a project. `confirm` is asked once the checks pass and before
/// anything is removed; `None` when it declined. Its agents are then waited
/// for, up to `timeout` ([`clean_stop`]); if any is still busy, nothing is
/// removed. `force` skips the wait as it does the checks.
pub fn delete(
    project_root: &Path,
    projects_dir: &Path,
    force: bool,
    timeout: Duration,
    tmux_server: Option<&str>,
    confirm: impl FnOnce(&Pending) -> Result<bool>,
) -> Result<Option<Deleted>> {
    let pm_dir = paths::pm_dir(project_root);
    let features_dir = paths::features_dir(project_root);
    let config = ProjectConfig::load(&pm_dir)?;
    let project_name = config.project.name.clone();

    let features = FeatureState::list(&features_dir)?;
    let main_repo = paths::main_worktree(project_root);
    let main_branch = ProjectEntry::load(projects_dir, &project_name)?.main_branch;

    if !force && !features.is_empty() {
        let blockers = check_all_features_safety(project_root, &features, &main_branch)?;
        if !blockers.is_empty() {
            let mut reason =
                String::from("Cannot delete project — the following issues were found:");
            for b in &blockers {
                reason.push_str(&format!("\n  - {b}"));
            }
            return Err(PmError::Unsafe {
                reason,
                cli: "\n\nUse --force to override.".to_string(),
                remote: format!(
                    "\n\n`pm delete --force --project {project_name}` at a terminal deletes it anyway, \
                     along with its worktrees and the main checkout."
                ),
            });
        }
    }

    let warnings = if force {
        force_loss_warnings(&main_repo)
    } else {
        features
            .iter()
            .filter_map(|(name, state)| {
                let untracked =
                    git::untracked_files(&project_root.join(&state.worktree)).unwrap_or_default();
                (!untracked.is_empty()).then(|| {
                    format!(
                        "feature '{name}' has {} untracked file(s): {}",
                        untracked.len(),
                        listed(&untracked)
                    )
                })
            })
            .collect()
    };

    let pending = Pending {
        project: &project_name,
        features: features.len(),
        main: Some(&main_repo),
        warnings: &warnings,
    };
    if !confirm(&pending)? {
        return Ok(None);
    }
    let mut warnings = Vec::new();

    let scopes = scope::names(project_root)?;
    // Held until the sessions are gone.
    let _settled = if force {
        None
    } else {
        let mut targets = Vec::new();
        for scope in &scopes {
            targets.extend(clean_stop::scope_targets(project_root, scope, tmux_server)?);
        }
        let deadline = clean_stop::deadline(timeout);
        let settled = clean_stop::settle(&targets, false, deadline, tmux_server);
        if !settled.left.is_empty() {
            return Err(PmError::SafetyCheck(format!(
                "Cannot delete project '{project_name}': agents are still busy, so nothing was \
                 deleted:\n  - {}\nWait for them and retry, or pass --force, which also skips \
                 the safety checks.",
                clean_stop::left_lines(&settled).join("\n  - ")
            )));
        }
        Some(settled)
    };

    // --- Delete all features ---
    let own = tmux::own_session(tmux_server)
        .filter(|own| {
            scopes
                .iter()
                .any(|scope| tmux::session_name(&project_name, scope) == *own)
        })
        .map(|name| tmux::OwnSession {
            name,
            preferred: None,
        });
    for (name, state) in &features {
        let worktree_path = project_root.join(&state.worktree);
        let session_name = tmux::session_name(&project_name, name);
        let kill_session = own.as_ref().is_none_or(|own| own.name != session_name);

        if force {
            // --force: full cleanup including worktree directory removal
            let cleanup = cleanup_feature(&CleanupParams {
                repo: &main_repo,
                worktree_path: &worktree_path,
                branch: &state.branch,
                features_dir: &features_dir,
                name,
                project_name: &project_name,
                force_worktree: true,
                worktree_created: true,
                tmux_server,
                kill_session,
                delete_branch: true,
                best_effort: false,
                base_scope: &base_scope(
                    project_root,
                    &main_branch,
                    state.base_branch(&main_branch),
                ),
                ending: None,
            })?;
            warnings.extend(cleanup);
        } else {
            // Soft teardown: remove pm state and tmux session, but leave
            // the worktree directories and git branches intact so the user
            // can still use them as plain git repos.
            FeatureState::delete(&features_dir, name)?;

            // Clean up per-feature agent registry and message queue
            let agents_dir = paths::agents_dir(project_root);
            AgentRegistry::delete(&agents_dir, name)?;
            let messages_dir = paths::messages_dir(project_root);
            messages::delete_feature(&messages_dir, name)?;

            if kill_session && tmux::has_session(tmux_server, &session_name)? {
                let main_session = tmux::session_name(&project_name, scope::MAIN);
                tmux::clients::move_off(
                    tmux_server,
                    std::slice::from_ref(&session_name),
                    Some(&main_session),
                )?;
                tmux::kill_session(tmux_server, &session_name)?;
            }
        }
    }

    // The registry entry goes first: a failure before `.pm/` is gone leaves
    // an unregistered directory, where the other order would leave a
    // registered project every command fails on.
    let registry_file = projects_dir.join(format!("{project_name}.toml"));
    if registry_file.exists() {
        std::fs::remove_file(&registry_file)?;
    }
    if pm_dir.exists() {
        std::fs::remove_dir_all(&pm_dir)?;
    }

    // --- Remove the main checkout and the project root (--force only) ---
    if force {
        remove_main_checkout(&main_repo)?;
        // Only an empty root is pm's to remove: anything else in it is the user's.
        let _ = std::fs::remove_dir(project_root);
    }

    let main_session = tmux::session_name(&project_name, scope::MAIN);
    if own.as_ref().is_none_or(|own| own.name != main_session)
        && tmux::has_session(tmux_server, &main_session)?
    {
        tmux::clients::move_off(tmux_server, std::slice::from_ref(&main_session), None)?;
        tmux::kill_session(tmux_server, &main_session)?;
    }

    Ok(Some(Deleted {
        project: project_name,
        warnings,
        own,
    }))
}

/// The first few of `files`, and how many more there are.
fn listed(files: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut out = files[..files.len().min(SHOWN)].join(", ");
    if files.len() > SHOWN {
        out.push_str(&format!(" and {} more", files.len() - SHOWN));
    }
    out
}

/// What `--force` would destroy along with `main` that exists nowhere else:
/// the whole history when the repository has no remote, commits its branch
/// has not pushed, and uncommitted changes.
fn force_loss_warnings(main_repo: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let shown = main_repo.display();
    if git::list_remotes(main_repo)
        .map(|r| r.trim().is_empty())
        .unwrap_or(false)
    {
        out.push(format!(
            "{shown} has no remote; --force deletes its only copy of the history"
        ));
    } else if git::has_unpushed_commits(main_repo).unwrap_or(false) {
        out.push(format!(
            "{shown} has unpushed commits; --force deletes them"
        ));
    }
    if git::has_uncommitted_changes(main_repo).unwrap_or(false) {
        out.push(format!(
            "{shown} has uncommitted changes; --force deletes them"
        ));
    }
    out
}

/// Remove `main` from disk. A symlinked `main` points at a repository pm never
/// owned, so only the link goes.
fn remove_main_checkout(main_repo: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(main_repo) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        std::fs::remove_file(main_repo)?;
    } else {
        std::fs::remove_dir_all(main_repo)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::feat_new;
    use crate::testing::{ControlClient, OwnServer, TestServer};
    use tempfile::tempdir;

    #[test]
    fn delete_moves_only_the_clients_viewing_the_project_off_it() {
        let dir = tempdir().unwrap();
        let (project, projects_dir, name) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        let own = OwnServer::start("delete-clients");
        let login = tmux::session_name(&name, "login");
        for session in ["elsewhere", &tmux::session_name(&name, "main"), &login] {
            tmux::create_session(own.name(), session, dir.path()).unwrap();
        }
        // The bystander attaches last, so it is the client tmux takes to be
        // current.
        let _viewer = ControlClient::attach(own.name(), &login);
        let _bystander = ControlClient::attach(own.name(), "elsewhere");
        let clients = tmux::clients::list(own.name()).unwrap();
        let bystander = clients.iter().find(|c| c.session == "elsewhere").unwrap();
        let bystander = bystander.name.clone();

        delete(
            &project,
            &projects_dir,
            false,
            Duration::ZERO,
            own.name(),
            |_| Ok(true),
        )
        .unwrap();

        let clients = tmux::clients::list(own.name()).unwrap();
        assert_eq!(clients.len(), 2, "a client was detached: {clients:?}");
        let stayed = clients.iter().find(|c| c.name == bystander).unwrap();
        assert_eq!(stayed.session, "elsewhere");
        assert!(clients.iter().all(|c| !c.session.starts_with(&name)));
    }

    #[test]
    fn delete_empty_project_removes_all_resources() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        let main_session = tmux::session_name(&project_name, "main");

        assert!(tmux::has_session(server.name(), &main_session).unwrap());

        delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        assert!(!paths::pm_dir(&project_path).exists());
        assert!(!projects_dir.join(format!("{project_name}.toml")).exists());
        assert!(!tmux::has_session(server.name(), &main_session).unwrap());
    }

    #[test]
    fn a_busy_agent_blocks_the_delete_after_confirm_and_nothing_is_removed() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, projects_dir, name) = server.setup_project(dir.path());
        let main = tmux::session_name(&name, "main");
        server.spawn_fake_agent(&project, &main, "main", "implementer");
        let mut asked = false;

        let err = delete(
            &project,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| {
                asked = true;
                Ok(true)
            },
        )
        .err()
        .unwrap()
        .to_string();

        assert!(asked);
        assert!(
            err.contains("main: agent 'implementer': it is mid-turn"),
            "{err}"
        );
        assert!(paths::pm_dir(&project).exists());
        assert!(projects_dir.join(format!("{name}.toml")).exists());
        assert!(tmux::has_session(server.name(), &main).unwrap());
    }

    #[test]
    fn delete_cleans_up_features() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();
        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "api",
            server.name(),
        ))
        .unwrap();

        delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        assert!(!FeatureState::exists(&features_dir, "login"));
        assert!(!FeatureState::exists(&features_dir, "api"));
        assert!(
            !tmux::has_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap()
        );
        assert!(
            !tmux::has_session(server.name(), &tmux::session_name(&project_name, "api")).unwrap()
        );
        assert!(!paths::pm_dir(&project_path).exists());
    }

    #[test]
    fn delete_blocked_by_uncommitted_changes() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let worktree = project_path.join("login");
        std::fs::write(worktree.join("dirty.txt"), "uncommitted").unwrap();
        git::stage_file(&worktree, "dirty.txt").unwrap();

        let result = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        );
        assert!(result.is_err());

        // Everything should still exist
        assert!(paths::pm_dir(&project_path).exists());
        assert!(projects_dir.join(format!("{project_name}.toml")).exists());
    }

    #[test]
    fn delete_blocked_by_unmerged_commits() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let worktree = project_path.join("login");
        std::fs::write(worktree.join("feature.txt"), "content").unwrap();
        git::stage_file(&worktree, "feature.txt").unwrap();
        git::commit(&worktree, "feature work").unwrap();

        let result = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        );
        assert!(result.is_err());

        assert!(paths::pm_dir(&project_path).exists());
    }

    #[test]
    fn delete_blocked_by_commits_a_merged_pr_lacks() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) =
            server.setup_project_with_feature_no_tmux(dir.path(), "login");
        TestServer::add_feature_commit(&project_path, "login");
        let (_gh, _) = TestServer::link_merged_pr(&project_path, "login", "7");
        let worktree = project_path.join("login");
        TestServer::commit_file(&worktree, "later.txt", "later work");

        let Err(err) = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        ) else {
            panic!("delete went ahead");
        };
        let err = err.to_string();

        assert!(err.contains("PR #7 lacks"), "{err}");
        assert!(err.contains(" later work"), "{err}");
        assert!(worktree.exists());
    }

    #[test]
    fn delete_checks_merges_against_the_registered_main_branch() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_master_project(dir.path());
        let main = paths::main_worktree(&project_path);

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();
        let worktree = project_path.join("login");
        std::fs::write(worktree.join("feature.txt"), "content").unwrap();
        git::stage_file(&worktree, "feature.txt").unwrap();
        git::commit(&worktree, "feature work").unwrap();
        git::merge_no_ff(&main, "login").unwrap();

        delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        assert!(!paths::pm_dir(&project_path).exists());
    }

    #[test]
    fn delete_force_bypasses_safety_checks_and_removes_worktrees() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let worktree = project_path.join("login");
        std::fs::write(worktree.join("dirty.txt"), "uncommitted").unwrap();
        git::stage_file(&worktree, "dirty.txt").unwrap();

        delete(
            &project_path,
            &projects_dir,
            true,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        assert!(!paths::pm_dir(&project_path).exists());
        assert!(!projects_dir.join(format!("{project_name}.toml")).exists());
        assert!(!project_path.join("login").exists());
        assert!(!paths::main_worktree(&project_path).exists());
        assert!(!project_path.exists());
    }

    #[test]
    fn delete_force_removes_only_the_link_of_a_symlinked_main() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        // Stand in for `pm register` symlink mode: main → a repo pm doesn't own.
        let main = paths::main_worktree(&project_path);
        let real_repo = dir.path().join("real-repo");
        std::fs::rename(&main, &real_repo).unwrap();
        std::os::unix::fs::symlink(&real_repo, &main).unwrap();

        delete(
            &project_path,
            &projects_dir,
            true,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        assert!(!project_path.exists());
        assert!(real_repo.join(".git").exists());
    }

    #[test]
    fn a_long_list_of_untracked_files_is_cut_to_the_first_few() {
        let files: Vec<String> = (1..=7).map(|i| format!("f{i}")).collect();
        assert_eq!(listed(&files[..2]), "f1, f2");
        assert_eq!(listed(&files), "f1, f2, f3, f4, f5 and 2 more");
    }

    #[test]
    fn force_warns_about_history_only_main_holds() {
        let dir = tempdir().unwrap();
        let (project_path, _, _) = TestServer::new().setup_project_no_tmux(dir.path());
        let main = paths::main_worktree(&project_path);

        let warnings = force_loss_warnings(&main);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("no remote"), "{warnings:?}");

        std::fs::write(main.join("wip.txt"), "wip").unwrap();
        git::stage_file(&main, "wip.txt").unwrap();
        let warnings = force_loss_warnings(&main);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[1].contains("uncommitted changes"), "{warnings:?}");
    }

    #[test]
    fn delete_keeps_a_root_holding_user_files() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        std::fs::write(project_path.join("notes.txt"), "mine").unwrap();

        delete(
            &project_path,
            &projects_dir,
            true,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        assert!(!paths::main_worktree(&project_path).exists());
        assert!(project_path.join("notes.txt").exists());
    }

    #[test]
    fn a_delete_that_fails_removing_state_leaves_the_project_unregistered() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, name) = server.setup_project(dir.path());
        let features = paths::features_dir(&project_path);
        std::fs::write(features.join("stuck.txt"), "").unwrap();
        let mode = |m| std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(&features, mode(0o500)).unwrap();

        let result = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        );
        std::fs::set_permissions(&features, mode(0o755)).unwrap();

        assert!(result.is_err());
        assert!(matches!(
            ProjectEntry::load(&projects_dir, &name),
            Err(PmError::ProjectNotFound(_))
        ));
    }

    #[test]
    fn delete_merged_features_succeeds_but_leaves_worktrees_on_disk() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());

        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        // Merge the feature branch into main so safety checks pass
        let main_repo = paths::main_worktree(&project_path);
        git::merge_no_ff(&main_repo, "login").unwrap();

        delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        )
        .unwrap();

        // pm state and registry are cleaned up
        assert!(!paths::pm_dir(&project_path).exists());
        assert!(!projects_dir.join(format!("{project_name}.toml")).exists());
        // Without --force, worktree directories and branches are left on disk;
        // the feature worktree is only usable while main's repository stays.
        assert!(project_path.join("login").exists());
        assert!(main_repo.join(".git").exists());
        assert!(git::branch_exists(&main_repo, "login").unwrap());
    }

    #[test]
    fn delete_nonexistent_project_fails() {
        let dir = tempdir().unwrap();
        let project_path = dir.path().join("noproject");
        let projects_dir = dir.path().join("registry");
        std::fs::create_dir_all(&projects_dir).unwrap();

        let result = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            None,
            |_| Ok(true),
        );
        assert!(result.is_err());
    }

    #[test]
    fn delete_only_blocks_for_problematic_features() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        // Create two features — one clean (merged), one dirty
        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "clean",
            server.name(),
        ))
        .unwrap();
        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "dirty",
            server.name(),
        ))
        .unwrap();

        let main_repo = paths::main_worktree(&project_path);
        git::merge_no_ff(&main_repo, "clean").unwrap();

        let worktree = project_path.join("dirty");
        std::fs::write(worktree.join("file.txt"), "content").unwrap();
        git::stage_file(&worktree, "file.txt").unwrap();

        let result = delete(
            &project_path,
            &projects_dir,
            false,
            Duration::ZERO,
            server.name(),
            |_| Ok(true),
        );
        assert!(result.is_err());

        // Nothing should have been deleted
        assert!(paths::pm_dir(&project_path).exists());
    }
}
