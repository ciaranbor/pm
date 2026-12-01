//! Workflow definitions live in two tiers, resolved project-first by name:
//! `<project>/.pm/workflows/<name>/` (the project's customs) and the global
//! tier ([`GlobalTier`]), which is two dirs read in order: the bundled
//! workflows under the pm data dir, rewritten by every `pm update`, then
//! global customs under the pm config dir, which the registry repo syncs.
//! A bundled name resolves from the config dir only while the data dir
//! lacks it (a binary whose `pm update` hasn't run, or a disabled bundled
//! workflow); `pm doctor` reports such leftovers.
//!
//! Each workflow directory contains:
//! - `config.toml` — machine-readable: description, agents, brief_agents,
//!   summary_owner
//! - `workflow.md` — human-readable routing prose, surfaced by
//!   `pm workflow show`
//!
//! New fields can be added without breaking on-disk files.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{PmError, Result};
use crate::state::paths;

mod definitions;
pub use definitions::{Definition, list_definitions};

/// Reserved agent name meaning a definition-less vanilla harness session.
/// Unconditional: even if a `default.md` definition file exists, this name
/// spawns with no definition flag. Validation skips the definition-file
/// check for it.
pub const VANILLA_AGENT: &str = "plain";

/// The vanilla agent's name before it became [`VANILLA_AGENT`]; now an
/// ordinary name.
pub const LEGACY_VANILLA_AGENT: &str = "default";

/// Whether `name` is the reserved vanilla agent.
pub fn is_vanilla(name: &str) -> bool {
    name == VANILLA_AGENT
}

/// Parsed `<workflow>/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDef {
    /// One-line description, shown by `pm workflow list`.
    pub description: String,
    /// Optional hint, aimed at the `main` orchestrator, describing the
    /// situation this workflow fits. Surfaced by `pm workflow list`.
    /// Advisory metadata — a custom workflow needn't provide one.
    #[serde(default)]
    pub when_to_use: Option<String>,
    /// The full agent team for the workflow. **All** of these are spawned
    /// at `pm feat new`/`feat adopt --workflow <name>` time (with or
    /// without `--context`).
    #[serde(default)]
    pub agents: Vec<String>,
    /// Subset of the team that receives a copy of the `--context` brief.
    /// Spawning is *not* its job — that's `agents`.
    #[serde(default)]
    pub brief_agents: Vec<String>,
    /// The member of `agents` who writes the summary and whom pm tells of
    /// a failing or conflicting PR. A workflow without one gets no such
    /// message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_owner: Option<String>,
}

impl WorkflowDef {
    /// Load a workflow's `config.toml` from whichever tier resolves it.
    /// Errors if neither has it or the file is malformed.
    pub fn load(project_root: &Path, name: &str) -> Result<Self> {
        Self::load_with_global(Some(project_root), name, &GlobalTier::resolve()?)
    }

    /// [`load`](Self::load) against an explicit global tier; `project_root`
    /// `None` consults the global tier only.
    pub fn load_with_global(
        project_root: Option<&Path>,
        name: &str,
        global: &GlobalTier,
    ) -> Result<Self> {
        let (dir, _) = resolve_dir(project_root, name, global)
            .ok_or_else(|| PmError::WorkflowNotFound(name.to_string()))?;
        Self::load_from_dir(&dir)
    }

    fn load_from_dir(dir: &Path) -> Result<Self> {
        let path = dir.join("config.toml");
        let content = std::fs::read_to_string(&path)?;
        let malformed = |e: toml::de::Error| PmError::WorkflowConfigMalformed {
            path: path.clone(),
            reason: one_line(&e, &content),
        };
        let table: toml::Table = toml::from_str(&content).map_err(malformed)?;
        // Serde would silently drop `auto_spawn`, leaving a workflow that only
        // sets it with no team.
        if table.contains_key("auto_spawn") {
            return Err(PmError::WorkflowAutoSpawn { path });
        }
        table.try_into().map_err(malformed)
    }

    /// Validate the workflow's spawn set:
    ///   1. every member of `agents` has a definition file in a canonical
    ///      store (see [`definition_paths`]), and
    ///   2. every `brief_agents` entry, and the `summary_owner`, is a member
    ///      of `agents`.
    ///
    /// The feature worktree typically doesn't exist yet when this runs, so
    /// it isn't consulted.
    pub fn validate(&self, project_root: &Path, workflow_name: &str) -> Result<()> {
        self.validate_with_home(
            project_root,
            workflow_name,
            paths::home_dir().ok().as_deref(),
        )
    }

