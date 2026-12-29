//! `feat_adopt` end to end for branches from a remote, and for what a
//! `[github] ship` project records from the branch's PR.

use std::path::{Path, PathBuf};

use tempfile::tempdir;

use super::*;
use crate::gh::fake;
use crate::git::{add_remote, init_bare, run_git};
use crate::testing::TestServer;

fn params<'a>(
    project_root: &'a Path,
    projects_dir: &'a Path,
    name: &'a str,
    tmux_server: Option<&'a str>,
) -> FeatAdoptParams<'a> {
    FeatAdoptParams {
        project_root,
        projects_dir,
        name,
        name_override: None,
        context: None,
        from: None,
        workflow: None,
        tmux_server,
        home: None,
    }
}

/// Give the project a bare `origin` holding `main`.
fn add_origin(dir: &Path, project: &Path) -> PathBuf {
    let bare = dir.join("origin.git");
    init_bare(&bare).unwrap();
    let main_wt = paths::main_worktree(project);
    add_remote(&main_wt, "origin", &bare.to_string_lossy()).unwrap();
    run_git(&main_wt, &["push", "-q", "origin", "main"]).unwrap();
    main_wt
}

/// Put `branch` on origin only, one commit beyond `main`, with no local
/// branch or remote-tracking ref.
fn push_remote_only(main_wt: &Path, branch: &str) {
    let sha = run_git(
        main_wt,
        &["commit-tree", "main^{tree}", "-p", "main", "-m", branch],
    )
    .unwrap();
    run_git(
        main_wt,
        &[
            "push",
            "-q",
            "origin",
            &format!("{sha}:refs/heads/{branch}"),
        ],
    )
    .unwrap();
    run_git(
        main_wt,
        &["update-ref", "-d", &format!("refs/remotes/origin/{branch}")],
    )
    .unwrap();
}

fn configure(project: &Path, edit: impl FnOnce(&mut ProjectConfig)) {
    let pm_dir = paths::pm_dir(project);
    let mut config = ProjectConfig::load(&pm_dir).unwrap();
    edit(&mut config);
    config.save(&pm_dir).unwrap();
}

fn state(project: &Path, feature: &str) -> FeatureState {
    FeatureState::load(&paths::features_dir(project), feature).unwrap()
}

#[test]
fn adopting_a_remote_only_branch_creates_a_local_branch_tracking_it() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    let main_wt = add_origin(dir.path(), &project);
    push_remote_only(&main_wt, "foo/bar");

    let name = feat_adopt(&params(
        &project,
        &projects_dir,
        "origin/foo/bar",
        server.name(),
    ))
    .unwrap();

    assert_eq!(name, "foo-bar");
    assert_eq!(state(&project, "foo-bar").branch, "foo/bar");
    assert_eq!(
        git::tracking_branch(&main_wt, "foo/bar")
            .unwrap()
            .as_deref(),
        Some("origin/foo/bar")
    );
    assert_eq!(
        git::current_branch(&project.join("foo-bar")).unwrap(),
        "foo/bar"
    );
}

#[test]
fn a_failed_adopt_deletes_the_branch_it_created_from_a_remote() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, project_name) = server.setup_project(dir.path());
    let main_wt = add_origin(dir.path(), &project);
    push_remote_only(&main_wt, "login");
    tmux::create_session(
        server.name(),
        &tmux::session_name(&project_name, "login"),
        dir.path(),
    )
    .unwrap();

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap_err();

    assert!(!git::branch_exists(&main_wt, "login").unwrap());
    assert!(git::ref_exists(&main_wt, "refs/remotes/origin/login").unwrap());
    assert!(!FeatureState::exists(
        &paths::features_dir(&project),
        "login"
    ));
}

#[test]
fn a_diverged_local_branch_refuses_the_adopt_and_writes_nothing() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project_no_tmux(dir.path());
    let main_wt = add_origin(dir.path(), &project);
    push_remote_only(&main_wt, "login");
    run_git(&main_wt, &["checkout", "-q", "-b", "login"]).unwrap();
    run_git(&main_wt, &["commit", "-q", "--allow-empty", "-m", "local"]).unwrap();
    run_git(&main_wt, &["checkout", "-q", "main"]).unwrap();
    let local = git::branch_commit(&main_wt, "login").unwrap();

    let err = feat_adopt(&params(
        &project,
        &projects_dir,
        "origin/login",
        server.name(),
    ))
    .unwrap_err();

    assert!(matches!(err, PmError::BranchDiverged { .. }), "{err}");
    assert_eq!(git::branch_commit(&main_wt, "login").unwrap(), local);
    assert!(!FeatureState::exists(
        &paths::features_dir(&project),
        "login"
    ));
    assert!(!project.join("login").exists());
}

