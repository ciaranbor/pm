use super::*;
use crate::state::runtime::Waiting;
use crate::testing::TestServer;
use crate::tmux;
use tempfile::tempdir;

fn ask(root: &Path, agent: &str) {
    let waiting = Waiting::now(WaitingKind::Question, Some("Which DB?".into()));
    runtime::write_waiting(root, "login", agent, &waiting).unwrap();
}

#[test]
fn a_busy_agent_is_waited_for_and_one_still_busy_at_the_deadline_is_left_with_its_wake_released() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let (root, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
    let session = tmux::session_name(&project_name, "login");
    server.spawn_fake_agent_busy_for(&root, &session, "login", "settling", 2);
    server.spawn_fake_agent(&root, &session, "login", "busy");
    server.spawn_idle_fake_agent(&root, &session, "login", "idle");
    let targets = ["settling", "busy", "idle"].map(|a| Target::new(&root, "login", a));

    let started = Instant::now();
    let settled = settle(
        &targets,
        false,
        deadline(Duration::from_secs(4)),
        server.name(),
    );

    assert!(started.elapsed() >= Duration::from_secs(4));
    assert_eq!(settled.ready(&targets[2]), Some(Was::Idle));
    assert!(settled.ready(&targets[0]).is_some(), "{settled:?}");
    assert_eq!(
        settled.left(&targets[1]),
        Some("it is still mid-turn after 4s")
    );
    let held = |agent: &str| runtime::stop_pending(&root, "login", agent);
    assert!(
        !held("busy"),
        "a left agent's waiter delivers again at once"
    );
    assert!(held("idle"));
    drop(settled);
    assert!(!held("idle"));
}

#[test]
fn an_asking_agent_is_left_at_once_and_force_waits_for_none() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let (root, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
    let session = tmux::session_name(&project_name, "login");
    server.spawn_fake_agent(&root, &session, "login", "asking");
    ask(&root, "asking");
    server.spawn_fake_agent(&root, &session, "login", "busy");
    let asking = Target::new(&root, "login", "asking");
    let busy = Target::new(&root, "login", "busy");
    let long = || deadline(Duration::from_secs(30));

    let started = Instant::now();
    let settled = settle(std::slice::from_ref(&asking), false, long(), server.name());
    assert_eq!(settled.left(&asking), Some("a dialog waits on the user"));

    let forced = settle(&[asking.clone(), busy.clone()], true, long(), server.name());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(forced.ready(&busy), Some(Was::MidTurn));
    assert_eq!(forced.ready(&asking), Some(Was::MidTurn));
    assert!(!runtime::stop_pending(&root, "login", "busy"));
}

#[test]
fn agents_of_many_scopes_and_projects_share_one_deadline() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let (first, projects_dir, first_name) = server.setup_project_with_feature(dir.path(), "login");
    let other_name = server.scope("other");
    let other = dir.path().join(&other_name);
    crate::commands::init::init(&other, &projects_dir, None, server.name()).unwrap();
    server.spawn_fake_agent(
        &first,
        &tmux::session_name(&first_name, "login"),
        "login",
        "a",
    );
    server.spawn_fake_agent(
        &other,
        &tmux::session_name(&other_name, "main"),
        "main",
        "b",
    );
    let targets = [
        Target::new(&first, "login", "a"),
        Target::new(&other, "main", "b"),
    ];

    let started = Instant::now();
    let settled = settle(
        &targets,
        false,
        deadline(Duration::from_secs(3)),
        server.name(),
    );

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(settled.left.len(), 2, "{settled:?}");
}

#[test]
fn a_name_that_is_not_a_registered_agent_gets_no_runtime_dir() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let (root, _, _) = server.setup_project_with_feature(dir.path(), "login");
    let targets = ["../../escaped", "nonexistent"].map(|a| Target::new(&root, "login", a));

    let settled = settle(&targets, false, deadline(Duration::ZERO), server.name());
    drop(settled);

    let runtime = paths::pm_dir(&root).join("runtime");
    assert!(!runtime.join("login/nonexistent").exists());
    assert!(!runtime.join("escaped").exists() && !root.join(".pm/escaped").exists());
}
