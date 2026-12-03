//! Diffing main's settings against a feature's, key by key through nested
//! JSON objects; arrays diff as sets.

use std::path::Path;

use super::{load_file_pairs, settings_files};
use crate::commands::feat_common::require_feature;
use crate::error::Result;
use crate::harness::Harness;
use crate::term::{Line, Role, Text};

/// Diff main's settings against a feature's settings. Empty means no
/// differences.
pub fn diff(project_root: &Path, feature_name: &str, harness: Harness) -> Result<Text> {
    let files = settings_files(harness)?;
    require_feature(project_root, feature_name)?;

    let mut text = Text::new();
    for pair in load_file_pairs(project_root, feature_name, files, harness)? {
        match (&pair.main, &pair.feature) {
            (None, None) => {}
            (Some(_), None) => {
                text.push(Role::Header.span(pair.filename));
                text.push(Role::Bad.span("  file only in main"));
            }
            (None, Some(_)) => {
                text.push(Role::Header.span(pair.filename));
                text.push(Role::Good.span("  file only in feature"));
            }
            (Some(m), Some(f)) => {
                if m != f {
                    diff_json(&mut text, pair.filename, m, f);
                }
            }
        }
    }

    Ok(text)
}

/// Produce a structured diff of two JSON strings, recursing into nested objects and arrays.
fn diff_json(text: &mut Text, filename: &str, main_str: &str, feature: &str) {
    let main_val: std::result::Result<serde_json::Value, _> = serde_json::from_str(main_str);
    let feature_val: std::result::Result<serde_json::Value, _> = serde_json::from_str(feature);

    let (Ok(m), Ok(f)) = (main_val, feature_val) else {
        text.push(Role::Header.span(filename));
        text.push(Role::Warn.span("  content differs (not valid JSON objects)"));
        return;
    };

    let mut file_lines = Vec::new();
    diff_values(&mut file_lines, &m, &f, "");

    if !file_lines.is_empty() {
        text.push(Role::Header.span(filename));
        text.extend(file_lines);
    }
}

fn removed(val: &str) -> Line {
    Role::Bad.span(format!("    - {val}")).into()
}

fn added(val: &str) -> Line {
    Role::Good.span(format!("    + {val}")).into()
}

fn key(path: &str) -> Line {
    Role::Warn.span(format!("  {path}")).into()
}

/// Recursively diff two JSON values, building indented output lines.
fn diff_values(
    lines: &mut Vec<Line>,
    main_val: &serde_json::Value,
    feature_val: &serde_json::Value,
    path: &str,
) {
    use serde_json::Value;

    if main_val == feature_val {
        return;
    }

    match (main_val, feature_val) {
        (Value::Object(m_map), Value::Object(f_map)) => {
            let mut all_keys: Vec<&String> = m_map.keys().chain(f_map.keys()).collect();
            all_keys.sort();
            all_keys.dedup();

            for k in all_keys {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match (m_map.get(k), f_map.get(k)) {
                    (Some(mv), Some(fv)) => {
                        diff_values(lines, mv, fv, &child_path);
                    }
                    (Some(mv), None) => {
                        lines.push(key(&child_path));
                        lines.push(removed(&format_value(mv)));
                        lines.push(Role::Dim.span("    (only in main)").into());
                    }
                    (None, Some(fv)) => {
                        lines.push(key(&child_path));
                        lines.push(added(&format_value(fv)));
                        lines.push(Role::Dim.span("    (only in feature)").into());
                    }
                    (None, None) => unreachable!(),
                }
            }
        }
        (Value::Array(m_arr), Value::Array(f_arr)) => {
            let only_main: Vec<_> = m_arr.iter().filter(|v| !f_arr.contains(v)).collect();
            let only_feat: Vec<_> = f_arr.iter().filter(|v| !m_arr.contains(v)).collect();

            if !only_main.is_empty() || !only_feat.is_empty() {
                lines.push(key(path));
                lines.extend(only_main.iter().map(|v| removed(&format_value(v))));
                lines.extend(only_feat.iter().map(|v| added(&format_value(v))));
            }
        }
        _ => {
            let indent = if path.is_empty() {
                ""
            } else {
                lines.push(key(path));
                "  "
            };
            lines.push(
                Role::Bad
                    .span(format!("{indent}  - {}", format_value(main_val)))
                    .into(),
            );
            lines.push(
                Role::Good
                    .span(format!("{indent}  + {}", format_value(feature_val)))
                    .into(),
            );
        }
    }
}

