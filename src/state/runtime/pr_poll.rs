//! **PR poll record**: what the PR poller
//! ([`pr_poll`](crate::commands::pr_poll)) last saw of the project's
//! feature PRs, in `<project>/.pm/runtime/.pr-poll.json`, and the claim of
//! the poll running now: an exclusive lock on `.pr-poll.claim` beside it,
//! which the kernel releases when its holder exits, however it exits.
//! Both are machine-local, like all runtime state.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{created, root};
use crate::error::Result;
use crate::fs_utils::write_atomic;

const RECORD: &str = ".pr-poll.json";
const CLAIM: &str = ".pr-poll.claim";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPoll {
    /// When the last poll started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled: Option<Timestamp>,
    /// Why the last poll could not ask GitHub, if it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Each watched feature's PR, by feature name.
    #[serde(default)]
    pub features: BTreeMap<String, PrWatch>,
}

/// What a poll saw of one feature's open PR, and what it has told the
/// feature's summary owner.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrWatch {
    pub pr: String,
    pub head_oid: String,
    /// The checks failing on `head_oid`.
    #[serde(default)]
    pub failing: Vec<String>,
    /// The checks still running or waiting on `head_oid`.
    #[serde(default)]
    pub pending: Vec<String>,
    /// How many checks `head_oid` has, whatever their outcome.
    #[serde(default)]
    pub checks: usize,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub conflicting: bool,
    /// The branch the PR merges into.
    #[serde(default)]
    pub base: String,
    /// The CI failure last told, as [`PrWatch::ci_event`] keys it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_told: Option<String>,
    /// Whether the conflict standing now was told.
    #[serde(default)]
    pub conflict_told: bool,
    /// Checks have failed on the PR since its checks last all passed.
    #[serde(default)]
    pub ci_red: bool,
}

impl PrWatch {
    /// The CI failure standing now: its head and failing checks, so a new
    /// push that fails again is a new one. `None` while nothing fails.
    pub fn ci_event(&self) -> Option<String> {
        if self.failing.is_empty() {
            return None;
        }
        let mut failing = self.failing.clone();
        failing.sort();
        Some(format!("{} {}", self.head_oid, failing.join(",")))
    }
}

fn record_path(project_root: &Path) -> PathBuf {
    root(project_root).join(RECORD)
}

fn claim_path(project_root: &Path) -> PathBuf {
    root(project_root).join(CLAIM)
}

/// The project's record; empty if it has none or it can't be read.
pub fn load(project_root: &Path) -> PrPoll {
    std::fs::read(record_path(project_root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save(project_root: &Path, record: &PrPoll) -> Result<()> {
    created(root(project_root), project_root)?;
    write_atomic(&record_path(project_root), &serde_json::to_vec(record)?)
}

/// The claim of a poll, held until dropped.
#[derive(Debug)]
pub struct PollClaim {
    _locked: std::fs::File,
}

impl PollClaim {
    /// Claim the project's poll for this process, unless another holds it.
    pub fn take(project_root: &Path) -> Result<Option<Self>> {
        let file = claim_file(project_root)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _locked: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

fn claim_file(project_root: &Path) -> Result<std::fs::File> {
    created(root(project_root), project_root)?;
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(claim_path(project_root))?)
}

/// Whether another process is polling the project now. A process holding
/// the claim itself reads true too.
pub fn polling(project_root: &Path) -> bool {
    claim_file(project_root).is_ok_and(|file| file.try_lock().is_err())
}

/// Wait, up to a second, for a dropped claim to be released: a child
/// another test thread forks meanwhile holds the lock until it execs.
#[cfg(test)]
pub(crate) fn await_released(project_root: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while polling(project_root) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_claim_excludes_others_until_released() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        let claim = PollClaim::take(root).unwrap().expect("first claim");
        assert!(PollClaim::take(root).unwrap().is_none());
        assert!(polling(root));
        drop(claim);
        await_released(root);
        assert!(!polling(root));
        assert!(PollClaim::take(root).unwrap().is_some());
    }
}
