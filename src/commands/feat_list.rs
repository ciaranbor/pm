use std::path::Path;

use unicode_width::UnicodeWidthStr;

use crate::error::Result;
use crate::state::feature::{FeatureState, FeatureStatus, Progress};
use crate::state::paths;
use crate::state::project::ProjectEntry;
use crate::term::{self, Role, Span, Text};

/// The PR-derived lifecycle status as a listing token, omitted while it is
/// the unremarkable `wip`.
pub(crate) fn lifecycle_token(status: FeatureStatus) -> Option<String> {
    (status != FeatureStatus::Wip).then(|| format!("lifecycle:{status}"))
}

/// List all features for the project at the given root.
pub fn feat_list(project_root: &Path) -> Result<Text> {
    let features_dir = paths::features_dir(project_root);
    let features = FeatureState::list(&features_dir)?;

    let rows = features
        .iter()
        .map(|(name, state)| {
            let mut tokens = Vec::new();
            let mut token = |span: Span| {
                if !tokens.is_empty() {
                    tokens.push(Span::plain("  "));
                }
                tokens.push(span);
            };
            if let Some(lifecycle) = lifecycle_token(state.status) {
                let role = match state.status {
                    FeatureStatus::Approved | FeatureStatus::Merged => Role::Good,
                    _ => Role::Plain,
                };
                token(role.span(lifecycle));
            }
            if !state.branch.is_empty() && state.branch != *name {
                token(Role::Dim.span(format!("branch:{}", state.branch)));
            }
            if !state.base.is_empty() {
                token(Role::Dim.span(format!("base:{}", state.base)));
            }
            if !state.pr.is_empty() {
                token(Role::Dim.span(format!("pr:{}", state.pr)));
            }
            let progress = match state.team.progress {
                Progress::Blocked => Role::Bad,
                Progress::Ready => Role::Good,
                Progress::Wip => Role::Dim,
            };
            // The name column is at least 4 columns wide.
            let pad = " ".repeat(4usize.saturating_sub(name.width()));
            vec![
                vec![Role::Name.span(name), Span::plain(pad)],
                vec![progress.span(state.team.progress.to_string())],
                tokens,
            ]
        })
        .collect();

    Ok(term::columns(rows).into_iter().collect())
}

/// [`feat_list`] for every registered project on this machine, each
/// project's rows under a header. A project whose state can't be read gets a
/// one-line note instead, so one broken entry doesn't hide the rest.
pub fn feat_list_all(projects_dir: &Path) -> Result<Text> {
    let mut text = Text::new();
    for (name, entry) in ProjectEntry::list(projects_dir)? {
        if !entry.presence().is_here() {
            continue;
        }
        let root = entry.root_path();
        let listed = if paths::pm_dir(&root).is_dir() {
            feat_list(&root).map_err(|e| e.to_string())
        } else {
            Err(format!("no pm project at {}", root.display()))
        };
        let header = Role::Name.span(&name);
        match listed {
            Ok(rows) if rows.is_empty() => {
                text.push(vec![header, Span::plain(": no features")]);
            }
            Ok(rows) => {
                text.push(vec![header, Span::plain(":")]);
                text.extend(rows.into_iter().map(|r| r.indent("  ")));
            }
            Err(e) => text.push(vec![
                header,
                Span::plain(": "),
                Role::Warn.span(format!("skipped ({e})")),
            ]),
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{feat_new, init};
    use crate::testing::{TestServer, feature_state};
    use tempfile::tempdir;

    #[test]
    fn feat_list_with_no_features_returns_empty() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());

        let lines = feat_list(&project_path).unwrap().plain_lines();
        assert!(lines.is_empty());
    }

    #[test]
    fn feat_list_shows_annotations_for_enriched_fields() {
        use crate::state::feature::{FeatureState, FeatureStatus};

        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project(dir.path());

        // Create a feature with non-default branch, base, and pr
        let features_dir = paths::features_dir(&project_path);
        let state = FeatureState {
            status: FeatureStatus::Review,
            team: crate::state::scope::TeamStatus {
                progress: crate::state::feature::Progress::Blocked,
                ..Default::default()
            },
            worktree: "login".to_string(),
            base: "develop".to_string(),
            pr: "https://github.com/org/repo/pull/42".to_string(),
            ..feature_state("feature/login-v2")
        };
        state.save(&features_dir, "login").unwrap();

        let lines = feat_list(&project_path).unwrap().plain_lines();
        assert_eq!(lines.len(), 1);
        let columns: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(columns[..3], ["login", "blocked", "lifecycle:review"]);
        assert!(lines[0].contains("branch:feature/login-v2"));
        assert!(lines[0].contains("base:develop"));
        assert!(lines[0].contains("pr:https://github.com/org/repo/pull/42"));
    }

    #[test]
    fn feat_list_omits_branch_when_same_as_name() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, _, _) = server.setup_project_with_feature(dir.path(), "alpha");

        let lines = feat_list(&project_path).unwrap().plain_lines();
        assert!(!lines[0].contains("branch:"));
    }

    #[test]
    fn feat_list_shows_all_features_with_status() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project_path, projects_dir, _) =
            server.setup_project_with_feature(dir.path(), "alpha");
        feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
            &project_path,
            &projects_dir,
            "beta",
            server.name(),
        ))
        .unwrap();

        let lines = feat_list(&project_path).unwrap().plain_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "alpha  wip  base:main");
        assert_eq!(lines[1], "beta   wip  base:main");
    }

    #[test]
    fn feat_list_all_groups_features_by_project_and_leaves_out_those_not_here() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let projects_dir = dir.path().join("registry");
        let mut roots = Vec::new();
        for (project, feature) in [("alpha", "login"), ("beta", "search")] {
            let root = dir.path().join(server.scope(project));
            init::init(&root, &projects_dir, None, server.name()).unwrap();
            feat_new::feat_new(&feat_new::FeatNewParams::with_defaults(
                &root,
                &projects_dir,
                feature,
                server.name(),
            ))
            .unwrap();
            roots.push(root);
        }
        let gone = dir.path().join(server.scope("gone"));
        init::init(&gone, &projects_dir, None, server.name()).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        let husk = dir.path().join(server.scope("husk"));
        init::init(&husk, &projects_dir, None, server.name()).unwrap();
        std::fs::remove_dir_all(paths::main_worktree(&husk)).unwrap();
        let stateless = dir.path().join(server.scope("stateless"));
        init::init(&stateless, &projects_dir, None, server.name()).unwrap();
        std::fs::remove_dir_all(paths::pm_dir(&stateless)).unwrap();

        let lines = feat_list_all(&projects_dir).unwrap().plain_lines();

        assert_eq!(
            lines,
            vec![
                format!("{}:", server.scope("alpha")),
                "  login  wip  base:main".to_string(),
                format!("{}:", server.scope("beta")),
                "  search  wip  base:main".to_string(),
                format!(
                    "{}: skipped (no pm project at {})",
                    server.scope("stateless"),
                    stateless.display()
                ),
            ]
        );
    }
}
