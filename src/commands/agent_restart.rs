//! `pm agent restart <names>`. [`agent_restart_many`] is the per-scope
//! restart that `--all` ([`agent_restart_all`](super::agent_restart_all))
//! and `pm update` also run.
//!
//! A restart first waits for its agents to settle
//! ([`clean_stop`]); one still mid-turn or on background work at the
//! deadline is left running and refused, unless `force` interrupts it and has it
//! resume. An agent known idle as it stops resumes with nothing to carry
//! on, so it gets no launch prompt unless its harness needs one to arm
//! ([`SpawnParams::idle`](super::agent_spawn::SpawnParams::idle)).

use std::path::Path;
use std::time::Instant;

use crate::commands::agent_spawn::{SpawnOutcome, agent_spawn, agent_spawn_in, notes_suffix};
use crate::commands::clean_stop::{self, Target, Was};
use crate::commands::launch_check::{self, FailedLaunch};
use crate::error::{PmError, Result};
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::project::ProjectConfig;
use crate::tmux::{self, panes};

/// Restart a single agent: respawn it in its window's agent pane, which
/// keeps the window, its name, and any panes the user split beside it.
/// The `active` flag stays `true` throughout. If the agent has a stored
/// `session_id`, its harness resumes that session on respawn. If the entry
/// records an explicit `agent_definition`, the definition is preserved
/// across the restart (relayed via `agent_spawn` reading the registry).
///
/// When `keep_old` is set the old pane is left running and returned, for a
/// caller whose own process lives in it; the agent starts in a pane split
/// off it, which takes back the old one's area once it is killed. When `resume` is
/// set the agent is first sent a message telling it to resume, which its
/// respawned session reads at its first Stop hook. `idle` says it was known
/// idle as it stopped. With `focus`, its window becomes its session's
/// current one, which moves every client viewing it.
#[allow(clippy::too_many_arguments)]
fn restart_one(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    tmux_server: Option<&str>,
    keep_old: bool,
    resume: bool,
    idle: bool,
    focus: bool,
) -> Result<(String, Option<String>)> {
    crate::messages::validate_name(agent_name, "agent")?;

    let pm_dir = paths::pm_dir(project_root);
    let agents_dir = paths::agents_dir(project_root);
    let config = ProjectConfig::load(&pm_dir)?;
    let session_name = tmux::session_name(&config.project.name, feature);

    let registry = AgentRegistry::load(&agents_dir, feature)?;

    registry.require(agent_name, feature)?;

    let messages_dir = paths::messages_dir(project_root);
    let told = if resume {
        Some(messages::send(
            &messages_dir,
            feature,
            agent_name,
            RESUME_SENDER,
            resume_body(keep_old),
        )?)
    } else {
        None
    };

    let worktree = project_root.join(feature);
    // The resume message is queued first, so the spawn sees it unread and
    // launches no prompt of its own; a refused spawn takes it back.
    let spawned = (|| -> Result<_> {
        let old_pane = match tmux::find_window(tmux_server, &session_name, agent_name)? {
            Some(window) => panes::agent_pane(tmux_server, &window)?,
            None => None,
        };
        // `None` for the definition makes agent_spawn re-read the stored one,
        // so an aliased agent keeps its definition.
        Ok(match old_pane {
            None => (
                agent_spawn(project_root, feature, agent_name, None, None, tmux_server)?,
                None,
            ),
            Some(pane) if keep_old => {
                let fresh = panes::split(tmux_server, &pane, &worktree)?;
                (
                    agent_spawn_in(
                        project_root,
                        feature,
                        agent_name,
                        None,
                        &fresh,
                        false,
                        tmux_server,
                    )?,
                    Some(pane),
                )
            }
            Some(pane) => {
                panes::respawn(tmux_server, &pane, &worktree)?;
                (
                    agent_spawn_in(
                        project_root,
                        feature,
                        agent_name,
                        None,
                        &pane,
                        idle,
                        tmux_server,
                    )?,
                    None,
                )
            }
        })
    })();
    if spawned.is_err()
        && let Some(index) = told
    {
        let _ = messages::withdraw(&messages_dir, feature, agent_name, RESUME_SENDER, index);
    }
    let ((outcome, _, notes), kept) = spawned?;

    if focus && let Some(window) = tmux::find_window(tmux_server, &session_name, agent_name)? {
        let _ = tmux::select_window(tmux_server, &window);
    }

    let mut line = restarted_line(agent_name, outcome, &notes);
    if resume && !keep_old {
        line.push_str("; it was interrupted mid-turn and is told to resume");
    }
    Ok((line, kept))
}

