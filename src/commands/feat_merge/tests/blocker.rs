//! `blocker`: the reason a device's Merge is off, which follows the CLI's
//! refusals and adds a branch behind its base.

use super::*;
use crate::git::run_git;

#[test]
fn a_device_is_told_why_merge_is_off_whenever_the_cli_would_refuse_or_the_branch_is_behind() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
    let feature = project.join("login");
    let main = paths::main_worktree(&project);
    let blocker = || super::blocker(&project, &registry, "login").unwrap();
    let refusal = || {
        feat_merge(
            &project,
            &registry,
            "login",
            true,
            std::time::Duration::ZERO,
            server.name(),
        )
        .unwrap_err()
        .to_string()
    };
    TestServer::add_feature_commit(&project, "login");
    assert_eq!(blocker(), None);

    std::fs::write(feature.join("draft.txt"), "draft").unwrap();
    git::stage_file(&feature, "draft.txt").unwrap();
    assert_eq!(blocker().as_deref(), Some("Uncommitted changes"));
    assert!(refusal().contains("feature 'login' has uncommitted changes"));
    run_git(&feature, &["rm", "-qf", "draft.txt"]).unwrap();

    std::fs::write(feature.join("notes.txt"), "notes").unwrap();
    assert_eq!(blocker().as_deref(), Some("Untracked files"));
    assert!(refusal().contains("feature 'login' has untracked files"));
    assert!(refusal().contains("notes.txt"));
    std::fs::write(feature.join(".gitignore"), "notes.txt\n").unwrap();
    git::stage_file(&feature, ".gitignore").unwrap();
    git::commit(&feature, "ignore notes").unwrap();
    assert_eq!(blocker(), None);

    commit(&main, "upstream.txt");
    assert_eq!(blocker().as_deref(), Some("Behind main: rebase first"));
    TestServer::pause_rebase(&feature, "main");
    assert_eq!(blocker().as_deref(), Some("Rebase in progress"));
    run_git(&feature, &["rebase", "--abort"]).unwrap();
    run_git(&feature, &["rebase", "-q", "main"]).unwrap();
    assert_eq!(blocker(), None);

    git::create_branch_from(&main, "side", "main").unwrap();
    let side = dir.path().join("side");
    git::add_worktree(&main, &side, "side").unwrap();
    commit(&side, "side.txt");
    run_git(&main, &["merge", "--no-ff", "--no-commit", "side"]).unwrap();
    assert_eq!(blocker().as_deref(), Some("Merge in progress in main"));
    assert!(refusal().contains("main worktree has a merge in progress"));
}

#[test]
fn a_device_is_told_when_the_base_is_gone() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_orphaned_child(dir.path());

    assert_eq!(
        super::blocker(&project, &registry, "child")
            .unwrap()
            .as_deref(),
        Some("Base parent is gone")
    );
}

#[test]
fn a_feature_already_merged_only_cleans_up_so_is_never_behind() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
    TestServer::add_feature_commit(&project, "login");
    commit(&paths::main_worktree(&project), "upstream.txt");
    assert!(
        super::blocker(&project, &registry, "login")
            .unwrap()
            .is_some()
    );

    git::merge_no_ff(&paths::main_worktree(&project), "login").unwrap();
    commit(&paths::main_worktree(&project), "later-upstream.txt");
    let features_dir = paths::features_dir(&project);
    let mut state = FeatureState::load(&features_dir, "login").unwrap();
    state.status = FeatureStatus::Merged;
    state.save(&features_dir, "login").unwrap();

    assert_eq!(super::blocker(&project, &registry, "login").unwrap(), None);
}

#[test]
fn a_feature_kept_after_its_merge_and_committed_to_since_is_not_behind() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
    TestServer::add_feature_commit(&project, "login");
    feat_merge(
        &project,
        &registry,
        "login",
        true,
        std::time::Duration::ZERO,
        server.name(),
    )
    .unwrap();
    commit(&project.join("login"), "later.txt");

    assert_eq!(super::blocker(&project, &registry, "login").unwrap(), None);
}

#[test]
fn a_branch_merged_on_origin_but_not_pulled_is_not_behind() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
    let main = paths::main_worktree(&project);
    let remote = dir.path().join("remote.git");
    git::init_bare(&remote).unwrap();
    git::add_remote(&main, "origin", &remote.to_string_lossy()).unwrap();
    run_git(&main, &["push", "-q", "-u", "origin", "main"]).unwrap();
    TestServer::add_feature_commit(&project, "login");
    git::push(&project.join("login"), "origin", "login").unwrap();

    let elsewhere = dir.path().join("elsewhere");
    run_git(
        dir.path(),
        &["clone", "-q", &remote.to_string_lossy(), "elsewhere"],
    )
    .unwrap();
    commit(&elsewhere, "upstream.txt");
    run_git(&elsewhere, &["merge", "-q", "--no-ff", "origin/login"]).unwrap();
    run_git(&elsewhere, &["push", "-q", "origin", "main"]).unwrap();
    commit(&main, "local.txt");

    assert_eq!(super::blocker(&project, &registry, "login").unwrap(), None);
}

#[test]
fn a_branch_holding_origin_but_behind_an_unpushed_base_is_behind() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, registry, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
    let main = paths::main_worktree(&project);
    let remote = dir.path().join("remote.git");
    git::init_bare(&remote).unwrap();
    git::add_remote(&main, "origin", &remote.to_string_lossy()).unwrap();
    run_git(&main, &["push", "-q", "-u", "origin", "main"]).unwrap();
    TestServer::add_feature_commit(&project, "login");
    commit(&main, "unpushed.txt");

    assert_eq!(
        super::blocker(&project, &registry, "login")
            .unwrap()
            .as_deref(),
        Some("Behind main: rebase first")
    );
}
