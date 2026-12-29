//! `pm register`: make a pm project of an existing git repo. pm creates a
//! wrapper directory holding the repo as `main/`: by default `<name>-pm/`
//! beside the repo, with `main/` a symlink to it; with `--move`, `<name>/`
//! beside it (the repo's own path unless `--name` differs), with the repo
//! moved in as `main/`. It then sets up `.pm/` as `pm init` does and opens the
//! `<project>/main` session.

use std::path::{Path, PathBuf};

use crate::error::{PmError, Result};
use crate::state::paths;
use crate::state::project::ProjectEntry;
use crate::state::scope;
use crate::tmux;

/// Register an existing git repo as a pm project.
///
/// Returns the project root, the wrapper directory.
///
/// The `tmux_server` parameter allows tests to use an isolated tmux server.
pub fn register(
    repo_path: &Path,
    name: Option<&str>,
    projects_dir: &Path,
    move_repo: bool,
    tmux_server: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf> {
    // Validate the repo path exists and is a git repo
    let repo_path = repo_path.canonicalize().map_err(|_| {
        PmError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("path does not exist: {}", repo_path.display()),
        ))
    })?;

    if !crate::git::is_git_repo(&repo_path) {
        return Err(PmError::NotAGitRepo(repo_path.to_path_buf()));
    }
    let main_branch = crate::git::main_branch(&repo_path)
        .map_err(|_| PmError::DetachedHead(repo_path.to_path_buf()))?;

    // Determine project name
    let project_name = name
        .map(|n| n.to_string())
        .or_else(|| {
            repo_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_string())
        })
        .ok_or_else(|| {
            PmError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "could not determine project name from path",
            ))
        })?;

    // Check if this repo is already registered under a different name
    for (existing_name, entry) in ProjectEntry::list(projects_dir)? {
        let existing_main = paths::main_worktree(&entry.root_path());
        if let Ok(existing_canonical) = existing_main.canonicalize()
            && existing_canonical == repo_path
        {
            return Err(PmError::RepoAlreadyRegistered(existing_name));
        }
    }

    let parent = repo_path.parent().ok_or_else(|| {
        PmError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "repo path has no parent directory",
        ))
    })?;

    // Move mode: wrapper takes the project name directly (no -pm suffix);
    // when that is the repo's own name, the move vacates the path first.
    // Symlink mode: the -pm suffix avoids a collision with the original repo.
    let wrapper = if move_repo {
        parent.join(&project_name)
    } else {
        parent.join(format!("{project_name}-pm"))
    };
    ProjectEntry::ensure_name_free(projects_dir, &project_name, &wrapper)?;

    let wrapper_dir = if move_repo {
        // Temporarily rename the repo so we can create the wrapper at the target path
        let tmp_name = parent.join(format!(".{project_name}-pm-tmp"));
        if tmp_name.exists() {
            return Err(PmError::PathAlreadyExists(tmp_name));
        }
        std::fs::rename(&repo_path, &tmp_name)?;
        std::fs::create_dir_all(&wrapper)?;
        std::fs::rename(&tmp_name, paths::main_worktree(&wrapper))?;
        wrapper
    } else {
        if wrapper.exists() {
            return Err(PmError::PathAlreadyExists(wrapper));
        }
        std::fs::create_dir_all(&wrapper)?;

        let main_path = paths::main_worktree(&wrapper);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&repo_path, &main_path)?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&repo_path, &main_path)?;
        wrapper
    };

    let new_main = paths::main_worktree(&wrapper_dir);
    for line in super::harness_migrate::carry_sessions(&super::harness_migrate::Carry {
        from: &repo_path,
        to: &new_main,
        project_root: &wrapper_dir,
        home,
        tmux_server,
    }) {
        eprintln!("{line}");
    }

    super::init::scaffold_state(
        &wrapper_dir,
        &project_name,
        &super::skills::GlobalStore::resolve()?,
    )?;

    // Register in global registry
    // Try to read the origin URL from the main worktree
    let main_path_reg = paths::main_worktree(&wrapper_dir);
    let repo_url = if crate::git::is_git_repo(&main_path_reg) {
        crate::git::remote_url(&main_path_reg, "origin").unwrap_or(None)
    } else {
        None
    };
    let entry = ProjectEntry {
        root: crate::path_utils::to_portable(&wrapper_dir),
        main_branch,
        repo_url,
        state_remote: None,
    };
    entry.save(projects_dir, &project_name)?;

    // Create main tmux session
    let session_name = tmux::session_name(&project_name, scope::MAIN);
    let main_path = paths::main_worktree(&wrapper_dir);
    tmux::create_session(tmux_server, &session_name, &main_path)?;

    Ok(wrapper_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    fn create_git_repo(path: &Path) {
        git::init_repo(path).unwrap();
    }

    #[test]
    fn register_records_the_branch_the_repo_is_on() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("masterrepo");
        let repo_path = dir.path().join(&name);
        std::fs::create_dir_all(&repo_path).unwrap();
        git::run_git(&repo_path, &["init", "--initial-branch=master"]).unwrap();
        git::run_git(&repo_path, &["commit", "--allow-empty", "-m", "init"]).unwrap();
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let entry = ProjectEntry::load(&projects_dir, &name).unwrap();
        assert_eq!(entry.main_branch, "master");
    }

    #[test]
    fn register_prefers_the_remote_default_over_the_checked_out_branch() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("remoterepo");
        let bare = dir.path().join("remote.git");
        git::init_bare(&bare).unwrap();
        let staging = dir.path().join("staging");
        create_git_repo(&staging);
        git::add_remote(&staging, "origin", &bare.to_string_lossy()).unwrap();
        git::push_branch(&staging, "main").unwrap();
        let repo_path = dir.path().join(&name);
        git::clone_repo(&bare.to_string_lossy(), &repo_path).unwrap();
        git::run_git(&repo_path, &["checkout", "-b", "fix-login"]).unwrap();
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let entry = ProjectEntry::load(&projects_dir, &name).unwrap();
        assert_eq!(entry.main_branch, "main");
    }

    #[test]
    fn register_refuses_a_name_the_registry_holds_for_another_project() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("taken");
        let projects_dir = dir.path().join("registry");
        let first = dir.path().join(&name);
        create_git_repo(&first);
        register(&first, None, &projects_dir, false, server.name(), None).unwrap();
        let second = dir.path().join("other");
        create_git_repo(&second);

        let err = register(
            &second,
            Some(&name),
            &projects_dir,
            true,
            server.name(),
            None,
        )
        .unwrap_err();

        assert!(matches!(err, PmError::ProjectNameTaken { .. }), "{err}");
        assert!(second.join(".git").exists(), "the repo was not moved");
        let entry = ProjectEntry::load(&projects_dir, &name).unwrap();
        assert_eq!(
            entry.root_path().canonicalize().unwrap(),
            dir.path()
                .join(format!("{name}-pm"))
                .canonicalize()
                .unwrap()
        );
    }

    #[test]
    fn register_refuses_a_detached_head_and_leaves_the_repo_alone() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("detached");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        git::run_git(&repo_path, &["checkout", "--detach"]).unwrap();
        let projects_dir = dir.path().join("registry");

        let err = register(&repo_path, None, &projects_dir, true, server.name(), None).unwrap_err();
        assert!(matches!(err, PmError::DetachedHead(_)), "{err}");
        assert!(repo_path.join(".git").exists());
        assert!(!projects_dir.join(format!("{name}.toml")).exists());
    }

    #[test]
    fn register_creates_wrapper_directory() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let wrapper = dir.path().join(format!("{name}-pm"));
        assert!(wrapper.exists());
        assert!(wrapper.is_dir());
    }

    #[test]
    fn register_symlink_creates_symlink_to_original_repo() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let symlink = dir.path().join(format!("{name}-pm")).join("main");
        assert!(symlink.exists());
        assert!(symlink.is_symlink());
        assert_eq!(
            symlink.canonicalize().unwrap(),
            repo_path.canonicalize().unwrap()
        );
        // Original repo still exists
        assert!(repo_path.exists());
    }

    #[test]
    fn register_move_moves_repo_into_wrapper() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, true, server.name(), None).unwrap();

        // With --move, wrapper uses the project name directly (no -pm suffix)
        let wrapper = dir.path().join(&name);
        let main_path = paths::main_worktree(&wrapper);
        assert!(main_path.exists());
        assert!(main_path.join(".git").exists());
        assert!(!main_path.is_symlink());
        // Wrapper dir now has .pm/
        assert!(wrapper.join(".pm").exists());
    }

    #[test]
    fn register_creates_pm_structure() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let wrapper = dir.path().join(format!("{name}-pm"));
        assert!(wrapper.join(".pm").exists());
        assert!(wrapper.join(".pm").join("config.toml").exists());
        assert!(wrapper.join(".pm").join("features").exists());
        assert!(wrapper.join(crate::hooks::POST_CREATE_PATH).is_file());
        assert!(wrapper.join(crate::hooks::POST_MERGE_PATH).is_file());
        assert_eq!(
            crate::commands::upgrade::upgrade_project(&wrapper).unwrap(),
            Vec::<String>::new(),
            "a registered project, like an initialised one, needs no upgrade"
        );
    }

    #[test]
    fn registering_a_former_project_removes_its_old_bundled_copies_but_not_tracked_files() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("former");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let tracked = repo_path.join(".claude/agents/reviewer.md");
        let stale = repo_path.join(".agents/skills/messaging/SKILL.md");
        for file in [&tracked, &stale] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "old").unwrap();
        }
        git::run_git(&repo_path, &["add", ".claude"]).unwrap();
        git::run_git(&repo_path, &["commit", "-qm", "team reviewer"]).unwrap();
        let projects_dir = dir.path().join("registry");

        let wrapper =
            register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        assert!(!stale.exists());
        assert!(tracked.exists());
        assert!(crate::commands::skills::is_migrated(&wrapper));
    }

    #[test]
    fn register_writes_correct_root_in_registry() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        let entry = ProjectEntry::load(&projects_dir, &name).unwrap();
        // Compare canonicalized paths to handle /var vs /private/var on macOS
        let entry_root = entry.root_path().canonicalize().unwrap();
        let expected = dir
            .path()
            .join(format!("{name}-pm"))
            .canonicalize()
            .unwrap();
        assert_eq!(entry_root, expected);
    }

    #[test]
    fn register_with_custom_name() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let repo_name = server.scope("myapp");
        let custom_name = server.scope("custom");
        let repo_path = dir.path().join(&repo_name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(
            &repo_path,
            Some(&custom_name),
            &projects_dir,
            false,
            server.name(),
            None,
        )
        .unwrap();

        let wrapper = dir.path().join(format!("{custom_name}-pm"));
        assert!(wrapper.exists());
        assert!(ProjectEntry::load(&projects_dir, &custom_name).is_ok());
    }

    #[test]
    fn register_non_git_repo_fails() {
        let dir = tempdir().unwrap();
        let not_a_repo = dir.path().join("not-a-repo");
        std::fs::create_dir(&not_a_repo).unwrap();
        let projects_dir = dir.path().join("registry");

        let result = register(&not_a_repo, None, &projects_dir, false, None, None);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), PmError::NotAGitRepo(_)));
    }

    #[test]
    fn register_when_wrapper_exists_fails() {
        let dir = tempdir().unwrap();
        let repo_path = dir.path().join("myapp");
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        // Pre-create the wrapper directory
        std::fs::create_dir(dir.path().join("myapp-pm")).unwrap();

        let result = register(&repo_path, None, &projects_dir, false, None, None);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), PmError::PathAlreadyExists(_)));
    }

    #[test]
    fn register_same_repo_twice_fails() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        // Second register detects duplicate repo in the registry
        let result = register(&repo_path, None, &projects_dir, false, server.name(), None);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            PmError::RepoAlreadyRegistered(_)
        ));
    }

    #[test]
    fn register_same_repo_different_name_fails() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        // Try to register the same repo under a different name
        let other_name = server.scope("other-name");
        let result = register(
            &repo_path,
            Some(&other_name),
            &projects_dir,
            false,
            server.name(),
            None,
        );
        assert!(result.is_err());
        match result.unwrap_err() {
            PmError::RepoAlreadyRegistered(registered_name) => assert_eq!(registered_name, name),
            other => panic!("expected RepoAlreadyRegistered, got: {other}"),
        }
    }

    #[test]
    fn register_worktree_checkout_where_git_is_a_file() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let wt_proj_name = server.scope("wt-proj");
        let main_repo = dir.path().join("main-repo");
        create_git_repo(&main_repo);

        // Create a branch and a worktree — its .git is a file, not a directory
        git::create_branch(&main_repo, "wt-branch").unwrap();
        let wt_path = dir.path().join("wt-checkout");
        git::add_worktree(&main_repo, &wt_path, "wt-branch").unwrap();

        // Sanity: .git should be a file in a worktree
        assert!(wt_path.join(".git").is_file());

        let projects_dir = dir.path().join("registry");

        register(
            &wt_path,
            Some(&wt_proj_name),
            &projects_dir,
            false,
            server.name(),
            None,
        )
        .unwrap();

        let wrapper = dir.path().join(format!("{wt_proj_name}-pm"));
        assert!(wrapper.exists());
        assert!(wrapper.join(".pm").join("config.toml").exists());
        assert!(
            tmux::has_session(server.name(), &tmux::session_name(&wt_proj_name, "main")).unwrap()
        );
    }

    #[test]
    fn register_creates_main_tmux_session() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        register(&repo_path, None, &projects_dir, false, server.name(), None).unwrap();

        assert!(tmux::has_session(server.name(), &tmux::session_name(&name, "main")).unwrap());
    }

    #[test]
    fn register_symlink_leaves_claude_sessions_where_claude_reads_them() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        let claude_base = dir.path().join(".claude");
        let repo_canonical = repo_path.canonicalize().unwrap();
        let sessions = claude_base
            .join("projects")
            .join(crate::testing::claude_key(&repo_canonical));
        std::fs::create_dir_all(&sessions).unwrap();
        let transcript = format!("{{\"cwd\":\"{}\"}}\n", repo_canonical.display());
        std::fs::write(sessions.join("session.jsonl"), &transcript).unwrap();
        let history = format!("{{\"project\":\"{}\"}}\n", repo_canonical.display());
        std::fs::write(claude_base.join("history.jsonl"), &history).unwrap();

        register(
            &repo_path,
            None,
            &projects_dir,
            false,
            server.name(),
            Some(dir.path()),
        )
        .unwrap();

        // `main` is a symlink to the repo, which is the path Claude records.
        assert_eq!(
            std::fs::read_to_string(sessions.join("session.jsonl")).unwrap(),
            transcript
        );
        assert_eq!(
            std::fs::read_to_string(claude_base.join("history.jsonl")).unwrap(),
            history
        );
        assert_eq!(
            std::fs::read_dir(claude_base.join("projects"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn register_move_migrates_claude_sessions() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let name = server.scope("myapp");
        let repo_path = dir.path().join(&name);
        create_git_repo(&repo_path);
        let projects_dir = dir.path().join("registry");

        // Set up fake Claude session data keyed to the original repo path
        let claude_base = dir.path().join(".claude");
        let repo_canonical = repo_path.canonicalize().unwrap();
        let old_key = crate::testing::claude_key(&repo_canonical);
        let old_session_dir = claude_base.join("projects").join(&old_key);
        std::fs::create_dir_all(&old_session_dir).unwrap();
        std::fs::write(
            old_session_dir.join("session.jsonl"),
            format!("{{\"cwd\":\"{}\"}}\n", repo_canonical.display()),
        )
        .unwrap();

        register(
            &repo_path,
            None,
            &projects_dir,
            true,
            server.name(),
            Some(dir.path()),
        )
        .unwrap();

        // With --move, wrapper is at canonical parent + scoped name, main inside it
        let canonical_parent = repo_canonical.parent().unwrap();
        let new_main = canonical_parent.join(&name).join("main");
        let new_key = crate::testing::claude_key(&new_main);
        let new_session_dir = claude_base.join("projects").join(&new_key);
        assert!(new_session_dir.exists());
        let content = std::fs::read_to_string(new_session_dir.join("session.jsonl")).unwrap();
        assert!(content.contains(&new_main.to_string_lossy().to_string()));
    }
}