/// The command that restarts `agent` of `scope` in `project`, quoted for a
/// message; it names both, so it runs from anywhere.
pub(crate) fn restart_command(project: &str, scope: &str, agent: &str) -> String {
    format!("`pm agent restart {agent} --scope {scope} --project {project}`")
}

/// The report line for an agent that was stopped and respawned.
pub(super) fn restarted_line(agent_name: &str, outcome: SpawnOutcome, notes: &[String]) -> String {
    let resumed = if outcome == SpawnOutcome::Resumed {
        " (resumed session)"
    } else {
        ""
    };
    format!(
        "Restarted agent '{agent_name}'{resumed}{}",
        notes_suffix(notes)
    )
}

/// Completed restarts, in the order they ran.
#[derive(Debug)]
pub struct Restarted {
    pub results: Vec<Result<String>>,
    /// The agent each of `results` is for.
    pub agents: Vec<String>,
    /// The agents refused as mid-turn, each with why, in a clause naming
    /// no agent.
    pub(super) refused: Vec<(String, String)>,
    /// The agents other than the caller restarted mid-turn, each told to
    /// resume.
    pub(super) interrupted: Vec<String>,
    /// The agents whose harness was left running without coming up.
    pub(super) not_up: Vec<String>,
    /// Each restarted agent but the caller, by its index in `results`: the
    /// caller's report prints in its old pane, which is killed right after,
    /// so its launch is not waited for.
    launched: Vec<(usize, String)>,
    /// The old pane of the agent the restart ran from, left to
    /// [`Restarted::finish`].
    caller_pane: Option<String>,
}

impl Restarted {
    /// Turn the result of each launched agent whose harness exited at
    /// launch or did not come up into an error saying why
    /// ([`launch_check`]).
    pub fn confirm_launches(
        &mut self,
        project_root: &Path,
        scope: &str,
        tmux_server: Option<&str>,
    ) {
        let names: Vec<String> = self.launched.iter().map(|(_, n)| n.clone()).collect();
        let failed = launch_check::confirm(project_root, scope, &names, tmux_server);
        self.record_failures(failed);
    }

    /// The agents whose launch [`Restarted::confirm_launches`] would watch.
    pub(super) fn launched(&self) -> impl Iterator<Item = &str> {
        self.launched.iter().map(|(_, n)| n.as_str())
    }

    pub(super) fn record_failures(&mut self, failed: Vec<FailedLaunch>) {
        for failure in failed {
            if let Some((at, name)) = self
                .launched
                .iter()
                .find(|(_, n)| *n == failure.launch.agent)
            {
                self.results[*at] = Err(PmError::Agent(failure.message()));
                if failure.not_up() {
                    self.not_up.push(name.clone());
                }
            }
        }
    }

    /// The restart's closing error when agents left running without coming
    /// up change what it says ([`not_up_failure`]).
    pub fn not_up_failure(&self) -> Option<String> {
        if self.not_up.is_empty() {
            return None;
        }
        let failed: Vec<&str> = self
            .results
            .iter()
            .zip(&self.agents)
            .filter(|(r, _)| r.is_err())
            .map(|(_, a)| a.as_str())
            .collect();
        let named = crate::commands::agent_stop::named_agents(&failed);
        match not_up_failure(failed.len(), self.not_up.len())? {
            NOT_UP => Some(format!("restarted, but {named} did not come up")),
            _ => Some(format!("{named} failed to restart or did not come up")),
        }
    }

    /// Kill the old pane the restart ran from, if it ran from one. That
    /// ends the calling process, so it comes after the results are printed.
    pub fn finish(self, tmux_server: Option<&str>) {
        if let Some(pane) = self.caller_pane {
            let _ = panes::kill(tmux_server, &pane);
        }
    }
}

const NOT_UP: &str = "restarted, but some agents did not come up";

