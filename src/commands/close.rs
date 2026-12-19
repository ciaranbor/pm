//! `pm close`: kill a project's tmux sessions, or every registered
//! project's, once their agents are ready ([`clean_stop`]). All the agents
//! of every session to close are waited for under one deadline; a session
//! with an agent still busy, or asking, is left open and reported, unless
//! `force`. The agent this process runs in is not waited for, and its
//! session, if closed, is left to the caller ([`Closed::own`]).

use std::path::Path;
use std::time::Duration;

use crate::commands::clean_stop::{self, Settled, Target};
use crate::error::Result;
use crate::state::project::{ProjectConfig, ProjectEntry};
use crate::state::{paths, scope};
use crate::tmux;

/// What [`close`] did.
pub struct Closed {
    pub project: String,
    /// How many sessions it closed, `own` included.
    pub killed: usize,
    /// The session this process runs in, when it was one of the project's.
    pub own: Option<tmux::OwnSession>,
    /// A line for each session left open, naming its busy agents.
    pub left: Vec<String>,
    /// Each busy agent of those sessions, its scope and why, with no way out offered: for a
    /// caller that offers its own.
    pub busy: Vec<String>,
}

/// A project's live sessions, and the agents running in them.
struct Doomed {
    project: String,
    /// Each live session, by scope.
    sessions: Vec<(String, String)>,
    /// The active agents of those sessions but the caller.
    targets: Vec<Target>,
}

fn doomed(project_root: &Path, tmux_server: Option<&str>) -> Result<Doomed> {
    let config = ProjectConfig::load(&paths::pm_dir(project_root))?;
    let project = config.project.name;
    let mut sessions = Vec::new();
    let mut targets = Vec::new();
    for scope in scope::names(project_root)? {
        let session = tmux::session_name(&project, &scope);
        if !tmux::has_session(tmux_server, &session)? {
            continue;
        }
        targets.extend(clean_stop::scope_targets(
            project_root,
            &scope,
            tmux_server,
        )?);
        sessions.push((scope, session));
    }
    Ok(Doomed {
        project,
        sessions,
        targets,
    })
}

/// Kill each of `doomed`'s sessions none of whose agents `settled` left
/// running.
fn kill(doomed: Doomed, settled: &Settled, tmux_server: Option<&str>) -> Result<Closed> {
    let mut left = Vec::new();
    let mut busy_all = Vec::new();
    let mut killing = Vec::new();
    for (scope, session) in doomed.sessions {
        let busy: Vec<(&str, &str)> = doomed
            .targets
            .iter()
            .filter(|t| t.scope == scope)
            .filter_map(|t| Some((t.agent.as_str(), settled.left(t)?)))
            .collect();
        if busy.is_empty() {
            killing.push(session);
        } else {
            let named: Vec<String> = busy
                .iter()
                .map(|(agent, why)| format!("agent '{agent}': {why}"))
                .collect();
            left.push(format!(
                "{session} left open: {}; `pm close --force --project {}` interrupts {}",
                named.join(", "),
                doomed.project,
                if busy.len() == 1 { "it" } else { "them" }
            ));
            busy_all.extend(
                busy.iter()
                    .map(|(agent, why)| format!("{agent} in {scope}: {why}")),
            );
        }
    }
    let killed = killing.len();
    let own = tmux::own_session(tmux_server);
    let own = killing
        .iter()
        .position(|s| Some(s) == own.as_ref())
        .map(|at| tmux::OwnSession {
            name: killing.remove(at),
            preferred: None,
        });

    tmux::clients::move_off(tmux_server, &killing, None)?;
    for session in &killing {
        tmux::kill_session(tmux_server, session)?;
    }
    Ok(Closed {
        project: doomed.project,
        killed,
        own,
        left,
        busy: busy_all,
    })
}

