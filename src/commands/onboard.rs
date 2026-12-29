//! `pm onboard`: set up this machine's home project and start its
//! supervisor with a brief to onboard the user.
//!
//! Home is an ordinary registered project at `$XDG_DATA_HOME/pm/home`,
//! whose empty `main/` repo belongs to no project's code. It shadows the
//! `orchestrator` workflow with a team of [`SUPERVISOR`], so its main scope
//! runs the supervisor, and everything that follows main's orchestrator
//! ([`scope::orchestrator_definition`]) follows it. The global config's
//! `home` key names it on this machine; only the snapshot's `home` flag and
//! this command read it.
//!
//! Home's project tier also holds [`SKILL_NAME`], the supervisor's command
//! guide. It is never a bundled item: the global tier is listed in every
//! agent's context on every harness, while home's `main/` is a repo only the
//! supervisor runs in. pm owns that one custom and rewrites it whenever it
//! differs, at `pm onboard` and at `pm update`, so a user edit there does not
//! last.
//!
//! Every step is idempotent, so a rerun finishes a setup cut short and
//! otherwise only opens home. A home `pm delete` left on disk is taken back
//! ([`Found::Leftover`]): its `.pm/` is rebuilt around the `main/` it keeps,
//! so customs and harness settings there survive, and its supervisor starts
//! afresh with [`BRIEF`]. The shadow is written before anything is
//! spawned in home, since `pm init`'s spawn would launch bundled `main`.

use std::path::{Path, PathBuf};

use crate::commands::config::{self, Files, Tier};
use crate::commands::skills::{self, GlobalStore};
use crate::commands::{feat_common, harness_check, hooks_install, init};
use crate::error::{PmError, Result};
use crate::fs_utils;
use crate::harness::{Harness, HookTrustStatus, Probe};
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::dirs::Dirs;
use crate::state::paths;
use crate::state::project::{GlobalConfig, ProjectEntry};
use crate::state::scope;

/// The home project's registered name.
pub const HOME_NAME: &str = "home";

/// The definition home's main scope runs.
pub const SUPERVISOR: &str = "supervisor";

/// The supervisor's first message, queued as a `feat new` brief is: from
/// pm, with no one to reply to.
pub const BRIEF: &str = "The user just ran `pm onboard` on this machine. Onboard them: ask \
what they want set up, then walk them through it one step at a time.";

/// The skill only home's supervisor lists: which pm command fits which
/// administrative case.
pub const SKILL_NAME: &str = "pm-admin";

const SKILL: &str = include_str!("../../bundled/home/skills/pm-admin/SKILL.md");

const SHADOW_DESCRIPTION: &str =
    "This machine's home: the supervisor, working for the user across every project";

const SHADOW_WORKFLOW: &str = "# orchestrator\n\nThis machine's home project. Its main \
scope runs the supervisor, which works for the user across every project.\n\n## any agent\n\n\
Report to the user in your own session.\n";

/// Where home lives under `dirs`.
pub fn home_root(dirs: &Dirs) -> PathBuf {
    dirs.data.join(HOME_NAME)
}

/// Whether the project `name` at `root` is this machine's home: the one the
/// global config's `home` names, where `pm onboard` puts it. A project that
/// took the name after home was deleted is not.
pub fn is_home(config: &GlobalConfig, name: &str, root: &Path) -> bool {
    config.home.as_deref() == Some(name)
        && paths::global_dirs().is_ok_and(|dirs| root == home_root(&dirs))
}

/// Where home stands on this machine, as [`find`] judges it.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// Registered and here, at this root.
    Here(PathBuf),
    /// Not registered, but a home `pm delete` left on disk: [`adopt`] takes
    /// it back.
    Leftover,
    /// Nothing at its root: [`create`] makes a new one.
    Absent,
}