    /// Test-friendly variant of [`Self::validate`] that takes an explicit home
    /// directory instead of reading `$HOME` from the process environment.
    /// Production callers should use [`Self::validate`]; tests use this to avoid
    /// races on process-global `$HOME`.
    pub fn validate_with_home(
        &self,
        project_root: &Path,
        workflow_name: &str,
        home: Option<&Path>,
    ) -> Result<()> {
        let team = &self.agents;
        for agent in team {
            // The reserved vanilla name needs no definition file.
            if is_vanilla(agent) {
                continue;
            }
            if !definition_exists(project_root, agent, home) {
                if agent == LEGACY_VANILLA_AGENT {
                    return Err(PmError::WorkflowNamesLegacyVanilla {
                        workflow: workflow_name.to_string(),
                    });
                }
                return Err(PmError::WorkflowAgentMissing {
                    workflow: workflow_name.to_string(),
                    agent: agent.clone(),
                    searched: definition_paths(project_root, agent, home),
                });
            }
        }
        // Every brief recipient must be part of the spawned team — a brief
        // sent to an agent that never spawns would be silently swallowed.
        for agent in &self.brief_agents {
            if !team.contains(agent) {
                return Err(PmError::SafetyCheck(format!(
                    "workflow '{workflow_name}' lists '{agent}' in `brief_agents` but not in \
                     `agents`. Every brief recipient must be a member of the spawned team."
                )));
            }
        }
        if let Some(owner) = &self.summary_owner
            && !team.contains(owner)
        {
            return Err(PmError::SafetyCheck(format!(
                "workflow '{workflow_name}' names '{owner}' as `summary_owner` but not in \
                 `agents`. The summary owner must be a member of the spawned team."
            )));
        }
        Ok(())
    }
}

/// Which tier a workflow resolved from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Project,
    Global,
}

impl std::fmt::Display for Tier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Tier::Project => "project",
            Tier::Global => "global",
        })
    }
}

/// `e` on one line: its message, and where in `content` it is when known.
fn one_line(e: &toml::de::Error, content: &str) -> String {
    let message = e.message().trim_end();
    let Some(span) = e.span() else {
        return message.to_string();
    };
    let before = &content[..span.start.min(content.len())];
    let line = before.matches('\n').count() + 1;
    let column = before[before.rfind('\n').map_or(0, |i| i + 1)..]
        .chars()
        .count()
        + 1;
    format!("{message} (line {line}, column {column})")
}

/// The global workflow tier's dirs, in lookup order.
#[derive(Debug, Clone)]
pub struct GlobalTier {
    pub bundled: PathBuf,
    pub customs: PathBuf,
}

impl GlobalTier {
    /// The tier for this process.
    pub fn resolve() -> Result<Self> {
        let dirs = paths::global_dirs()?;
        Ok(Self::in_dirs(&dirs.data, &dirs.config))
    }

    /// The tier under explicit pm data and config dirs.
    pub fn in_dirs(data_dir: &Path, config_dir: &Path) -> Self {
        Self {
            bundled: paths::bundled_workflows_dir_in(data_dir),
            customs: paths::custom_workflows_dir_in(config_dir),
        }
    }

    /// The tier under a test home's default XDG layout.
    #[cfg(test)]
    pub fn under(home: &Path) -> Self {
        let dirs = paths::Dirs::resolve(home, |_| None);
        Self::in_dirs(&dirs.data, &dirs.config)
    }

    fn dirs(&self) -> [&Path; 2] {
        [&self.bundled, &self.customs]
    }
}

/// The directory holding workflow `name` and the tier it came from: the
/// project's `.pm/workflows/<name>/` when that has a `config.toml`, else the
/// first of `global`'s dirs that does. `None` when none does.
pub fn resolve_dir(
    project_root: Option<&Path>,
    name: &str,
    global: &GlobalTier,
) -> Option<(PathBuf, Tier)> {
    if let Some(root) = project_root {
        let dir = paths::workflows_dir(root).join(name);
        if dir.join("config.toml").is_file() {
            return Some((dir, Tier::Project));
        }
    }
    global
        .dirs()
        .into_iter()
        .map(|d| d.join(name))
        .find(|dir| dir.join("config.toml").is_file())
        .map(|dir| (dir, Tier::Global))
}

