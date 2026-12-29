//! Which branch `pm feat adopt <name>` adopts, and from where.
//!
//! A local branch named `<name>` always wins and needs no remote. Otherwise
//! a first segment naming a configured remote splits `<name>` into
//! `<remote>/<branch>`; anything else is a bare branch name looked for on
//! every remote, which must hold it on exactly one. A remote is asked with
//! `ls-remote` before anything is fetched, so an unreachable remote is told
//! apart from one without the branch. The branch is fetched through an
//! explicit refspec, and a remote whose refspecs don't cover it (a
//! `--single-branch` clone's) gains it among its fetched branches before it
//! is tracked: git tracks only a ref some refspec maps.
//!
//! The local branch keeps the remote branch's name: `gh pr list --head`
//! and every push rely on the two matching.

use std::path::Path;

use crate::error::{PmError, Result};
use crate::git;

/// What `<name>` names, read from local state alone.
pub(super) enum Target {
    /// An existing local branch.
    Local(String),
    /// `<remote>/<branch>`, with `remote` configured.
    Explicit { remote: String, branch: String },
    /// A branch to look for on every remote.
    Bare(String),
}

impl Target {
    pub(super) fn parse(repo: &Path, name: &str) -> Result<Self> {
        if git::branch_exists(repo, name)? {
            return Ok(Self::Local(name.to_string()));
        }
        if let Some((remote, branch)) = name.split_once('/')
            && !branch.is_empty()
            && git::has_remote(repo, remote)?
        {
            return Ok(Self::Explicit {
                remote: remote.to_string(),
                branch: branch.to_string(),
            });
        }
        Ok(Self::Bare(name.to_string()))
    }

    /// The branch, local and remote alike.
    pub(super) fn branch(&self) -> &str {
        match self {
            Self::Local(b) | Self::Bare(b) | Self::Explicit { branch: b, .. } => b,
        }
    }

    /// Fetch what the target needs and decide how the local branch comes
    /// to be, writing nothing but remote-tracking refs.
    pub(super) fn resolve(&self, repo: &Path) -> Result<Source> {
        match self {
            Self::Local(_) => Ok(Source::Local),
            Self::Explicit { remote, branch } => {
                git::fetch_branch(repo, remote, branch)?;
                if git::branch_exists(repo, branch)? {
                    reconcile(repo, branch, remote)
                } else {
                    Ok(Source::Remote {
                        remote: remote.clone(),
                    })
                }
            }
            Self::Bare(branch) => {
                let remote = sole_remote_with(repo, branch)?;
                git::fetch_branch(repo, &remote, branch)?;
                Ok(Source::Remote { remote })
            }
        }
    }
}

/// How the adopted local branch comes to be.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// It exists and is used as it is.
    Local,
    /// Adopt creates it, tracking the same-named branch on `remote`;
    /// rollback deletes it.
    Remote { remote: String },
    /// It exists and `remote` was named explicitly: it moves forward to
    /// `remote`'s copy when strictly behind it, and gains that as upstream
    /// when it has none, both after the worktree-conflict check.
    Existing {
        remote: String,
        fast_forward: bool,
        set_upstream: bool,
    },
}

impl Source {
    /// The remote named or found for the branch; `None` for a local one.
    pub(super) fn remote(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote { remote } | Self::Existing { remote, .. } => Some(remote),
        }
    }

    pub(super) fn creates_branch(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    pub(super) fn update_existing(&self, repo: &Path, branch: &str) -> Result<()> {
        if let Self::Existing {
            remote,
            fast_forward,
            set_upstream,
        } = self
        {
            let remote_ref = format!("{remote}/{branch}");
            if *fast_forward {
                git::move_branch(repo, branch, &remote_ref)?;
            }
            if *set_upstream {
                git::fetch_branch_too(repo, remote, branch)?;
                git::set_upstream(repo, branch, &remote_ref)?;
            }
        }
        Ok(())
    }

    pub(super) fn create(&self, repo: &Path, branch: &str) -> Result<()> {
        if let Self::Remote { remote } = self {
            git::fetch_branch_too(repo, remote, branch)?;
            git::create_branch_tracking(repo, branch, &format!("{remote}/{branch}"))?;
        }
        Ok(())
    }
}

