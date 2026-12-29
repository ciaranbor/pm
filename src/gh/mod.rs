//! Every `gh` call pm makes, through one runner, which tests replace with
//! the `fake` module so they run offline.

use std::path::Path;
use std::process::Command;

use crate::error::{PmError, Result};
use serde::Deserialize;

mod checks;
mod merge;
mod poll;
pub use checks::{Outcome, PrChecks, pr_checks};
pub use merge::{
    MergeMethod, PrMergeState, RepoMergeSettings, merge_pr, pr_merge_state, repo_merge_settings,
};
pub use poll::{Mergeable, OpenPr, open_prs, pr_state};

#[cfg(test)]
pub(crate) mod fake;

fn run_gh(repo_dir: &Path, args: &[&str]) -> Result<String> {
    #[cfg(test)]
    if let Some(reply) = fake::reply(args) {
        return reply;
    }
    let output = Command::new("gh")
        .args(args)
        .current_dir(repo_dir)
        .output()?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(PmError::Gh(stderr))
    }
}

/// [`run_gh`], stopping a call that has not answered within `limit`.
fn run_gh_within(repo_dir: &Path, args: &[&str], limit: std::time::Duration) -> Result<String> {
    #[cfg(test)]
    if let Some(reply) = fake::reply(args) {
        return reply;
    }
    let output = crate::bounded::run(Command::new("gh").args(args).current_dir(repo_dir), limit)
        .map_err(|failure| PmError::Gh(failure.describe(&format!("`gh {}`", args.join(" ")))))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(PmError::Gh(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

/// Basic PR reference.
#[derive(Debug, Clone)]
pub struct PrRef {
    pub number: String,
    pub url: String,
    pub is_draft: bool,
    pub base: String,
}

/// The open PR whose head is `branch`, if one exists. With `owner`, only a
/// PR from that account's repository counts: forks often share branch names.
pub fn existing_pr(repo_dir: &Path, branch: &str, owner: Option<&str>) -> Result<Option<PrRef>> {
    let output = run_gh(
        repo_dir,
        &[
            "pr",
            "list",
            "--head",
            branch,
            "--json",
            "number,url,isDraft,baseRefName,headRepositoryOwner",
            "--limit",
            "100",
        ],
    )?;
    if output.is_empty() {
        return Ok(None);
    }
    let parsed: Vec<serde_json::Value> =
        serde_json::from_str(&output).map_err(|e| PmError::Gh(format!("parse PR list: {e}")))?;
    let found = parsed.iter().find(|pr| {
        owner.is_none_or(|owner| {
            pr["headRepositoryOwner"]["login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(owner))
        })
    });
    match found {
        Some(pr) => {
            let number = pr["number"]
                .as_u64()
                .map(|n| n.to_string())
                .ok_or_else(|| PmError::Gh("PR list missing 'number' field".to_string()))?;
            let url = pr["url"].as_str().unwrap_or("").to_string();
            let is_draft = pr["isDraft"].as_bool().unwrap_or(false);
            let base = pr["baseRefName"].as_str().unwrap_or("").to_string();
            Ok(Some(PrRef {
                number,
                url,
                is_draft,
                base,
            }))
        }
        None => Ok(None),
    }
}

/// Result of creating a PR: the full URL and the extracted PR number.
#[derive(Debug, Clone)]
pub struct CreatePrResult {
    pub url: String,
    pub number: String,
}

/// Create a PR for the given branch, `owner:branch` when `owner` is given
/// so a branch pushed to a fork is found there. Returns the PR URL and number.
/// Uses `--fill-first` to auto-populate the title from the first commit
/// without dumping all commit messages into the body.
/// If `draft` is true, creates a draft PR.
/// If `body` is Some, uses it as the PR body.
pub fn create_pr(
    repo_dir: &Path,
    branch: &str,
    owner: Option<&str>,
    draft: bool,
    body: Option<&str>,
    base: &str,
) -> Result<CreatePrResult> {
    let head = match owner {
        Some(owner) => format!("{owner}:{branch}"),
        None => branch.to_string(),
    };
    let mut args = vec![
        "pr",
        "create",
        "--fill-first",
        "--head",
        &head,
        "--base",
        base,
    ];
    if draft {
        args.push("--draft");
    }
    if let Some(body) = body {
        args.push("--body");
        args.push(body);
    }
    let url = run_gh(repo_dir, &args)?;
    // gh pr create returns the URL; extract the number from the end
    let number = pr_number_from_url(&url);
    Ok(CreatePrResult { url, number })
}

/// PR status info returned by a single `gh pr view` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    /// "OPEN", "MERGED", or "CLOSED"
    pub state: String,
    /// Whether the PR is a draft (only meaningful when state is "OPEN")
    pub is_draft: bool,
    /// Review decision: "APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED", or empty
    pub review_decision: String,
}

/// Raw JSON shape returned by `gh pr view --json state,isDraft,reviewDecision`.
#[derive(Deserialize)]
struct PrInfoJson {
    state: String,
    #[serde(rename = "isDraft")]
    is_draft: bool,
    #[serde(rename = "reviewDecision", default)]
    review_decision: String,
}

/// Get the state and draft status of a PR in a single gh call.
pub fn pr_info(repo_dir: &Path, pr_number: &str) -> Result<PrInfo> {
    let output = run_gh(
        repo_dir,
        &[
            "pr",
            "view",
            pr_number,
            "--json",
            "state,isDraft,reviewDecision",
        ],
    )?;
    let parsed: PrInfoJson =
        serde_json::from_str(&output).map_err(|e| PmError::Gh(format!("parse PR info: {e}")))?;
    Ok(PrInfo {
        state: parsed.state.to_uppercase(),
        is_draft: parsed.is_draft,
        review_decision: parsed.review_decision.to_uppercase(),
    })
}

/// Mark an existing PR as ready for review.
pub fn mark_pr_ready(repo_dir: &Path, pr: &str) -> Result<()> {
    run_gh(repo_dir, &["pr", "ready", pr])?;
    Ok(())
}

/// Edit a PR's title and/or body. At least one must be Some.
pub fn edit_pr(
    repo_dir: &Path,
    pr_number: &str,
    title: Option<&str>,
    body: Option<&str>,
) -> Result<()> {
    debug_assert!(
        title.is_some() || body.is_some(),
        "edit_pr called with neither title nor body"
    );
    let mut args = vec!["pr", "edit", pr_number];
    if let Some(t) = title {
        args.push("--title");
        args.push(t);
    }
    if let Some(b) = body {
        args.push("--body");
        args.push(b);
    }
    run_gh(repo_dir, &args)?;
    Ok(())
}

/// PR details returned by `gh pr view`.
#[derive(Debug, Clone)]
pub struct PrDetails {
    pub number: String,
    pub title: String,
    pub body: String,
    pub url: String,
    pub head_ref: String,
}

/// Fetch full details for a PR by number or URL.
pub fn pr_details(repo_dir: &Path, pr: &str) -> Result<PrDetails> {
    let output = run_gh(
        repo_dir,
        &[
            "pr",
            "view",
            pr,
            "--json",
            "number,title,body,url,headRefName",
        ],
    )?;
    let parsed: serde_json::Value =
        serde_json::from_str(&output).map_err(|e| PmError::Gh(format!("parse PR JSON: {e}")))?;
    let number = parsed["number"]
        .as_u64()
        .map(|n| n.to_string())
        .ok_or_else(|| PmError::Gh("PR response missing 'number' field".to_string()))?;
    let head_ref = parsed["headRefName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PmError::Gh("PR response missing 'headRefName' field".to_string()))?
        .to_string();
    Ok(PrDetails {
        number,
        title: parsed["title"].as_str().unwrap_or("").to_string(),
        body: parsed["body"].as_str().unwrap_or("").to_string(),
        url: parsed["url"].as_str().unwrap_or("").to_string(),
        head_ref,
    })
}

/// Create a private GitHub repo and return its SSH URL.
/// `name` is the repo name (e.g. "myproject-pm-state").
pub fn create_private_repo(name: &str) -> Result<String> {
    let output = Command::new("gh")
        .args(["repo", "create", name, "--private", "--confirm"])
        .output()?;

    if output.status.success() {
        // gh repo create prints an HTTPS URL to stdout, but we need the SSH
        // URL because many setups only have SSH auth configured. Query the
        // repo we just created for its sshUrl.
        let ssh_output = Command::new("gh")
            .args(["repo", "view", name, "--json", "sshUrl", "--jq", ".sshUrl"])
            .output()?;
        if ssh_output.status.success() {
            let ssh_url = String::from_utf8_lossy(&ssh_output.stdout)
                .trim()
                .to_string();
            if !ssh_url.is_empty() {
                return Ok(ssh_url);
            }
        }
        // Fallback: construct SSH URL from username
        let whoami = Command::new("gh")
            .args(["api", "user", "--jq", ".login"])
            .output()?;
        if whoami.status.success() {
            let login = String::from_utf8_lossy(&whoami.stdout).trim().to_string();
            Ok(format!("git@github.com:{login}/{name}.git"))
        } else {
            Err(PmError::Gh(
                "could not determine GitHub username".to_string(),
            ))
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(PmError::Gh(stderr))
    }
}

/// Check if `gh` CLI is available and authenticated.
pub fn is_available() -> bool {
    Command::new("gh")
        .args(["auth", "status"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Extract the PR number from a gh PR URL (the last path segment).
fn pr_number_from_url(url: &str) -> String {
    url.rsplit('/').next().unwrap_or(url).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr_number_from_url_extracts_trailing_number() {
        assert_eq!(
            pr_number_from_url("https://github.com/owner/repo/pull/42"),
            "42"
        );
    }

    #[test]
    fn pr_number_from_url_handles_bare_number() {
        assert_eq!(pr_number_from_url("99"), "99");
    }

    #[test]
    fn pr_number_from_url_handles_trailing_slash() {
        // Shouldn't happen in practice, but verify no panic
        assert_eq!(
            pr_number_from_url("https://github.com/owner/repo/pull/7/"),
            ""
        );
    }

    #[test]
    fn pr_info_json_parses_open_non_draft() {
        let json = r#"{"state":"OPEN","isDraft":false}"#;
        let parsed: PrInfoJson = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.state, "OPEN");
        assert!(!parsed.is_draft);
        assert_eq!(parsed.review_decision, "");
    }

    #[test]
    fn pr_info_json_parses_open_draft() {
        let json = r#"{"state":"OPEN","isDraft":true}"#;
        let parsed: PrInfoJson = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.state, "OPEN");
        assert!(parsed.is_draft);
    }

    #[test]
    fn pr_info_json_parses_merged() {
        let json = r#"{"state":"MERGED","isDraft":false}"#;
        let parsed: PrInfoJson = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.state, "MERGED");
        assert!(!parsed.is_draft);
    }

    #[test]
    fn pr_info_json_parses_review_decision() {
        let json = r#"{"state":"OPEN","isDraft":false,"reviewDecision":"APPROVED"}"#;
        let parsed: PrInfoJson = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.state, "OPEN");
        assert!(!parsed.is_draft);
        assert_eq!(parsed.review_decision, "APPROVED");
    }

    #[test]
    fn pr_info_json_defaults_missing_review_decision() {
        let json = r#"{"state":"OPEN","isDraft":false}"#;
        let parsed: PrInfoJson = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.review_decision, "");
    }
}