/// The closing error of a restart with `failed` failures, `not_up` of them
/// agents restarted but not come up; `None` when none is. An agent that
/// didn't come up was still restarted, so failures that are all such don't
/// say the restart failed.
pub fn not_up_failure(failed: usize, not_up: usize) -> Option<&'static str> {
    match (failed, not_up) {
        (_, 0) => None,
        (f, n) if f == n => Some(NOT_UP),
        _ => Some("some agents failed to restart or did not come up"),
    }
}

/// The sender of the message that tells an interrupted agent to resume.
pub(super) const RESUME_SENDER: &str = "no-reply-restart";

/// Restart multiple agents. Continues on error. An agent whose turn the
/// restart would cut short — busy, asking, or running background work — is
/// waited for until `deadline` (module docs), then refused, unless `force`,
/// and is then told to resume once it is back. An agent whose window holds
/// this process is restarted last, never waited for, always told to
/// resume, and its old pane left to [`Restarted::finish`]: killing it ends
/// the restart. With `focus`, each restarted agent's window becomes its
/// session's current one, moving every client viewing the session; a
/// restart asked for away from the terminal leaves what clients view alone.
pub fn agent_restart_many(
    project_root: &Path,
    feature: &str,
    names: &[String],
    force: bool,
    focus: bool,
    deadline: Instant,
    tmux_server: Option<&str>,
) -> Restarted {
    let caller = callers_agent(project_root, feature, names, tmux_server);
    let others: Vec<Target> = names
        .iter()
        .filter(|n| Some(*n) != caller)
        .map(|n| Target::new(project_root, feature, n))
        .collect();
    let settled = clean_stop::settle(&others, force, deadline, tmux_server);
    let mut restarted = Restarted {
        results: Vec::new(),
        agents: Vec::new(),
        refused: Vec::new(),
        interrupted: Vec::new(),
        not_up: Vec::new(),
        launched: Vec::new(),
        caller_pane: None,
    };
    for target in &others {
        let name = &target.agent;
        let result = match settled.left(target) {
            Some(why) => {
                restarted.refused.push((name.clone(), why.to_string()));
                Err(PmError::SafetyCheck(format!(
                    "agent '{name}' was left running: {why}; pass --force to interrupt it and \
                     have it resume"
                )))
            }
            None => {
                let was = settled.ready(target).unwrap_or(Was::Unknown);
                let resume = was == Was::MidTurn;
                restart_one(
                    project_root,
                    feature,
                    name,
                    tmux_server,
                    false,
                    resume,
                    was == Was::Idle,
                    focus,
                )
                .map(|(line, _)| {
                    restarted
                        .launched
                        .push((restarted.results.len(), name.clone()));
                    if resume {
                        restarted.interrupted.push(name.clone());
                    }
                    line
                })
            }
        };
        restarted.agents.push(name.clone());
        restarted.results.push(result);
    }
    if let Some(name) = caller {
        let result = restart_one(
            project_root,
            feature,
            name,
            tmux_server,
            true,
            true,
            false,
            focus,
        )
        .map(|(line, kept)| {
            restarted.caller_pane = kept;
            line
        });
        restarted.agents.push(name.clone());
        restarted.results.push(result);
    }
    restarted
}

fn resume_body(caller: bool) -> &'static str {
    if caller {
        "`pm agent restart` restarted you mid-turn, as you asked; the restart completed. \
         Resume the task you were working on."
    } else {
        "`pm agent restart --force` restarted you mid-turn. Your last tool call or background \
         task may not have completed: check its effect, then resume the task you were \
         working on."
    }
}

