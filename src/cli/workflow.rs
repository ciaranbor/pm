use clap::Subcommand;

use super::ProjectFlag;

#[derive(Subcommand)]
pub enum WorkflowCommands {
    /// Print the active workflow's routing prose (workflow.md)
    Show {
        /// Target scope (feature name or "main"; defaults to current scope)
        #[arg(long)]
        scope: Option<String>,
        #[command(flatten)]
        target: ProjectFlag,
    },
    /// List installed workflows (project tier first, then global) with
    /// their descriptions
    List,
}