/// Where home stands. A registered home that isn't here, but whose state a
/// remote holds, is an error: `pm restore` brings it back with that state,
/// where a new one would not. So is one registered at another root, whose
/// name a new home could not take, and anything at `root` when home is not
/// here and that is not a [`Found::Leftover`]. Each is refused before
/// onboard asks the user anything.
pub fn find(projects_dir: &Path, root: &Path) -> Result<Found> {
    match ProjectEntry::load(projects_dir, HOME_NAME) {
        Ok(entry) if entry.presence().is_here() => {
            let registered = entry.root_path();
            if registered != root {
                return Err(PmError::Onboard(format!(
                    "a project named '{HOME_NAME}' is already registered at {}; home needs \
                     that name, at {}",
                    registered.display(),
                    root.display()
                )));
            }
            return Ok(Found::Here(registered));
        }
        Ok(entry) if entry.state_remote.is_some() => {
            return Err(PmError::Onboard(format!(
                "home is registered but not on this machine; `pm restore --project \
                 {HOME_NAME}` brings it back with its state, then run `pm onboard` again"
            )));
        }
        Ok(entry) if entry.root_path() != root => {
            return Err(PmError::Onboard(format!(
                "a project named '{HOME_NAME}' is registered at {}, which is not on this \
                 machine; home needs that name, at {}: `pm delete --project {HOME_NAME}` \
                 frees it",
                entry.root_path().display(),
                root.display()
            )));
        }
        Ok(_) | Err(PmError::ProjectNotFound(_)) => {}
        Err(e) => return Err(e),
    }
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return Ok(Found::Absent);
    };
    if meta.is_dir() && is_leftover(root) {
        return Ok(Found::Leftover);
    }
    Err(PmError::Onboard(format!(
        "{} is in the way of a new home and isn't one pm left behind; remove it, then run \
         `pm onboard` again",
        root.display()
    )))
}

/// Whether the directory `root` holds a home whose `.pm/` is gone: a real
/// `main/` repo with home's [`SKILL_NAME`] skill, which onboard writes on
/// every run and no other project holds.
fn is_leftover(root: &Path) -> bool {
    let main = paths::main_worktree(root);
    std::fs::symlink_metadata(paths::pm_dir(root)).is_err()
        && std::fs::symlink_metadata(&main).is_ok_and(|m| m.is_dir())
        && crate::git::is_git_repo(&main)
        && skill_path(root).is_file()
}

/// Install what `pm init` would — pm's hooks and the global asset tier —
/// so [`readiness`] judges the harnesses as home's spawn will find them.
pub fn install(global: &GlobalStore) -> Result<()> {
    hooks_install::install_quietly(&global.home)?;
    skills::install_global_in(global)?;
    Ok(())
}

/// The harnesses to ask the user to let pm trust its hooks in, as
/// installed under `user_home`.
pub fn hook_trust_offers(global: &GlobalConfig, user_home: &Path) -> Result<Vec<Harness>> {
    let mut offers = Vec::new();
    for &harness in Harness::SUPPORTED {
        if harness.hook_trust_consent_key().is_none()
            || harness.hook_trust_consent(&global.harness).is_some()
            || harness
                .unusable_reason(&global.harness, Probe::Cached)
                .is_some()
        {
            continue;
        }
        let Some(root) = hooks_install::user_hooks_root(harness, user_home)? else {
            continue;
        };
        let trust = harness.hook_trust(user_home, Probe::Fresh);
        let all_trusted = hooks_install::pm_hook_positions(harness, &root)
            .into_iter()
            .all(|(event, entry, hook)| {
                trust.status(event, entry, hook) == HookTrustStatus::Trusted
            });
        if !all_trusted {
            offers.push(harness);
        }
    }
    Ok(offers)
}

/// Record the user's answer to pm trusting its hooks in `harness`, so they
/// are asked once, then on yes trust them; returns what to print.
pub fn answer_hook_trust(
    config_dir: &Path,
    harness: Harness,
    consent: bool,
    user_home: &Path,
) -> Result<Vec<String>> {
    let Some(key) = harness.hook_trust_consent_key() else {
        return Ok(Vec::new());
    };
    config::set(
        &global_files(config_dir),
        Tier::Global,
        key,
        &consent.to_string(),
    )?;
    let mut lines = vec![format!("Saved {key} = {consent}")];
    if consent {
        lines.extend(hooks_install::trust_in(user_home, true)?);
    }
    Ok(lines)
}

/// What stands between the supervisor and a working session on one harness.
pub struct Readiness {
    pub harness: Harness,
    /// Empty when it is ready.
    pub problems: Vec<String>,
}

