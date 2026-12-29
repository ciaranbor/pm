use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::error::Result;

use super::run_git;

/// Clone a remote git repository into the given path.
pub fn clone_repo(url: &str, path: &Path) -> Result<()> {
    let output = Command::new("git")
        .args(["clone", url, &path.to_string_lossy()])
        .output()?;

    if !output.status.success() {
        return Err(super::failure(&output));
    }

    Ok(())
}

/// Fetch from all remotes. Works from any worktree.
pub fn fetch(repo: &Path) -> Result<()> {
    run_git(repo, &["fetch"])?;
    Ok(())
}

/// Pull from the remote (fast-forward only).
pub fn pull(repo: &Path) -> Result<()> {
    run_git(repo, &["pull", "--ff-only"])?;
    Ok(())
}

/// Fetch from a specific remote.
pub fn fetch_remote(repo: &Path, remote: &str) -> Result<()> {
    run_git(repo, &["fetch", remote])?;
    Ok(())
}

/// Run a git command that may reach a remote, without prompting for
/// credentials.
fn run_git_unprompted(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(["-C", &repo.to_string_lossy()])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(super::failure(&output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Fetch `branch` from `remote` into `refs/remotes/<remote>/<branch>`
/// without prompting for credentials. The refspec is explicit, so the ref is
/// written even in a clone whose configured refspec doesn't cover the branch
/// (`--single-branch`).
pub fn fetch_branch(repo: &Path, remote: &str, branch: &str) -> Result<()> {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    run_git_unprompted(repo, &["fetch", remote, &refspec])?;
    Ok(())
}

/// Add `branch` to the branches `remote` fetches (`git remote set-branches
/// --add`) unless one of its refspecs already covers it, as a
/// `--single-branch` clone's don't: git tracks only a ref some refspec maps.
pub fn fetch_branch_too(repo: &Path, remote: &str, branch: &str) -> Result<()> {
    let refspecs = match run_git(
        repo,
        &["config", "--get-all", &format!("remote.{remote}.fetch")],
    ) {
        Ok(out) => out,
        Err(crate::error::PmError::Git(_)) => String::new(),
        Err(e) => return Err(e),
    };
    if !refspecs_cover(&refspecs, &format!("refs/heads/{branch}")) {
        run_git(repo, &["remote", "set-branches", "--add", remote, branch])?;
    }
    Ok(())
}

/// Whether a positive refspec among `refspecs` (one per line) has a source
/// matching `target`.
fn refspecs_cover(refspecs: &str, target: &str) -> bool {
    refspecs
        .lines()
        .map(str::trim)
        .filter(|spec| !spec.starts_with('^'))
        .map(|spec| spec.trim_start_matches('+'))
        .map(|spec| spec.split_once(':').map_or(spec, |(src, _)| src))
        .any(|src| match src.split_once('*') {
            Some((pre, post)) => {
                target.len() >= pre.len() + post.len()
                    && target.starts_with(pre)
                    && target.ends_with(post)
            }
            None => src == target,
        })
}

/// Whether `remote` holds exactly `branch`, asked of the remote itself.
/// `ls-remote` reads its pattern as a glob, so the match is checked here.
pub fn remote_has_branch(repo: &Path, remote: &str, branch: &str) -> Result<bool> {
    let target = format!("refs/heads/{branch}");
    let out = run_git_unprompted(repo, &["ls-remote", "--heads", remote, &target])?;
    Ok(out
        .lines()
        .any(|line| line.split_once('\t').is_some_and(|(_, r)| r == target)))
}

/// The names of the repo's configured remotes.
pub fn remote_names(repo: &Path) -> Result<Vec<String>> {
    Ok(run_git(repo, &["remote"])?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// The remote `branch` tracks, if it has an upstream.
pub fn branch_remote(repo: &Path, branch: &str) -> Result<Option<String>> {
    match run_git(repo, &["config", &format!("branch.{branch}.remote")]) {
        Ok(remote) if !remote.is_empty() => Ok(Some(remote)),
        Ok(_) | Err(crate::error::PmError::Git(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The branches `remote` holds and the commit each points at, asked of the
/// remote itself (`git ls-remote --heads`) rather than read from the last
/// fetch, and without prompting for credentials.
pub fn remote_heads(repo: &Path, remote: &str) -> Result<BTreeMap<String, String>> {
    Ok(run_git_unprompted(repo, &["ls-remote", "--heads", remote])?
        .lines()
        .filter_map(|line| {
            let (sha, name) = line.split_once('\t')?;
            Some((
                name.strip_prefix("refs/heads/")?.to_string(),
                sha.to_string(),
            ))
        })
        .collect())
}

/// Hard-reset the current branch to a given ref (e.g. `origin/main`).
pub fn reset_hard(repo: &Path, refspec: &str) -> Result<()> {
    run_git(repo, &["reset", "--hard", refspec])?;
    Ok(())
}

/// List remote tracking branches (e.g. `origin/main`).
/// Returns branch names as they appear in `git branch -r` output.
pub fn list_remote_branches(repo: &Path) -> Result<Vec<String>> {
    let output = run_git(repo, &["branch", "-r"])?;
    Ok(output
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.contains("->"))
        .collect())
}

/// Remove a remote from a repo.
pub fn remove_remote(repo: &Path, name: &str) -> Result<()> {
    run_git(repo, &["remote", "remove", name])?;
    Ok(())
}

/// Add a remote to a repo.
pub fn add_remote(repo: &Path, name: &str, url: &str) -> Result<()> {
    run_git(repo, &["remote", "add", name, url])?;
    Ok(())
}

/// Check if a named remote exists in the repo.
pub fn has_remote(repo: &Path, name: &str) -> Result<bool> {
    Ok(remote_names(repo)?.iter().any(|r| r == name))
}

/// Push a branch to a remote.
pub fn push(repo: &Path, remote: &str, branch: &str) -> Result<()> {
    run_git(repo, &["push", "-u", remote, branch])?;
    Ok(())
}

/// Fetch a PR by number from origin into a local branch.
/// Uses GitHub's `pull/<number>/head` ref, which works for both same-repo and fork PRs.
/// Creates or force-updates the local branch to match the PR head.
pub fn fetch_pr(repo: &Path, pr_number: &str, local_branch: &str) -> Result<()> {
    run_git(
        repo,
        &[
            "fetch",
            "origin",
            &format!("pull/{pr_number}/head:{local_branch}"),
        ],
    )?;
    Ok(())
}

/// Push a branch to the remote (origin).
pub fn push_branch(repo: &Path, branch: &str) -> Result<()> {
    run_git(repo, &["push", "-u", "origin", branch])?;
    Ok(())
}

/// The account owning `remote`'s repository, read from its URL; `None` for
/// a local path or a URL with no `owner/repo` path.
pub fn remote_owner(repo: &Path, remote: &str) -> Result<Option<String>> {
    Ok(remote_url(repo, remote)?.and_then(|url| url_owner(&url)))
}

fn url_owner(url: &str) -> Option<String> {
    let path = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme == "file" {
            return None;
        }
        rest.split_once('/')?.1
    } else {
        let (host, path) = url.split_once(':')?;
        if host.contains('/') {
            return None;
        }
        path
    };
    let mut segments = path.trim_end_matches('/').rsplit('/');
    segments.next().filter(|repo| !repo.is_empty())?;
    segments
        .next()
        .filter(|owner| !owner.is_empty())
        .map(str::to_string)
}

/// The remote `branch` was pushed to: its upstream's, else `origin`.
pub fn push_remote(repo: &Path, branch: &str) -> Result<String> {
    match run_git(
        repo,
        &["config", "--get", &format!("branch.{branch}.remote")],
    ) {
        Ok(remote) if !remote.is_empty() => Ok(remote),
        Ok(_) | Err(crate::error::PmError::Git(_)) => Ok("origin".to_string()),
        Err(e) => Err(e),
    }
}

/// Delete `branch` from `remote`.
pub fn delete_remote_branch(repo: &Path, remote: &str, branch: &str) -> Result<()> {
    run_git(repo, &["push", remote, "--delete", branch])?;
    Ok(())
}

/// List remotes with their URLs.
pub fn list_remotes(repo: &Path) -> Result<String> {
    run_git(repo, &["remote", "-v"])
}

/// Get the URL of a named remote (e.g. "origin").
/// Returns `None` if the remote doesn't exist.
pub fn remote_url(repo: &Path, name: &str) -> Result<Option<String>> {
    if !has_remote(repo, name)? {
        return Ok(None);
    }
    let url = run_git(repo, &["remote", "get-url", name])?;
    let url = url.trim();
    if url.is_empty() {
        Ok(None)
    } else {
        Ok(Some(url.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{init_bare, init_repo};
    use tempfile::tempdir;

    #[test]
    fn url_owner_reads_remote_urls_and_skips_local_paths() {
        for (url, owner) in [
            ("git@github.com:alice/pm.git", Some("alice")),
            ("https://github.com/alice/pm", Some("alice")),
            ("https://github.com/alice/pm.git/", Some("alice")),
            ("ssh://git@github.com/alice/pm.git", Some("alice")),
            ("github-work:alice/pm.git", Some("alice")),
            ("/tmp/x/remote.git", None),
            ("../remote.git", None),
            ("file:///tmp/alice/pm.git", None),
            ("https://github.com/pm", None),
        ] {
            assert_eq!(url_owner(url).as_deref(), owner, "{url}");
        }
    }

    #[test]
    fn clone_repo_creates_clone() {
        // Read side of CWD_LOCK (serialises against the CWD mutator) — see `testing::CWD_LOCK`.
        let _cwd = crate::testing::CWD_LOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempdir().unwrap();

        // Create a bare repo as remote
        let bare_path = dir.path().join("remote.git");
        init_bare(&bare_path).unwrap();

        // Push content to it
        let staging = dir.path().join("staging");
        init_repo(&staging).unwrap();
        add_remote(&staging, "origin", &bare_path.to_string_lossy()).unwrap();
        push(&staging, "origin", "main").unwrap();

        // Clone it
        let clone_path = dir.path().join("cloned");
        clone_repo(&bare_path.to_string_lossy(), &clone_path).unwrap();

        assert!(clone_path.join(".git").exists());
        // Should have the commit from staging
        let log = run_git(&clone_path, &["log", "--oneline"]).unwrap();
        assert!(!log.is_empty());
    }

    #[test]
    fn clone_repo_fails_for_invalid_url() {
        // Read side of CWD_LOCK (serialises against the CWD mutator) — see `testing::CWD_LOCK`.
        let _cwd = crate::testing::CWD_LOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempdir().unwrap();
        let clone_path = dir.path().join("cloned");

        let result = clone_repo("/nonexistent/repo.git", &clone_path);
        assert!(result.is_err());
    }
}
