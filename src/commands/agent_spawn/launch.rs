//! What config a spawn launches with: the agent's settings, harness config
//! and the directories it may write outside its worktree.

use std::path::Path;

use crate::commands::onboard;
use crate::error::Result;
use crate::harness::Harness;
use crate::state::project::{
    AgentSettings, AgentsConfig, GlobalConfig, HarnessConfig, ProjectConfig,
    resolve_agent_settings, resolve_harness_config,
};
use crate::state::workflow;
use crate::state::{paths, scope};

/// The agent definition a spawn keys on — for the harness's definition flag
/// and for the per-agent settings lookup alike. The explicit override wins;
/// otherwise the display name doubles as the definition (back-compat).
pub(super) fn effective_definition<'a>(
    agent_definition: Option<&'a str>,
    agent_name: &'a str,
) -> &'a str {
    agent_definition.unwrap_or(agent_name)
}

/// The harness config selects for `definition`, checked before a respawn
/// or fork so a stored session id from a different harness isn't resumed.
pub(crate) fn configured_harness(
    definition: &str,
    project: &AgentsConfig,
    global: &AgentsConfig,
) -> Result<Harness> {
    Ok(resolve_agent_settings(project, global, definition)?.harness)
}

/// Directories outside the worktree an agent must be able to write, for a
/// harness that sandboxes: pm's state, the shared `.git` every worktree
/// writes through, pm's global dirs ([`global_dirs`]), plus any
/// `[harness.codex] writable_roots` (relative ones resolve against the
/// project root).
pub(super) fn writable_dirs(
    project_root: &Path,
    config: &HarnessConfig,
) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![
        paths::pm_dir(project_root),
        paths::main_worktree(project_root).join(".git"),
    ];
    dirs.extend(global_dirs());
    for root in config.codex.writable_roots.as_deref().unwrap_or(&[]) {
        let path = Path::new(root);
        dirs.push(if path.is_absolute() {
            path.to_path_buf()
        } else {
            project_root.join(path)
        });
    }
    dirs
}

/// pm's global dirs, none inside another.
fn global_dirs() -> Vec<std::path::PathBuf> {
    let Ok(pm) = paths::global_dirs() else {
        return Vec::new();
    };
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for dir in [pm.config, pm.state, pm.cache, pm.runtime] {
        if !out.iter().any(|d| dir.starts_with(d)) {
            out.push(dir);
        }
    }
    out
}

/// Directories outside the worktree an agent only reads, for a harness
/// whose sandbox blocks reads: the bundled workflows, which `pm workflow
/// show` reads. Not the whole data dir, which also holds home's project.
fn read_dirs() -> Vec<std::path::PathBuf> {
    paths::global_data_dir()
        .map(|data| paths::bundled_workflows_dir_in(&data))
        .into_iter()
        .collect()
}

/// The pm state dirs outside its worktree that an agent of `definition`
/// edits: every agent may own a summary, the orchestrator also keeps the
/// information store, and the supervisor edits pm's config.
fn edit_dirs(project_root: &Path, definition: &str) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![paths::summaries_dir(project_root)];
    if definition == scope::orchestrator_definition(project_root) {
        dirs.insert(0, paths::docs_dir(project_root));
    }
    if definition == onboard::SUPERVISOR
        && let Ok(config) = paths::global_config_dir()
    {
        dirs.push(config);
    }
    dirs
}

/// The directories an agent of `scope` must not edit: main's checkout,
/// for every scope but main's.
pub(crate) fn protected_dirs(project_root: &Path, scope: &str) -> Vec<std::path::PathBuf> {
    if scope == scope::MAIN {
        Vec::new()
    } else {
        vec![paths::main_worktree(project_root)]
    }
}

/// The definition that reaches the harness: the effective definition, except
/// the reserved vanilla name, which launches a definition-less
/// session even if a matching definition file happens to exist.
pub(crate) fn definition_flag(effective_definition: &str) -> Option<&str> {
    (!workflow::is_vanilla(effective_definition)).then_some(effective_definition)
}

/// What config has a spawn of `definition` (the effective one) launch with:
/// the one resolution a spawn and its
/// [`launch_stamp`](crate::commands::launch_stamp) share.
pub(crate) struct LaunchConfig {
    /// Re-resolved from config on every spawn, never stored on the registry
    /// entry, so restart, fork and heal pick up config edits.
    pub settings: AgentSettings,
    pub harness_config: HarnessConfig,
    pub writable_dirs: Vec<std::path::PathBuf>,
    pub read_dirs: Vec<std::path::PathBuf>,
    pub edit_dirs: Vec<std::path::PathBuf>,
    pub protected_dirs: Vec<std::path::PathBuf>,
}

