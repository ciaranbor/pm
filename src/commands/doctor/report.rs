//! [`doctor`]'s report, and applying each fix under `--fix`.

use std::path::Path;

use super::warnings::{
    baseline_capability_warnings, global_config_warning, keychain_warning, registry_warnings,
    serve_warnings, tmux_warning, wake_warnings,
};
use super::{Depth, Fix, FixAction, diagnose};
use crate::commands::feat_delete::{self, CleanupParams};
use crate::commands::{agent_spawn, hooks_install};
use crate::error::Result;
use crate::git;
use crate::state::feature::FeatureState;
use crate::state::paths;
use crate::state::project::{ProjectConfig, ProjectEntry};
use crate::term::{Line, Role, Span, Text};

/// One line of a [`Report`], for one scope.
struct Entry {
    scope: String,
    outcome: Outcome,
}

/// What a scope's check, or one of its issues, came to.
enum Outcome {
    Ok,
    Issue(String),
    Fixed(String),
    FixFailed { error: String, issue: String },
    Skipped(String),
}

impl Entry {
    fn is_issue(&self) -> bool {
        !matches!(self.outcome, Outcome::Ok)
    }

    fn line(&self) -> Line {
        let mut spans = vec![
            Span::plain("  "),
            Role::Name.span(&self.scope),
            Span::plain(" — "),
        ];
        let (head, rest) = match &self.outcome {
            Outcome::Ok => (Role::Good.span("ok"), None),
            Outcome::Issue(issue) => (Role::Bad.span(issue), None),
            Outcome::Fixed(issue) => (Role::Good.span("fixed"), Some(issue)),
            Outcome::FixFailed { error, issue } => {
                (Role::Bad.span(format!("fix failed ({error})")), Some(issue))
            }
            Outcome::Skipped(issue) => (Role::Warn.span("skipped (ambiguous)"), Some(issue)),
        };
        spans.push(head);
        if let Some(rest) = rest {
            spans.push(Span::plain(format!(": {rest}")));
        }
        Line::from(spans)
    }
}

/// The outcome of a [`doctor`] run.
pub struct Report {
    feature_count: usize,
    entries: Vec<Entry>,
    fixed_count: usize,
    fix: bool,
    warnings: Vec<String>,
}

impl Report {
    /// Issues found, fixed ones included.
    pub fn issue_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_issue()).count()
    }

    /// One line per issue found, naming its scope and, under `--fix`, what
    /// became of it.
    pub fn issue_lines(&self) -> impl Iterator<Item = Line> {
        self.entries
            .iter()
            .filter(|e| e.is_issue())
            .map(Entry::line)
    }

    /// Project-independent warnings.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// [`Self::warnings`], one line each.
    pub fn warning_lines(&self) -> impl Iterator<Item = Line> {
        self.warnings.iter().map(|w| Line::from(Role::Warn.span(w)))
    }

    /// The full report: a summary line, a line per scope or issue, then the
    /// warnings.
    pub fn text(&self) -> Text {
        let mut summary = vec![Span::plain(format!(
            "Checked main and {} feature(s): ",
            self.feature_count
        ))];
        let total = self.issue_count();
        if total == 0 {
            summary.push(Role::Good.span("all healthy"));
        } else {
            summary.push(Role::Bad.span(format!("{total} issue(s) found")));
            if self.fix && self.fixed_count > 0 {
                summary.push(Span::plain(", "));
                summary.push(Role::Good.span(format!("{} fixed", self.fixed_count)));
            }
        }
        std::iter::once(Line::from(summary))
            .chain(self.entries.iter().map(Entry::line))
            .chain(self.warning_lines())
            .collect()
    }

    /// [`Self::text`] without formatting.
    pub fn lines(&self) -> Vec<String> {
        self.text().plain_lines()
    }
}

