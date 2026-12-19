//! `pm agent definitions`: the definitions a spawn can launch, as
//! [`list_definitions`] finds them.

use std::path::Path;

use crate::error::Result;
use crate::state::workflow::list_definitions;
use crate::term::{Line, Role, Span, Text};

/// One row per definition the project at `project_root` and the global
/// store under `home` hold, each with its description.
pub fn definitions(project_root: &Path, home: Option<&Path>) -> Result<Text> {
    let listed = list_definitions(project_root, home)?;
    let width = listed.iter().map(|d| d.name.len()).max().unwrap_or(0);
    Ok(listed
        .into_iter()
        .map(|d| {
            let mut line = vec![Span::plain("  ")];
            match d.description {
                Some(description) => {
                    line.push(Role::Name.span(format!("{:<width$}", d.name)));
                    line.push(Span::plain(format!("  — {description}")));
                }
                None => line.push(Role::Name.span(d.name)),
            }
            Line::from(line)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::paths;
    use tempfile::tempdir;

    #[test]
    fn each_definition_is_a_row_with_its_description_in_one_column() {
        let project = tempdir().unwrap();
        let home = tempdir().unwrap();
        let ours = paths::main_worktree(project.path()).join(".agents/agents");
        let global = home.path().join(".agents/agents");
        for dir in [&ours, &global] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(ours.join("bare.md"), "no front matter\n").unwrap();
        std::fs::write(
            global.join("frontend-dev.md"),
            "---\ndescription: Builds the UI\n---\n",
        )
        .unwrap();

        let rows = definitions(project.path(), Some(home.path()))
            .unwrap()
            .plain_lines();

        assert_eq!(
            rows,
            [
                "  plain         — no definition: a vanilla session",
                "  bare",
                "  frontend-dev  — Builds the UI",
            ]
        );
    }
}