#[test]
fn the_branch_prefix_is_left_out_of_the_feature_name_for_local_and_remote_branches() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    configure(&project, |c| {
        c.project.branch_prefix = Some("ciaran/".into())
    });
    let main_wt = add_origin(dir.path(), &project);
    git::create_branch(&main_wt, "ciaran/login").unwrap();
    push_remote_only(&main_wt, "ciaran/signup");

    let local = feat_adopt(&params(
        &project,
        &projects_dir,
        "ciaran/login",
        server.name(),
    ))
    .unwrap();
    let remote = feat_adopt(&params(
        &project,
        &projects_dir,
        "ciaran/signup",
        server.name(),
    ))
    .unwrap();

    assert_eq!(local, "login");
    assert_eq!(state(&project, "login").branch, "ciaran/login");
    assert_eq!(remote, "signup");
    assert_eq!(state(&project, "signup").branch, "ciaran/signup");
}

fn pr_reply(base: &str) -> String {
    serde_json::json!([{"number": 7, "url": "https://x/pull/7", "isDraft": false, "baseRefName": base}])
        .to_string()
}

#[test]
fn a_ship_project_records_the_open_pr_and_its_local_base() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    configure(&project, |c| c.github.ship = Some(true));
    let main_wt = paths::main_worktree(&project);
    git::create_branch(&main_wt, "parent").unwrap();
    git::create_branch(&main_wt, "login").unwrap();
    let gh = fake::install(|args| match args {
        ["pr", "list", "--head", "login", ..] => Ok(pr_reply("parent")),
        other => panic!("unexpected gh call: {other:?}"),
    });

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap();

    let state = state(&project, "login");
    assert_eq!(state.pr, "7");
    assert_eq!(state.base, "parent");
    assert_eq!(gh.calls().len(), 1);
}

#[test]
fn of_prs_sharing_the_branch_name_the_one_from_the_branch_remote_owner_is_recorded() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    configure(&project, |c| c.github.ship = Some(true));
    let main_wt = paths::main_worktree(&project);
    git::create_branch(&main_wt, "login").unwrap();
    add_remote(&main_wt, "alice", "git@github.com:alice/pm.git").unwrap();
    run_git(&main_wt, &["config", "branch.login.remote", "alice"]).unwrap();
    let _gh = fake::install(|_| {
        Ok(serde_json::json!([
            {"number": 3, "baseRefName": "main", "headRepositoryOwner": {"login": "bob"}},
            {"number": 8, "baseRefName": "main", "headRepositoryOwner": {"login": "Alice"}},
        ])
        .to_string())
    });

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap();

    assert_eq!(state(&project, "login").pr, "8");
}

#[test]
fn a_pr_base_with_no_local_branch_keeps_the_base_read_from_the_cwd() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    configure(&project, |c| c.github.ship = Some(true));
    git::create_branch(&paths::main_worktree(&project), "login").unwrap();
    let _gh = fake::install(|_| Ok(pr_reply("elsewhere")));

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap();

    let state = state(&project, "login");
    assert_eq!(state.pr, "7");
    assert_eq!(state.base, "main");
}

#[test]
fn a_failed_pr_lookup_still_adopts() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    configure(&project, |c| c.github.ship = Some(true));
    git::create_branch(&paths::main_worktree(&project), "login").unwrap();
    let _gh = fake::install(|_| Err(PmError::Gh("HTTP 401: Bad credentials".into())));

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap();

    assert_eq!(state(&project, "login").pr, "");
}

#[test]
fn a_project_that_does_not_ship_asks_gh_nothing() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project(dir.path());
    git::create_branch(&paths::main_worktree(&project), "login").unwrap();
    let gh = fake::install(|_| Ok(pr_reply("main")));

    feat_adopt(&params(&project, &projects_dir, "login", server.name())).unwrap();

    assert!(gh.calls().is_empty());
    assert_eq!(state(&project, "login").pr, "");
}

#[test]
fn a_worktree_conflict_leaves_a_local_branch_behind_its_remote_untouched() {
    let dir = tempdir().unwrap();
    let server = TestServer::new();
    let (project, projects_dir, _) = server.setup_project_no_tmux(dir.path());
    let main_wt = add_origin(dir.path(), &project);
    git::create_branch(&main_wt, "login").unwrap();
    push_remote_only(&main_wt, "login");
    let elsewhere = dir.path().join("elsewhere");
    git::add_worktree(&main_wt, &elsewhere, "login").unwrap();
    let local = git::branch_commit(&main_wt, "login").unwrap();

    let err = feat_adopt(&params(
        &project,
        &projects_dir,
        "origin/login",
        server.name(),
    ))
    .unwrap_err();

    assert!(matches!(err, PmError::WorktreeConflict { .. }), "{err}");
    assert_eq!(git::branch_commit(&main_wt, "login").unwrap(), local);
    assert_eq!(git::tracking_branch(&main_wt, "login").unwrap(), None);
}
