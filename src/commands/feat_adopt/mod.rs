//! `pm feat adopt <branch>`: make a pm feature of a branch that already
//! exists, locally or only on a remote (`source`), as `pm feat new` does
//! ([`feat_common`]). A local branch adopt created from a remote is pm's and
//! a failed adopt deletes it; a pre-existing one is never deleted, nor a
//! fast-forward of it undone. The feature is named after the branch without
//! its remote or the project's branch prefix. A branch checked
//! out in another worktree is refused before anything is written, unless
//! `--from`: then that worktree is moved aside to `<path>.bak.<timestamp>`,
//! which no rollback restores, and the harness sessions recorded at the
//! `--from` path are carried to the new worktree
//! ([`harness_migrate`](super::harness_migrate)).
//!
//! In a `[github] ship` project the branch's open PR is recorded, and its
//! base replaces the one read from the CWD when it is a local branch, since
//! the ship gate needs a base it can resolve.

#[cfg(test)]
mod remote_tests;
mod source;

use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::commands::feat_common::{self, InitStateFields};
use crate::commands::feat_delete;
use crate::error::{PmError, Result};
use crate::hooks;
use crate::state::feature::{FeatureState, FeatureStatus};
use crate::state::paths;
use crate::state::project::{ProjectConfig, ProjectEntry};
use crate::{git, tmux};

/// Parameters for adopting an existing branch as a pm feature.
pub struct FeatAdoptParams<'a> {
    pub project_root: &'a Path,
    /// The project registry, holding the project's `main_branch`.
    pub projects_dir: &'a Path,
    pub name: &'a str,
    pub name_override: Option<&'a str>,
    pub context: Option<&'a str>,
    /// Path to an existing worktree to carry sessions from.
    pub from: Option<&'a Path>,
    /// Workflow to activate for this feature. When `None` and `context` is
    /// provided, defaults to `feat_common::DEFAULT_WORKFLOW` (a context
    /// needs a recipient).
    pub workflow: Option<&'a str>,
    /// Allows tests to use an isolated tmux server. Pass `None` in production.
    pub tmux_server: Option<&'a str>,
    /// The home holding the session store, for migration. `None` uses the
    /// user's.
    pub home: Option<&'a Path>,
}