/// Close a project by killing all its tmux sessions (main + features),
/// waiting up to `timeout` for their busy agents unless `force` (module
/// docs).
///
/// This is the counterpart to `pm open`. No state or files are deleted.
/// Idempotent — sessions that are already gone are silently skipped.
pub fn close(
    project_root: &Path,
    force: bool,
    timeout: Duration,
    tmux_server: Option<&str>,
) -> Result<Closed> {
    let doomed = doomed(project_root, tmux_server)?;
    let deadline = clean_stop::deadline(timeout);
    let settled = clean_stop::settle(&doomed.targets, force, deadline, tmux_server);
    kill(doomed, &settled, tmux_server)
}

/// What [`close_all`] did.
pub struct ClosedAll {
    /// A status line per project.
    pub lines: Vec<String>,
    /// The session this process runs in, as [`Closed::own`].
    pub own: Option<tmux::OwnSession>,
    /// A line for each session left open, as [`Closed::left`].
    pub left: Vec<String>,
}

/// Close every project in the global registry by killing their tmux sessions.
///
/// Iterates over all registered projects, running the same non-destructive
/// close as the single-project path, every project's agents waited for
/// under one deadline. A project with no live sessions is a no-op;
/// per-project failures are reported but never abort the sweep. No state
/// or files are deleted.
pub fn close_all(force: bool, timeout: Duration, tmux_server: Option<&str>) -> Result<ClosedAll> {
    let projects_dir = paths::global_projects_dir()?;
    close_all_with_dir(&projects_dir, force, timeout, tmux_server)
}

