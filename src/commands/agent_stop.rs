//! `pm agent stop`, and the clean stop of several agents that it and `pm
//! agent delete` share ([`end_many`]).

use std::path::Path;
use std::time::Instant;

use crate::commands::agent_restart::callers_agent;
use crate::commands::clean_stop::{self, Target};
use crate::error::{PmError, Result};
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::project::ProjectConfig;
use crate::tmux;

/// Stop a running agent: end it in its window ([`tmux::panes::end_agent`])
/// and set `active = false` in the registry. Idempotent — succeeds even if
/// the window is already gone. It does not wait: [`agent_stop_many`] does.
pub fn agent_stop(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    tmux_server: Option<&str>,
) -> Result<String> {
    let (line, window) = stop_entry(project_root, feature, agent_name, tmux_server)?;
    // Idempotent, and last: it may end this process.
    if let Some(target) = window {
        let _ = tmux::panes::end_agent(tmux_server, &target);
    }
    Ok(line)
}

/// Mark the agent inactive; its report line, and its window, left running.
fn stop_entry(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    tmux_server: Option<&str>,
) -> Result<(String, Option<String>)> {
    crate::messages::validate_name(agent_name, "agent")?;

    let pm_dir = paths::pm_dir(project_root);
    let agents_dir = paths::agents_dir(project_root);
    let config = ProjectConfig::load(&pm_dir)?;
    let session_name = tmux::session_name(&config.project.name, feature);

    let mut registry = AgentRegistry::load(&agents_dir, feature)?;

    let entry = registry.require_mut(agent_name, feature)?;

    entry.active = false;
    registry.save(&agents_dir, feature)?;

    let window = tmux::find_window(tmux_server, &session_name, agent_name)?;
    Ok((format!("Stopped agent '{agent_name}' in {feature}"), window))
}

/// What a stop or delete of several agents did.
#[derive(Debug)]
pub struct Ended {
    /// One per agent, in the order asked for, the caller's last.
    pub results: Vec<Result<String>>,
    /// The agent each of `results` is for.
    pub agents: Vec<String>,
    /// How many of `results`' errors are agents left running.
    pub left: usize,
    /// The window of the agent this process runs in, ended by
    /// [`Ended::finish`].
    own: Option<String>,
}

impl Ended {
    /// End the window this process runs in, if it was among those ended:
    /// that ends the process, so it comes after the results are printed.
    pub fn finish(self, tmux_server: Option<&str>) {
        if let Some(target) = self.own {
            let _ = tmux::panes::end_agent(tmux_server, &target);
        }
    }
}

/// End each of `names` with `end`, which returns its report line and the
/// window to end, once it is ready ([`clean_stop`]): busy ones are waited
/// for until `deadline`, and those still busy, or asking, are left running,
/// unless `force`. `verb` names the command, as `stop` or `delete`. The
/// agent this process runs in is never waited for and is ended last, by
/// [`Ended::finish`]. Continues on error.
#[allow(clippy::too_many_arguments)]
pub fn end_many(
    project_root: &Path,
    feature: &str,
    names: &[String],
    force: bool,
    deadline: Instant,
    tmux_server: Option<&str>,
    verb: &str,
    end: impl Fn(&str) -> Result<(String, Option<String>)>,
) -> Ended {
    let caller = callers_agent(project_root, feature, names, tmux_server);
    let others: Vec<Target> = names
        .iter()
        .filter(|n| Some(*n) != caller)
        .map(|n| Target::new(project_root, feature, n))
        .collect();
    let settled = clean_stop::settle(&others, force, deadline, tmux_server);
    let mut ended = Ended {
        results: Vec::new(),
        agents: Vec::new(),
        left: 0,
        own: None,
    };
    for target in &others {
        let name = &target.agent;
        let result = match settled.left(target) {
            Some(why) => {
                ended.left += 1;
                Err(PmError::SafetyCheck(format!(
                    "agent '{name}' was left running: {why}; {} interrupts it",
                    force_command(project_root, feature, name, verb)
                )))
            }
            None => end(name).map(|(line, window)| {
                if let Some(window) = window {
                    let _ = tmux::panes::end_agent(tmux_server, &window);
                }
                line
            }),
        };
        ended.agents.push(name.clone());
        ended.results.push(result);
    }
    drop(settled);
    if let Some(name) = caller {
        let result = end(name).map(|(line, window)| {
            ended.own = window;
            line
        });
        ended.agents.push(name.clone());
        ended.results.push(result);
    }
    ended
}

