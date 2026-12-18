use super::*;
use crate::harness::Harness;
use crate::harness::transcript::items::Body;

#[test]
fn build_cmd_names_the_settings_layer_then_what_config_resolved() {
    let writable = vec![PathBuf::from("/proj/.pm")];
    let edit = vec![PathBuf::from("/proj/.pm/summaries")];
    let pre = PreLaunch {
        env_remove: vec!["ANTIGRAVITY_LS_ADDRESS".into()],
        settings_file: Some("/rt/agy-settings.json".into()),
        ..Default::default()
    };
    let cmd = build_cmd(
        &SpawnSpec {
            definition: Some("reviewer"),
            append_prompt_file: Some("/x/baseline.md"),
            model: Some("gemini-4-neon-low"),
            permission_mode: Some("plan"),
            writable_dirs: &writable,
            edit_dirs: &edit,
            resume_session: Some("c12a"),
            prompt: Some("Stand by."),
            ..Default::default()
        },
        &pre,
    );
    assert_eq!(
        cmd,
        "'env' '-u' 'ANTIGRAVITY_LS_ADDRESS' 'agy' '--settings' '/rt/agy-settings.json' \
         '--model' 'gemini-4-neon-low' '--mode' 'plan' '--conversation' 'c12a' \
         '-i' 'Stand by.'"
    );
    let bypass = build_cmd(
        &SpawnSpec {
            permission_mode: Some("bypass"),
            ..Default::default()
        },
        &PreLaunch::default(),
    );
    assert_eq!(bypass, "'env' 'agy' '--dangerously-skip-permissions'");
}

#[test]
fn the_settings_layer_allows_state_dirs_reads_data_and_denies_main_but_its_git() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().canonicalize().unwrap().join("real");
    std::fs::create_dir_all(real.join("main/.git/worktrees")).unwrap();
    std::fs::create_dir_all(real.join("main/src")).unwrap();
    std::fs::create_dir_all(real.join("feat")).unwrap();
    std::fs::create_dir_all(real.join("outside")).unwrap();
    std::fs::write(real.join("main/a.txt"), "a").unwrap();
    std::os::unix::fs::symlink(real.join("outside"), real.join("main/link")).unwrap();
    // Every path reaches pm through a symlink, as `/tmp` does on macOS.
    let root = tmp.path().join("root");
    std::os::unix::fs::symlink(&real, &root).unwrap();
    let writable = vec![
        PathBuf::from("/proj/.pm"),
        root.join("main/.git"),
        PathBuf::from("/odd[dir]"),
    ];
    let edit = vec![PathBuf::from("/proj/.pm")];
    let protected = protected_entries(&[root.join("main"), root.join("absent")]);
    let layer = settings(
        &root.join("feat"),
        &SpawnSpec {
            writable_dirs: &writable,
            read_dirs: &[PathBuf::from("/data/pm")],
            edit_dirs: &edit,
            ..Default::default()
        },
        &protected,
    );
    let (work, main) = (real.join("feat"), real.join("main"));
    let (work, main) = (work.display(), main.display());
    assert_eq!(
        layer,
        json!({
            "trustedWorkspaces": [work.to_string()],
            "vimInsertFirst": true,
            "permissions": {
                "allow": [
                    format!("read_file({work}/.git)"),
                    "read_file(/proj/.pm)",
                    "write_file(/proj/.pm)",
                    format!("read_file({main}/.git)"),
                    format!("write_file({main}/.git)"),
                    "read_file(/data/pm)",
                ],
                "deny": [
                    format!("write_file({main}/a.txt)"),
                    format!("write_file({main}/link)"),
                    format!("write_file({main}/src)"),
                ],
            },
        })
    );
}

#[test]
fn a_protected_dir_no_rule_can_name_is_noted_once_and_not_denied() {
    let root = tempfile::tempdir().unwrap();
    let odd = root.path().join("odd[main]");
    std::fs::create_dir_all(odd.join("src")).unwrap();
    std::fs::write(odd.join("a.txt"), "a").unwrap();
    let worktree = root.path().join("login");
    std::fs::create_dir_all(&worktree).unwrap();
    let protected = vec![odd.clone()];
    let pre = pre_launch(
        &LaunchContext {
            project_root: root.path(),
            feature: "login",
            worktree: &worktree,
            agent: "reviewer",
        },
        &SpawnSpec {
            protected_dirs: &protected,
            ..Default::default()
        },
    )
    .unwrap();
    let odd = odd.canonicalize().unwrap();
    assert_eq!(pre.notes.len(), 1, "{:?}", pre.notes);
    assert!(pre.notes[0].contains(&odd.display().to_string()));
    assert!(!pre.notes[0].contains("a.txt"), "{:?}", pre.notes);
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(pre.settings_file.unwrap()).unwrap())
            .unwrap();
    assert_eq!(written["permissions"]["deny"], json!([]));
}

