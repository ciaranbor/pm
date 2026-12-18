use super::*;

#[test]
fn open_backfills_hook_scripts_for_existing_projects() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, _name) = server.setup_project(dir.path());

    // Simulate a pre-hooks project by removing the bootstrapped hooks
    std::fs::remove_dir_all(project_path.join(".pm/hooks")).unwrap();
    assert!(!project_path.join(hooks::POST_CREATE_PATH).exists());

    open(&project_path, &projects_dir, server.name()).unwrap();

    assert!(project_path.join(hooks::POST_CREATE_PATH).is_file());
    assert!(project_path.join(hooks::POST_MERGE_PATH).is_file());
    assert!(project_path.join(hooks::RESTORE_PATH).is_file());
}

/// Recreate the `login` session through `open` with `restore` as its
/// restore hook; returns the session's name and the project's root.
fn open_with_restore_hook(server: &TestServer, root: &Path, restore: &str) -> (String, PathBuf) {
    let (project_path, projects_dir, name) = server.setup_project_with_feature(root, "login");
    crate::testing::write_executable(&project_path.join(hooks::RESTORE_PATH), restore);
    let session = tmux::session_name(&name, "login");
    tmux::kill_session(server.name(), &session).unwrap();

    open(&project_path, &projects_dir, server.name()).unwrap();
    (session, project_path)
}

#[test]
fn open_restore_hook_window_closes_when_hook_succeeds() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (session, project_path) = open_with_restore_hook(
        &server,
        dir.path(),
        "#!/bin/sh\ntouch \"$PM_WORKTREE/restore-ran\"\n",
    );

    server.wait_for_window_gone(&session, "hook");
    assert!(project_path.join("login/restore-ran").exists());
    assert_eq!(tmux::list_windows(server.name(), &session).unwrap(), 1);
}

#[test]
fn open_restore_hook_window_stays_when_hook_fails() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (session, _) =
        open_with_restore_hook(&server, dir.path(), "#!/bin/sh\necho restore-ran\nexit 1\n");

    let hook = tmux::find_window(server.name(), &session, "hook")
        .unwrap()
        .expect("hook window");
    server.wait_for_pane_text(&hook, "restore-ran");
    // The shell behind a failed hook still answers, so its window stays.
    tmux::send_line(server.name(), &hook, "echo still-$((1+1))").unwrap();
    server.wait_for_pane_text(&hook, "still-2");
}

#[test]
fn open_skips_restore_hook_for_existing_sessions() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, name) = server.setup_project(dir.path());

    // Create a restore hook
    let restore_path = project_path.join(hooks::RESTORE_PATH);
    // A failing hook keeps its window, so a run would show.
    crate::testing::write_executable(&restore_path, "#!/bin/sh\nexit 1\n");

    // Sessions already exist from init — open should NOT run restore hook
    open(&project_path, &projects_dir, server.name()).unwrap();

    // No hook window should exist since sessions were not recreated
    assert!(
        tmux::find_window(server.name(), &tmux::session_name(&name, "main"), "hook")
            .unwrap()
            .is_none()
    );
}