/// Run a health check on all features in the project.
///
/// Wraps [`diagnose`] with reporting and (optionally) auto-fix logic.
/// Runs at [`Depth::Full`], so PR drift is reported here.
///
/// With `fix == true`, auto-resolves clear-cut issues and skips ambiguous ones.
pub fn doctor(
    project_root: &Path,
    projects_dir: &Path,
    fix: bool,
    tmux_server: Option<&str>,
) -> Result<Report> {
    run(project_root, projects_dir, fix, tmux_server, Depth::Full)
}

/// [`doctor`] without fixes, at [`Depth::Quick`].
pub fn offline(
    project_root: &Path,
    projects_dir: &Path,
    tmux_server: Option<&str>,
) -> Result<Report> {
    run(project_root, projects_dir, false, tmux_server, Depth::Quick)
}

fn run(
    project_root: &Path,
    projects_dir: &Path,
    fix: bool,
    tmux_server: Option<&str>,
    depth: Depth,
) -> Result<Report> {
    let mut warnings = baseline_capability_warnings(project_root, depth.probe())?;
    warnings.extend(wake_warnings(project_root, depth.probe())?);
    warnings.extend(tmux_warning(tmux_server));
    warnings.extend(global_config_warning());
    warnings.extend(registry_warnings(projects_dir)?);
    warnings.extend(serve_warnings(depth));
    warnings.extend(keychain_warning(depth));
    warnings.extend(super::install::install_warnings(depth));

    let findings = diagnose(project_root, projects_dir, tmux_server, depth)?;
    let feature_count = FeatureState::list(&paths::features_dir(project_root))?.len();

    let pm_dir = paths::pm_dir(project_root);
    let config = ProjectConfig::load(&pm_dir)?;
    let project_name = &config.project.name;

    let mut entries = Vec::new();
    let mut fixed_count = 0;
    let mut outcomes = Vec::new();

    for finding in &findings {
        if finding.issues.is_empty() {
            entries.push(Entry {
                scope: finding.scope.clone(),
                outcome: Outcome::Ok,
            });
            continue;
        }

        for issue in &finding.issues {
            let outcome = match &issue.fix {
                Fix::Auto(action) if fix => {
                    match applied(&mut outcomes, &finding.scope, action, || {
                        apply_fix(
                            action,
                            project_root,
                            projects_dir,
                            &finding.scope,
                            project_name,
                            tmux_server,
                        )
                    }) {
                        Ok(notes) => {
                            fixed_count += 1;
                            Outcome::Fixed(format!(
                                "{}{}",
                                issue.message,
                                agent_spawn::notes_suffix(&notes)
                            ))
                        }
                        Err(error) => Outcome::FixFailed {
                            error,
                            issue: issue.message.clone(),
                        },
                    }
                }
                Fix::Skip if fix => Outcome::Skipped(issue.message.clone()),
                _ => Outcome::Issue(issue.message.clone()),
            };
            entries.push(Entry {
                scope: finding.scope.clone(),
                outcome,
            });
        }
    }

    Ok(Report {
        feature_count,
        entries,
        fixed_count,
        fix,
        warnings,
    })
}

/// Each fix applied so far: its scope, action and what it came to.
type Outcomes<'a> = Vec<(
    &'a str,
    &'a FixAction,
    std::result::Result<Vec<String>, String>,
)>;

/// What applying `action` to `scope` came to: applied now, or, when an
/// earlier finding asked for the same fix, what it came to then — one
/// hooks install fixes every finding about the hooks.
fn applied<'a>(
    outcomes: &mut Outcomes<'a>,
    scope: &'a str,
    action: &'a FixAction,
    apply: impl FnOnce() -> Result<Vec<String>>,
) -> std::result::Result<Vec<String>, String> {
    if let Some((_, _, outcome)) = outcomes
        .iter()
        .find(|(s, a, _)| *s == scope && *a == action)
    {
        return outcome.clone();
    }
    let outcome = apply().map_err(|e| e.to_string());
    outcomes.push((scope, action, outcome.clone()));
    outcome
}

