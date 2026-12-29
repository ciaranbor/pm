//! Taking back what a feature that is gone left under its name, before
//! `pm feat new` creates one by that name: a project deleted without
//! `--force` leaves its features' worktrees and branches, and a project
//! rebuilt around the same `main/` (a home taken back, a re-registered
//! repo) inherits them. Only what holds nothing is taken: git's record of a
//! worktree at the feature's path whose directory is gone (pm locks its
//! worktrees' records, so a plain prune keeps it), a worktree of the branch
//! with no changed or untracked file, an empty directory, and a branch
//! whose every commit the base already has. Anything else refuses the name, before
//! anything is written, saying what is in the way.

use std::path::Path;

use crate::error::{PmError, Result};
use crate::git;

/// Clear `worktree` and `branch` for a new feature based on `base`, in
/// `main`'s repository; returns a line per thing taken back.
pub(super) fn reclaim(
    main: &Path,
    worktree: &Path,
    branch: &str,
    base: &str,
) -> Result<Vec<String>> {
    let refuse = |why: String| {
        Err(PmError::SafetyCheck(format!(
            "cannot create the feature: {why}"
        )))
    };
    let in_the_way = || {
        refuse(format!(
            "{} is in the way; remove it, or pick another name",
            worktree.display()
        ))
    };
    // Not followed: a symlink there, dangling or not, is the user's.
    let meta = std::fs::symlink_metadata(worktree).ok();
    match &meta {
        None => {
            git::unlock_worktree(main, worktree);
        }
        Some(m) if !m.is_dir() => return in_the_way(),
        Some(_) => {}
    }
    git::prune_worktrees(main)?;

    let leftover_worktree = meta.is_some() && git::is_worktree(main, worktree)?;
    let empty_dir = meta.is_some()
        && !leftover_worktree
        && std::fs::read_dir(worktree).is_ok_and(|mut d| d.next().is_none());
    if leftover_worktree {
        let checked_out = git::current_branch(worktree)?;
        if checked_out != branch {
            return refuse(format!(
                "{} is a worktree of '{checked_out}'; remove it, or pick another name",
                worktree.display()
            ));
        }
        if !git::changed_paths(worktree)?.is_empty() {
            return refuse(format!(
                "{} is a leftover worktree of '{branch}' with uncommitted or untracked \
                 files; `pm feat adopt {branch}` works on it, or commit or remove them",
                worktree.display()
            ));
        }
    } else if meta.is_some() && !empty_dir {
        return in_the_way();
    }

    let branch_exists = git::branch_exists(main, branch)?;
    if branch_exists {
        if let Some(at) = git::find_worktree_for_branch(main, branch)?
            && !(leftover_worktree && same_path(&at, worktree))
        {
            return refuse(format!(
                "branch '{branch}' is checked out at {}",
                at.display()
            ));
        }
        if !git::branch_merged_into(main, branch, base)? {
            return refuse(format!(
                "branch '{branch}' exists with commits '{base}' lacks; `pm feat adopt \
                 {branch}` works on it, or pick another name"
            ));
        }
    }

    let mut lines = Vec::new();
    if leftover_worktree {
        git::remove_worktree(main, worktree)?;
        lines.push(format!(
            "Removed {}, a leftover worktree with nothing uncommitted",
            worktree.display()
        ));
    } else if empty_dir {
        std::fs::remove_dir(worktree)?;
    }
    if branch_exists {
        git::delete_branch(main, branch)?;
        lines.push(format!(
            "Deleted branch '{branch}', left behind with nothing '{base}' lacks"
        ));
    }
    Ok(lines)
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canonical(a) == canonical(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run_git;
    use crate::state::paths;
    use tempfile::tempdir;

    fn repo(dir: &Path) -> std::path::PathBuf {
        let main = paths::main_worktree(dir);
        git::init_repo(&main).unwrap();
        main
    }

    fn commit_on(worktree: &Path, file: &str) {
        std::fs::write(worktree.join(file), file).unwrap();
        run_git(worktree, &["add", file]).unwrap();
        run_git(worktree, &["commit", "-qm", file]).unwrap();
    }

    #[test]
    fn a_clean_leftover_worktree_and_merged_branch_are_taken_back() {
        let dir = tempdir().unwrap();
        let main = repo(dir.path());
        let worktree = dir.path().join("login");
        git::create_branch(&main, "login").unwrap();
        git::add_worktree(&main, &worktree, "login").unwrap();

        let lines = reclaim(&main, &worktree, "login", "main").unwrap();

        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(!worktree.exists());
        assert!(!git::branch_exists(&main, "login").unwrap());
    }

    #[test]
    fn the_locked_record_of_a_worktree_deleted_by_hand_is_taken_back_alone() {
        let dir = tempdir().unwrap();
        let main = repo(dir.path());
        for name in ["login", "signup"] {
            git::create_branch(&main, name).unwrap();
            git::add_worktree(&main, &dir.path().join(name), name).unwrap();
            std::fs::remove_dir_all(dir.path().join(name)).unwrap();
        }

        reclaim(&main, &dir.path().join("login"), "login", "main").unwrap();

        assert!(!git::branch_exists(&main, "login").unwrap());
        assert!(
            git::find_worktree_for_branch(&main, "signup")
                .unwrap()
                .is_some(),
            "another feature's record stays"
        );
    }

    #[test]
    fn work_in_a_leftover_worktree_or_branch_refuses_the_name_and_is_kept() {
        let dir = tempdir().unwrap();
        let main = repo(dir.path());
        let worktree = dir.path().join("login");
        git::create_branch(&main, "login").unwrap();
        git::add_worktree(&main, &worktree, "login").unwrap();
        std::fs::write(worktree.join("draft.txt"), "wip").unwrap();

        assert!(reclaim(&main, &worktree, "login", "main").is_err());
        assert!(worktree.join("draft.txt").exists());

        commit_on(&worktree, "draft.txt");
        assert!(reclaim(&main, &worktree, "login", "main").is_err());
        assert!(worktree.exists());
        assert!(git::branch_exists(&main, "login").unwrap());

        let other = dir.path().join("signup");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("notes"), "mine").unwrap();
        assert!(reclaim(&main, &other, "signup", "main").is_err());
        assert!(other.join("notes").exists());
    }

    #[test]
    fn a_symlink_at_the_path_is_in_the_way_dangling_or_not() {
        let dir = tempdir().unwrap();
        let main = repo(dir.path());
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        for target in [empty.clone(), dir.path().join("nowhere")] {
            let link = dir.path().join("login");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let err = reclaim(&main, &link, "login", "main").unwrap_err();

            assert!(err.to_string().contains("in the way"), "{err}");
            assert!(std::fs::symlink_metadata(&link).is_ok());
            std::fs::remove_file(&link).unwrap();
        }
        assert!(empty.is_dir());
    }

    #[test]
    fn an_empty_dir_is_taken_but_a_branch_checked_out_elsewhere_refuses() {
        let dir = tempdir().unwrap();
        let main = repo(dir.path());
        let worktree = dir.path().join("login");
        std::fs::create_dir(&worktree).unwrap();
        assert!(
            reclaim(&main, &worktree, "login", "main")
                .unwrap()
                .is_empty()
        );
        assert!(!worktree.exists());

        git::create_branch(&main, "login").unwrap();
        let elsewhere = dir.path().join("elsewhere");
        git::add_worktree(&main, &elsewhere, "login").unwrap();
        let err = reclaim(&main, &worktree, "login", "main").unwrap_err();
        assert!(err.to_string().contains("checked out at"), "{err}");
        assert!(git::branch_exists(&main, "login").unwrap());
    }
}