/// Each supported harness's [`Readiness`] to run the supervisor, judged as
/// a spawn would under `global` plus a supervisor row naming it.
pub fn readiness(global: &GlobalConfig, root: &Path, user_home: &Path) -> Result<Vec<Readiness>> {
    let worktree = paths::main_worktree(root);
    Harness::SUPPORTED
        .iter()
        .map(|&harness| {
            let mut problems =
                harness_check::problems_on(harness, SUPERVISOR, global, &worktree, user_home)?;
            if problems.is_empty() && harness.logged_in() == Some(false) {
                problems.push(not_logged_in(harness, global));
            }
            Ok(Readiness { harness, problems })
        })
        .collect()
}

fn not_logged_in(harness: Harness, global: &GlobalConfig) -> String {
    let mut problem = format!(
        "not logged in: {}",
        harness.credentials_step(&global.harness)
    );
    if cfg!(target_os = "macos") && harness.reads_keychain() {
        problem.push_str(&format!(
            "; if you are, unlock the login keychain (`{}`)",
            crate::keychain::UNLOCK
        ));
    }
    problem
}

/// The harness to offer first: `configured` when it is ready, else the
/// first ready one.
pub fn default_choice(statuses: &[Readiness], configured: Option<Harness>) -> Option<Harness> {
    let ready = |h: &Harness| {
        statuses
            .iter()
            .any(|s| s.harness == *h && s.problems.is_empty())
    };
    configured.filter(ready).or_else(|| {
        statuses
            .iter()
            .find(|s| s.problems.is_empty())
            .map(|s| s.harness)
    })
}

/// Record `harness` as the supervisor's, globally; returns what to print.
pub fn set_harness(config_dir: &Path, harness: Harness) -> Result<Vec<String>> {
    config::set(
        &global_files(config_dir),
        Tier::Global,
        &format!("agents.harness.{SUPERVISOR}"),
        &harness.to_string(),
    )
}

/// Create home at `root` without spawning anything in it.
pub fn create(
    root: &Path,
    projects_dir: &Path,
    global: &GlobalStore,
    tmux_server: Option<&str>,
) -> Result<()> {
    init::init_in(
        root,
        Some(HOME_NAME),
        projects_dir,
        global,
        None,
        tmux_server,
    )?;
    Ok(())
}

/// Register the [`Found::Leftover`] home at `root` again, keeping what its
/// `main/` holds, without spawning anything in it.
pub fn adopt(
    root: &Path,
    projects_dir: &Path,
    global: &GlobalStore,
    tmux_server: Option<&str>,
) -> Result<()> {
    init::adopt_in(root, HOME_NAME, projects_dir, global, tmux_server)
}

/// Shadow home's `orchestrator` workflow with the supervisor's team, unless
/// a shadow is already there.
pub fn write_shadow(root: &Path) -> Result<()> {
    let dir = paths::workflows_dir(root).join(scope::MAIN_WORKFLOW);
    if dir.join("config.toml").exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("workflow.md"), SHADOW_WORKFLOW)?;
    std::fs::write(
        dir.join("config.toml"),
        format!("description = \"{SHADOW_DESCRIPTION}\"\nagents = [\"{SUPERVISOR}\"]\n"),
    )?;
    Ok(())
}

/// Bring home's [`SKILL_NAME`] skill up to date in its canonical store,
/// without projecting it. Returns what changed (`Would …` in `dry_run`,
/// which writes nothing), `None` when it is current.
pub fn write_skill(root: &Path, dry_run: bool) -> Result<Option<String>> {
    let path = skill_path(root);
    if std::fs::read_to_string(&path).is_ok_and(|s| s == SKILL) {
        return Ok(None);
    }
    if dry_run {
        return Ok(Some(format!("Would write home's {SKILL_NAME} skill")));
    }
    fs_utils::write_atomic(&path, SKILL.as_bytes())?;
    Ok(Some(format!("Wrote home's {SKILL_NAME} skill")))
}

/// [`write_skill`], then project home's store so each harness reads it.
pub fn install_skill(root: &Path) -> Result<()> {
    write_skill(root, false)?;
    skills::project_assets(root, false)?;
    Ok(())
}