pub(crate) fn resolve_launch(
    project_root: &Path,
    scope: &str,
    definition: &str,
    config: &ProjectConfig,
    global: &GlobalConfig,
) -> Result<LaunchConfig> {
    let settings = resolve_agent_settings(&config.agents, &global.agents, definition)?;
    let harness_config = resolve_harness_config(&config.harness, &global.harness);
    let writable_dirs = writable_dirs(project_root, &harness_config);
    let edit_dirs = edit_dirs(project_root, definition);
    Ok(LaunchConfig {
        settings,
        harness_config,
        writable_dirs,
        read_dirs: read_dirs(),
        edit_dirs,
        protected_dirs: protected_dirs(project_root, scope),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{self, Harness, SpawnSpec};
    use crate::state::project::{AgentsConfig, HarnessConfig};
    use std::path::PathBuf;

    #[test]
    fn vanilla_agent_gets_no_definition_flag() {
        // The reserved name is filtered out of the definition flag; any
        // other definition passes through.
        let alias = "plain";
        assert_eq!(definition_flag(alias), None, "{alias}");
        let cmd = Harness::ClaudeCode.build_cmd(
            &SpawnSpec {
                definition: definition_flag(alias),
                ..Default::default()
            },
            &HarnessConfig::default(),
            &harness::PreLaunch::default(),
        );
        assert!(
            !cmd.contains("--agent"),
            "vanilla spawn must not pass --agent, got: {cmd}"
        );
        assert_eq!(definition_flag("reviewer"), Some("reviewer"));
    }

    #[test]
    fn the_orchestrator_also_edits_the_information_store() {
        let root = Path::new("/proj");
        assert_eq!(
            edit_dirs(root, scope::DEFAULT_ORCHESTRATOR),
            [
                PathBuf::from("/proj/.pm/docs"),
                PathBuf::from("/proj/.pm/summaries")
            ]
        );
        assert_eq!(
            edit_dirs(root, "reviewer"),
            [PathBuf::from("/proj/.pm/summaries")]
        );
    }

    #[test]
    fn the_supervisor_also_edits_pm_config() {
        let root = Path::new("/proj");
        assert_eq!(
            edit_dirs(root, onboard::SUPERVISOR),
            [
                PathBuf::from("/proj/.pm/summaries"),
                paths::global_config_dir().unwrap()
            ]
        );
    }

    #[test]
    fn only_agents_outside_main_are_kept_out_of_main() {
        let root = Path::new("/proj");
        assert!(protected_dirs(root, scope::MAIN).is_empty());
        assert_eq!(
            protected_dirs(root, "feat-x"),
            [PathBuf::from("/proj/main")]
        );
    }

    #[test]
    fn writable_dirs_are_pm_state_shared_git_global_dirs_and_configured_roots() {
        let root = Path::new("/proj");
        let config = HarnessConfig {
            codex: crate::state::project::CodexConfig {
                writable_roots: Some(vec!["/abs/cache".into(), "main/target".into()]),
                ..Default::default()
            },
            ..Default::default()
        };
        let pm = paths::global_dirs().unwrap();
        let mut expected = vec![
            PathBuf::from("/proj/.pm"),
            PathBuf::from("/proj/main/.git"),
            pm.config,
            pm.state,
            pm.cache,
        ];
        expected.extend([
            PathBuf::from("/abs/cache"),
            PathBuf::from("/proj/main/target"),
        ]);
        assert_eq!(writable_dirs(root, &config), expected);
    }

    #[test]
    fn settings_are_keyed_by_definition_not_display_name() {
        // A named agent (display `backend-dev`, definition `implementer`)
        // takes the definition's settings, not the display name's.
        let project = AgentsConfig {
            models: [
                ("implementer".to_string(), "opus".to_string()),
                ("backend-dev".to_string(), "haiku".to_string()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let named = effective_definition(Some("implementer"), "backend-dev");
        let settings = resolve_agent_settings(&project, &AgentsConfig::default(), named).unwrap();
        assert_eq!(settings.model.as_deref(), Some("opus"));

        // With no override the display name doubles as the definition.
        let plain = effective_definition(None, "backend-dev");
        let settings = resolve_agent_settings(&project, &AgentsConfig::default(), plain).unwrap();
        assert_eq!(settings.model.as_deref(), Some("haiku"));
    }
}