/// `close_all` with an injectable registry dir (for tests).
pub fn close_all_with_dir(
    projects_dir: &Path,
    force: bool,
    timeout: Duration,
    tmux_server: Option<&str>,
) -> Result<ClosedAll> {
    let projects = ProjectEntry::list(projects_dir)?;
    let mut all = ClosedAll {
        lines: Vec::new(),
        own: None,
        left: Vec::new(),
    };
    if projects.is_empty() {
        all.lines.push("No projects in registry".to_string());
        return Ok(all);
    }

    let mut found = Vec::new();
    for (name, entry) in &projects {
        if !entry.presence().is_here() {
            found.push(Err(format!("{name}: skipped (not on this machine)")));
            continue;
        }
        found.push(
            doomed(&entry.root_path(), tmux_server).map_err(|e| format!("{name}: error: {e}")),
        );
    }
    let targets: Vec<Target> = found
        .iter()
        .filter_map(|d| d.as_ref().ok())
        .flat_map(|d| d.targets.iter().cloned())
        .collect();
    let deadline = clean_stop::deadline(timeout);
    let settled = clean_stop::settle(&targets, force, deadline, tmux_server);
    for doomed in found {
        let closed = doomed.and_then(|d| {
            let name = d.project.clone();
            kill(d, &settled, tmux_server).map_err(|e| format!("{name}: error: {e}"))
        });
        match closed {
            Ok(closed) => {
                all.lines.push(format!(
                    "{}: closed (killed {} session{})",
                    closed.project,
                    closed.killed,
                    if closed.killed == 1 { "" } else { "s" }
                ));
                all.left.extend(closed.left);
                all.own = all.own.or(closed.own);
            }
            Err(line) => all.lines.push(line),
        }
    }

    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::feat_new;
    use crate::state::feature::FeatureState;
    use crate::testing::{ControlClient, OwnServer, TestServer, project_entry};
    use tempfile::tempdir;

    #[test]
    fn close_moves_only_the_clients_viewing_the_project() {
        let dir = tempdir().unwrap();
        let (project, _, name) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        let own = OwnServer::start("close-clients");
        for session in [
            "elsewhere".into(),
            format!("{name}/main"),
            format!("{name}/login"),
        ] {
            tmux::create_session(own.name(), &session, dir.path()).unwrap();
        }
        // The bystander attaches last, so it is the client tmux takes to be
        // current.
        let _viewer = ControlClient::attach(own.name(), &format!("{name}/login"));
        let _bystander = ControlClient::attach(own.name(), "elsewhere");
        let clients = tmux::clients::list(own.name()).unwrap();
        let bystander = clients.iter().find(|c| c.session == "elsewhere").unwrap();
        let bystander = bystander.name.clone();

        close(&project, false, Duration::ZERO, own.name()).unwrap();

        let clients = tmux::clients::list(own.name()).unwrap();
        assert_eq!(clients.len(), 2, "a client was detached: {clients:?}");
        let stayed = clients.iter().find(|c| c.name == bystander).unwrap();
        assert_eq!(stayed.session, "elsewhere");
        assert!(clients.iter().all(|c| !c.session.starts_with(&name)));
    }

    #[test]
    fn close_leaves_open_only_the_session_whose_agent_stays_busy() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, name) = server.setup_project_with_feature(dir.path(), "login");
        let login = tmux::session_name(&name, "login");
        let main = tmux::session_name(&name, "main");
        server.spawn_fake_agent(&project, &login, "login", "implementer");
        server.spawn_idle_fake_agent(&project, &main, "main", "main");

        let closed = close(&project, false, Duration::from_secs(1), server.name()).unwrap();

        assert_eq!(closed.killed, 1);
        assert_eq!(
            closed.left,
            [format!(
                "{login} left open: agent 'implementer': it is still mid-turn after 1s; \
                 `pm close --force --project {name}` interrupts it"
            )]
        );
        assert!(tmux::has_session(server.name(), &login).unwrap());
        assert!(!tmux::has_session(server.name(), &main).unwrap());

        let closed = close(&project, true, Duration::from_secs(60), server.name()).unwrap();
        assert!(closed.left.is_empty());
        assert!(!tmux::has_session(server.name(), &login).unwrap());
    }

    #[test]
    fn close_kills_all_sessions() {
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

        // Verify sessions exist
        assert!(tmux::has_session(server.name(), &format!("{project_name}/main")).unwrap());
        assert!(tmux::has_session(server.name(), &format!("{project_name}/login")).unwrap());
        assert!(tmux::has_session(server.name(), &format!("{project_name}/api")).unwrap());

        let Closed {
            project: name,
            killed,
            ..
        } = close(&project_path, false, Duration::ZERO, server.name()).unwrap();

        assert_eq!(name, project_name);
        assert_eq!(killed, 3);
        assert!(!tmux::has_session(server.name(), &format!("{project_name}/main")).unwrap());
        assert!(!tmux::has_session(server.name(), &format!("{project_name}/login")).unwrap());
        assert!(!tmux::has_session(server.name(), &format!("{project_name}/api")).unwrap());
    }

    #[test]
    fn close_preserves_state() {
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

        close(&project_path, false, Duration::ZERO, server.name()).unwrap();

        // State files should still exist
        assert!(paths::pm_dir(&project_path).exists());
        assert!(projects_dir.join(format!("{project_name}.toml")).exists());
        let features_dir = paths::features_dir(&project_path);
        assert!(FeatureState::exists(&features_dir, "login"));
        // Worktree directory should still exist
        assert!(project_path.join("login").exists());
    }

    #[test]
    fn close_idempotent_when_sessions_already_gone() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());

        // Kill sessions manually first
        let main_session = format!("{project_name}/main");
        tmux::kill_session(server.name(), &main_session).unwrap();

        // close should not error
        let Closed {
            project: name,
            killed,
            ..
        } = close(&project_path, false, Duration::ZERO, server.name()).unwrap();
        assert_eq!(name, project_name);
        assert_eq!(killed, 0);
    }

    #[test]
    fn close_only_main_session() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());

        let Closed {
            project: name,
            killed,
            ..
        } = close(&project_path, false, Duration::ZERO, server.name()).unwrap();
        assert_eq!(name, project_name);
        assert_eq!(killed, 1);
        assert!(!tmux::has_session(server.name(), &format!("{project_name}/main")).unwrap());
    }

    #[test]
    fn close_all_closes_every_project() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let projects_dir = dir.path().join("registry");

        // Two distinct projects sharing one registry
        let name_a = server.scope("alpha");
        let path_a = dir.path().join(&name_a);
        crate::commands::init::init(&path_a, &projects_dir, None, server.name()).unwrap();

        let name_b = server.scope("beta");
        let path_b = dir.path().join(&name_b);
        crate::commands::init::init(&path_b, &projects_dir, None, server.name()).unwrap();

        assert!(tmux::has_session(server.name(), &format!("{name_a}/main")).unwrap());
        assert!(tmux::has_session(server.name(), &format!("{name_b}/main")).unwrap());

        let msgs = close_all_with_dir(&projects_dir, false, Duration::ZERO, server.name())
            .unwrap()
            .lines;

        assert!(msgs.iter().any(|m| m.contains(&name_a)), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains(&name_b)), "{msgs:?}");
        assert!(!tmux::has_session(server.name(), &format!("{name_a}/main")).unwrap());
        assert!(!tmux::has_session(server.name(), &format!("{name_b}/main")).unwrap());

        // State is preserved for both
        assert!(paths::pm_dir(&path_a).exists());
        assert!(paths::pm_dir(&path_b).exists());
    }

    #[test]
    fn close_all_no_sessions_is_no_op() {
        // No tmux sessions created — close_all should report killed 0, not error.
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (_, projects_dir, project_name) = server.setup_project_no_tmux(dir.path());

        let msgs = close_all_with_dir(&projects_dir, false, Duration::ZERO, server.name())
            .unwrap()
            .lines;
        assert!(
            msgs.iter()
                .any(|m| m.contains(&project_name) && m.contains("killed 0 sessions")),
            "{msgs:?}"
        );
    }

    #[test]
    fn close_all_empty_registry() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let projects_dir = dir.path().join("registry");
        std::fs::create_dir_all(&projects_dir).unwrap();

        let msgs = close_all_with_dir(&projects_dir, false, Duration::ZERO, server.name())
            .unwrap()
            .lines;
        assert!(msgs.iter().any(|m| m.contains("No projects")), "{msgs:?}");
    }

    #[test]
    fn close_all_skips_missing_directory() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let projects_dir = dir.path().join("registry");

        let entry = project_entry(dir.path().join("gone"));
        entry.save(&projects_dir, "ghost").unwrap();

        let msgs = close_all_with_dir(&projects_dir, false, Duration::ZERO, server.name())
            .unwrap()
            .lines;
        assert!(
            msgs.iter()
                .any(|m| m.contains("ghost") && m.contains("not on this machine")),
            "{msgs:?}"
        );
    }

    #[test]
    fn close_all_reports_per_project_error_and_continues() {
        // A registered dir that exists but has no valid .pm/config.toml makes
        // close() error; close_all should report it and still sweep the rest.
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let projects_dir = dir.path().join("registry");

        // Broken project: on this machine, no .pm/ config
        let broken_path = dir.path().join("broken");
        std::fs::create_dir_all(paths::main_worktree(&broken_path)).unwrap();
        let broken = project_entry(&broken_path);
        broken.save(&projects_dir, "broken").unwrap();

        // Healthy project alongside it
        let name_ok = server.scope("healthy");
        let path_ok = dir.path().join(&name_ok);
        crate::commands::init::init(&path_ok, &projects_dir, None, server.name()).unwrap();

        let msgs = close_all_with_dir(&projects_dir, false, Duration::ZERO, server.name())
            .unwrap()
            .lines;

        assert!(
            msgs.iter()
                .any(|m| m.contains("broken") && m.contains("error")),
            "{msgs:?}"
        );
        // Sweep continued: the healthy project was still closed
        assert!(msgs.iter().any(|m| m.contains(&name_ok)), "{msgs:?}");
        assert!(!tmux::has_session(server.name(), &format!("{name_ok}/main")).unwrap());
    }

    #[test]
    fn close_does_not_kill_other_sessions() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, project_name) = server.setup_project(dir.path());

        // Create a session that belongs to a different project
        let other_session = format!("{}-other/main", server.scope(""));
        tmux::create_session(server.name(), &other_session, dir.path()).unwrap();

        close(&project_path, false, Duration::ZERO, server.name()).unwrap();

        // Our sessions are gone
        assert!(!tmux::has_session(server.name(), &format!("{project_name}/main")).unwrap());
        // The other session is untouched
        assert!(tmux::has_session(server.name(), &other_session).unwrap());

        // Clean up
        tmux::kill_session(server.name(), &other_session).unwrap();
    }
}
