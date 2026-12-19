use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tempfile::tempdir;

use super::*;
use crate::commands::agent_send::tests::setup_project_with_tmux;
use crate::gh::fake;
use crate::messages;
use crate::testing::{TestServer, feature_state, project_config};

/// A project shipping to GitHub whose feature `login` has PR #7 and runs
/// workflow `team`, whose summary owner is `owner`. With `session`, the
/// feature's session is open on `server` and `implementer` runs in it.
fn ship_project(dir: &Path, server: &TestServer, session: bool, owner: Option<&str>) -> PathBuf {
    let root = match session {
        true => {
            let (root, session, feature) = setup_project_with_tmux(dir, server);
            server.spawn_fake_agent(&root, &session, &feature, "implementer");
            root
        }
        false => {
            let pm_dir = paths::pm_dir(dir);
            std::fs::create_dir_all(pm_dir.join("features")).unwrap();
            project_config(&server.scope("proj")).save(&pm_dir).unwrap();
            feature_state("login")
                .save(&paths::features_dir(dir), "login")
                .unwrap();
            dir.to_path_buf()
        }
    };
    let pm_dir = paths::pm_dir(&root);
    let mut config = ProjectConfig::load(&pm_dir).unwrap();
    config.github.ship = Some(true);
    config.save(&pm_dir).unwrap();
    let workflow = pm_dir.join("workflows/team");
    std::fs::create_dir_all(&workflow).unwrap();
    let owner = owner.map_or(String::new(), |o| format!("summary_owner = \"{o}\"\n"));
    std::fs::write(
        workflow.join("config.toml"),
        format!("description = \"x\"\nagents = [\"implementer\"]\n{owner}"),
    )
    .unwrap();
    std::fs::write(workflow.join("workflow.md"), "x").unwrap();
    edit_feature(&root, |f| {
        f.pr = "7".to_string();
        f.workflow = Some("team".to_string());
    });
    root
}

fn edit_feature(root: &Path, edit: impl FnOnce(&mut FeatureState)) {
    let dir = paths::features_dir(root);
    let mut feature = FeatureState::load(&dir, "login").unwrap();
    edit(&mut feature);
    feature.save(&dir, "login").unwrap();
}

fn feature(root: &Path) -> FeatureState {
    FeatureState::load(&paths::features_dir(root), "login").unwrap()
}

fn standing_now(root: &Path) -> Option<PrStanding> {
    watch_of(&pr_poll::load(root), "login", &feature(root)).and_then(standing)
}

/// `gh pr list`'s reply holding PR #7 only.
fn open(head: &str, mergeable: &str, failing: &[&str]) -> String {
    let checks: Vec<String> = failing
        .iter()
        .map(|n| format!(r#"{{"name":"{n}","status":"COMPLETED","conclusion":"FAILURE"}}"#))
        .chain([r#"{"name":"lint","status":"COMPLETED","conclusion":"SUCCESS"}"#.to_string()])
        .collect();
    format!(
        r#"[{{"number":7,"headRefOid":"{head}","isDraft":false,"reviewDecision":"","mergeable":"{mergeable}","statusCheckRollup":[{}]}}]"#,
        checks.join(",")
    )
}

/// Answer `gh pr list` with whatever the returned cell holds, and
/// `gh pr view` with `view`.
fn github(list: &str, view: &'static str) -> (fake::Fake, Rc<RefCell<String>>) {
    let reply = Rc::new(RefCell::new(list.to_string()));
    let shared = reply.clone();
    let gh = fake::install(move |args| match args[1] {
        "list" => Ok(shared.borrow().clone()),
        _ => Ok(view.to_string()),
    });
    (gh, reply)
}

/// The bodies `implementer` has from the poller, oldest first.
fn told(root: &Path) -> Vec<String> {
    let dir = paths::messages_dir(root);
    (1..)
        .map_while(|n| messages::read_at(&dir, "login", "implementer", SENDER, n).unwrap())
        .map(|m| m.body)
        .collect()
}

#[test]
fn a_ci_failure_is_told_once_per_head_and_failing_checks() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, true, Some("implementer"));
    let (_gh, reply) = github(&open("aaa1111", "MERGEABLE", &["test"]), "");

    run(&root, server.name()).unwrap();
    run(&root, server.name()).unwrap();
    let told_once = told(&root);
    assert_eq!(told_once.len(), 1, "{told_once:?}");
    assert!(told_once[0].contains("aaa1111: test."), "{}", told_once[0]);

    *reply.borrow_mut() = open("bbb2222", "MERGEABLE", &["test"]);
    run(&root, server.name()).unwrap();
    *reply.borrow_mut() = open("bbb2222", "MERGEABLE", &["test", "clippy"]);
    run(&root, server.name()).unwrap();
    assert_eq!(told(&root).len(), 3);
}

#[test]
fn a_poll_records_pending_checks_and_draft_and_tells_no_one_of_them() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, true, Some("implementer"));
    let list = r#"[{"number":7,"headRefOid":"aaa","isDraft":true,"reviewDecision":"","mergeable":"MERGEABLE",
        "statusCheckRollup":[{"name":"test","status":"IN_PROGRESS","conclusion":""},
                             {"name":"lint","status":"COMPLETED","conclusion":"SUCCESS"}]}]"#;
    let (_gh, _) = github(list, "");

    run(&root, server.name()).unwrap();

    let record = pr_poll::load(&root);
    let watch = watch_of(&record, "login", &feature(&root)).unwrap();
    assert_eq!(watch.pending, ["test"]);
    assert!(watch.draft);
    assert_eq!(standing(watch), None);
    assert!(told(&root).is_empty());
}