#[test]
fn pre_launch_writes_the_layer_and_unsets_the_parent_s_server() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("login");
    std::fs::create_dir_all(&worktree).unwrap();
    let cache = vec![root.path().join("home/.cache/pm")];
    let pre = pre_launch(
        &LaunchContext {
            project_root: root.path(),
            feature: "login",
            worktree: &worktree,
            agent: "reviewer",
        },
        &SpawnSpec {
            writable_dirs: &cache,
            ..Default::default()
        },
    )
    .unwrap();
    let file = pre.settings_file.clone().unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["vimInsertFirst"], json!(true));
    let cache = cache[0].canonicalize().unwrap();
    let allow = written["permissions"]["allow"].as_array().unwrap();
    assert!(
        allow.contains(&json!(format!("write_file({})", cache.display()))),
        "{allow:?}"
    );

    // The window types only a short line; the script holds the rest and
    // execs agy, so the pane runs agy itself.
    let script = pre.launch_script.clone().unwrap();
    assert_eq!(
        build_cmd(&SpawnSpec::default(), &pre),
        format!("sh '{}'", script.display())
    );
    let body = std::fs::read_to_string(&script).unwrap();
    assert!(
        body.starts_with("#!/bin/sh\nexec 'env' '-u' 'ANTIGRAVITY_LS_ADDRESS'"),
        "{body}"
    );
    assert!(
        body.contains(&format!("'--settings' '{}'", file.display())),
        "{body}"
    );
}

#[test]
fn global_skills_project_and_the_project_tier_is_read_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let canonical = tmp.path().join(".agents");
    std::fs::create_dir_all(canonical.join("skills/pm")).unwrap();
    std::fs::create_dir_all(canonical.join("agents")).unwrap();
    std::fs::write(canonical.join("skills/pm/SKILL.md"), "s").unwrap();
    std::fs::write(canonical.join("agents/reviewer.md"), "a").unwrap();
    let scope = ProjectionScope::default();
    assert!(
        project_assets(&canonical, &canonical, &scope, false)
            .unwrap()
            .is_empty()
    );
    let global = tmp.path().join(".gemini/config");
    let projected = project_assets(&canonical, &global, &scope, false).unwrap();
    assert_eq!(projected.written, [PathBuf::from("skills/pm/SKILL.md")]);
    assert!(!global.join("agents").exists());
}

#[test]
fn version_problem_names_a_missing_or_old_binary() {
    assert!(version_problem(None).unwrap().contains("could not be run"));
    assert!(version_problem(Some("1.5.20")).unwrap().contains("1.5.21"));
    assert_eq!(version_problem(Some("1.5.21")), None);
}

#[test]
fn a_turn_writing_no_reply_yet_shows_what_it_is_doing_in_the_latest_line() {
    let home = tempfile::tempdir().unwrap();
    let transcript = transcript_path(home.path(), "c1");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let agent = crate::harness::AgentSession {
        project_root: home.path(),
        scope: "main",
        name: "reviewer",
        session_id: "c1",
        worktree: home.path(),
        home: home.path(),
    };
    let step = |line: Value| line.to_string() + "\n";
    let mut text = step(
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "content": "Standing by."}),
    ) + &step(
        json!({"step_index": 2, "type": "USER_INPUT", "content": "<USER_REQUEST>test it</USER_REQUEST>"}),
    ) + &step(
        json!({"step_index": 3, "type": "PLANNER_RESPONSE", "thinking": "Tests first.",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "cargo test"}}]}),
    );
    std::fs::write(&transcript, &text).unwrap();
    let latest = || {
        Harness::Antigravity
            .conversation(&agent)
            .unwrap()
            .latest_line_item()
            .unwrap()
            .unwrap()
            .body
    };
    assert!(
        matches!(latest(), Body::Tool { input, .. } if input == "cargo test"),
        "{:?}",
        latest()
    );

    text += &step(json!({"step_index": 4, "source": "MODEL", "type": "GENERIC", "content": "ok"}));
    text += &step(json!({"step_index": 5, "type": "PLANNER_RESPONSE", "thinking": "All green."}));
    std::fs::write(&transcript, &text).unwrap();
    assert_eq!(
        latest(),
        Body::Thinking {
            text: "All green.".into()
        }
    );

    text += &step(json!({"step_index": 6, "type": "PLANNER_RESPONSE", "content": "Tests pass."}));
    std::fs::write(&transcript, &text).unwrap();
    assert_eq!(
        latest(),
        Body::Assistant {
            text: "Tests pass.".into()
        }
    );
}

#[test]
fn agentapi_usage_on_stderr_lists_send_message() {
    // Bare `agy agentapi` on 1.6.0: usage on stderr, exit 1.
    let usage = "Usage: agentapi <command> [args]\n\nAvailable Commands:\n  \
                 send-message [--title=<title>] <recipient_id> <content>\n";
    let exit = |stdout: &str, stderr: &str| probe::Exit {
        success: false,
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    assert!(lists_send_message(&exit("", usage)));
    assert!(lists_send_message(&exit(usage, "")));
    assert!(!lists_send_message(&exit(
        "",
        "Usage: agentapi <command>\n"
    )));
}
