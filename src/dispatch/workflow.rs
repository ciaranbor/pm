use pm::commands;
use pm::error::Result;

use pm::state::paths;

use super::scope::{optional_project_root, project_root, resolve_scope_with_flag};
use crate::cli::WorkflowCommands;

pub(super) fn run(cmd: WorkflowCommands) -> Result<()> {
    match cmd {
        WorkflowCommands::Show { scope, target } => {
            let project_root =
                project_root(&paths::global_projects_dir()?, target.project.as_deref())?;
            let scope = resolve_scope_with_flag(&project_root, scope)?;
            match commands::workflow::show(&project_root, &scope)? {
                Some(body) => {
                    // Use print! (not println!) to avoid adding a
                    // trailing blank line — workflow.md already
                    // ends in a newline.
                    print!("{body}");
                    if !body.ends_with('\n') {
                        println!();
                    }
                }
                None => {
                    println!("No workflow active for this feature.");
                }
            }
            Ok(())
        }
        WorkflowCommands::List => {
            let project_root = optional_project_root()?;
            let out = commands::workflow::list_rows(project_root.as_deref())?;
            // Print rows to stdout (the normal listing).
            if out.rows.is_empty() {
                println!("No workflows installed. Run `pm update` to install bundled workflows.");
            } else {
                for line in &out.rows {
                    println!("{line}");
                }
            }
            // Print warnings to stderr so they don't pollute pipe
            // consumers but still surface broken workflows.
            for w in &out.warnings {
                eprintln!("{w}");
            }
            Ok(())
        }
    }
}