/// Path to a workflow's `workflow.md` (the prose dumped by `pm workflow
/// show`) in whichever tier resolves it; `None` if the workflow isn't
/// installed. The file itself may still be missing.
pub fn workflow_md_path(project_root: &Path, name: &str) -> Option<PathBuf> {
    let global = GlobalTier::resolve().ok()?;
    resolve_dir(Some(project_root), name, &global).map(|(dir, _)| dir.join("workflow.md"))
}

/// Whether a workflow is installed in either tier.
pub fn exists(project_root: &Path, name: &str) -> bool {
    GlobalTier::resolve()
        .ok()
        .is_some_and(|g| resolve_dir(Some(project_root), name, &g).is_some())
}

/// A parsed workflow and where it resolved from.
pub struct InstalledWorkflow {
    pub name: String,
    pub def: WorkflowDef,
    pub tier: Tier,
}

/// Outcome of [`list_installed_with_errors`]: the successfully-parsed
/// workflows plus a per-name reason for any that couldn't be parsed.
/// Callers (e.g. `pm workflow list`) typically print the successes to
/// stdout and the errors to stderr so neither hides the other.
pub struct InstalledWorkflows {
    pub workflows: Vec<InstalledWorkflow>,
    pub errors: Vec<(String, String)>,
}

/// Every installed workflow across both tiers, sorted by name; a project
/// entry shadows a same-named global one. `project_root` `None` lists the
/// global tier only. Parse failures are returned alongside so the caller
/// can warn about broken `config.toml` files.
pub fn list_installed_with_errors(project_root: Option<&Path>) -> Result<InstalledWorkflows> {
    list_installed_in(project_root, &GlobalTier::resolve()?)
}