/// `agent 'a'`, or `agents 'a', 'b'`.
pub fn named_agents(agents: &[&str]) -> String {
    let quoted: Vec<String> = agents.iter().map(|a| format!("'{a}'")).collect();
    let s = if agents.len() == 1 { "" } else { "s" };
    format!("agent{s} {}", quoted.join(", "))
}

/// The command that ends `agent` of `scope` without waiting, quoted.
pub(crate) fn force_command(project_root: &Path, scope: &str, agent: &str, verb: &str) -> String {
    format!(
        "`pm agent {verb} {agent} --force --scope {scope} --project {}`",
        paths::project_name(project_root)
    )
}

/// Stop multiple agents, each once it is ready ([`end_many`]).
pub fn agent_stop_many(
    project_root: &Path,
    feature: &str,
    names: &[String],
    force: bool,
    deadline: Instant,
    tmux_server: Option<&str>,
) -> Ended {
    end_many(
        project_root,
        feature,
        names,
        force,
        deadline,
        tmux_server,
        "stop",
        |name| stop_entry(project_root, feature, name, tmux_server),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_spawn::test_support::setup_project;
    use crate::testing::{TestServer, agent_entry};
    use tempfile::tempdir;

    fn register_agent(dir: &Path, feature: &str, name: &str) {
        let agents_dir = paths::agents_dir(dir);
        let mut registry = AgentRegistry::load(&agents_dir, feature).unwrap();
        registry.register(name, agent_entry(name));
        registry.save(&agents_dir, feature).unwrap();
    }

    #[test]
    fn stop_kills_window_and_marks_inactive() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        // Create a window for the agent
        let worktree = dir.path().join(&feature);
        tmux::new_window(
            server.name(),
            &session_name,
            &worktree,
            Some("reviewer"),
            true,
        )
        .unwrap();
        register_agent(dir.path(), &feature, "reviewer");

        let msg = agent_stop(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Stopped agent 'reviewer'"));

        // Window should be gone
        let window = tmux::find_window(server.name(), &session_name, "reviewer").unwrap();
        assert!(window.is_none());

        // active flag should be false
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(!registry.get("reviewer").unwrap().active);
    }

    #[test]
    fn stop_idempotent_when_window_already_gone() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        // Register agent but don't create a window
        register_agent(dir.path(), &feature, "reviewer");

        let msg = agent_stop(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Stopped agent 'reviewer'"));

        // active flag should be false
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(!registry.get("reviewer").unwrap().active);
    }

    #[test]
    fn stop_errors_for_unknown_agent() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        let result = agent_stop(dir.path(), &feature, "nonexistent", server.name());
        assert!(result.is_err());
    }

    #[test]
    fn stop_rejects_invalid_name() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        let result = agent_stop(dir.path(), &feature, "../evil", server.name());
        assert!(result.is_err());
    }

    #[test]
    fn stop_waits_for_a_busy_agent_leaves_one_still_busy_running_and_force_stops_it() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_fake_agent_busy_for(&project, &session, "login", "settling", 1);
        server.spawn_fake_agent(&project, &session, "login", "busy");
        let names = ["settling", "busy"].map(String::from);
        let active = |agent: &str| {
            let registry = AgentRegistry::load(&paths::agents_dir(&project), "login").unwrap();
            registry.get(agent).unwrap().active
        };
        let window = |agent: &str| tmux::find_window(server.name(), &session, agent).unwrap();

        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        let ended = agent_stop_many(&project, "login", &names, false, deadline, server.name());

        assert!(ended.results[0].is_ok(), "{:?}", ended.results[0]);
        assert!(!active("settling") && window("settling").is_none());
        let left = ended.results[1].as_ref().unwrap_err().to_string();
        assert_eq!(
            left,
            format!(
                "agent 'busy' was left running: it is still mid-turn after 3s; `pm agent stop \
                 busy --force --scope login --project {project_name}` interrupts it"
            )
        );
        assert_eq!(ended.left, 1);
        assert!(active("busy") && window("busy").is_some());

        let names = ["busy".to_string()];
        let far = Instant::now() + std::time::Duration::from_secs(60);
        let ended = agent_stop_many(&project, "login", &names, true, far, server.name());
        assert!(ended.results[0].is_ok(), "{:?}", ended.results[0]);
        assert!(!active("busy") && window("busy").is_none());
    }

    #[test]
    fn stop_many_continues_on_error() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        register_agent(dir.path(), &feature, "reviewer");
        // "nonexistent" is not registered

        let results = agent_stop_many(
            dir.path(),
            &feature,
            &["reviewer".to_string(), "nonexistent".to_string()],
            false,
            Instant::now(),
            server.name(),
        )
        .results;
        assert_eq!(results.len(), 2);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
    }
}