/// Adopt an existing branch as a pm feature.
pub fn feat_adopt(params: &FeatAdoptParams<'_>) -> Result<String> {
    // Resolve the effective workflow (explicit wins; a context with no
    // workflow defaults to `solo`) — fail early before any side effects.
    let workflow =
        feat_common::resolve_workflow(params.project_root, params.workflow, params.context)?;

    // Check feature limit before doing any work
    crate::state::project::check_feature_limit(params.project_root)?;

    let main_worktree = paths::main_worktree(params.project_root);
    let target = source::Target::parse(&main_worktree, params.name)?;
    let branch = target.branch();
    let prefix = crate::state::project::branch_prefix(params.project_root);
    let stem = match params.name_override {
        Some(_) => branch,
        None => super::feat_new::branch_stem(&prefix, branch)?,
    };
    let feature_name = super::feat_new::sanitize_feature_name(stem, params.name_override)?;
    let features_dir = paths::features_dir(params.project_root);
    let pm_dir = paths::pm_dir(params.project_root);

    // Check for duplicate
    if FeatureState::exists(&features_dir, &feature_name) {
        return Err(PmError::FeatureAlreadyExists(feature_name));
    }
    super::feat_summary::ensure_no_untriaged(params.project_root, &feature_name)?;

    // Load project config for name
    let config = ProjectConfig::load(&pm_dir)?;
    let project_name = &config.project.name;

    // Load workflow def and validate up-front (see `feat_new` for rationale).
    let workflow_def = workflow
        .map(|w| feat_common::load_and_validate_workflow(params.project_root, w))
        .transpose()?;
    // The full team is spawned; the brief subset receives --context.
    let team: &[String] = workflow_def
        .as_ref()
        .map(|d| d.agents.as_slice())
        .unwrap_or(&[]);
    let brief_agents: &[String] = workflow_def
        .as_ref()
        .map(|d| d.brief_agents.as_slice())
        .unwrap_or(&[]);

    // Block context-with-empty-brief-agents (see `feat_new` for rationale).
    if params.context.is_some() && brief_agents.is_empty() {
        return Err(PmError::SafetyCheck(format!(
            "workflow '{}' has an empty `brief_agents` list, so --context has no recipient. \
             Add at least one agent to `brief_agents` in the workflow's config.toml, \
             or drop --context.",
            workflow.unwrap_or("<none>"),
        )));
    }

    // Resolve context upfront (file contents or literal text)
    let resolved_context = params
        .context
        .map(super::feat_new::resolve_context)
        .transpose()?;

    // Resolve base branch (detected from the agent's worktree or the CWD, or the main branch). Even though
    // feat_adopt takes an existing branch, recording a base tells feat_merge
    // what to merge into.
    let main_branch = ProjectEntry::load(params.projects_dir, project_name)?.main_branch;
    let source = target.resolve(&main_worktree)?;
    let cwd = paths::agent_dir()?;
    let mut resolved_base =
        super::feat_new::resolve_base(params.project_root, &main_branch, None, &cwd)?;
    let mut pr = String::new();
    if crate::state::project::ships_to_github(params.project_root) {
        let remote = match source.remote() {
            Some(remote) => remote.to_string(),
            None => git::push_remote(&main_worktree, branch)?,
        };
        let owner = git::remote_owner(&main_worktree, &remote)?;
        match crate::gh::existing_pr(&main_worktree, branch, owner.as_deref()) {
            Ok(Some(found)) => {
                if git::branch_exists(&main_worktree, &found.base)? {
                    resolved_base = found.base;
                } else {
                    eprintln!(
                        "warning: PR #{}'s base '{}' is not a local branch; recording base '{resolved_base}'",
                        found.number, found.base
                    );
                }
                pr = found.number;
            }
            Ok(None) => {}
            Err(e) => eprintln!("warning: could not look up a PR for '{branch}': {e}"),
        }
    }

    // Handle pre-existing worktree for this branch up-front, *before* writing
    // state. With --from: back up the old worktree and prune so add_worktree
    // can succeed. Without --from: fail with a clear error. Running this
    // before the state write keeps the on-disk state honest: we never leave a
    // stale Initializing entry just because the branch was already checked
    // out elsewhere.
    //
    // Note: the .bak.<timestamp> backup is intentionally NOT restored on
    // rollback (see the rollback block below). Restoring would require
    // unwinding the rename plus re-registering with `git worktree add`, and
    // the user can recover the backup manually if needed.
    if let Some(existing_wt) = git::find_worktree_for_branch(&main_worktree, branch)? {
        if params.from.is_some() {
            if existing_wt.exists() {
                let timestamp = Timestamp::now().strftime("%Y%m%d%H%M%S");
                let mut backup = existing_wt.clone().into_os_string();
                backup.push(format!(".bak.{timestamp}"));
                let backup = PathBuf::from(backup);
                std::fs::rename(&existing_wt, &backup)?;
                eprintln!(
                    "Moved existing worktree {} → {}",
                    existing_wt.display(),
                    backup.display()
                );
            }
            git::unlock_worktree(&main_worktree, &existing_wt);
            git::prune_worktrees(&main_worktree)?;
        } else {
            return Err(PmError::WorktreeConflict {
                branch: branch.to_string(),
                worktree: existing_wt,
            });
        }
    }
    source.update_existing(&main_worktree, branch)?;

    // Step 1: Write state with status = initializing
    let mut state = feat_common::write_initializing_state(
        &features_dir,
        &feature_name,
        InitStateFields {
            branch,
            worktree: &feature_name,
            base: &resolved_base,
            pr: &pr,
            context: resolved_context.as_deref().unwrap_or(""),
            workflow,
        },
    )?;

    // Steps 2+: Create resources, rolling back on failure.
    let worktree_path = params.project_root.join(&feature_name);
    let session_name = tmux::session_name(project_name, &feature_name);
    let hook_path = params.project_root.join(hooks::POST_CREATE_PATH);

    let result: Result<()> = (|| {
        // Step 2: Create git worktree, and the local branch when only a remote has it
        source.create(&main_worktree, branch)?;
        git::add_worktree(&main_worktree, &worktree_path, branch)?;

        // Step 2.5: Seed harness assets and settings from main worktree
        let filled = super::seed::fill_worktree(params.project_root, &worktree_path, &feature_name);
        if let Some(copied) = filled.required()? {
            eprintln!("{copied}");
        }

        // Step 2.6: Sessions are recorded at the `--from` path itself, not
        // at the backup the old worktree was moved to.
        if let Some(old_path) = params.from {
            for line in super::harness_migrate::carry_sessions(&super::harness_migrate::Carry {
                from: old_path,
                to: &worktree_path,
                project_root: params.project_root,
                home: params.home,
                tmux_server: params.tmux_server,
            }) {
                eprintln!("{line}");
            }
        }

        // Step 2.7: Enqueue the initial context as a message to each
        // brief_agents agent (if context provided). pm's waiter wakes each
        // agent with it once its session starts; TASK.md is never written.
        if let Some(ref resolved) = resolved_context {
            feat_common::enqueue_initial_context(
                params.project_root,
                &feature_name,
                brief_agents,
                resolved,
            )?;
        }

        // Step 3: Create tmux session
        let first_window = tmux::create_session(params.tmux_server, &session_name, &worktree_path)?;

        // Step 3.5: Spawn the workflow's full agent team (if any), with or
        // without --context. The first agent reuses the first window to avoid
        // leaving an empty shell.
        if !team.is_empty() {
            feat_common::spawn_team(
                params.project_root,
                &feature_name,
                team,
                Some(&first_window),
                params.tmux_server,
            )?;
        }

        // Step 3.6: Run post-create hook in a named "hook" window (non-fatal)
        hooks::run_hook(
            params.tmux_server,
            &hooks::HookContext::scope(params.project_root, project_name, &feature_name),
            &hook_path,
        );

        // Step 4: Update status to wip
        state.status = FeatureStatus::Wip;
        state.last_active = Timestamp::now();
        state.save(&features_dir, &feature_name)?;

        Ok(())
    })();

    if let Err(e) = result {
        feat_common::rollback_creation(&feat_common::RollbackParams {
            project_root: params.project_root,
            feature_name: &feature_name,
            branch,
            project_name,
            tmux_server: params.tmux_server,
            delete_branch: source.creates_branch(),
            base_scope: &feat_delete::base_scope(params.project_root, &main_branch, &resolved_base),
        });
        return Err(e);
    }

    Ok(feature_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    /// Create a branch on the main worktree so feat_adopt can find it.
    fn create_branch(project_path: &Path, name: &str) {
        let main_worktree = paths::main_worktree(project_path);
        git::create_branch(&main_worktree, name).unwrap();
    }

    /// Helper to build FeatAdoptParams with common defaults for tests.
    fn default_adopt_params<'a>(
        project_root: &'a Path,
        projects_dir: &'a Path,
        name: &'a str,
        tmux_server: Option<&'a str>,
    ) -> FeatAdoptParams<'a> {
        FeatAdoptParams {
            project_root,
            projects_dir,
            name,
            name_override: None,
            context: None,
            from: None,
            workflow: None,
            tmux_server,
            home: None,
        }
    }

    #[test]
    fn feat_adopt_creates_state_file_with_wip_status() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.status, FeatureStatus::Wip);
    }

    #[test]
    fn feat_adopt_creates_worktree() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let worktree_path = project_path.join("login");
        assert!(worktree_path.exists());
        assert!(worktree_path.is_dir());
    }

    #[test]
    fn feat_adopt_creates_tmux_session() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        assert!(
            tmux::has_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap()
        );
    }

    #[test]
    fn feat_adopt_does_not_create_branch() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Branch exists before adopt
        let main_wt = paths::main_worktree(&project_path);
        assert!(git::branch_exists(&main_wt, "login").unwrap());

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        // Branch still exists (not a new one, same one)
        assert!(git::branch_exists(&main_wt, "login").unwrap());
    }

    #[test]
    fn feat_adopt_fails_when_branch_does_not_exist() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "nonexistent",
            server.name(),
        ));

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), PmError::BranchNotFound(_)));
    }

    #[test]
    fn feat_adopt_refuses_a_name_with_an_untriaged_summary() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project_no_tmux(dir.path());
        create_branch(&project_path, "login");
        let summary = paths::summary_path(&project_path, "login");
        std::fs::create_dir_all(summary.parent().unwrap()).unwrap();
        std::fs::write(&summary, "earlier notes").unwrap();

        let err = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap_err()
        .to_string();

        assert!(err.contains("earlier feature 'login'"), "{err}");
        assert!(!project_path.join("login").exists());
        assert!(!FeatureState::exists(
            &paths::features_dir(&project_path),
            "login"
        ));
        assert_eq!(std::fs::read_to_string(&summary).unwrap(), "earlier notes");
    }

    #[test]
    fn feat_adopt_fails_when_feature_already_exists() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();
        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ));

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            PmError::FeatureAlreadyExists(_)
        ));
    }

    #[test]
    fn feat_adopt_with_context_enqueues_message() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&FeatAdoptParams {
            context: Some("Adopt existing login branch"),
            workflow: Some("implement-and-review"),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        // No TASK.md is written any more.
        assert!(!project_path.join("login").join("TASK.md").exists());

        // The context is queued as a message in the resolved agent's inbox.
        let messages_dir = paths::messages_dir(&project_path);
        let summaries = crate::messages::list(&messages_dir, "login", "implementer", None).unwrap();
        assert_eq!(summaries.len(), 1);
        let msg = crate::messages::read_at(
            &messages_dir,
            "login",
            "implementer",
            &summaries[0].sender,
            summaries[0].index,
        )
        .unwrap()
        .unwrap();
        assert!(msg.body.contains("Adopt existing login branch"));
    }

    #[test]
    fn feat_adopt_refuses_a_team_whose_harness_cannot_run_it_and_creates_nothing() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");
        let pm_dir = paths::pm_dir(&project_path);
        let mut config = ProjectConfig::load(&pm_dir).unwrap();
        config
            .agents
            .harness
            .insert("reviewer".to_string(), "aider".to_string());
        config.save(&pm_dir).unwrap();

        let err = feat_adopt(&FeatAdoptParams {
            workflow: Some("implement-and-review"),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("1 of 2 team member(s) cannot run on their harness"),
            "{err}"
        );
        assert!(
            err.contains("\n  reviewer: unknown harness 'aider'"),
            "{err}"
        );

        assert!(!FeatureState::exists(
            &paths::features_dir(&project_path),
            "login"
        ));
        assert!(!project_path.join("login").exists());
        assert!(
            !tmux::has_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap()
        );
        // The adopted branch is the user's.
        assert!(git::branch_exists(&paths::main_worktree(&project_path), "login").unwrap());
    }

    #[test]
    fn feat_adopt_sets_timestamps() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");
        let before = Timestamp::now();

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert!(state.created >= before);
        assert!(state.last_active >= state.created);
    }

    #[test]
    fn feat_adopt_with_context_creates_claude_window() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&FeatAdoptParams {
            context: Some("Adopt existing login branch"),
            workflow: Some("implement-and-review"),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        // implement-and-review spawns the full team; the first takes the shell.
        let session = tmux::session_name(&project_name, "login");
        server.wait_for_window_gone(&session, "hook");
        assert_eq!(server.window_names(&session), ["implementer", "reviewer"]);
    }

    #[test]
    fn feat_adopt_without_a_team_keeps_its_shell_and_closes_the_hook_window() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ))
        .unwrap();

        let session = tmux::session_name(&project_name, "login");
        server.wait_for_window_gone(&session, "hook");
        assert_eq!(tmux::list_windows(server.name(), &session).unwrap(), 1);
    }

    #[test]
    fn feat_adopt_tmux_failure_cleans_up_but_preserves_branch() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Pre-create a tmux session to cause a conflict
        tmux::create_session(
            server.name(),
            &tmux::session_name(&project_name, "login"),
            dir.path(),
        )
        .unwrap();

        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ));
        assert!(result.is_err());

        // State file, worktree and our new tmux session should be rolled back...
        let features_dir = paths::features_dir(&project_path);
        assert!(!FeatureState::exists(&features_dir, "login"));
        assert!(!project_path.join("login").exists());

        // ...but the user-owned branch must NOT be deleted.
        let main_wt = paths::main_worktree(&project_path);
        assert!(
            git::branch_exists(&main_wt, "login").unwrap(),
            "feat_adopt rollback must preserve the user's branch"
        );
    }

    #[test]
    fn feat_adopt_worktree_failure_preserves_user_branch() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Pre-create the worktree path with a file inside so `git worktree add`
        // fails. This exercises rollback before the worktree has been created.
        std::fs::create_dir(project_path.join("login")).unwrap();
        std::fs::write(project_path.join("login").join("blocker.txt"), "").unwrap();

        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ));
        assert!(result.is_err());

        // State file should be cleaned up
        let features_dir = paths::features_dir(&project_path);
        assert!(!FeatureState::exists(&features_dir, "login"));

        // Branch must still exist — it's the user's branch
        let main_wt = paths::main_worktree(&project_path);
        assert!(git::branch_exists(&main_wt, "login").unwrap());
    }

    #[test]
    fn feat_adopt_with_from_migrates_claude_sessions() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Set up fake Claude session data keyed to some old path
        let claude_base = dir.path().join(".claude");
        let old_path = std::path::Path::new("/tmp/old-repo");
        let old_key = crate::testing::claude_key(old_path);
        let old_session_dir = claude_base.join("projects").join(&old_key);
        std::fs::create_dir_all(&old_session_dir).unwrap();
        std::fs::write(
            old_session_dir.join("session.jsonl"),
            format!("{{\"cwd\":\"{}\"}}\n", old_path.display()),
        )
        .unwrap();

        feat_adopt(&FeatAdoptParams {
            from: Some(old_path),
            home: Some(dir.path()),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        // New session dir should exist with updated path
        let worktree_path = project_path.join("login").canonicalize().unwrap();
        let new_key = crate::testing::claude_key(&worktree_path);
        let new_session_dir = claude_base.join("projects").join(&new_key);
        assert!(new_session_dir.exists());
        let content = std::fs::read_to_string(new_session_dir.join("session.jsonl")).unwrap();
        assert!(content.contains(&worktree_path.to_string_lossy().to_string()));
        assert!(!content.contains("/tmp/old-repo"));
    }

    #[test]
    fn feat_adopt_slash_branch_sanitizes_feature_name() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "ciaran/login");

        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "ciaran/login",
            server.name(),
        ))
        .unwrap();

        // Feature name should be sanitized
        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "ciaran-login").unwrap();
        assert_eq!(state.status, FeatureStatus::Wip);
        assert_eq!(state.branch, "ciaran/login");
        assert_eq!(state.worktree, "ciaran-login");

        // Worktree dir uses sanitized name
        assert!(project_path.join("ciaran-login").exists());

        // Tmux session uses sanitized name
        assert!(
            tmux::has_session(
                server.name(),
                &tmux::session_name(&project_name, "ciaran-login")
            )
            .unwrap()
        );
    }

    #[test]
    fn feat_adopt_with_name_override() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "ciaran/eval");

        feat_adopt(&FeatAdoptParams {
            name_override: Some("eval"),
            ..default_adopt_params(&project_path, &projects_dir, "ciaran/eval", server.name())
        })
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "eval").unwrap();
        assert_eq!(state.branch, "ciaran/eval");
        assert_eq!(state.worktree, "eval");
        assert!(project_path.join("eval").exists());
        assert!(
            tmux::has_session(server.name(), &tmux::session_name(&project_name, "eval")).unwrap()
        );
    }

    #[test]
    fn feat_adopt_with_from_handles_existing_worktree() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // A pre-existing checkout, named with a dot so its backup must keep
        // the whole name.
        let old_worktree = dir.path().canonicalize().unwrap().join("old-checkout.v2");
        let main_wt = paths::main_worktree(&project_path);
        git::add_worktree(&main_wt, &old_worktree, "login").unwrap();
        assert!(old_worktree.exists());

        // Set up fake Claude session data keyed to the old worktree path
        let claude_base = dir.path().join(".claude");
        let old_key = crate::testing::claude_key(&old_worktree);
        let old_session_dir = claude_base.join("projects").join(&old_key);
        std::fs::create_dir_all(&old_session_dir).unwrap();
        std::fs::write(
            old_session_dir.join("session.jsonl"),
            format!("{{\"cwd\":\"{}\"}}\n", old_worktree.display()),
        )
        .unwrap();

        // This should succeed despite the branch already having a worktree
        feat_adopt(&FeatAdoptParams {
            from: Some(old_worktree.as_path()),
            home: Some(dir.path()),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        // New worktree should exist
        let new_worktree = project_path.join("login");
        assert!(new_worktree.exists());

        // Old worktree should have been moved to a timestamped .bak
        assert!(!old_worktree.exists());
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("old-checkout.v2.bak.")
            })
            .collect();
        assert_eq!(backups.len(), 1, "expected exactly one timestamped backup");

        // Claude sessions should be migrated to the new path
        let new_worktree = new_worktree.canonicalize().unwrap();
        let new_key = crate::testing::claude_key(&new_worktree);
        let new_session_dir = claude_base.join("projects").join(&new_key);
        assert!(new_session_dir.exists());
        let content = std::fs::read_to_string(new_session_dir.join("session.jsonl")).unwrap();
        assert!(content.contains(&new_worktree.to_string_lossy().to_string()));

        // Feature state should be Wip
        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.status, FeatureStatus::Wip);
    }

    #[test]
    fn feat_adopt_fails_with_worktree_conflict_without_from() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Create an existing worktree for the branch
        let old_worktree = dir.path().canonicalize().unwrap().join("old-checkout");
        let main_wt = paths::main_worktree(&project_path);
        git::add_worktree(&main_wt, &old_worktree, "login").unwrap();

        // Without --from, should fail with WorktreeConflict
        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "login",
            server.name(),
        ));

        assert!(result.is_err());
        assert!(
            matches!(result.unwrap_err(), PmError::WorktreeConflict { .. }),
            "expected WorktreeConflict error"
        );
    }

    #[test]
    fn feat_adopt_rollback_preserves_backed_up_worktree() {
        // When --from is supplied and the branch already has a worktree,
        // feat_adopt renames the old worktree to .bak.<timestamp> *before*
        // entering the rollback closure. If a later step fails, the rollback
        // must clean up the new worktree but leave the .bak backup
        // untouched so the user can recover it manually.
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        // Pre-create an existing worktree for the branch (will be backed up).
        let old_worktree = dir.path().canonicalize().unwrap().join("old-checkout");
        let main_wt = paths::main_worktree(&project_path);
        git::add_worktree(&main_wt, &old_worktree, "login").unwrap();
        assert!(old_worktree.exists());

        // Force a failure in the rollback closure: pre-create a tmux session
        // with the name feat_adopt will try to use, so create_session fails.
        tmux::create_session(
            server.name(),
            &tmux::session_name(&project_name, "login"),
            dir.path(),
        )
        .unwrap();

        let result = feat_adopt(&FeatAdoptParams {
            from: Some(old_worktree.as_path()),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        });
        assert!(result.is_err());

        // State and the new worktree should be cleaned up.
        let features_dir = paths::features_dir(&project_path);
        assert!(!FeatureState::exists(&features_dir, "login"));
        assert!(!project_path.join("login").exists());

        // The user-owned branch must be preserved.
        assert!(git::branch_exists(&main_wt, "login").unwrap());

        // The .bak backup of the original worktree must NOT have been
        // restored or deleted — it should still be sitting on disk for the
        // user to recover.
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("old-checkout.bak.")
            })
            .collect();
        assert_eq!(
            backups.len(),
            1,
            "rollback should preserve the .bak backup for manual recovery"
        );
    }

    #[test]
    fn feat_adopt_blocked_by_feature_limit() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());

        // Set max_features = 1
        let pm_dir = paths::pm_dir(&project_path);
        let mut config = crate::state::project::ProjectConfig::load(&pm_dir).unwrap();
        config.project.max_features = Some(1);
        config.save(&pm_dir).unwrap();

        // Create first feature via feat_new to use up the limit
        create_branch(&project_path, "first");
        feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "first",
            server.name(),
        ))
        .unwrap();

        // Try to adopt a second branch — should be blocked
        create_branch(&project_path, "second");
        let result = feat_adopt(&default_adopt_params(
            &project_path,
            &projects_dir,
            "second",
            server.name(),
        ));
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, PmError::SafetyCheck(_)));
        assert!(err.to_string().contains("Feature limit reached"));
    }

    #[test]
    fn feat_adopt_context_without_workflow_defaults_to_solo() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&FeatAdoptParams {
            context: Some("do X"),
            workflow: None,
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.workflow.as_deref(), Some("solo"));

        // The brief is queued to solo's sole brief agent (the reserved
        // vanilla `plain` name).
        let messages_dir = paths::messages_dir(&project_path);
        let summaries = crate::messages::list(&messages_dir, "login", "plain", None).unwrap();
        assert_eq!(summaries.len(), 1);
    }

    #[test]
    fn feat_adopt_workflow_recorded_in_state() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) = server.setup_project(dir.path());
        create_branch(&project_path, "login");

        feat_adopt(&FeatAdoptParams {
            context: Some("Adopt existing login branch"),
            workflow: Some("implement-and-review"),
            ..default_adopt_params(&project_path, &projects_dir, "login", server.name())
        })
        .unwrap();

        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState::load(&features_dir, "login").unwrap();
        assert_eq!(state.workflow.as_deref(), Some("implement-and-review"));
    }
}