#[test]
fn a_conflict_is_told_again_only_after_the_pr_was_mergeable() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, true, Some("implementer"));
    let (_gh, reply) = github(&open("aaa", "CONFLICTING", &[]), "");
    let poll_with = |mergeable: &str| {
        *reply.borrow_mut() = open("aaa", mergeable, &[]);
        run(&root, server.name()).unwrap();
        told(&root).len()
    };

    assert_eq!(poll_with("CONFLICTING"), 1);
    assert_eq!(poll_with("CONFLICTING"), 1);
    assert_eq!(poll_with("UNKNOWN"), 1);
    assert_eq!(
        standing_now(&root),
        Some(PrStanding::Conflicts {
            base: String::new()
        })
    );
    assert_eq!(poll_with("MERGEABLE"), 1);
    assert_eq!(standing_now(&root), None);
    assert_eq!(poll_with("CONFLICTING"), 2);
    assert!(told(&root)[1].contains("never force-push"));
}

#[test]
fn a_pr_gone_from_the_open_list_is_looked_up_and_its_merge_recorded() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    let (gh, _) = github("[]", r#"{"state":"MERGED"}"#);

    let polled = run(&root, server.name()).unwrap();

    assert_eq!(feature(&root).status, FeatureStatus::Merged);
    assert_eq!(polled.merged, ["login"]);
    assert_eq!(gh.calls()[1][..3], ["pr", "view", "7"]);
}

#[test]
fn a_poll_is_due_once_per_interval_and_feat_sync_polls_regardless() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    let (gh, _) = github(&open("aaa", "MERGEABLE", &[]), "");
    let now = Timestamp::now();

    let claim = claim_if_due(&root, now).expect("first poll is due");
    assert!(claim_if_due(&root, now).is_none(), "claimed twice");
    run(&root, server.name()).unwrap();
    drop(claim);
    pr_poll::await_released(&root);
    assert!(claim_if_due(&root, Timestamp::now()).is_none());
    assert!(due(&root, Timestamp::now() + INTERVAL));

    feat_sync::feat_sync(&root, None, server.name()).unwrap();
    assert_eq!(gh.calls().len(), 2);
}

#[test]
fn a_feature_whose_workflow_names_no_owner_is_not_told_but_shows_failing() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, true, None);
    let (_gh, _) = github(&open("aaa", "MERGEABLE", &["test"]), "");

    let first = run(&root, server.name()).unwrap();
    let again = run(&root, server.name()).unwrap();

    assert!(told(&root).is_empty());
    assert!(first.lines[0].contains("no one told"), "{:?}", first.lines);
    assert!(again.lines.is_empty(), "said again: {:?}", again.lines);
    assert_eq!(
        standing_now(&root),
        Some(PrStanding::CiFailing(vec!["test".to_string()]))
    );
}

#[test]
fn a_feature_whose_session_is_closed_is_told_once_it_is_open() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    let (_gh, _) = github(&open("aaa", "MERGEABLE", &["test"]), "");

    let polled = run(&root, server.name()).unwrap();

    assert!(told(&root).is_empty());
    assert!(
        polled.lines[0].contains("told once the feature's session is open"),
        "{:?}",
        polled.lines
    );
    assert_eq!(pr_poll::load(&root).features["login"].ci_told, None);
}

/// Add feature `name` with PR `pr` to the project at `root`.
fn add_feature(root: &Path, name: &str, pr: &str, edit: impl FnOnce(&mut FeatureState)) {
    let mut feature = FeatureState {
        pr: pr.to_string(),
        workflow: Some("team".to_string()),
        ..feature_state(name)
    };
    edit(&mut feature);
    feature.save(&paths::features_dir(root), name).unwrap();
}