pub fn list_installed_in(
    project_root: Option<&Path>,
    global: &GlobalTier,
) -> Result<InstalledWorkflows> {
    let mut names: Vec<String> = Vec::new();
    let mut dirs: Vec<PathBuf> = global.dirs().map(Path::to_path_buf).into();
    if let Some(root) = project_root {
        dirs.push(paths::workflows_dir(root));
    }
    for dir in dirs {
        if !dir.exists() {
            continue;
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && !names.iter().any(|n| n == name)
            {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    let mut workflows = Vec::new();
    let mut errors = Vec::new();
    for name in names {
        let Some((dir, tier)) = resolve_dir(project_root, &name, global) else {
            // A directory with no `config.toml` in the tier that would win.
            errors.push((name, "config.toml missing".to_string()));
            continue;
        };
        match WorkflowDef::load_from_dir(&dir) {
            Ok(def) => workflows.push(InstalledWorkflow { name, def, tier }),
            Err(e) => errors.push((name, e.to_string())),
        }
    }
    Ok(InstalledWorkflows { workflows, errors })
}

/// Where an agent definition file may live, in lookup order: the main
/// worktree's canonical `.agents/agents/`, then the global `~/.agents/agents/`.
/// Only the canonical stores count — a harness's own dir (`.claude/agents/`)
/// is a projection of them, never a source. When `home` is `None` the global
/// entry is a `~/…` placeholder used only for error messages. Shared so
/// callers resolving a definition report the same paths the validator checks.
pub fn definition_paths(project_root: &Path, agent: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let filename = format!("{agent}.md");
    definition_stores(project_root, home)
        .into_iter()
        .map(|store| store.join(&filename))
        .collect()
}

/// The directories [`definition_paths`] looks in, in its order; the global
/// one is the `~/…` placeholder when `home` is `None`.
fn definition_stores(project_root: &Path, home: Option<&Path>) -> [PathBuf; 2] {
    [
        paths::main_worktree(project_root).join(".agents/agents"),
        match home {
            Some(h) => global_store(h),
            None => PathBuf::from("~/.agents/agents"),
        },
    ]
}

fn global_store(home: &Path) -> PathBuf {
    home.join(".agents/agents")
}

/// Where agent definition `agent` lives in the global tier under `home`.
pub fn global_definition_path(home: &Path, agent: &str) -> PathBuf {
    global_store(home).join(format!("{agent}.md"))
}

/// The body of the first definition file found at [`definition_paths`],
/// without its YAML front matter (the name/description block a harness reads
/// as metadata, not as prompt). `None` when no file resolves.
pub fn definition_body(
    project_root: &Path,
    agent: &str,
    home: Option<&Path>,
) -> Result<Option<String>> {
    for path in definition_paths(project_root, agent, home) {
        if path.is_absolute() && path.exists() {
            let content = std::fs::read_to_string(&path)?;
            return Ok(Some(strip_front_matter(&content).to_string()));
        }
    }
    Ok(None)
}

/// `content` after a leading `---` … `---` block, if any.
fn strip_front_matter(content: &str) -> &str {
    front_matter(content).map_or(content, |(_, body)| body)
}

/// A leading `---` … `---` block of `content`, and what follows it.
fn front_matter(content: &str) -> Option<(&str, &str)> {
    let rest = content.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    Some((&rest[..end], rest[end + 5..].trim_start_matches('\n')))
}

/// True iff an agent definition file exists at any of [`definition_paths`].
/// The feature worktree is intentionally not consulted — at `feat new` time
/// it doesn't exist yet. `~/…` placeholders (no home) are never checked.
pub fn definition_exists(project_root: &Path, agent: &str, home: Option<&Path>) -> bool {
    definition_paths(project_root, agent, home)
        .iter()
        .any(|p| p.is_absolute() && p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn definition_body_drops_front_matter_and_prefers_the_project_tier() {
        let dir = tempdir().unwrap();
        let home = tempdir().unwrap();
        assert_eq!(
            definition_body(dir.path(), "impl", Some(home.path())).unwrap(),
            None
        );

        let global = home.path().join(".agents/agents");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(
            global.join("impl.md"),
            "---\nname: impl\ndescription: x\n---\n\n# Impl\n\nBody --- with dashes\n",
        )
        .unwrap();
        assert_eq!(
            definition_body(dir.path(), "impl", Some(home.path()))
                .unwrap()
                .as_deref(),
            Some("# Impl\n\nBody --- with dashes\n")
        );

        let main = paths::main_worktree(dir.path()).join(".agents/agents");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(main.join("impl.md"), "no front matter").unwrap();
        assert_eq!(
            definition_body(dir.path(), "impl", Some(home.path()))
                .unwrap()
                .as_deref(),
            Some("no front matter")
        );
        // An unterminated block is body, not metadata.
        assert_eq!(strip_front_matter("---\nname: x\n"), "---\nname: x\n");
    }

    fn write_workflow(project_root: &Path, name: &str, body: &str) {
        let dir = paths::workflows_dir(project_root).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
        std::fs::write(dir.join("workflow.md"), "# md").unwrap();
    }

    #[test]
    fn parses_minimal_config_toml() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["a", "b"]
brief_agents = ["a"]
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        assert_eq!(def.description, "x");
        assert_eq!(def.agents, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(def.brief_agents, vec!["a".to_string()]);
        // `when_to_use` is optional advisory metadata; absent parses as None.
        assert_eq!(def.when_to_use, None);
    }

    #[test]
    fn parses_when_to_use_when_present() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
when_to_use = "use it here"
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        assert_eq!(def.when_to_use.as_deref(), Some("use it here"));
    }

    #[test]
    fn errors_on_missing_description() {
        let dir = tempdir().unwrap();
        write_workflow(dir.path(), "demo", "agents = [\"a\"]\n");
        let result = WorkflowDef::load(dir.path(), "demo");
        assert!(result.is_err());
    }

    #[test]
    fn empty_optional_lists_default_to_empty() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        assert!(def.agents.is_empty());
        assert!(def.brief_agents.is_empty());
    }

    #[test]
    fn load_missing_workflow_returns_workflow_not_found() {
        let dir = tempdir().unwrap();
        let err = WorkflowDef::load(dir.path(), "missing").unwrap_err();
        assert!(matches!(err, PmError::WorkflowNotFound(_)));
    }

    #[test]
    fn validate_ok_when_definition_in_main() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["implementer"]
brief_agents = ["implementer"]
"#,
        );
        let main_agents = paths::main_worktree(dir.path()).join(".agents/agents");
        std::fs::create_dir_all(&main_agents).unwrap();
        std::fs::write(main_agents.join("implementer.md"), "stub").unwrap();

        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        def.validate(dir.path(), "demo").unwrap();
    }

    #[test]
    fn validate_errors_when_team_member_definition_missing() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["frontend-impl"]
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        // Use the explicit-home variant so the test never mutates process
        // env. Pointing the home at our tempdir guarantees no spurious hit
        // on a user's real `~/.agents/agents/frontend-impl.md`.
        let result = def.validate_with_home(dir.path(), "demo", Some(dir.path()));
        assert!(matches!(
            result.unwrap_err(),
            PmError::WorkflowAgentMissing { .. }
        ));
    }

    #[test]
    fn validate_errors_when_home_is_none() {
        // When `home` is None, `validate` should also fail cleanly if main
        // has no matching definition.
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["frontend-impl"]
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        let result = def.validate_with_home(dir.path(), "demo", None);
        assert!(matches!(
            result.unwrap_err(),
            PmError::WorkflowAgentMissing { .. }
        ));
    }

    #[test]
    fn validate_skips_definition_check_for_vanilla_agent() {
        // The reserved vanilla name means a definition-less session —
        // validation must pass with no def file anywhere.
        let name = VANILLA_AGENT;
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            &format!(
                r#"description = "x"
agents = ["{name}"]
brief_agents = ["{name}"]
"#
            ),
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        // Home pointed at the empty tempdir: no definition can resolve.
        def.validate_with_home(dir.path(), "demo", Some(dir.path()))
            .unwrap();
    }

    #[test]
    fn validate_treats_legacy_vanilla_name_as_an_ordinary_agent() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["default"]
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        let err = def
            .validate_with_home(dir.path(), "demo", Some(dir.path()))
            .unwrap_err();
        assert!(
            matches!(err, PmError::WorkflowNamesLegacyVanilla { .. }),
            "{err:?}"
        );

        let main_agents = paths::main_worktree(dir.path()).join(".agents/agents");
        std::fs::create_dir_all(&main_agents).unwrap();
        std::fs::write(main_agents.join("default.md"), "stub").unwrap();
        def.validate_with_home(dir.path(), "demo", Some(dir.path()))
            .unwrap();
    }

    #[test]
    fn validate_resolves_definition_from_either_canonical_store() {
        // The main worktree's `.agents/agents/` and the home one are each
        // sufficient; a harness's own dir is not a source.
        for (in_home, rel, ok) in [
            (false, ".agents/agents", true),
            (true, ".agents/agents", true),
            (false, ".claude/agents", false),
            (true, ".claude/agents", false),
        ] {
            let dir = tempdir().unwrap();
            let home = tempdir().unwrap();
            write_workflow(
                dir.path(),
                "demo",
                r#"description = "x"
agents = ["impl"]
"#,
            );
            let base = if in_home {
                home.path().to_path_buf()
            } else {
                paths::main_worktree(dir.path())
            };
            std::fs::create_dir_all(base.join(rel)).unwrap();
            std::fs::write(base.join(rel).join("impl.md"), "stub").unwrap();
            let def = WorkflowDef::load(dir.path(), "demo").unwrap();
            let result = def.validate_with_home(dir.path(), "demo", Some(home.path()));
            assert_eq!(result.is_ok(), ok, "{rel} (home={in_home}): {result:?}");
        }
    }

    #[test]
    fn missing_definition_error_lists_every_searched_path() {
        let dir = tempdir().unwrap();
        let home = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["ghost"]
"#,
        );
        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        let err = def
            .validate_with_home(dir.path(), "demo", Some(home.path()))
            .unwrap_err()
            .to_string();
        for p in definition_paths(dir.path(), "ghost", Some(home.path())) {
            assert!(err.contains(&p.display().to_string()), "{err}");
        }
        assert!(err.contains(".agents/agents/ghost.md"));
        assert!(!err.contains(".claude"));
    }

    #[test]
    fn validate_errors_when_brief_agent_not_in_team() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["implementer"]