fn skill_path(root: &Path) -> PathBuf {
    paths::main_worktree(root)
        .join(skills::CANONICAL_DIR)
        .join("skills")
        .join(SKILL_NAME)
        .join("SKILL.md")
}

/// Name home in the global config, unless it already does.
pub fn mark(config_dir: &Path) -> Result<()> {
    if GlobalConfig::load(config_dir)?.home.as_deref() == Some(HOME_NAME) {
        return Ok(());
    }
    config::set(&global_files(config_dir), Tier::Global, "home", HOME_NAME)?;
    Ok(())
}

/// Start home's supervisor unless it is running: a first spawn gets
/// [`BRIEF`], and a stopped one resumes its conversation. Returns what to
/// print, `None` when it was already running.
pub fn spawn_supervisor(root: &Path, tmux_server: Option<&str>) -> Result<Option<String>> {
    let registry = AgentRegistry::load(&paths::agents_dir(root), scope::MAIN)?;
    let name = scope::orchestrator(root);
    match registry.get(&name) {
        Some(entry) if entry.active => return Ok(None),
        Some(_) => {}
        None => queue_brief(root, name)?,
    }
    init::spawn_main(root, tmux_server).map(Some)
}

/// Queue [`BRIEF`] for `name` unless its inbox already holds a message: a
/// spawn that failed leaves the brief queued and nothing registered, so a
/// rerun reaches here again.
fn queue_brief(root: &Path, name: String) -> Result<()> {
    if messages::unread_count(&paths::messages_dir(root), scope::MAIN, &name) == 0 {
        feat_common::enqueue_initial_context(root, scope::MAIN, &[name], BRIEF)?;
    }
    Ok(())
}

