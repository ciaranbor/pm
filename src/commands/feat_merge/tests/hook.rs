//! The post-merge hook run in a hook window of the base session.

use super::*;

#[test]
fn merge_runs_post_merge_hook_in_main_session_and_closes_its_window() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, project_name) =
        server.setup_project_with_feature(dir.path(), "login");
    crate::testing::write_executable(
        &project_path.join(hooks::POST_MERGE_PATH),
        "#!/bin/sh\ntouch \"$PM_WORKTREE/post-merge-ran\"\n",
    );

    TestServer::add_feature_commit(&project_path, "login");
    feat_merge(
        &project_path,
        &projects_dir,
        "login",
        true,
        std::time::Duration::ZERO,
        server.name(),
    )
    .unwrap();

    let main = tmux::session_name(&project_name, "main");
    server.wait_for_window_gone(&main, "hook");
    assert!(
        paths::main_worktree(&project_path)
            .join("post-merge-ran")
            .exists()
    );
    assert_eq!(tmux::list_windows(server.name(), &main).unwrap(), 1);
}

#[test]
fn merge_skips_hook_when_script_removed() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, project_name) =
        server.setup_project_with_feature(dir.path(), "login");

    // Remove the bootstrapped hook script
    std::fs::remove_file(project_path.join(hooks::POST_MERGE_PATH)).unwrap();

    TestServer::add_feature_commit(&project_path, "login");
    feat_merge(
        &project_path,
        &projects_dir,
        "login",
        true,
        std::time::Duration::ZERO,
        server.name(),
    )
    .unwrap();

    // Main session should still have just 1 window
    let windows =
        tmux::list_windows(server.name(), &tmux::session_name(&project_name, "main")).unwrap();
    assert_eq!(windows, 1);
}

#[test]
fn merge_hook_succeeds_when_main_session_absent() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project_path, projects_dir, project_name) =
        server.setup_project_with_feature(dir.path(), "login");

    TestServer::add_feature_commit(&project_path, "login");

    // Kill the main session before merging
    tmux::kill_session(server.name(), &tmux::session_name(&project_name, "main")).unwrap();

    // Merge should still succeed — hook skip is non-fatal
    feat_merge(
        &project_path,
        &projects_dir,
        "login",
        true,
        std::time::Duration::ZERO,
        server.name(),
    )
    .unwrap();

    // Verify the merge itself worked
    let features_dir = paths::features_dir(&project_path);
    let state = FeatureState::load(&features_dir, "login").unwrap();
    assert_eq!(state.status, FeatureStatus::Merged);
}
