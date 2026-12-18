use super::*;
use crate::testing::agent_entry;

#[test]
fn open_respawns_agents_for_restored_features() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project_with_feature(dir.path(), "login");

    // Register an agent for the feature
    let agents_dir = paths::agents_dir(&project_path);
    let mut registry = AgentRegistry::default();
    registry.register("reviewer", agent_entry("reviewer"));
    registry.save(&agents_dir, "login").unwrap();

    // Kill the feature session (simulating reboot)
    tmux::kill_session(server.name(), &tmux::session_name(&name, "login")).unwrap();

    let result = open(&project_path, &projects_dir, server.name()).unwrap();

    // Session restored and agent respawned
    assert_eq!(result.sessions_restored, 1);
    assert_eq!(result.agents_respawned, 1);

    // Agent window should exist in the restored session
    assert!(
        tmux::find_window(
            server.name(),
            &tmux::session_name(&name, "login"),
            "reviewer"
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn open_clears_stale_active_flags() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project_with_feature(dir.path(), "login");

    // Register an agent marked active (but its window won't exist after session kill)
    let agents_dir = paths::agents_dir(&project_path);
    let mut registry = AgentRegistry::default();
    registry.register("reviewer", agent_entry("reviewer"));
    registry.save(&agents_dir, "login").unwrap();

    // Kill the feature session
    tmux::kill_session(server.name(), &tmux::session_name(&name, "login")).unwrap();

    open(&project_path, &projects_dir, server.name()).unwrap();

    // After open, the agent should be respawned (window exists)
    let session_name = tmux::session_name(&name, "login");
    let window = tmux::find_window(server.name(), &session_name, "reviewer").unwrap();
    assert!(window.is_some(), "reviewer window should be respawned");
}

#[test]
fn open_respawns_agents_for_main_scope() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project(dir.path());

    // Install its definition so pre-spawn validation resolves, then
    // register an agent in the main scope.
    let orch_def = paths::main_worktree(&project_path).join(".agents/agents/orchestrator.md");
    std::fs::create_dir_all(orch_def.parent().unwrap()).unwrap();
    std::fs::write(&orch_def, "# stub").unwrap();
    let agents_dir = paths::agents_dir(&project_path);
    let mut registry = AgentRegistry::default();
    registry.register("orchestrator", agent_entry("orchestrator"));
    registry.save(&agents_dir, "main").unwrap();

    // Kill the main session (simulating reboot)
    tmux::kill_session(server.name(), &tmux::session_name(&name, "main")).unwrap();

    let result = open(&project_path, &projects_dir, server.name()).unwrap();

    // Session restored and agent respawned
    assert_eq!(result.sessions_restored, 1);
    assert_eq!(result.agents_respawned, 1);

    // Agent window should exist in the restored main session
    assert!(
        tmux::find_window(
            server.name(),
            &tmux::session_name(&name, "main"),
            "orchestrator"
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn open_respawns_agents_when_session_already_exists() {
    // This is the core bug fix: when tmux-resurrect preserves the session
    // but the agent window is gone, open should still respawn agents.
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project_with_feature(dir.path(), "login");

    // Register an agent marked active (simulating a previously running agent)
    let agents_dir = paths::agents_dir(&project_path);
    let mut registry = AgentRegistry::default();
    registry.register("reviewer", agent_entry("reviewer"));
    registry.save(&agents_dir, "login").unwrap();

    // Session still exists (NOT killed) — simulates tmux-resurrect preserving it.
    // But the agent window doesn't exist (it was in a different window that wasn't preserved).
    assert!(tmux::has_session(server.name(), &tmux::session_name(&name, "login")).unwrap());

    let result = open(&project_path, &projects_dir, server.name()).unwrap();

    // Session was NOT restored (it already existed)
    assert_eq!(result.sessions_restored, 0);
    // But agent should still be respawned (exactly one registered)
    assert_eq!(result.agents_respawned, 1);

    // Agent window should exist
    assert!(
        tmux::find_window(
            server.name(),
            &tmux::session_name(&name, "login"),
            "reviewer"
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn open_idempotent_reports_zero_agents_respawned() {
    // Regression: a second `pm open` in a row was reporting
    // "Respawned N agents" even though every agent was already alive.
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, _name) =
        server.setup_project_with_feature(dir.path(), "login");

    // Spawn the agent fresh so its window actually exists.
    let agents_dir = paths::agents_dir(&project_path);
    let mut registry = AgentRegistry::default();
    registry.register("reviewer", agent_entry("reviewer"));
    registry.save(&agents_dir, "login").unwrap();

    // First open: agent window doesn't exist yet → spawn count = 1
    let first = open(&project_path, &projects_dir, server.name()).unwrap();
    assert_eq!(first.agents_respawned, 1);

    // Second open: nothing to do, every agent is already running.
    let second = open(&project_path, &projects_dir, server.name()).unwrap();
    assert_eq!(
        second.sessions_restored, 0,
        "no sessions should be created on idempotent re-run"
    );
    assert_eq!(
        second.agents_respawned, 0,
        "no agents should be respawned on idempotent re-run"
    );
}

#[test]
fn open_leaves_a_recreated_session_only_its_agent_windows() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project_with_feature(dir.path(), "login");
    let mut registry = AgentRegistry::default();
    registry.register("implementer", agent_entry("implementer"));
    registry.register("reviewer", agent_entry("reviewer"));
    registry
        .save(&paths::agents_dir(&project_path), "login")
        .unwrap();
    let session = tmux::session_name(&name, "login");
    tmux::kill_session(server.name(), &session).unwrap();

    let result = open(&project_path, &projects_dir, server.name()).unwrap();

    assert_eq!(result.agents_respawned, 2);
    server.wait_for_window_gone(&session, "hook");
    let mut windows = server.window_names(&session);
    windows.sort();
    assert_eq!(windows, ["implementer", "reviewer"]);
}