/// The one of `names` whose agent pane this process runs in. Only the
/// agent `PM_AGENT_NAME` names is looked for: every agent pane exports it.
pub(crate) fn callers_agent<'a>(
    project_root: &Path,
    feature: &str,
    names: &'a [String],
    tmux_server: Option<&str>,
) -> Option<&'a String> {
    let own = std::env::var("PM_AGENT_NAME").ok()?;
    let name = names.iter().find(|name| **name == own)?;
    let config = ProjectConfig::load(&paths::pm_dir(project_root)).ok()?;
    let session_name = tmux::session_name(&config.project.name, feature);
    let window = tmux::find_window(tmux_server, &session_name, name).ok()??;
    let pid = std::process::id();
    tmux::pane_processes(tmux_server, &window)
        .unwrap_or_default()
        .iter()
        .any(|p| p.pid == pid)
        .then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_spawn;
    use crate::commands::agent_spawn::test_support::setup_project;
    use crate::commands::launch_check::Launch;
    use crate::harness::Harness;
    use crate::testing::{TestServer, agent_entry};
    use tempfile::tempdir;

    fn restart(
        project_root: &Path,
        feature: &str,
        agent_name: &str,
        tmux_server: Option<&str>,
    ) -> Result<String> {
        restart_one(
            project_root,
            feature,
            agent_name,
            tmux_server,
            false,
            false,
            false,
            true,
        )
        .map(|(line, _)| line)
    }

    #[test]
    fn restart_respawns_agent_window() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        // Spawn agent first
        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();

        // Verify window exists
        assert!(
            tmux::find_window(server.name(), &session_name, "reviewer")
                .unwrap()
                .is_some()
        );

        // Restart
        let msg = restart(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Restarted agent 'reviewer'"));

        // Window should still exist (new one)
        assert!(
            tmux::find_window(server.name(), &session_name, "reviewer")
                .unwrap()
                .is_some()
        );

        // active flag should still be true
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert!(registry.get("reviewer").unwrap().active);
    }

    #[test]
    fn restart_lands_on_new_window() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        // Spawn the agent, then create and select a different window so the
        // active window is NOT the agent's at restart time.
        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();

        let other = tmux::new_window(
            server.name(),
            &session_name,
            dir.path(),
            Some("other"),
            true,
        )
        .unwrap();
        tmux::select_window(server.name(), &other).unwrap();
        assert_eq!(
            tmux::active_window_name(server.name(), &session_name).unwrap(),
            Some("other".to_string())
        );

        restart(dir.path(), &feature, "reviewer", server.name()).unwrap();

        // After restart, the client should be focused on the reviewer window.
        assert_eq!(
            tmux::active_window_name(server.name(), &session_name).unwrap(),
            Some("reviewer".to_string())
        );
    }

    #[test]
    fn restart_respawns_only_the_agents_pane_of_a_split_window() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);
        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();
        let window = tmux::find_window(server.name(), &session_name, "reviewer")
            .unwrap()
            .unwrap();
        let agent = panes::agent_pane(server.name(), &window).unwrap().unwrap();
        let user = server.split_before(&window);
        let user_pid = server.tmux_stdout(&["display-message", "-p", "-t", &user, "#{pane_pid}"]);
        let agent_pid = server.tmux_stdout(&["display-message", "-p", "-t", &agent, "#{pane_pid}"]);

        restart(dir.path(), &feature, "reviewer", server.name()).unwrap();

        assert_eq!(
            tmux::find_window(server.name(), &session_name, "reviewer").unwrap(),
            Some(window.clone())
        );
        assert_eq!(
            panes::agent_pane(server.name(), &window).unwrap(),
            Some(agent.clone())
        );
        let pid =
            |pane: &str| server.tmux_stdout(&["display-message", "-p", "-t", pane, "#{pane_pid}"]);
        assert_eq!(pid(&user), user_pid);
        assert_ne!(pid(&agent), agent_pid);
        server.wait_for_pane_text(&agent, "PM_AGENT_NAME=reviewer");
    }

    #[test]
    fn restart_with_session_id_resumes() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        // Spawn agent and set a session_id
        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();

        agent_spawn::test_support::record_session(dir.path(), &feature, "reviewer", "sess-abc");

        let msg = restart(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("resumed session"));

        // Window should exist
        assert!(
            tmux::find_window(server.name(), &session_name, "reviewer")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn restart_of_a_session_that_never_took_a_turn_starts_fresh_and_says_so() {
        // SessionStart recorded the id, but Claude Code writes no transcript
        // until a turn, and its `--resume` of that id would exit.
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);
        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();
        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        registry.get_mut("reviewer").unwrap().session_id = "sess-unturned".to_string();
        registry.save(&agents_dir, &feature).unwrap();

        let msg = restart(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert_eq!(
            msg,
            "Restarted agent 'reviewer' (claude-code has no conversation for session \
             sess-unturned; previous session not resumed)"
        );
        let target = tmux::find_window(server.name(), &session_name, "reviewer")
            .unwrap()
            .unwrap();
        server.wait_for_pane_text(&target, "PM_AGENT_NAME=reviewer && claude");
        let text = tmux::capture_pane(server.name(), &target).unwrap();
        assert!(!text.contains("--resume"), "{text}");
    }

    #[test]
    fn restart_after_harness_change_reports_it() {
        let _guard = crate::testing::CODEX_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        agent_spawn::agent_spawn(dir.path(), &feature, "reviewer", None, None, server.name())
            .unwrap();
        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        registry.get_mut("reviewer").unwrap().session_id = "cc-session".to_string();
        registry.save(&agents_dir, &feature).unwrap();

        let pm_dir = paths::pm_dir(dir.path());
        let mut config = ProjectConfig::load(&pm_dir).unwrap();
        config
            .agents
            .harness
            .insert("reviewer".to_string(), "codex".to_string());
        config.save(&pm_dir).unwrap();

        let msg = restart(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert_eq!(
            msg,
            "Restarted agent 'reviewer' (harness changed claude-code → codex; previous session \
             not resumed)"
        );
        let target = tmux::find_window(server.name(), &session_name, "reviewer")
            .unwrap()
            .unwrap();
        server.wait_for_pane_text(
            &target,
            "&& pm harness codex-host --approval 'never' --sandbox 'danger-full-access' --prompt 'Stand by.'",
        );
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        assert_eq!(registry.get("reviewer").unwrap().harness, Harness::Codex);
    }

    #[test]
    fn restart_without_window_still_spawns() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        // Register agent without creating a window
        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", agent_entry("reviewer"));
        registry.save(&agents_dir, &feature).unwrap();

        let msg = restart(dir.path(), &feature, "reviewer", server.name()).unwrap();
        assert!(msg.contains("Restarted agent 'reviewer'"));
    }

    #[test]
    fn restart_preserves_agent_definition_alias() {
        // After spawning an aliased agent (display name != definition),
        // a restart must preserve the stored definition so the new claude
        // process is launched with the same `--agent <def>` flag.
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (session_name, feature) = setup_project(dir.path(), &server);

        agent_spawn::agent_spawn(
            dir.path(),
            &feature,
            "frontend-dev",
            Some("implementer"),
            None,
            server.name(),
        )
        .unwrap();

        let msg = restart(dir.path(), &feature, "frontend-dev", server.name()).unwrap();
        assert!(msg.contains("Restarted agent 'frontend-dev'"));

        // Window still exists under display name
        assert!(
            tmux::find_window(server.name(), &session_name, "frontend-dev")
                .unwrap()
                .is_some()
        );

        // Registry retains the definition
        let agents_dir = paths::agents_dir(dir.path());
        let registry = AgentRegistry::load(&agents_dir, &feature).unwrap();
        let entry = registry.get("frontend-dev").unwrap();
        assert_eq!(entry.agent_definition.as_deref(), Some("implementer"));
    }

    #[test]
    fn restart_errors_for_unknown_agent() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        let result = restart(dir.path(), &feature, "nonexistent", server.name());
        assert!(result.is_err());
    }

    #[test]
    fn restart_many_continues_on_error() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (_session_name, feature) = setup_project(dir.path(), &server);

        // Register only reviewer
        let agents_dir = paths::agents_dir(dir.path());
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", agent_entry("reviewer"));
        registry.save(&agents_dir, &feature).unwrap();

        let results = agent_restart_many(
            dir.path(),
            &feature,
            &["reviewer".to_string(), "nonexistent".to_string()],
            false,
            true,
            Instant::now(),
            server.name(),
        )
        .results;
        assert_eq!(results.len(), 2);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
    }

    #[test]
    fn only_the_restarted_agent_that_exited_at_launch_has_its_result_turned_into_an_error() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_fake_agent(&project, &session, "login", "implementer");
        server.spawn_dead_fake_agent(&project, &session, "login", "reviewer");
        server.spawn_dead_fake_agent(&project, &session, "login", "qa");
        let names = ["implementer", "reviewer", "qa"].map(String::from);

        let mut restarted = agent_restart_many(
            &project,
            "login",
            &names,
            false,
            true,
            Instant::now(),
            server.name(),
        );
        restarted.record_failures(vec![FailedLaunch {
            launch: Launch {
                project_root: project.clone(),
                scope: "login".to_string(),
                agent: "reviewer".into(),
            },
            failure: crate::commands::launch_check::Failure::Exited,
            output: "  error: bad flag".into(),
        }]);

        let results = &restarted.results;
        assert!(
            results[0]
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("--force")
        );
        let exited = results[1].as_ref().unwrap_err().to_string();
        assert!(
            exited.contains("agent 'reviewer': its harness exited at launch")
                && exited.ends_with("error: bad flag"),
            "{exited}"
        );
        assert!(
            results[2]
                .as_ref()
                .unwrap()
                .starts_with("Restarted agent 'qa'")
        );
    }

    #[test]
    fn a_restart_whose_only_failures_did_not_come_up_says_it_restarted() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_dead_fake_agent(&project, &session, "login", "reviewer");
        server.spawn_dead_fake_agent(&project, &session, "login", "qa");
        let names = ["reviewer", "qa"].map(String::from);
        let failed = |agent: &str, failure| FailedLaunch {
            launch: Launch {
                project_root: project.clone(),
                scope: "login".to_string(),
                agent: agent.into(),
            },
            failure,
            output: String::new(),
        };
        let not_up = || crate::commands::launch_check::Failure::NotUp {
            harness: Harness::ClaudeCode,
            after: std::time::Duration::from_secs(20),
        };

        let mut restarted = agent_restart_many(
            &project,
            "login",
            &names,
            false,
            true,
            Instant::now(),
            server.name(),
        );
        assert_eq!(restarted.not_up_failure(), None);
        restarted.record_failures(vec![failed("reviewer", not_up())]);
        assert_eq!(
            restarted.not_up_failure().as_deref(),
            Some("restarted, but agent 'reviewer' did not come up")
        );
        restarted.record_failures(vec![failed(
            "qa",
            crate::commands::launch_check::Failure::Exited,
        )]);
        assert_eq!(
            restarted.not_up_failure().as_deref(),
            Some("agents 'reviewer', 'qa' failed to restart or did not come up")
        );
    }

    #[test]
    fn a_mid_turn_agent_is_restarted_only_with_force_and_then_told_to_resume() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_fake_agent(&project, &session, "login", "implementer");
        server.spawn_idle_fake_agent(&project, &session, "login", "reviewer");
        let messages_dir = paths::messages_dir(&project);
        let told = |agent: &str| {
            messages::list(&messages_dir, "login", agent, Some(RESUME_SENDER))
                .unwrap()
                .len()
        };

        let results = agent_restart_many(
            &project,
            "login",
            &["implementer".to_string(), "reviewer".to_string()],
            false,
            true,
            Instant::now(),
            server.name(),
        )
        .results;
        let refused = results[0].as_ref().unwrap_err().to_string();
        assert!(refused.contains("--force"), "{refused}");
        assert!(results[1].is_ok(), "{:?}", results[1]);
        assert_eq!((told("implementer"), told("reviewer")), (0, 0));
        assert!(
            tmux::pane_processes(server.name(), &format!("{session}:implementer"))
                .unwrap()
                .iter()
                .any(|p| p.command.contains("999")),
            "a refused agent keeps running"
        );

        let results = agent_restart_many(
            &project,
            "login",
            &["implementer".to_string()],
            true,
            true,
            Instant::now(),
            server.name(),
        )
        .results;
        let line = results[0].as_ref().unwrap();
        assert!(line.ends_with("is told to resume"), "{line}");
        assert_eq!(told("implementer"), 1);
    }

    #[test]
    fn a_restart_refused_for_a_closed_session_leaves_no_resume_message() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        let agents_dir = paths::agents_dir(&project);
        let mut registry = AgentRegistry::default();
        registry.register("implementer", agent_entry("implementer"));
        registry.save(&agents_dir, "login").unwrap();

        let refused = restart_one(
            &project,
            "login",
            "implementer",
            server.name(),
            false,
            true,
            false,
            false,
        )
        .unwrap_err();

        assert!(
            matches!(refused, PmError::SessionNotRunning { .. }),
            "{refused}"
        );
        let messages_dir = paths::messages_dir(&project);
        assert_eq!(
            messages::unread_count(&messages_dir, "login", "implementer"),
            0
        );
    }

    #[test]
    fn an_idle_agent_resumes_without_a_launch_prompt_and_a_dead_one_is_told_to_carry_on() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_idle_fake_agent(&project, &session, "login", "reviewer");
        server.spawn_dead_fake_agent(&project, &session, "login", "qa");
        for agent in ["reviewer", "qa"] {
            let id = format!("sess-{agent}");
            agent_spawn::test_support::record_session(&project, "login", agent, &id);
        }
        let names = ["reviewer", "qa"].map(String::from);

        let restarted = agent_restart_many(
            &project,
            "login",
            &names,
            false,
            false,
            Instant::now(),
            server.name(),
        );

        for result in &restarted.results {
            assert!(
                result.as_ref().is_ok_and(|l| l.contains("resumed")),
                "{result:?}"
            );
        }
        let prompted = |agent| crate::state::runtime::take_launch_prompt(&project, "login", agent);
        assert!(
            !prompted("reviewer"),
            "its SessionStart arms it with no turn"
        );
        assert!(prompted("qa"));
        let told = messages::list(
            &paths::messages_dir(&project),
            "login",
            "reviewer",
            Some(RESUME_SENDER),
        )
        .unwrap();
        assert!(told.is_empty());
    }

    #[test]
    fn an_idle_codex_agent_resumes_told_only_to_stand_by() {
        let _guard = crate::testing::CODEX_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        let pm_dir = paths::pm_dir(&project);
        let mut config = ProjectConfig::load(&pm_dir).unwrap();
        config
            .agents
            .harness
            .insert("reviewer".into(), "codex".into());
        config.save(&pm_dir).unwrap();
        let shell = crate::testing::fake_harness_binary(Harness::Codex, Path::new("/bin/sh"));
        let window = server.spawn_harness_agent(
            &project,
            &session,
            "login",
            "reviewer",
            Harness::Codex,
            &format!(
                "{} -c \"sh -c 'sleep 999; :' {} codex; :\"",
                shell.display(),
                crate::commands::hooks_install::PM_HOOK_MARKER
            ),
            crate::commands::running_agents::Liveness::Idle,
        );
        agent_spawn::test_support::record_session(&project, "login", "reviewer", "sess-cx");

        let names = ["reviewer".to_string()];
        let restarted = agent_restart_many(
            &project,
            "login",
            &names,
            false,
            false,
            Instant::now(),
            server.name(),
        );

        assert!(restarted.results[0].is_ok(), "{:?}", restarted.results[0]);
        server.wait_for_pane_text(&window, "--prompt 'Stand by.'");
        let pane = tmux::capture_pane(server.name(), &window).unwrap();
        assert!(pane.contains("sess-cx"), "{pane}");
        assert!(!pane.contains("pm resumed"), "{pane}");
    }

    #[test]
    fn an_agent_at_a_startup_dialog_restarts_without_force_and_is_never_told_to_resume() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = tmux::session_name(&project_name, "login");
        server.spawn_fake_agent(&project, &session, "login", "reviewer");
        let mut startup =
            crate::state::runtime::Waiting::now(crate::state::runtime::WaitingKind::Startup, None);
        startup.since -= jiff::SignedDuration::from_mins(10);
        let messages_dir = paths::messages_dir(&project);
        let told = || {
            messages::list(&messages_dir, "login", "reviewer", Some(RESUME_SENDER))
                .unwrap()
                .len()
        };

        for force in [false, true] {
            crate::state::runtime::write_waiting(&project, "login", "reviewer", &startup).unwrap();
            let restarted = agent_restart_many(
                &project,
                "login",
                &["reviewer".to_string()],
                force,
                true,
                Instant::now(),
                server.name(),
            );
            assert!(restarted.results[0].is_ok(), "{:?}", restarted.results[0]);
            assert!(restarted.interrupted.is_empty(), "force={force}");
            assert_eq!(told(), 0, "force={force}");
        }
    }
}