/// Apply a single fix action. Returns the notes a respawn, a recreated
/// session, a cleanup or a recreated worktree produced; empty for every
/// other action.
fn apply_fix(
    action: &FixAction,
    project_root: &Path,
    projects_dir: &Path,
    name: &str,
    project_name: &str,
    tmux_server: Option<&str>,
) -> Result<Vec<String>> {
    let features_dir = &paths::features_dir(project_root);
    let main_repo = &paths::main_worktree(project_root);
    match action {
        FixAction::RemoveState => {
            FeatureState::delete(features_dir, name)?;
        }
        FixAction::CleanupInitializing {
            worktree,
            branch,
            base_scope,
        } => {
            let worktree_path = project_root.join(worktree);
            return feat_delete::cleanup_feature(&CleanupParams {
                repo: main_repo,
                worktree_path: &worktree_path,
                branch,
                features_dir,
                name,
                project_name,
                force_worktree: true,
                worktree_created: false,
                tmux_server,
                kill_session: true,
                delete_branch: true,
                best_effort: false,
                base_scope,
                ending: None,
            });
        }
        FixAction::RecreateTmuxSession { worktree_path } => {
            return crate::commands::open::recreate_session(
                project_root,
                project_name,
                name,
                worktree_path,
                tmux_server,
                &mut Vec::new(),
            );
        }
        FixAction::UpdateStatus { new_status } => {
            FeatureState::update(features_dir, name, |state| {
                state.status = *new_status;
                Ok(())
            })?;
        }
        FixAction::RecreateWorktree {
            worktree_path,
            branch,
        } => {
            git::add_worktree(main_repo, worktree_path, branch)?;
            return Ok(
                crate::commands::seed::fill_worktree(project_root, worktree_path, name).lines(),
            );
        }
        FixAction::InstallStopHook => {
            hooks_install::install()?;
        }
        FixAction::TrustHooks => {
            hooks_install::trust_in(&paths::home_dir()?, true)?;
        }
        FixAction::RecordMainBranch { branch } => {
            let mut entry = ProjectEntry::load(projects_dir, project_name)?;
            entry.main_branch = branch.clone();
            entry.save(projects_dir, project_name)?;
        }
        FixAction::InstallGlobalAssets => {
            crate::commands::skills::install_global()?;
        }
        FixAction::RespawnAgent { agent_name } => {
            let (_, _, notes) =
                agent_spawn::agent_spawn(project_root, name, agent_name, None, None, tmux_server)?;
            return Ok(notes);
        }
        FixAction::TrustWorktree { harness, path } => {
            harness.trust_worktree(&paths::home_dir()?, path)?;
        }
        FixAction::PullFeatureAssets => {
            crate::commands::seed::pull(project_root, name, false)?;
        }
        FixAction::ExcludePmFiles => {
            crate::commands::repo_exclude::sync(project_root)?;
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::feature::{FeatureState, FeatureStatus};
    use crate::testing::TestServer;
    use crate::tmux;
    use tempfile::tempdir;

    #[test]
    fn fix_recreates_missing_tmux_session_with_only_its_agent_windows() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) =
            server.setup_project_with_feature(dir.path(), "login");
        let session_name = tmux::session_name(&project_name, "login");
        let mut registry = crate::state::agent::AgentRegistry::default();
        for agent in ["implementer", "reviewer"] {
            registry.register(agent, crate::testing::agent_entry(agent));
        }
        registry
            .save(&paths::agents_dir(&project_path), "login")
            .unwrap();

        tmux::kill_session(server.name(), &session_name).unwrap();
        assert!(!tmux::has_session(server.name(), &session_name).unwrap());

        let lines = doctor(&project_path, &projects_dir, true, server.name())
            .unwrap()
            .lines();
        assert!(
            lines.contains(&format!(
                "  login — fixed: tmux session '{session_name}' missing"
            )),
            "got: {lines:?}"
        );
        server.wait_for_window_gone(&session_name, "hook");
        let mut windows = server.window_names(&session_name);
        windows.sort();
        assert_eq!(windows, ["implementer", "reviewer"]);
    }

    #[test]
    fn a_tmux_out_of_reach_is_warned_of_not_reported_as_missing_sessions() {
        let dir = tempdir().unwrap();
        let server = TestServer::own("doctor-unreachable");
        let (project_path, projects_dir, _) =
            server.setup_project_with_feature(dir.path(), "login");
        let blocked = server.block_socket();

        let report = offline(&project_path, &projects_dir, server.name()).unwrap();
        drop(blocked);

        assert_eq!(report.issue_count(), 0, "{:?}", report.lines());
        assert!(
            report.warnings.iter().any(|w| w.contains("not checked")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn fix_cleans_up_stuck_initializing() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) =
            server.setup_project_with_feature(dir.path(), "login");

        let features_dir = paths::features_dir(&project_path);
        let mut state = FeatureState::load(&features_dir, "login").unwrap();
        state.status = FeatureStatus::Initializing;
        state.save(&features_dir, "login").unwrap();

        let lines = doctor(&project_path, &projects_dir, true, server.name())
            .unwrap()
            .lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("fixed") && l.contains("initializing")),
            "got: {lines:?}"
        );
        // State file should be removed
        assert!(!FeatureState::exists(&features_dir, "login"));
        // Worktree directory should be removed
        assert!(!project_path.join("login").exists());
        // Branch should be removed
        let main_repo = paths::main_worktree(&project_path);
        assert!(!git::branch_exists(&main_repo, "login").unwrap());
        // Tmux session should be removed
        assert!(
            !tmux::has_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap()
        );
    }

    #[test]
    fn fix_removes_orphaned_state() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) =
            server.setup_project_with_feature(dir.path(), "login");

        // Remove worktree, branch, and tmux session — leaving only the state file
        let main_repo = paths::main_worktree(&project_path);
        git::remove_worktree_force(&main_repo, &project_path.join("login")).unwrap();
        git::delete_branch(&main_repo, "login").unwrap();
        tmux::kill_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap();

        let features_dir = paths::features_dir(&project_path);
        assert!(FeatureState::exists(&features_dir, "login"));

        let lines = doctor(&project_path, &projects_dir, true, server.name())
            .unwrap()
            .lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("fixed") && l.contains("orphaned")),
            "got: {lines:?}"
        );
        assert!(!FeatureState::exists(&features_dir, "login"));
    }

    #[test]
    fn fix_recreates_missing_worktree() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) =
            server.setup_project_with_feature(dir.path(), "login");

        // Remove worktree directory — branch still exists, so doctor can recreate
        let main_repo = paths::main_worktree(&project_path);
        git::remove_worktree_force(&main_repo, &project_path.join("login")).unwrap();
        assert!(!project_path.join("login").exists());
        // What `feat new` would have filled the worktree with.
        std::fs::write(main_repo.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(main_repo.join(".env"), "SECRET=1").unwrap();
        std::fs::write(main_repo.join(".worktreeinclude"), ".env\n").unwrap();
        let skill = ".agents/skills/howto/SKILL.md";
        std::fs::create_dir_all(main_repo.join(skill).parent().unwrap()).unwrap();
        std::fs::write(main_repo.join(skill), "howto").unwrap();

        let lines = doctor(&project_path, &projects_dir, true, server.name())
            .unwrap()
            .lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("fixed") && l.contains("worktree directory missing")),
            "got: {lines:?}"
        );
        let login = project_path.join("login");
        assert_eq!(
            std::fs::read_to_string(login.join(".env")).unwrap(),
            "SECRET=1"
        );
        assert!(login.join(skill).exists());
        assert!(login.join(".claude/skills/howto/SKILL.md").exists());
    }

    #[test]
    fn fix_summary_shows_fixed_count() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, project_name) =
            server.setup_project_with_feature(dir.path(), "login");

        tmux::kill_session(server.name(), &tmux::session_name(&project_name, "login")).unwrap();

        let lines = doctor(&project_path, &projects_dir, true, server.name())
            .unwrap()
            .lines();
        assert!(
            lines[0].contains("fixed"),
            "summary should mention fixed count, got: {:?}",
            lines[0]
        );
    }
}