fn global_files(config_dir: &Path) -> Files {
    Files {
        project_root: None,
        global_dir: config_dir.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestServer, project_entry};
    use tempfile::tempdir;

    fn status(harness: Harness, problems: &[&str]) -> Readiness {
        Readiness {
            harness,
            problems: problems.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn default_choice_keeps_a_ready_configured_harness_else_takes_the_first_ready() {
        let statuses = [
            status(Harness::ClaudeCode, &["not logged in"]),
            status(Harness::Codex, &[]),
            status(Harness::OpenCode, &[]),
        ];
        assert_eq!(default_choice(&statuses, None), Some(Harness::Codex));
        assert_eq!(
            default_choice(&statuses, Some(Harness::OpenCode)),
            Some(Harness::OpenCode)
        );
        assert_eq!(
            default_choice(&statuses, Some(Harness::ClaudeCode)),
            Some(Harness::Codex)
        );
        assert_eq!(
            default_choice(&[status(Harness::Codex, &["x"])], None),
            None
        );
    }

    #[test]
    fn not_logged_in_says_to_unlock_the_keychain_only_for_a_keychain_reader_on_macos() {
        let global = GlobalConfig::default();
        let says_unlock = |h| not_logged_in(h, &global).contains(crate::keychain::UNLOCK);
        assert_eq!(says_unlock(Harness::ClaudeCode), cfg!(target_os = "macos"));
        assert!(!says_unlock(Harness::OpenCode));
    }

    #[test]
    fn hook_trust_is_offered_until_codex_trusts_pms_hooks_or_the_user_answers() {
        let dir = tempdir().unwrap();
        let home = dir.path().join("home");
        let mut global = GlobalConfig::default();
        assert!(hook_trust_offers(&global, &home).unwrap().is_empty());

        hooks_install::install_in(&home, false).unwrap();
        assert_eq!(hook_trust_offers(&global, &home).unwrap(), [Harness::Codex]);

        let config_dir = dir.path().join("config");
        answer_hook_trust(&config_dir, Harness::Codex, false, &home).unwrap();
        let answered = GlobalConfig::load(&config_dir).unwrap();
        assert_eq!(answered.harness.codex.trust_pm_hooks, Some(false));
        assert!(hook_trust_offers(&answered, &home).unwrap().is_empty());

        global.harness.codex.trust_pm_hooks = None;
        hooks_install::test_support::trust_codex_hooks(&home);
        assert!(hook_trust_offers(&global, &home).unwrap().is_empty());
    }

    #[test]
    fn a_rerun_after_a_failed_spawn_queues_no_second_brief() {
        let dir = tempdir().unwrap();
        queue_brief(dir.path(), SUPERVISOR.into()).unwrap();
        queue_brief(dir.path(), SUPERVISOR.into()).unwrap();
        let messages = paths::messages_dir(dir.path());
        assert_eq!(
            messages::unread_count(&messages, scope::MAIN, SUPERVISOR),
            1
        );
    }

    #[test]
    fn only_the_named_project_at_homes_root_is_home() {
        let config = GlobalConfig {
            home: Some(HOME_NAME.into()),
            ..Default::default()
        };
        let root = home_root(&paths::global_dirs().unwrap());
        assert!(is_home(&config, HOME_NAME, &root));
        assert!(!is_home(&config, HOME_NAME, Path::new("/elsewhere/home")));
        assert!(!is_home(&config, "app", &root));
        assert!(!is_home(&GlobalConfig::default(), HOME_NAME, &root));
    }

    #[test]
    fn find_refuses_what_a_new_home_cannot_replace() {
        let dir = tempdir().unwrap();
        let projects_dir = dir.path().join("projects");
        let root = dir.path().join("data/pm/home");
        assert_eq!(find(&projects_dir, &root).unwrap(), Found::Absent);
        std::fs::create_dir_all(paths::main_worktree(&root)).unwrap();
        assert!(matches!(
            find(&projects_dir, &root),
            Err(PmError::Onboard(m)) if m.contains("in the way")
        ));
        std::fs::remove_dir_all(&root).unwrap();

        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(paths::main_worktree(&elsewhere)).unwrap();
        let mut entry = project_entry(&elsewhere);
        entry.save(&projects_dir, HOME_NAME).unwrap();
        assert!(matches!(
            find(&projects_dir, &root),
            Err(PmError::Onboard(m)) if m.contains("already registered")
        ));
        std::fs::remove_dir_all(&elsewhere).unwrap();
        assert!(matches!(
            find(&projects_dir, &root),
            Err(PmError::Onboard(m)) if m.contains("not on this machine")
        ));

        entry.root = root.display().to_string();
        entry.save(&projects_dir, HOME_NAME).unwrap();
        assert_eq!(find(&projects_dir, &root).unwrap(), Found::Absent);
        entry.state_remote = Some("git@host:home-state.git".into());
        entry.save(&projects_dir, HOME_NAME).unwrap();
        assert!(matches!(
            find(&projects_dir, &root),
            Err(PmError::Onboard(m)) if m.contains("pm restore --project home")
        ));

        std::fs::create_dir_all(paths::main_worktree(&root)).unwrap();
        assert_eq!(find(&projects_dir, &root).unwrap(), Found::Here(root));
    }

    #[test]
    fn find_takes_back_only_a_home_whose_state_is_gone() {
        let dir = tempdir().unwrap();
        let projects_dir = dir.path().join("projects");
        let root = dir.path().join("home");
        let main = paths::main_worktree(&root);
        let in_the_way = |root: &Path| {
            matches!(
                find(&projects_dir, root),
                Err(PmError::Onboard(m)) if m.contains("in the way")
            )
        };

        crate::git::init_repo(&main).unwrap();
        assert!(in_the_way(&root));
        write_skill(&root, false).unwrap();
        assert_eq!(find(&projects_dir, &root).unwrap(), Found::Leftover);

        let linked_root = dir.path().join("linked-root");
        std::os::unix::fs::symlink(&root, &linked_root).unwrap();
        assert!(in_the_way(&linked_root));

        let linked_main = dir.path().join("linked-main");
        std::fs::create_dir_all(&linked_main).unwrap();
        std::os::unix::fs::symlink(&main, paths::main_worktree(&linked_main)).unwrap();
        assert!(in_the_way(&linked_main));

        let pm_dir = paths::pm_dir(&root);
        std::fs::create_dir_all(&pm_dir).unwrap();
        std::fs::write(pm_dir.join("notes.md"), "").unwrap();
        assert!(in_the_way(&root));
    }

    #[test]
    fn a_deleted_home_is_taken_back_with_what_its_main_holds() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let root = dir.path().join("pm/home");
        let projects_dir = dir.path().join("projects");
        let global = GlobalStore::resolve().unwrap();
        // Scoped, so the test server's cleanup finds its session.
        let name = server.scope(HOME_NAME);
        init::init_in(
            &root,
            Some(&name),
            &projects_dir,
            &global,
            None,
            server.name(),
        )
        .unwrap();
        write_shadow(&root).unwrap();
        install_skill(&root).unwrap();

        let main = paths::main_worktree(&root);
        let custom = main.join(".agents/agents/mine.md");
        std::fs::create_dir_all(custom.parent().unwrap()).unwrap();
        std::fs::write(&custom, "mine").unwrap();
        std::fs::write(main.join("kept.txt"), "kept").unwrap();
        crate::git::stage_file(&main, "kept.txt").unwrap();
        crate::git::commit(&main, "keep me").unwrap();
        let head = crate::git::branch_commit(&main, "main").unwrap();

        crate::commands::delete::delete(
            &root,
            &projects_dir,
            false,
            std::time::Duration::from_secs(5),
            server.name(),
            |_| Ok(true),
        )
        .unwrap();
        assert_eq!(find(&projects_dir, &root).unwrap(), Found::Leftover);

        init::adopt_in(&root, &name, &projects_dir, &global, server.name()).unwrap();
        let entry = ProjectEntry::load(&projects_dir, &name).unwrap();
        assert_eq!(entry.root_path(), root);
        assert_eq!(entry.main_branch, "main");
        assert!(paths::pm_dir(&root).join("config.toml").is_file());
        assert_eq!(std::fs::read_to_string(&custom).unwrap(), "mine");
        assert_eq!(crate::git::branch_commit(&main, "main").unwrap(), head);

        write_shadow(&root).unwrap();
        spawn_supervisor(&root, server.name()).unwrap().unwrap();
        let briefs = messages::check(&paths::messages_dir(&root), scope::MAIN, SUPERVISOR).unwrap();
        assert_eq!(briefs.len(), 1);
    }

    #[test]
    fn install_skill_writes_homes_skill_and_projects_it_for_claude_code() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(paths::main_worktree(root)).unwrap();
        let canonical = skill_path(root);
        let projected = paths::main_worktree(root)
            .join(".claude/skills")
            .join(SKILL_NAME)
            .join("SKILL.md");

        install_skill(root).unwrap();
        assert_eq!(std::fs::read_to_string(&canonical).unwrap(), SKILL);
        assert_eq!(std::fs::read_to_string(&projected).unwrap(), SKILL);
        assert_eq!(write_skill(root, true).unwrap(), None);

        std::fs::write(&canonical, "stale").unwrap();
        assert!(write_skill(root, true).unwrap().is_some());
        assert_eq!(std::fs::read_to_string(&canonical).unwrap(), "stale");
        install_skill(root).unwrap();
        assert_eq!(std::fs::read_to_string(&canonical).unwrap(), SKILL);
        assert_eq!(std::fs::read_to_string(&projected).unwrap(), SKILL);
    }

    #[test]
    fn home_runs_the_supervisor_as_its_orchestrator_with_the_brief() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let root = dir.path().join("pm/home");
        // Scoped, so the test server's cleanup finds its session.
        let name = server.scope(HOME_NAME);
        init::init_in(
            &root,
            Some(&name),
            &dir.path().join("projects"),
            &GlobalStore::resolve().unwrap(),
            None,
            server.name(),
        )
        .unwrap();
        write_shadow(&root).unwrap();
        write_shadow(&root).unwrap();
        assert_eq!(scope::orchestrator_definition(&root), SUPERVISOR);

        spawn_supervisor(&root, server.name()).unwrap().unwrap();
        let registry = AgentRegistry::load(&paths::agents_dir(&root), scope::MAIN).unwrap();
        assert!(registry.get(SUPERVISOR).is_some_and(|e| e.active));
        assert!(registry.get(scope::DEFAULT_ORCHESTRATOR).is_none());
        let messages = paths::messages_dir(&root);
        let briefs = messages::check(&messages, scope::MAIN, SUPERVISOR).unwrap();
        assert_eq!(briefs.len(), 1);
        assert!(messages::is_no_reply(&briefs[0].sender));
        assert_eq!(spawn_supervisor(&root, server.name()).unwrap(), None);
    }
}
