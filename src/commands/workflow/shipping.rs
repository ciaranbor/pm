//! The `## Shipping to GitHub` section `pm workflow show` appends where
//! `commands::ship_gate::applies`, which also enforces it. The project's
//! `[github]` commit conventions reach agents only here, never through a
//! definition or the baseline.

use crate::state::project::GithubConfig;

/// The section for a project with `github`'s settings.
pub(super) fn guidance(github: &GithubConfig) -> String {
    let signoff = github.signoff == Some(true);
    let messages = match &github.commit_style {
        Some(style) => format!(
            "messages in this style, which also governs the PR title and wins\n   \
             over a contributing guide's: {}. The first commit's subject\n   \
             becomes the PR title.",
            style.trim_end_matches('.')
        ),
        None => "imperative messages; the first\n   \
                 commit's subject becomes the PR title."
            .to_string(),
    };
    let (sign, merge, ready_signoff) = if signoff {
        (
            " Sign off every commit\n   (`git commit -s`).",
            "merge the base in with\n   `git merge --signoff origin/<base>`",
            ", the feature's own\ncommits are signed off,",
        )
    } else {
        ("", "merge `origin/<base>` into the\n   branch", "")
    };
    format!(
        "\
## Shipping to GitHub

This project ships each feature as a GitHub pull request. These steps are
the summary owner's, and are the instruction to use git for them. A feature
with nothing to ship, such as research alone, skips them. If the repo has a
contributing guide (`CONTRIBUTING.md` at its root, in `.github/` or in
`docs/`), follow its rules for commits and PRs.

Once the team's review loop has approved the work:

1. Commit it on the feature branch with {messages}{sign} Never commit to or
   push the base branch, never force-push, and never merge the PR.
2. Write the PR description to a file outside the worktree: the repo's
   `.github/pull_request_template.md` filled in if it has one, else a short
   description for the PR's reviewers. It is not the pm summary, and
   nothing about pm belongs in it.
3. Run `pm feat pr create --ready --body <file>`. It pushes the branch and
   opens the PR.
4. Wait for CI with `gh pr checks --watch`. On a failure, read
   `gh run view --log-failed`, fix it, send a non-trivial fix back through
   the review loop, commit, `git push`, and wait again.
5. If the PR conflicts with its base, {merge}, resolve the conflicts,
   commit, `git push`, and wait for CI again.

`pm feat status ready` refuses until the PR is out of draft, holds the
branch's latest commit{ready_signoff} and all its checks pass. pm watches the open PR afterwards and
messages the summary owner when its checks fail or it conflicts; take the
feature back to `pm feat status wip` while fixing it.
"
    )
}