/// The one remote that holds `branch`. An unreachable remote is skipped
/// with a warning, and named in the error when no reachable one has it.
fn sole_remote_with(repo: &Path, branch: &str) -> Result<String> {
    let mut found = Vec::new();
    let mut unreachable = Vec::new();
    for remote in git::remote_names(repo)? {
        match git::remote_has_branch(repo, &remote, branch) {
            Ok(true) => found.push(remote),
            Ok(false) => {}
            Err(PmError::Git(said)) => unreachable.push(format!("{remote}: {said}")),
            Err(e) => return Err(e),
        }
    }
    match found.len() {
        1 => {
            for line in &unreachable {
                eprintln!("warning: could not ask remote {line}");
            }
            Ok(found.remove(0))
        }
        0 if unreachable.is_empty() => Err(PmError::BranchNotFound(branch.to_string())),
        0 => Err(PmError::Git(format!(
            "branch '{branch}' is not local, and no reachable remote has it; could not ask {}",
            unreachable.join("; ")
        ))),
        _ => Err(PmError::AmbiguousRemoteBranch {
            branch: branch.to_string(),
            candidates: found.iter().map(|r| format!("{r}/{branch}")).collect(),
        }),
    }
}

fn reconcile(repo: &Path, branch: &str, remote: &str) -> Result<Source> {
    let local_ref = format!("refs/heads/{branch}");
    let remote_ref = format!("refs/remotes/{remote}/{branch}");
    let local_in_remote = git::branch_merged_into(repo, &local_ref, &remote_ref)?;
    let remote_in_local = git::branch_merged_into(repo, &remote_ref, &local_ref)?;
    if !local_in_remote && !remote_in_local {
        return Err(PmError::BranchDiverged {
            branch: branch.to_string(),
            remote_ref: format!("{remote}/{branch}"),
        });
    }
    // Local work not yet pushed: the branch is left exactly as it is.
    if !local_in_remote {
        return Ok(Source::Local);
    }
    Ok(Source::Existing {
        fast_forward: !remote_in_local,
        set_upstream: git::tracking_branch(repo, branch)?.is_none(),
        remote: remote.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{add_remote, commit, init_bare, init_repo, run_git, stage_file};
    use tempfile::{TempDir, tempdir};

    /// A repo with a bare `origin` holding `main`.
    fn repo_with_origin() -> (TempDir, std::path::PathBuf) {
        let dir = tempdir().unwrap();
        let bare = dir.path().join("origin.git");
        init_bare(&bare).unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo).unwrap();
        add_remote(&repo, "origin", &bare.to_string_lossy()).unwrap();
        run_git(&repo, &["push", "-q", "origin", "main"]).unwrap();
        (dir, repo)
    }

    /// Put `branch` on `remote` with one commit beyond `from`, leaving no
    /// local branch or remote-tracking ref behind, as a colleague's push
    /// after this clone's last fetch would.
    fn push_remote_only(repo: &Path, remote: &str, branch: &str, from: &str) -> String {
        let sha = run_git(
            repo,
            &[
                "commit-tree",
                &format!("{from}^{{tree}}"),
                "-p",
                from,
                "-m",
                branch,
            ],
        )
        .unwrap();
        run_git(
            repo,
            &["push", "-q", remote, &format!("{sha}:refs/heads/{branch}")],
        )
        .unwrap();
        run_git(
            repo,
            &[
                "update-ref",
                "-d",
                &format!("refs/remotes/{remote}/{branch}"),
            ],
        )
        .unwrap();
        sha
    }

    /// A local `branch` one commit beyond `from`, not checked out.
    fn local_commit(repo: &Path, branch: &str, from: &str) -> String {
        run_git(repo, &["checkout", "-q", "-b", branch, from]).unwrap();
        std::fs::write(repo.join("mine.txt"), branch).unwrap();
        stage_file(repo, ".").unwrap();
        commit(repo, "local work").unwrap();
        run_git(repo, &["checkout", "-q", "main"]).unwrap();
        git::branch_commit(repo, branch).unwrap().unwrap()
    }

    /// What adopt does to the repo's branches for `name`, in its order.
    fn adopt_branch(repo: &Path, name: &str) -> Result<String> {
        let target = Target::parse(repo, name)?;
        let source = target.resolve(repo)?;
        source.update_existing(repo, target.branch())?;
        source.create(repo, target.branch())?;
        Ok(target.branch().to_string())
    }

    fn upstream(repo: &Path, branch: &str) -> Option<String> {
        git::tracking_branch(repo, branch).unwrap()
    }

    #[test]
    fn a_bare_name_only_a_remote_has_becomes_a_local_branch_tracking_it() {
        let (_dir, repo) = repo_with_origin();
        let sha = push_remote_only(&repo, "origin", "login", "main");

        assert_eq!(adopt_branch(&repo, "login").unwrap(), "login");

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(sha));
        assert_eq!(upstream(&repo, "login").as_deref(), Some("origin/login"));
    }

    #[test]
    fn an_explicit_remote_splits_off_the_first_segment() {
        let (_dir, repo) = repo_with_origin();
        push_remote_only(&repo, "origin", "foo/bar", "main");

        assert_eq!(adopt_branch(&repo, "origin/foo/bar").unwrap(), "foo/bar");

        assert_eq!(
            upstream(&repo, "foo/bar").as_deref(),
            Some("origin/foo/bar")
        );
    }

    #[test]
    fn a_single_branch_clone_still_gets_the_remote_tracking_ref() {
        let (_dir, repo) = repo_with_origin();
        run_git(
            &repo,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        )
        .unwrap();
        let sha = push_remote_only(&repo, "origin", "login", "main");

        adopt_branch(&repo, "login").unwrap();

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(sha));
        assert_eq!(upstream(&repo, "login").as_deref(), Some("origin/login"));
    }

    #[test]
    fn a_local_branch_wins_over_a_remote_reading() {
        let (_dir, repo) = repo_with_origin();
        git::create_branch(&repo, "origin/foo").unwrap();

        assert_eq!(adopt_branch(&repo, "origin/foo").unwrap(), "origin/foo");
        assert_eq!(upstream(&repo, "origin/foo"), None);
    }

    #[test]
    fn a_bare_name_on_two_remotes_is_ambiguous_and_fetches_nothing() {
        let (dir, repo) = repo_with_origin();
        let upstream_repo = dir.path().join("upstream.git");
        init_bare(&upstream_repo).unwrap();
        add_remote(&repo, "upstream", &upstream_repo.to_string_lossy()).unwrap();
        push_remote_only(&repo, "origin", "login", "main");
        push_remote_only(&repo, "upstream", "login", "main");

        let err = adopt_branch(&repo, "login").unwrap_err();

        match err {
            PmError::AmbiguousRemoteBranch { candidates, .. } => {
                assert_eq!(candidates, ["origin/login", "upstream/login"]);
            }
            other => panic!("expected ambiguity, got {other}"),
        }
        assert!(!git::ref_exists(&repo, "refs/remotes/origin/login").unwrap());
        assert!(!git::branch_exists(&repo, "login").unwrap());
    }

    #[test]
    fn a_bare_name_no_remote_has_is_not_found() {
        let (_dir, repo) = repo_with_origin();

        let err = adopt_branch(&repo, "nowhere").unwrap_err();

        assert!(matches!(err, PmError::BranchNotFound(b) if b == "nowhere"));
    }

    #[test]
    fn a_glob_in_a_bare_name_matches_no_branch_and_fetches_nothing() {
        let (_dir, repo) = repo_with_origin();
        push_remote_only(&repo, "origin", "login", "main");

        for name in ["*", "log*"] {
            let err = adopt_branch(&repo, name).unwrap_err();
            assert!(matches!(err, PmError::BranchNotFound(_)), "{name}: {err}");
        }
        assert!(!git::ref_exists(&repo, "refs/remotes/origin/login").unwrap());
    }

    #[test]
    fn an_unreachable_remote_is_skipped_when_another_has_the_branch() {
        let (dir, repo) = repo_with_origin();
        add_remote(
            &repo,
            "dead",
            &dir.path().join("gone.git").to_string_lossy(),
        )
        .unwrap();
        push_remote_only(&repo, "origin", "login", "main");

        adopt_branch(&repo, "login").unwrap();

        assert_eq!(upstream(&repo, "login").as_deref(), Some("origin/login"));
    }

    #[test]
    fn an_unreachable_remote_is_named_when_no_reachable_one_has_the_branch() {
        let (dir, repo) = repo_with_origin();
        add_remote(
            &repo,
            "dead",
            &dir.path().join("gone.git").to_string_lossy(),
        )
        .unwrap();

        let err = adopt_branch(&repo, "login").unwrap_err();

        assert!(
            matches!(&err, PmError::Git(said) if said.contains("dead")),
            "{err}"
        );
    }

    #[test]
    fn an_explicit_remote_with_a_diverged_local_branch_is_refused_untouched() {
        let (_dir, repo) = repo_with_origin();
        push_remote_only(&repo, "origin", "login", "main");
        let local = local_commit(&repo, "login", "main");

        let err = adopt_branch(&repo, "origin/login").unwrap_err();

        assert!(matches!(err, PmError::BranchDiverged { .. }), "{err}");
        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(local));
        assert_eq!(upstream(&repo, "login"), None);
    }

    #[test]
    fn an_explicit_remote_ahead_of_the_local_branch_fast_forwards_it() {
        let (_dir, repo) = repo_with_origin();
        git::create_branch(&repo, "login").unwrap();
        let sha = push_remote_only(&repo, "origin", "login", "main");

        adopt_branch(&repo, "origin/login").unwrap();

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(sha));
        assert_eq!(upstream(&repo, "login").as_deref(), Some("origin/login"));
    }

    #[test]
    fn a_fast_forward_keeps_an_upstream_the_branch_already_has() {
        let (dir, repo) = repo_with_origin();
        let fork = dir.path().join("fork.git");
        init_bare(&fork).unwrap();
        add_remote(&repo, "fork", &fork.to_string_lossy()).unwrap();
        run_git(&repo, &["push", "-q", "fork", "main:login"]).unwrap();
        run_git(&repo, &["branch", "--track", "login", "fork/login"]).unwrap();
        let sha = push_remote_only(&repo, "origin", "login", "main");

        adopt_branch(&repo, "origin/login").unwrap();

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(sha));
        assert_eq!(upstream(&repo, "login").as_deref(), Some("fork/login"));
    }

    #[test]
    fn an_explicit_remote_at_the_local_branch_gives_it_an_upstream() {
        let (_dir, repo) = repo_with_origin();
        let sha = local_commit(&repo, "login", "main");
        run_git(&repo, &["push", "-q", "origin", "login"]).unwrap();
        run_git(&repo, &["update-ref", "-d", "refs/remotes/origin/login"]).unwrap();

        adopt_branch(&repo, "origin/login").unwrap();

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(sha));
        assert_eq!(upstream(&repo, "login").as_deref(), Some("origin/login"));
    }

    #[test]
    fn an_explicit_remote_behind_the_local_branch_leaves_it_as_it_is() {
        let (_dir, repo) = repo_with_origin();
        run_git(&repo, &["push", "-q", "origin", "main:login"]).unwrap();
        let local = local_commit(&repo, "login", "main");

        adopt_branch(&repo, "origin/login").unwrap();

        assert_eq!(git::branch_commit(&repo, "login").unwrap(), Some(local));
        assert_eq!(upstream(&repo, "login"), None);
    }
}
