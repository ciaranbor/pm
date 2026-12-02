use super::*;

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
         '--model' 'gemini-4-neon-low' '--mode' 'plan' '--add-dir' '/proj/.pm' \
         '--add-dir' '/proj/.pm/summaries' '--conversation' 'c12a' '-i' 'Stand by.'"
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
fn the_settings_layer_trusts_the_workspace_and_denies_protected_dirs() {
    let work = tempfile::tempdir().unwrap();
    let writable = vec![PathBuf::from("/proj/.pm")];
    let protected = vec![PathBuf::from("/proj/main"), PathBuf::from("/odd[dir]")];
    let layer = settings(
        work.path(),
        &SpawnSpec {
            writable_dirs: &writable,
            protected_dirs: &protected,
            ..Default::default()
        },
    );
    let worktree = work.path().canonicalize().unwrap();
    assert_eq!(
        layer,
        json!({
            "trustedWorkspaces": [worktree.to_string_lossy(), "/proj/.pm"],
            "vimInsertFirst": true,
            "permissions": {"deny": ["write_file(/proj/main)"]},
        })
    );
    assert!(
        settings(work.path(), &SpawnSpec::default())
            .get("permissions")
            .is_none()
    );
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
    assert!(
        cache[0].is_dir(),
        "a missing workspace dir fails agy's tools"
    );
    let file = pre.settings_file.clone().unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["vimInsertFirst"], json!(true));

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
