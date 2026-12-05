use std::path::PathBuf;

use pm::commands;
use pm::error::{PmError, Result};
use pm::state::paths;

use super::scope::project_root;
use crate::cli::{StateCommands, StateTier};

/// The project root `tier` names, or `None` for the global registry.
fn project(tier: StateTier) -> Result<Option<PathBuf>> {
    if tier.global {
        return Ok(None);
    }
    project_root(&paths::global_projects_dir()?, tier.project.as_deref()).map(Some)
}

pub(super) fn run(cmd: StateCommands) -> Result<()> {
    let msg = match cmd {
        StateCommands::Init { tier, remote } => match project(tier)? {
            None => commands::state_cmd::global_init_with_remote(remote.as_deref())?,
            Some(root) => commands::state_cmd::init_with_remote(&root, remote.as_deref())?,
        },
        StateCommands::Remote { url, tier } => match project(tier)? {
            None => {
                let u = url.ok_or_else(|| {
                    PmError::Git(
                        "--global requires a URL (interactive mode not supported for global registry)".to_string(),
                    )
                })?;
                commands::state_cmd::global_remote(&u)?
            }
            Some(root) => commands::state_cmd::remote(&root, url.as_deref())?,
        },
        StateCommands::Push { tier } => match project(tier)? {
            None => commands::state_cmd::global_push()?,
            Some(root) => commands::state_cmd::push(&root)?,
        },
        StateCommands::Pull { tier } => match project(tier)? {
            None => commands::state_cmd::global_pull()?,
            Some(root) => commands::state_cmd::pull(&root)?,
        },
        StateCommands::Status { tier } => match project(tier)? {
            None => commands::state_cmd::global_status()?,
            Some(root) => commands::state_cmd::status(&root)?,
        },
        StateCommands::Backfill => {
            for msg in commands::state_cmd::backfill()? {
                println!("{msg}");
            }
            return Ok(());
        }
    };
    println!("{msg}");
    Ok(())
}