/// Format a JSON value for display — strings without quotes wrapping, others as JSON.
fn format_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::harness_settings::test_support::*;
    use crate::error::PmError;
    use crate::state::paths;
    use crate::term::{Output, strip_escapes};
    use crate::testing::TestServer;
    use tempfile::tempdir;

    fn diff_output(project: &Path, feature: &str) -> String {
        diff(project, feature, CC).unwrap().plain_lines().join("\n")
    }

    #[test]
    fn a_diff_is_coloured_only_for_a_terminal() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        write_json(
            &paths::main_worktree(&project).join(".claude"),
            "settings.json",
            r#"{"key":"a"}"#,
        );
        write_json(
            &project.join("login/.claude"),
            "settings.json",
            r#"{"key":"b"}"#,
        );

        let text = diff(&project, "login", CC).unwrap();
        let plain = Output::Plain.render(&text);
        let styled = Output::Styled {
            color: true,
            width: 80,
        }
        .render(&text);
        assert!(!plain.contains('\x1b'), "{plain:?}");
        assert!(styled.contains('\x1b'), "{styled:?}");
        assert_eq!(strip_escapes(&styled), plain);
    }

    #[test]
    fn diff_no_differences() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        let feat_claude = project.join("login").join(".claude");
        write_json(&main_claude, "settings.json", r#"{"same":true}"#);
        write_json(&feat_claude, "settings.json", r#"{"same":true}"#);

        let result = diff(&project, "login", CC).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn diff_detects_value_difference() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        let feat_claude = project.join("login").join(".claude");
        write_json(&main_claude, "settings.json", r#"{"key":"a"}"#);
        write_json(&feat_claude, "settings.json", r#"{"key":"b"}"#);

        let output = diff_output(&project, "login");
        assert!(output.contains("settings.json"));
        assert!(output.contains("key"));
        assert!(output.contains("- a"));
        assert!(output.contains("+ b"));
    }

    #[test]
    fn diff_detects_key_only_in_main() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        let feat_claude = project.join("login").join(".claude");
        write_json(&main_claude, "settings.json", r#"{"extra":"val"}"#);
        write_json(&feat_claude, "settings.json", r#"{}"#);

        let output = diff_output(&project, "login");
        assert!(output.contains("only in main"));
    }

    #[test]
    fn diff_detects_key_only_in_feature() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        let feat_claude = project.join("login").join(".claude");
        write_json(&main_claude, "settings.json", r#"{}"#);
        write_json(&feat_claude, "settings.json", r#"{"new_perm":true}"#);

        let output = diff_output(&project, "login");
        assert!(output.contains("only in feature"));
    }

    #[test]
    fn diff_file_only_in_main() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        write_json(&main_claude, "settings.json", r#"{"x":1}"#);

        let output = diff_output(&project, "login");
        assert!(output.contains("only in main"));
    }

    #[test]
    fn diff_file_only_in_feature() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let feat_claude = project.join("login").join(".claude");
        write_json(&feat_claude, "settings.json", r#"{"x":1}"#);

        let output = diff_output(&project, "login");
        assert!(output.contains("only in feature"));
    }

    #[test]
    fn diff_both_files_missing_no_output() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let result = diff(&project, "login", CC).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn diff_fails_for_nonexistent_feature() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_no_tmux(dir.path());

        let result = diff(&project, "nonexistent", CC);
        assert!(matches!(result.unwrap_err(), PmError::FeatureNotFound(_)));
    }

    #[test]
    fn diff_ignores_settings_local_json() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");

        let main_claude = paths::main_worktree(&project).join(".claude");
        let feat_claude = project.join("login").join(".claude");
        write_json(&main_claude, "settings.json", r#"{"same":true}"#);
        write_json(&feat_claude, "settings.json", r#"{"same":true}"#);
        write_json(&main_claude, "settings.local.json", r#"{"env":"prod"}"#);
        write_json(&feat_claude, "settings.local.json", r#"{"env":"dev"}"#);

        assert!(diff(&project, "login", CC).unwrap().is_empty());
    }
}