brief_agents = ["reviewer"]
"#,
        );
        let main_agents = paths::main_worktree(dir.path()).join(".agents/agents");
        std::fs::create_dir_all(&main_agents).unwrap();
        std::fs::write(main_agents.join("implementer.md"), "stub").unwrap();

        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        let result = def.validate_with_home(dir.path(), "demo", Some(dir.path()));
        assert!(matches!(result.unwrap_err(), PmError::SafetyCheck(_)));
    }

    #[test]
    fn validate_errors_when_summary_owner_not_in_team() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
agents = ["plain"]
summary_owner = "implementer"
"#,
        );

        let def = WorkflowDef::load(dir.path(), "demo").unwrap();
        let err = def
            .validate_with_home(dir.path(), "demo", Some(dir.path()))
            .unwrap_err();
        assert!(err.to_string().contains("`summary_owner`"), "{err}");
    }

    #[test]
    fn a_config_still_on_auto_spawn_fails_to_load_naming_its_replacement() {
        let dir = tempdir().unwrap();
        write_workflow(
            dir.path(),
            "demo",
            r#"description = "x"
auto_spawn = ["implementer"]
"#,
        );

        let err = WorkflowDef::load(dir.path(), "demo").unwrap_err();

        assert!(matches!(err, PmError::WorkflowAutoSpawn { .. }), "{err}");
        let msg = err.to_string();
        assert!(
            msg.contains("`agents`") && msg.contains("`brief_agents`"),
            "{msg}"
        );
    }

    fn write_global_workflow(dir: &Path, name: &str, body: &str) {
        let dir = dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
        std::fs::write(dir.join("workflow.md"), "# global md").unwrap();
    }

    #[test]
    fn resolve_prefers_project_then_bundled_then_global_customs() {
        let project = tempdir().unwrap();
        let home = tempdir().unwrap();
        let global = GlobalTier::under(home.path());
        write_global_workflow(&global.bundled, "solo", "description = \"bundled\"\n");
        write_global_workflow(&global.customs, "solo", "description = \"leftover\"\n");
        write_global_workflow(
            &global.customs,
            "shared",
            "description = \"global custom\"\n",
        );
        write_global_workflow(&global.customs, "pr-review", "description = \"old copy\"\n");
        write_workflow(
            project.path(),
            "solo",
            "description = \"project override\"\n",
        );

        let (dir, tier) = resolve_dir(Some(project.path()), "solo", &global).unwrap();
        assert_eq!(tier, Tier::Project);
        assert_eq!(dir, paths::workflows_dir(project.path()).join("solo"));
        let (dir, tier) = resolve_dir(Some(project.path()), "shared", &global).unwrap();
        assert_eq!(tier, Tier::Global);
        assert_eq!(dir, global.customs.join("shared"));
        assert!(resolve_dir(Some(project.path()), "ghost", &global).is_none());
        // No project: the global tier alone, the bundled dir over the customs.
        assert_eq!(
            resolve_dir(None, "solo", &global).unwrap(),
            (global.bundled.join("solo"), Tier::Global)
        );
        // A bundled name the data dir lacks still resolves from the config dir.
        assert_eq!(
            resolve_dir(None, "pr-review", &global).unwrap().0,
            global.customs.join("pr-review")
        );

        let def = WorkflowDef::load_with_global(Some(project.path()), "solo", &global).unwrap();
        assert_eq!(def.description, "project override");
        let def = WorkflowDef::load_with_global(None, "solo", &global).unwrap();
        assert_eq!(def.description, "bundled");
        let err =
            WorkflowDef::load_with_global(Some(project.path()), "ghost", &global).unwrap_err();
        assert!(matches!(err, PmError::WorkflowNotFound(_)));

        let list = list_installed_in(Some(project.path()), &global).unwrap();
        let rows: Vec<(&str, Tier, &str)> = list
            .workflows
            .iter()
            .map(|w| (w.name.as_str(), w.tier, w.def.description.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("pr-review", Tier::Global, "old copy"),
                ("shared", Tier::Global, "global custom"),
                ("solo", Tier::Project, "project override")
            ]
        );
        assert!(list.errors.is_empty());
        let global_only = list_installed_in(None, &global).unwrap();
        assert!(global_only.workflows.iter().all(|w| w.tier == Tier::Global));
        assert_eq!(global_only.workflows.len(), 3);
    }

    #[test]
    fn list_installed_empty_when_neither_tier_exists() {
        let dir = tempdir().unwrap();
        let home = tempdir().unwrap();
        let list = list_installed_in(Some(dir.path()), &GlobalTier::under(home.path())).unwrap();
        assert!(list.workflows.is_empty() && list.errors.is_empty());
    }

    #[test]
    fn list_installed_reports_unparseable_workflows_as_errors() {
        let dir = tempdir().unwrap();
        let home = tempdir().unwrap();
        let workflows_dir = paths::workflows_dir(dir.path());
        std::fs::create_dir_all(workflows_dir.join("bad")).unwrap();
        std::fs::write(workflows_dir.join("bad").join("config.toml"), "not toml{{{").unwrap();
        write_workflow(dir.path(), "good", "description = \"ok\"\n");
        let list = list_installed_in(Some(dir.path()), &GlobalTier::under(home.path())).unwrap();
        let names: Vec<_> = list.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, vec!["good"]);
        assert_eq!(list.errors.len(), 1);
        assert_eq!(list.errors[0].0, "bad");
    }
}
