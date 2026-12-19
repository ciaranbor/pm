use clap::{ArgGroup, Subcommand};
use std::path::PathBuf;

use super::{ProjectFlag, WaitFlag};

#[derive(Subcommand)]
pub enum FeatCommands {
    /// Create a new feature (branch + worktree + tmux session)
    New {
        /// Branch name (slashes are sanitized to dashes for the feature name).
        /// A `[project] branch_prefix` is prepended unless the name already
        /// starts with it, and is left out of the feature name
        name: String,
        /// Override the derived feature name
        #[arg(long)]
        feature_name: Option<String>,
        /// Initial context (literal text, path to a file, or `-` to read the
        /// body from stdin, e.g. `--context - <<'EOF' … EOF`)
        #[arg(long)]
        context: Option<String>,
        /// Base branch to stack on (defaults to current branch from CWD)
        #[arg(long)]
        base: Option<String>,
        /// Base on the main branch, starting from its copy on the remote,
        /// fetched now (the default when the `fresh_base` config is set and
        /// the base is the main branch)
        #[arg(long, conflicts_with_all = ["base", "no_fresh"])]
        fresh: bool,
        /// Start from the local base even when `fresh_base` is set
        #[arg(long)]
        no_fresh: bool,
        /// Workflow name (defaults to 'solo' when --context is given).
        /// Run `pm workflow list` for installed workflows.
        #[arg(long)]
        workflow: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Adopt an existing branch as a feature (worktree + tmux session)
    ///
    /// A branch that exists only on a remote is fetched and adopted as a
    /// local branch of the same name tracking it. In a `[github] ship`
    /// project, the branch's open PR is recorded, and the PR's base becomes
    /// the feature's base when it is a local branch.
    Adopt {
        /// Branch to adopt: a local branch, else `<remote>/<branch>` when the
        /// first segment names a remote (pass `origin/feature/x` when `feature`
        /// is also a remote), else a branch looked for on every remote, which
        /// must have it on exactly one. The feature name leaves out the remote
        /// and the project's `branch_prefix`, with slashes turned into dashes
        name: String,
        /// Override the derived feature name
        #[arg(long)]
        feature_name: Option<String>,
        /// Initial context (literal text, path to a file, or `-` to read the
        /// body from stdin, e.g. `--context - <<'EOF' … EOF`)
        #[arg(long)]
        context: Option<String>,
        /// Migrate harness sessions from this old path
        #[arg(long)]
        from: Option<PathBuf>,
        /// Workflow name (defaults to 'solo' when --context is given).
        /// Run `pm workflow list` for installed workflows.
        #[arg(long)]
        workflow: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// List all features with their status, lifecycle, branch, base and PR
    List {
        /// List the features of every registered project
        #[arg(long, conflicts_with = "project")]
        all: bool,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Show detailed info for a feature
    Info {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Delete a feature (with safety checks). Its busy agents are waited
    /// for first; if any stay busy, nothing is deleted
    Delete {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        /// Skip safety checks and the wait for busy agents
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        wait: WaitFlag,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Merge a feature branch into the base branch; a feature with a PR
    /// merges it on GitHub, by `[github] merge_method`. Without --keep, its
    /// busy agents are waited for first; if any stay busy, nothing is merged
    Merge {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        /// Keep the feature after merge (preserve session, worktree, branch, and state); a later
        /// merge takes any commits made since
        #[arg(long)]
        keep: bool,
        #[command(flatten)]
        wait: WaitFlag,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// GitHub PR management
    #[command(subcommand)]
    Pr(PrCommands),
    /// Set where the scope's work stands: wip, blocked (waiting on the
    /// user), or, for a feature only, ready (done; notifies the
    /// orchestrator, needs a summary, and with `[github] ship` a PR whose
    /// checks pass). Works in main too, which is never ready. Without a
    /// status, show what needs attention: this feature, or main and every
    /// feature, most urgent first, when run from main or with --all
    Status {
        /// wip, blocked or ready; omit to view. Alone, a value that is not
        /// a status is taken as the scope name to view (`main` included)
        status: Option<String>,
        /// Feature name, or `main` (detected from CWD if omitted)
        name: Option<String>,
        /// What the user is to answer (only with `blocked`)
        #[arg(short = 'm', long)]
        reason: Option<String>,
        /// View every feature of every registered project
        #[arg(long, conflicts_with_all = ["status", "name", "reason", "project"])]
        all: bool,
        /// View as JSON (the attention snapshot; see docs/remote-api.md)
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// The feature's summary for the orchestrator (kept in pm state, not the branch)
    #[command(subcommand)]
    Summary(SummaryCommands),
    /// Check out a PR for review (fetch branch + worktree + tmux session)
    Review {
        /// PR number or GitHub PR URL
        pr: String,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Sync feature statuses with their linked GitHub PRs; in a `[github] ship` project, poll every watched feature's PR now
    Sync {
        /// Feature name (syncs just this feature). Detected from CWD if omitted. If not in a feature worktree, syncs all features. A `[github] ship` project's poll covers every feature it watches regardless.
        name: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
}

#[derive(Subcommand)]
pub enum SummaryCommands {
    /// Print the summary file's path, to edit like any other file
    Path {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Print the feature's summary
    Show {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
}

#[derive(Subcommand)]
pub enum PrCommands {
    /// Create or link a GitHub PR for a feature
    Create {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        /// Create a non-draft (ready) PR instead of draft; an existing
        /// draft PR is marked ready
        #[arg(long)]
        ready: bool,
        /// PR body (literal text, path to a file, or `-` to read from stdin;
        /// overrides template)
        #[arg(long)]
        body: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Edit an existing PR's title and/or description
    #[command(group(ArgGroup::new("edit_fields").required(true).multiple(true).args(["title", "body"])))]
    Edit {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        /// New PR title
        #[arg(long)]
        title: Option<String>,
        /// New PR body (literal text, path to a file, or `-` to read from stdin)
        #[arg(long)]
        body: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// Mark a feature's draft PR as ready for review
    Ready {
        /// Feature name (detected from CWD if omitted)
        name: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
}