#[test]
fn a_poll_asks_github_only_of_watched_features() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    add_feature(&root, "review", "8", |f| {
        f.workflow = Some(crate::commands::feat_review::REVIEW_WORKFLOW.to_string())
    });
    add_feature(&root, "done", "9", |f| f.status = FeatureStatus::Merged);
    let (gh, _) = github("[]", r#"{"state":"OPEN"}"#);

    run(&root, server.name()).unwrap();

    let calls = gh.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[1][..3], ["pr", "view", "7"]);
    assert_eq!(
        FeatureState::load(&paths::features_dir(&root), "review")
            .unwrap()
            .status,
        FeatureStatus::Wip
    );
}

#[test]
fn a_project_that_does_not_ship_is_never_due() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    assert!(due(&root, Timestamp::now()));

    let pm_dir = paths::pm_dir(&root);
    let mut config = ProjectConfig::load(&pm_dir).unwrap();
    config.github.ship = Some(false);
    config.save(&pm_dir).unwrap();

    assert!(!due(&root, Timestamp::now()));
}

#[test]
fn feat_sync_in_a_shipping_project_polls_watched_features_and_syncs_the_rest() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    add_feature(&root, "review", "8", |f| {
        f.workflow = Some(crate::commands::feat_review::REVIEW_WORKFLOW.to_string())
    });
    let (gh, _) = github(
        &open("aaa", "MERGEABLE", &[]),
        r#"{"state":"MERGED","isDraft":false,"reviewDecision":""}"#,
    );

    feat_sync::feat_sync(&root, None, server.name()).unwrap();

    let features = paths::features_dir(&root);
    assert_eq!(feature(&root).status, FeatureStatus::Review);
    assert_eq!(
        FeatureState::load(&features, "review").unwrap().status,
        FeatureStatus::Merged
    );
    let views: Vec<_> = gh
        .calls()
        .into_iter()
        .filter(|c| c[1] == "view")
        .map(|c| c[2].clone())
        .collect();
    assert_eq!(views, ["8"]);
}

#[test]
fn a_poll_that_cannot_ask_github_records_why_and_backs_off() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    let _gh = fake::install(|_| Err(PmError::Gh("gh: not logged in".to_string())));

    assert!(run(&root, server.name()).is_err());

    let record = pr_poll::load(&root);
    assert!(record.error.as_deref().unwrap().contains("not logged in"));
    assert!(!due(&root, Timestamp::now() + INTERVAL));
    assert!(due(&root, Timestamp::now() + ERROR_BACKOFF));
}

#[test]
fn a_ready_feature_is_announced_again_once_failing_checks_all_pass() {
    let server = TestServer::new();
    let dir = tempdir().unwrap();
    let root = ship_project(dir.path(), &server, false, Some("implementer"));
    std::fs::write(
        crate::commands::feat_summary::path(&root, "login").unwrap(),
        "notes",
    )
    .unwrap();
    edit_feature(&root, |f| {
        f.team.progress = crate::state::feature::Progress::Ready
    });
    assert_eq!(
        ready_notice::mark_ready(&root, "login", Some("implementer"), server.name()).unwrap(),
        ready_notice::Notice::Sent
    );
    let (_gh, reply) = github(&open("aaa", "MERGEABLE", &["test"]), "");
    let main_inbox = || {
        let dir = paths::messages_dir(&root);
        let main = crate::state::scope::orchestrator(&root);
        (1..)
            .map_while(|n| {
                messages::read_at(&dir, crate::state::scope::MAIN, &main, SENDER, n).unwrap()
            })
            .map(|m| m.body)
            .collect::<Vec<_>>()
    };
    let pending = r#"[{"number":7,"headRefOid":"bbb","isDraft":false,"reviewDecision":"","mergeable":"MERGEABLE",
        "statusCheckRollup":[{"name":"test","status":"IN_PROGRESS","conclusion":""}]}]"#;

    run(&root, server.name()).unwrap();
    *reply.borrow_mut() = pending.to_string();
    run(&root, server.name()).unwrap();
    assert!(main_inbox().is_empty());

    let no_checks_yet = r#"[{"number":7,"headRefOid":"bbb","isDraft":false,"reviewDecision":"","mergeable":"MERGEABLE",
        "statusCheckRollup":[]}]"#;
    *reply.borrow_mut() = no_checks_yet.to_string();
    run(&root, server.name()).unwrap();
    assert!(main_inbox().is_empty());

    *reply.borrow_mut() = open("bbb", "MERGEABLE", &[]);
    run(&root, server.name()).unwrap();
    run(&root, server.name()).unwrap();
    let told = main_inbox();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("pass again after failing"), "{}", told[0]);
}
