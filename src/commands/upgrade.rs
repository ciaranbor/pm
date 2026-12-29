//! The upgrade steps `pm update` runs, after installing any newer release
//! (`pm update --local` runs only these): reinstall pm's hooks and bundled
//! assets for every registered project, then restart the agents left stale
//! ([`super::upgrade_restart`]).

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::state::paths;
use crate::state::project::{GlobalConfig, ProjectEntry};

use super::hooks_install;
use super::onboard;
use super::serve_install::{self, Refresh};
use super::skills;
use super::upgrade_restart;

/// Upgrade a single project: bootstrap state, migrate any
/// pre-global-tier bundled copies away, and project the project's own
/// customs for each harness in use. Feature worktrees are untouched except by
/// that migration, which removes only pm-owned files.
/// The global asset tier and the hooks are installed separately (see
/// [`upgrade`]) since they are shared by every project. Returns a line per
/// change made, empty when the project was already up to date.
pub fn upgrade_project(project_root: &Path) -> Result<Vec<String>> {
    project_changes(project_root, false)
}

/// [`upgrade_project`], or with `dry_run` a `Would …` line per change it
/// would make, writing nothing.
fn project_changes(project_root: &Path, dry_run: bool) -> Result<Vec<String>> {
    let verb = |did: &str, would: &str| if dry_run { would } else { did }.to_string();
    let mut lines = Vec::new();

    // Information store (.pm/docs/) and state repo (.pm/), both idempotent.
    let created = super::docs::bootstrap_dry_run(project_root);
    let reconciled = super::docs::categories_to_reconcile(project_root);
    let initialises = super::state_cmd::would_init(project_root);
    if !dry_run {
        super::docs::bootstrap(project_root)?;
        super::state_cmd::init(project_root)?;
    }
    let created_verb = verb("Created", "Would create");
    lines.extend(
        created
            .iter()
            .map(|path| format!("{created_verb} {}", display_path(project_root, path))),
    );
    if !reconciled.is_empty() {
        lines.push(format!(
            "{} default categories {} to {}",
            verb("Added", "Would add"),
            reconciled.join(", "),
            display_path(project_root, &paths::doc_categories(project_root))
        ));
    }
    if initialises {
        lines.push(format!(
            "{} state repo in {}",
            verb("Initialised", "Would initialise"),
            display_path(project_root, &paths::pm_dir(project_root))
        ));
    }

    // One-shot: drop the bundled copies earlier releases installed per
    // project, so they can't shadow the global tier.
    if !skills::is_migrated(project_root) {
        let removed = skills::migrate_project_to_global(project_root, dry_run)?;
        lines.extend(removal_lines(removed, &verb("Removed", "Would remove")));
    }

    let messages = paths::messages_dir(project_root);
    let rekeyed = if dry_run {
        crate::messages::rekey_pending(&messages)?
    } else {
        crate::messages::rekey(&messages)?
    };
    if rekeyed > 0 {
        lines.push(format!(
            "{} {rekeyed} inbox messages to queues keyed by sender address",
            verb("Moved", "Would move")
        ));
    }

    // Harnesses read from their own dirs, not the canonical store. A dry run
    // compares the canonical store as it is on disk now.
    lines.extend(skills::project_assets(project_root, dry_run)?);
    Ok(lines)
}

/// One `<verb> …` line with a file count per worktree a migration removes
/// bundled copies from, and one per path elsewhere (`.pm/workflows/`, the
/// only ones recoverable: the rest sit in generated, gitignored dirs).
/// `removed` is relative to the project root.
fn removal_lines(removed: Vec<PathBuf>, verb: &str) -> Vec<String> {
    let mut per_worktree: Vec<(String, usize)> = Vec::new();
    let mut elsewhere = Vec::new();
    for path in removed {
        let top = path
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        if top == paths::PM_DIR_NAME {
            elsewhere.push(format!(
                "{verb} {} (in .pm/ git history; `pm state push` commits the deletion)",
                path.display()
            ));
        } else if let Some(entry) = per_worktree.iter_mut().find(|(w, _)| *w == top) {
            entry.1 += 1;
        } else {
            per_worktree.push((top, 1));
        }
    }
    let mut lines: Vec<String> = per_worktree
        .into_iter()
        .map(|(worktree, n)| {
            format!(
                "{verb} {n} bundled file{} under {worktree}/",
                if n == 1 { "" } else { "s" }
            )
        })
        .collect();
    lines.extend(elsewhere);
    lines
}

