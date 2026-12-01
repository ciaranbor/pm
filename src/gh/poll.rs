//! What the PR poller ([`pr_poll`](crate::commands::pr_poll)) asks GitHub:
//! every open PR of the repo in one call, and the state of a PR that has
//! left that list. Each call is stopped at [`LIMIT`], so a hung `gh` never
//! holds the poll.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::checks::{Outcome, name, outcome};
use super::run_gh_within;
use crate::error::{PmError, Result};

const LIMIT: Duration = Duration::from_secs(30);

/// The most open PRs one poll reads.
const MAX_OPEN: &str = "200";

/// Whether GitHub can merge a PR into its base. GitHub computes it lazily,
/// so a PR can read `Unknown` for a while after a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

/// An open PR, as one poll sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPr {
    pub number: String,
    pub head_oid: String,
    pub is_draft: bool,
    /// "APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED", or empty.
    pub review_decision: String,
    pub mergeable: Mergeable,
    /// The checks failing on the head, in rollup order.
    pub failing: Vec<String>,
    /// The checks still running or waiting on the head, in rollup order.
    pub pending: Vec<String>,
    /// How many checks the head has, whatever their outcome.
    pub checks: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenPrJson {
    number: u64,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default)]
    status_check_rollup: Option<Vec<Value>>,
}

/// Every open PR of the repo at `repo_dir`.
pub fn open_prs(repo_dir: &Path) -> Result<Vec<OpenPr>> {
    let output = run_gh_within(
        repo_dir,
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            MAX_OPEN,
            "--json",
            "number,headRefOid,isDraft,reviewDecision,mergeable,statusCheckRollup",
        ],
        LIMIT,
    )?;
    let parsed: Vec<OpenPrJson> =
        serde_json::from_str(&output).map_err(|e| PmError::Gh(format!("parse PR list: {e}")))?;
    Ok(parsed
        .into_iter()
        .map(|pr| {
            let rollup = pr.status_check_rollup.unwrap_or_default();
            let named = |want: Outcome| -> Vec<String> {
                rollup
                    .iter()
                    .filter(|c| outcome(c) == want)
                    .map(name)
                    .collect()
            };
            OpenPr {
                number: pr.number.to_string(),
                head_oid: pr.head_ref_oid,
                is_draft: pr.is_draft,
                review_decision: pr.review_decision.unwrap_or_default().to_uppercase(),
                mergeable: match pr.mergeable.unwrap_or_default().to_uppercase().as_str() {
                    "MERGEABLE" => Mergeable::Mergeable,
                    "CONFLICTING" => Mergeable::Conflicting,
                    _ => Mergeable::Unknown,
                },
                failing: named(Outcome::Fail),
                pending: named(Outcome::Pending),
                checks: rollup.len(),
            }
        })
        .collect())
}

/// PR `pr`'s state: "OPEN", "MERGED" or "CLOSED".
pub fn pr_state(repo_dir: &Path, pr: &str) -> Result<String> {
    let output = run_gh_within(repo_dir, &["pr", "view", pr, "--json", "state"], LIMIT)?;
    let parsed: Value =
        serde_json::from_str(&output).map_err(|e| PmError::Gh(format!("parse PR state: {e}")))?;
    parsed["state"]
        .as_str()
        .map(str::to_uppercase)
        .ok_or_else(|| PmError::Gh(format!("PR #{pr} has no state")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gh::fake;

    #[test]
    fn an_open_pr_reads_its_checks_draft_and_mergeability() {
        let _gh = fake::install(|_| {
            Ok(r#"[
              {"number":7,"headRefOid":"abc","isDraft":false,"reviewDecision":"","mergeable":"CONFLICTING",
               "statusCheckRollup":[
                 {"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE"},
                 {"__typename":"CheckRun","name":"slow","status":"IN_PROGRESS","conclusion":""},
                 {"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"SUCCESS"},
                 {"__typename":"StatusContext","context":"ci/deploy","state":"PENDING"},
                 {"__typename":"StatusContext","context":"ci/legacy","state":"ERROR"}]},
              {"number":8,"headRefOid":"def","isDraft":true,"reviewDecision":null,"mergeable":"UNKNOWN",
               "statusCheckRollup":null}
            ]"#
            .to_string())
        });
        let prs = open_prs(Path::new(".")).unwrap();
        assert_eq!(prs[0].failing, ["test", "ci/legacy"]);
        assert_eq!(prs[0].pending, ["slow", "ci/deploy"]);
        assert_eq!(prs[0].checks, 5);
        assert!(!prs[0].is_draft);
        assert_eq!(prs[0].mergeable, Mergeable::Conflicting);
        assert!(prs[1].failing.is_empty() && prs[1].pending.is_empty());
        assert_eq!(prs[1].checks, 0);
        assert_eq!(prs[1].mergeable, Mergeable::Unknown);
        assert!(prs[1].is_draft);
    }
}
