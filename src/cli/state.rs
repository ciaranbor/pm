use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum StateCommands {
    /// Initialise git repo in .pm/ (or ~/.config/pm/ with --global) for state backup and sync
    Init {
        #[command(flatten)]
        tier: StateTier,
        /// Set remote URL and pull after initialising (combines init + remote + pull)
        #[arg(long)]
        remote: Option<String>,
    },
    /// Set the git remote for the state repo (interactive if no URL given)
    Remote {
        /// Remote URL (e.g. a bare git repo or GitHub URL). Omit for interactive setup.
        url: Option<String>,
        #[command(flatten)]
        tier: StateTier,
    },
    /// Auto-commit and push state to the remote
    Push {
        #[command(flatten)]
        tier: StateTier,
    },
    /// Pull state from the remote
    Pull {
        #[command(flatten)]
        tier: StateTier,
    },
    /// Show git status of the state repo
    Status {
        #[command(flatten)]
        tier: StateTier,
    },
    /// Backfill repo_url and state_remote in global registry from existing projects
    Backfill,
}

/// Which state repo a `pm state` command acts on.
#[derive(Args)]
pub struct StateTier {
    /// Operate on the global registry (~/.config/pm/) instead of the project .pm/
    #[arg(long)]
    pub global: bool,
    /// Project name (defaults to current project from CWD)
    #[arg(long, conflicts_with = "global")]
    pub project: Option<String>,
}