/// Format a path relative to `project_root` when possible, otherwise display
/// the full path. Keeps dry-run output concise and stable across machines.
fn display_path(project_root: &Path, path: &Path) -> String {
    path.strip_prefix(project_root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// Install the global tier, then upgrade (or preview upgrading) every
/// project registered in `projects_dir`: a summary line per project, a
/// broken one included. Also returns whether a dry run would change what
/// agents launch with ([`install_global_lines`]).
fn upgrade_projects(projects_dir: &Path, dry_run: bool) -> Result<(Vec<String>, bool)> {
    let projects = ProjectEntry::list(projects_dir)?;
    let global = GlobalConfig::load_or_default();
    let (mut lines, launch_changes) = install_global_lines(dry_run);
    if projects.is_empty() {
        lines.push("No registered projects".to_string());
        return Ok((lines, launch_changes));
    }

    for (name, entry) in &projects {
        // A relative root would resolve against the caller's CWD; skip it
        // rather than fail, since `pm update` is how users pick up fixes.
        if !crate::path_utils::is_portable(&entry.root) {
            lines.push(format!(
                "{name}: skipped (non-portable root \"{}\" — run `pm state backfill` for details)",
                entry.root
            ));
            continue;
        }
        let root = entry.root_path();
        if !entry.presence().is_here() {
            lines.push(format!(
                "{name}: skipped (not on this machine: run `pm restore {name}`)"
            ));
            continue;
        }
        let is_home = onboard::is_home(&global, name, &root);
        match upgrade_one(name, &root, is_home, dry_run) {
            Ok(project_lines) => lines.extend(project_lines),
            Err(e) => lines.push(format!("{name}: error: {e}")),
        }
    }
    Ok((lines, launch_changes))
}

/// Upgrade (or with `dry_run` preview upgrading) `root`, home's skill
/// included if `is_home`; returns a `name:` line then indented changes, or
/// one `name: up to date` line.
fn upgrade_one(name: &str, root: &Path, is_home: bool, dry_run: bool) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    if is_home {
        changes.extend(onboard::write_skill(root, dry_run)?);
    }
    changes.extend(project_changes(root, dry_run)?);
    if changes.is_empty() {
        return Ok(vec![format!("{name}: up to date")]);
    }
    let mut lines = vec![format!("{name}:")];
    lines.extend(changes.into_iter().map(|c| format!("  {c}")));
    Ok(lines)
}

/// Install (or preview installing) the shared global asset tier and pm's
/// hooks (trusting them where the user consented), and refresh the `pm
/// serve` LaunchAgent if one is installed. A failure here — no resolvable
/// home, say — is reported as a line rather than aborting the per-project
/// work that follows. Also returns whether a dry run would change what
/// agents launch with: the global tier's definitions and baseline, or the
/// hooks.
fn install_global_lines(dry_run: bool) -> (Vec<String>, bool) {
    let result = if dry_run {
        skills::install_global_dry_run()
    } else {
        skills::install_global()
    };
    let mut launch_changes = false;
    let mut lines = match result {
        Ok(lines) => {
            launch_changes |= !lines.is_empty();
            lines
        }
        Err(e) => vec![format!("global assets: error: {e}")],
    };
    match paths::home_dir().and_then(|home| hooks_install::install_in(&home, dry_run)) {
        Ok(installed) => {
            launch_changes |= !installed.is_empty();
            lines.extend(installed);
        }
        Err(e) => lines.push(format!("hooks: error: {e}")),
    }
    let launch_changes = dry_run && launch_changes;
    let refreshed = paths::home_dir().and_then(|home| {
        serve_install::refresh(
            &home,
            serve_install::shell_env,
            dry_run,
            serve_install::reload,
        )
    });
    match refreshed {
        Ok(Refresh::NotInstalled | Refresh::Current) => {}
        Ok(Refresh::Updated) if dry_run => {
            lines.push("Would update pm serve LaunchAgent".to_string())
        }
        Ok(Refresh::Updated) => lines.push("updated pm serve LaunchAgent".to_string()),
        Err(e) => lines.push(format!("pm serve LaunchAgent: error: {e}")),
    }
    (lines, launch_changes)
}

/// Upgrade every registered project, then restart the agents left stale
/// ([`upgrade_restart`]). The global tier, hooks and `pm serve` LaunchAgent
/// are the machine's, so upgrading one project alone would leave the others
/// half-upgraded. When `dry_run` is `true`, preview changes without writing
/// anything.
pub fn upgrade(dry_run: bool, tmux_server: Option<&str>) -> Result<Vec<String>> {
    upgrade_in(&paths::global_projects_dir()?, dry_run, tmux_server)
}

/// [`upgrade`] of the projects registered in `projects_dir`.
fn upgrade_in(
    projects_dir: &Path,
    dry_run: bool,
    tmux_server: Option<&str>,
) -> Result<Vec<String>> {
    let (mut lines, launch_changes) = upgrade_projects(projects_dir, dry_run)?;
    let global = GlobalConfig::load_or_default();
    let (scopes, unread) = upgrade_restart::scopes(projects_dir);
    lines.extend(unread);
    lines.extend(upgrade_restart::restart_stale(
        &scopes,
        &global,
        dry_run,
        tmux_server,
    ));
    if launch_changes && global.upgrade.restarts_agents() {
        lines.push(upgrade_restart::DRY_RUN_CAVEAT.to_string());
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{bare_project, project_entry};
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_feature_toml(root: &std::path::Path, name: &str) {
        let content = format!(
            r#"status = "wip"
branch = "{name}"
worktree = "{name}"
base = ""
pr = ""
context = ""
created = "2026-01-01T00:00:00Z"
last_active = "2026-01-01T00:00:00Z"
"#
        );
        fs::write(
            root.join(".pm")
                .join("features")
                .join(format!("{name}.toml")),
            content,
        )
        .unwrap();
    }

    #[test]
    fn a_default_category_merged_into_an_existing_categories_file_is_reported() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        skills::install_global().unwrap();
        upgrade_project(&root).unwrap();
        let categories = paths::doc_categories(&root);
        let content = fs::read_to_string(&categories).unwrap();
        let without_findings = content
            .split("\n[[category]]")
            .filter(|t| !t.contains("findings.md"));
        fs::write(
            &categories,
            without_findings.collect::<Vec<_>>().join("\n[[category]]"),
        )
        .unwrap();

        assert_eq!(
            upgrade_project(&root).unwrap(),
            ["Added default categories findings.md to .pm/docs/categories.toml"]
        );
        assert!(
            fs::read_to_string(&categories)
                .unwrap()
                .contains("findings.md")
        );
    }

    #[test]
    fn upgrade_installs_hooks_and_state_but_no_bundled_copies() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        // The tier `pm update` installs before touching any project — the
        // per-project pass deliberately doesn't.
        skills::install_global().unwrap();

        let changes = upgrade_project(&root).unwrap();
        assert!(
            changes.contains(&"Created .pm/docs".to_string())
                && changes.contains(&"Initialised state repo in .pm".to_string()),
            "{changes:?}"
        );
        assert!(skills::is_migrated(&root));
        assert_eq!(
            upgrade_project(&root).unwrap(),
            Vec::<String>::new(),
            "a second upgrade changes nothing"
        );

        // Bundled assets go to the global tier, never into the project.
        let main = paths::main_worktree(&root);
        assert!(!main.join(".agents").exists());
        assert!(!main.join(".claude/agents").exists());
        assert!(!paths::workflows_dir(&root).exists());
        let home = paths::home_dir().unwrap();
        assert!(home.join(".agents/agents/reviewer.md").exists());
        assert!(home.join(".claude/agents/reviewer.md").exists());
        assert!(home.join(".agents/pm-baseline.md").exists());
        assert!(
            paths::bundled_workflows_dir_in(&paths::global_data_dir().unwrap())
                .join("implement-and-review/workflow.md")
                .exists()
        );
    }

    #[test]
    fn upgrade_migrates_pre_global_layout_and_keeps_live_state() {
        // A project last touched by a release that installed bundled copies
        // per project: everything under `main/.claude/` and `.pm/workflows/`,
        // a user custom def, live registry/feature/message state. One upgrade
        // must leave it working.
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        let main = paths::main_worktree(&root);
        let claude = main.join(".claude");
        fs::create_dir_all(claude.join("agents")).unwrap();
        fs::create_dir_all(claude.join("skills/pm")).unwrap();
        fs::write(claude.join("agents/reviewer.md"), "stale bundled def").unwrap();
        fs::write(claude.join("agents/custom.md"), "user's own def").unwrap();
        fs::write(claude.join("skills/pm/SKILL.md"), "stale skill").unwrap();
        fs::write(claude.join("pm-baseline.md"), "stale baseline").unwrap();
        let solo = paths::workflows_dir(&root).join("solo");
        fs::create_dir_all(&solo).unwrap();
        fs::write(
            solo.join("config.toml"),
            "description = \"old\"\nagents = [\"claude\"]\nbrief_agents = [\"claude\"]\n",
        )
        .unwrap();
        fs::write(solo.join("workflow.md"), "# solo\n## claude\n").unwrap();
        let my_flow = paths::workflows_dir(&root).join("my-flow");
        fs::create_dir_all(&my_flow).unwrap();
        fs::write(my_flow.join("config.toml"), "description = \"mine\"\n").unwrap();
        let agents_toml = root.join(".pm/agents/main.toml");
        fs::create_dir_all(agents_toml.parent().unwrap()).unwrap();
        let registry =
            "[agents.orchestrator]\nagent_type = \"agent\"\nsession_id = \"abc\"\nactive = true\n";
        fs::write(&agents_toml, registry).unwrap();
        write_feature_toml(&root, "login");
        let feat = root.join("login");
        fs::create_dir_all(feat.join(".claude/agents")).unwrap();
        fs::write(feat.join(".claude/agents/reviewer.md"), "seeded stale").unwrap();
        let feature_toml = fs::read(root.join(".pm/features/login.toml")).unwrap();
        let msg = root.join(".pm/messages/login/implementer/from-user/001.md");
        fs::create_dir_all(msg.parent().unwrap()).unwrap();
        fs::write(&msg, "hello").unwrap();

        let dry = project_changes(&root, true).unwrap();
        assert!(
            dry.contains(&"Would remove 3 bundled files under main/".to_string()),
            "{dry:?}"
        );
        assert!(
            dry.contains(&"Would remove 1 bundled file under login/".to_string()),
            "{dry:?}"
        );
        assert!(
            dry.iter()
                .any(|l| l.starts_with("Would remove .pm/workflows/solo (in .pm/ git history")),
            "{dry:?}"
        );
        assert!(claude.join("agents/reviewer.md").exists(), "dry-run wrote");

        let applied = upgrade_project(&root).unwrap();
        let would: Vec<String> = applied
            .iter()
            .map(|l| l.replacen("Removed", "Would remove", 1))
            .filter(|l| l.starts_with("Would remove"))
            .collect();
        assert_eq!(
            would,
            dry.iter()
                .filter(|l| l.starts_with("Would remove"))
                .cloned()
                .collect::<Vec<_>>(),
            "the upgrade removes what its dry run named"
        );

        // Every bundled copy is gone from main and the feature …
        assert!(!claude.join("agents/reviewer.md").exists());
        assert!(!claude.join("skills/pm").exists());
        assert!(!claude.join("pm-baseline.md").exists());
        assert!(!feat.join(".claude/agents/reviewer.md").exists());
        assert!(!solo.exists());
        // … while customs and live state are untouched.
        assert_eq!(
            fs::read_to_string(claude.join("agents/custom.md")).unwrap(),
            "user's own def"
        );
        assert!(my_flow.join("config.toml").exists());
        assert_eq!(fs::read_to_string(&agents_toml).unwrap(), registry);
        assert_eq!(
            fs::read(root.join(".pm/features/login.toml")).unwrap(),
            feature_toml
        );
        assert_eq!(fs::read_to_string(&msg).unwrap(), "hello");

        // `solo` now resolves from the global tier, and a second run is a no-op.
        assert!(crate::state::workflow::exists(&root, "solo"));
        let actions = project_changes(&root, true).unwrap();
        assert!(actions.is_empty(), "second dry-run not empty: {actions:?}");
    }

    #[test]
    fn migrated_project_keeps_its_customs_on_later_upgrades() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        upgrade_project(&root).unwrap();

        // A bundled-named file written after the marker is the user's.
        let custom = paths::main_worktree(&root).join(".agents/agents/reviewer.md");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&custom, "my reviewer").unwrap();
        let user_flow = paths::workflows_dir(&root).join("solo");
        fs::create_dir_all(&user_flow).unwrap();
        fs::write(user_flow.join("config.toml"), "description = \"my solo\"\n").unwrap();

        upgrade_project(&root).unwrap();
        assert_eq!(fs::read_to_string(&custom).unwrap(), "my reviewer");
        assert_eq!(
            fs::read_to_string(user_flow.join("config.toml")).unwrap(),
            "description = \"my solo\"\n"
        );
        // And it is projected where the harness reads it.
        assert_eq!(
            fs::read_to_string(paths::main_worktree(&root).join(".claude/agents/reviewer.md"))
                .unwrap(),
            "my reviewer"
        );
    }

    /// Every file under `dir`, relative to it, with its bytes.
    fn snapshot(dir: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.push((path.strip_prefix(base).unwrap().to_path_buf(), Vec::new()));
                    walk(&path, base, out);
                } else {
                    out.push((
                        path.strip_prefix(base).unwrap().to_path_buf(),
                        fs::read(&path).unwrap(),
                    ));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn upgrade_leaves_feature_worktrees_untouched() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        // Main has customs and settings the feature lacks or holds stale.
        let main = paths::main_worktree(&root);
        for rel in [
            ".agents/agents/custom.md",
            ".agents/skills/howto/SKILL.md",
            ".claude/settings.json",
        ] {
            let path = main.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "main's").unwrap();
        }
        write_feature_toml(&root, "my-feat");
        let feat = root.join("my-feat");
        for rel in [
            ".agents/agents/custom.md",
            ".claude/settings.json",
            "src/lib.rs",
        ] {
            let path = feat.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "feature's").unwrap();
        }
        let before = snapshot(&feat);

        upgrade_project(&root).unwrap();

        assert_eq!(snapshot(&feat), before);
        // Main's own projection still ran.
        assert!(main.join(".claude/agents/custom.md").exists());
        assert!(project_changes(&root, true).unwrap().is_empty());
    }

    #[test]
    fn upgrade_bootstraps_docs() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        upgrade_project(&root).unwrap();

        let docs_dir = root.join(".pm").join("docs");
        assert!(docs_dir.join("categories.toml").exists());
        assert!(docs_dir.join("todo.md").exists());
        // Docs are tracked by the parent .pm/ state repo, not a separate git repo
        assert!(!docs_dir.join(".git").exists());
        assert!(root.join(".pm").join(".git").exists());
    }

    // --- Dry-run tests ---

    #[test]
    fn dry_run_reports_actions_on_fresh_project_and_writes_nothing() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let actions = project_changes(&root, true).unwrap();
        let joined = actions.join("\n");
        assert!(
            joined.contains("Would create"),
            "missing docs create lines, got: {joined}"
        );
        assert!(
            joined.contains("Would initialise state repo"),
            "missing state repo line, got: {joined}"
        );

        let main = paths::main_worktree(&root);
        assert!(!main.join(".claude").exists());
        assert!(!main.join(".agents").exists());
        assert!(!root.join(".pm").join("docs").exists());
        assert!(!root.join(".pm").join(".git").exists());
        assert!(!skills::is_migrated(&root));
    }

    #[test]
    fn dry_run_returns_empty_when_up_to_date_and_reports_drifted_projections() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        upgrade_project(&root).unwrap();
        assert!(project_changes(&root, true).unwrap().is_empty());

        let main = paths::main_worktree(&root);
        let custom = main.join(".agents/agents/custom.md");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&custom, "custom def").unwrap();

        let actions = project_changes(&root, true).unwrap();
        assert!(
            actions.iter().any(|a| a.starts_with("Would project")),
            "expected projection line, got: {actions:?}"
        );
        assert!(!main.join(".claude/agents/custom.md").exists());
    }

    #[test]
    fn dry_run_lists_each_project_then_the_stale_agents() {
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let registry = tempdir().unwrap();
        let (root, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        project_entry(&root)
            .save(registry.path(), &project_name)
            .unwrap();
        let session = crate::tmux::session_name(&project_name, "login");
        server.spawn_idle_fake_agent(&root, &session, "login", "reviewer");
        skills::install_global().unwrap();
        upgrade_project(&root).unwrap();
        let dry_run = || upgrade_in(registry.path(), true, server.name()).unwrap();
        assert_eq!(dry_run(), [format!("{project_name}: up to date")]);

        crate::state::runtime::write_launch_stamp(&root, "login", "reviewer", "old").unwrap();
        assert_eq!(
            dry_run(),
            [
                format!("{project_name}: up to date"),
                format!("{session}: Would restart agent 'reviewer'"),
            ],
        );

        let custom = paths::main_worktree(&root).join(".agents/agents/custom.md");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&custom, "custom def").unwrap();
        assert!(
            !dry_run().contains(&upgrade_restart::DRY_RUN_CAVEAT.to_string()),
            "a projection changes nothing agents launch with"
        );
    }

    // --- upgrade_projects tests ---

    /// Write a registry entry directly to disk, bypassing the
    /// ProjectEntry::save validation. Used to simulate legacy bad entries
    /// from before the relative-root guard existed.
    fn write_raw_registry_entry(projects_dir: &std::path::Path, name: &str, root: &str) {
        fs::create_dir_all(projects_dir).unwrap();
        fs::write(
            projects_dir.join(format!("{name}.toml")),
            format!("root = \"{root}\"\nmain_branch = \"main\"\n"),
        )
        .unwrap();
    }

    #[test]
    fn upgrade_installs_the_global_tier_once_and_upgrades_every_project() {
        let dir = tempdir().unwrap();
        let projects_dir = dir.path().join("registry");
        for name in ["one", "two"] {
            let root = bare_project(&dir.path().join(name));
            project_entry(&root).save(&projects_dir, name).unwrap();
        }

        // The machine's hooks and global tier are reported before any
        // project, never under one: previewed, then installed. (Tests share
        // one home, so whether there is anything to report varies.)
        for dry_run in [true, false] {
            let lines = upgrade_projects(&projects_dir, dry_run).unwrap().0;
            let first_project = lines.iter().position(|l| l.starts_with("one")).unwrap();
            assert!(
                !lines[first_project..]
                    .iter()
                    .any(|l| l.contains("pm hooks") || l.contains("(global)")),
                "dry_run={dry_run}: {lines:?}"
            );
        }
        let again = upgrade_projects(&projects_dir, false).unwrap().0;
        assert!(
            again.contains(&"one: up to date".to_string())
                && again.contains(&"two: up to date".to_string()),
            "{again:?}"
        );
        for name in ["one", "two"] {
            assert!(skills::is_migrated(&dir.path().join(name)));
        }
        assert!(
            paths::home_dir()
                .unwrap()
                .join(".agents/agents/main.md")
                .exists()
        );
    }

    #[test]
    fn upgrade_skips_a_project_not_on_this_machine_without_writing_to_it() {
        let dir = tempdir().unwrap();
        let projects_dir = dir.path().join("registry");
        let husk = dir.path().join("husk");
        fs::create_dir_all(husk.join(".pm/messages")).unwrap();
        project_entry(&husk).save(&projects_dir, "husk").unwrap();

        let skip = "husk: skipped (not on this machine: run `pm restore husk`)".to_string();
        assert!(
            upgrade_projects(&projects_dir, true)
                .unwrap()
                .0
                .contains(&skip)
        );
        assert!(
            upgrade_projects(&projects_dir, false)
                .unwrap()
                .0
                .contains(&skip)
        );
        assert!(!husk.join(".pm/docs").exists());
        assert!(!husk.join(".pm/.git").exists());
    }

    #[test]
    fn upgrade_skips_legacy_non_portable_root() {
        // Regression: a single bad entry must not break `pm update`, which
        // is the command users would run to *pick up* this fix.
        let dir = tempdir().unwrap();
        let projects_dir = dir.path().join("registry");
        write_raw_registry_entry(&projects_dir, "exo-bench", "exo-bench");

        let good_root = bare_project(&dir.path().join("good"));
        project_entry(&good_root)
            .save(&projects_dir, "good")
            .unwrap();

        let lines = upgrade_projects(&projects_dir, false).unwrap().0;
        let joined = lines.join("\n");
        assert!(
            joined.contains("exo-bench: skipped (non-portable root")
                && joined.contains("pm state backfill"),
            "expected non-portable skip line, got: {joined}"
        );
        assert!(
            joined.contains("good:") && !joined.contains("good: skipped"),
            "good project should not be skipped, got: {joined}"
        );

        let (lines, _) = upgrade_projects(&projects_dir, true).unwrap();
        assert!(
            lines
                .join("\n")
                .contains("exo-bench: skipped (non-portable root"),
            "expected non-portable skip line in dry-run, got: {lines:?}"
        );
    }
}
