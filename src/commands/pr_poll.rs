//! The PR poller: in a project that ships features as GitHub PRs
//! (`[github] ship`), pm watches each feature's open PR so nobody has to
//! run `pm feat sync`. A feature is watched while it has a PR that is
//! neither merged nor closed and ships it ([`ship_gate::applies`]: a
//! `pm feat review` feature's PR is someone else's).
//!
//! A poll asks GitHub once for every open PR of the repo ([`gh::open_prs`])
//! and once more for each watched PR missing from that list, which has been
//! merged or closed since ([`gh::pr_state`]). It then, per feature:
//! - records the status the PR implies, as `pm feat sync` does
//!   ([`feat_sync::apply`]), so a merged PR shows cleanup;
//! - records the PR's head, its checks failing and pending, whether it is
//!   a draft and whether GitHub can merge it, which the attention views and
//!   a device's Merge read ([`pr_poll`] record);
//! - tells the summary owner (the workflow's `summary_owner`) once per CI
//!   failure, keyed by head and failing checks so a new push that fails
//!   again is told again, and once per conflict, told again only after
//!   GitHub has found the PR mergeable since. Mergeability GitHub has yet
//!   to compute changes nothing. A feature whose session is closed is not
//!   told — a send would reopen it — and so is told once it is open again;
//! - announces a ready feature to `main` again once checks that failed all
//!   pass ([`ready_notice::reannounce`]); a head with no checks yet, as
//!   just after a push, has not passed them.
//!
//! No timer process runs it. Every waiter of the project checks at its
//! sweep whether a poll is [`due`] — [`INTERVAL`] since the last, or
//! [`ERROR_BACKOFF`] after one that could not ask GitHub — and none is
//! running, and if so starts a detached `pm harness hooks pr-poll`, so the
//! waiter never waits on `gh`. That process runs the poll if it is the
//! first to claim it ([`PollClaim`]) and it is still due, then exits.
//! Polls so run only while some agent of the project waits between turns,
//! as `main` usually does. `pm feat sync` polls at once.

use std::path::Path;

use jiff::{SignedDuration, Timestamp};

use super::agent_send::{Home, Sender, send_as};
use super::{feat_sync, ready_notice, ship_gate};
use crate::error::{PmError, Result};
use crate::gh::{self, Mergeable, OpenPr, PrInfo};
use crate::state::feature::{FeatureState, FeatureStatus};
use crate::state::paths;
use crate::state::project::{self, ProjectConfig};
use crate::state::runtime::pr_poll::{self, PollClaim, PrPoll, PrWatch};
use crate::state::workflow::WorkflowDef;
use crate::{git, tmux};

pub const INTERVAL: SignedDuration = SignedDuration::from_mins(3);
pub const ERROR_BACKOFF: SignedDuration = SignedDuration::from_mins(15);

/// How long a successful poll's record is taken as GitHub's word: a few
/// polls, so one missed poll doesn't matter.
pub const RECENT: SignedDuration = SignedDuration::from_mins(10);

/// Whether the project's last poll, as `record` holds it, asked GitHub
/// successfully within [`RECENT`] of `now`.
pub fn recent(record: &PrPoll, now: Timestamp) -> bool {
    record.error.is_none()
        && record
            .polled
            .is_some_and(|polled| now.duration_since(polled) < RECENT)
}

/// Who the poller's messages are from: no agent, so no reply.
pub const SENDER: &str = "no-reply-pr";

/// What a poll did, for `pm feat sync` to print.
#[derive(Debug, Default)]
pub struct Polled {
    pub lines: Vec<String>,
    /// The watched features whose PR it found merged.
    pub merged: Vec<String>,
}

/// Whether `feature` is watched in the project at `project_root`.
pub fn watches(project_root: &Path, feature: &FeatureState) -> bool {
    !feature.pr.is_empty()
        && !matches!(feature.status, FeatureStatus::Merged | FeatureStatus::Stale)
        && ship_gate::applies(project_root, feature.workflow.as_deref())
}

fn watched(project_root: &Path) -> Result<Vec<(String, FeatureState)>> {
    Ok(FeatureState::list(&paths::features_dir(project_root))?
        .into_iter()
        .filter(|(_, f)| watches(project_root, f))
        .collect())
}

/// Whether the project at `project_root` is due a poll at `now`.
pub fn due(project_root: &Path, now: Timestamp) -> bool {
    let record = pr_poll::load(project_root);
    if let Some(polled) = record.polled {
        let wait = if record.error.is_some() {
            ERROR_BACKOFF
        } else {
            INTERVAL
        };
        if now.duration_since(polled) < wait {
            return false;
        }
    }
    project::ships_to_github(project_root) && watched(project_root).is_ok_and(|w| !w.is_empty())
}

/// Whether a waiter should start a poll of the project at `project_root`:
/// one is [`due`] at `now` and no process is polling.
pub fn should_start(project_root: &Path, now: Timestamp) -> bool {
    due(project_root, now) && !pr_poll::polling(project_root)
}

/// The poll of the project at `project_root`, claimed if no other process
/// has claimed it and it is still due at `now`. Of several processes
/// started for one poll, the first claims it and the rest find it done.
pub fn claim_if_due(project_root: &Path, now: Timestamp) -> Option<PollClaim> {
    let claim = PollClaim::take(project_root).ok().flatten()?;
    due(project_root, now).then_some(claim)
}

/// Poll now, whenever the last poll was: `pm feat sync`'s.
pub fn poll_now(project_root: &Path, tmux_server: Option<&str>) -> Result<Polled> {
    let Some(_claim) = PollClaim::take(project_root)? else {
        return Err(PmError::Gh(
            "another pm process is polling the project's PRs now; try again in a moment"
                .to_string(),
        ));
    };
    run(project_root, tmux_server)
}

/// Poll the project at `project_root`, whose poll this process holds,
/// recording what it saw, or why it could not ask GitHub.
pub fn run(project_root: &Path, tmux_server: Option<&str>) -> Result<Polled> {
    let mut record = pr_poll::load(project_root);
    record.polled = Some(Timestamp::now());
    pr_poll::save(project_root, &record)?;
    let polled = Poll {
        project_root,
        repo: &paths::main_worktree(project_root),
        tmux_server,
    }
    .run(&mut record);
    record.error = polled.as_ref().err().map(|e| e.to_string());
    pr_poll::save(project_root, &record)?;
    polled
}

struct Poll<'a> {
    project_root: &'a Path,
    repo: &'a Path,
    tmux_server: Option<&'a str>,
}

impl Poll<'_> {
    fn run(&self, record: &mut PrPoll) -> Result<Polled> {
        let watched = watched(self.project_root)?;
        record
            .features
            .retain(|name, _| watched.iter().any(|(n, _)| n == name));
        let mut polled = Polled::default();
        if watched.is_empty() {
            return Ok(polled);
        }
        let open = gh::open_prs(self.repo)?;
        let features_dir = paths::features_dir(self.project_root);
        for (name, mut feature) in watched {
            let was = feature.status;
            let seen = match open.iter().find(|pr| pr.number == feature.pr) {
                Some(pr) => {
                    let info = PrInfo {
                        state: "OPEN".to_string(),
                        is_draft: pr.is_draft,
                        review_decision: pr.review_decision.clone(),
                    };
                    let applied = feat_sync::apply(&mut feature, &features_dir, &name, &info);
                    let watch = record.features.entry(name.clone()).or_default();
                    self.watch(&name, &feature, pr, watch, &mut polled.lines);
                    applied
                }
                None => {
                    record.features.remove(&name);
                    self.left_open(&name, &mut feature, &features_dir)
                }
            };
            match seen {
                Ok(()) if feature.status != was => {
                    polled
                        .lines
                        .push(format!("  {name}: {was} -> {}", feature.status));
                    if feature.status == FeatureStatus::Merged {
                        polled.merged.push(name);
                    }
                }
                Ok(()) => {}
                Err(e) => polled.lines.push(format!(
                    "  {name}: failed to update PR #{} — {e}",
                    feature.pr
                )),
            }
        }
        Ok(polled)
    }

    /// Record what `pr` shows of `feature`, named `name`, in `watch`, and
    /// tell the summary owner of a failure or conflict not yet told.
    fn watch(
        &self,
        name: &str,
        feature: &FeatureState,
        pr: &OpenPr,
        watch: &mut PrWatch,
        lines: &mut Vec<String>,
    ) {
        if watch.pr != feature.pr {
            *watch = PrWatch {
                pr: feature.pr.clone(),
                ..PrWatch::default()
            };
        }
        watch.base = self.base(feature);
        watch.head_oid = pr.head_oid.clone();
        watch.failing = pr.failing.clone();
        watch.pending = pr.pending.clone();
        watch.checks = pr.checks;
        watch.draft = pr.is_draft;
        match pr.mergeable {
            Mergeable::Mergeable => {
                watch.conflicting = false;
                watch.conflict_told = false;
            }
            Mergeable::Conflicting => watch.conflicting = true,
            Mergeable::Unknown => {}
        }
        match watch.ci_event() {
            Some(event) if watch.ci_told.as_ref() != Some(&event) => {
                let body = ci_message(&feature.pr, &watch.head_oid, &watch.failing);
                if self.tell(name, feature, &body, "failing checks", lines) {
                    watch.ci_told = Some(event);
                }
            }
            Some(_) => {}
            None => watch.ci_told = None,
        }
        if !watch.failing.is_empty() {
            watch.ci_red = true;
        } else if watch.ci_red && watch.pending.is_empty() && watch.checks > 0 {
            let why = format!("PR #{}'s checks pass again after failing.", feature.pr);
            match ready_notice::reannounce(self.project_root, name, SENDER, &why, self.tmux_server)
            {
                Ok(told) => {
                    watch.ci_red = false;
                    if told {
                        lines.push(format!(
                            "  {name}: checks pass again; announced to main again"
                        ));
                    }
                }
                Err(e) => lines.push(format!(
                    "  {name}: checks pass again; could not tell main: {e}"
                )),
            }
        }
        if watch.conflicting && !watch.conflict_told {
            let body = conflict_message(&feature.pr, &watch.base);
            if self.tell(name, feature, &body, "a conflict", lines) {
                watch.conflict_told = true;
            }
        }
    }

    /// Record the state of `feature`'s PR, which has left the open list.
    fn left_open(&self, name: &str, feature: &mut FeatureState, features_dir: &Path) -> Result<()> {
        let state = gh::pr_state(self.repo, &feature.pr)?;
        // Open but past the list's limit: its draft and review state are
        // unknown, so its status is left alone.
        if state == "OPEN" {
            return Ok(());
        }
        let info = PrInfo {
            state,
            is_draft: false,
            review_decision: String::new(),
        };
        feat_sync::apply(feature, features_dir, name, &info)
    }

    /// Send `body` to the summary owner of `feature`, named `name`, about
    /// `what`. Returns whether the event is handled: sent, or no owner to
    /// send it to (a later poll would find none either). A line says which.
    fn tell(
        &self,
        name: &str,
        feature: &FeatureState,
        body: &str,
        what: &str,
        lines: &mut Vec<String>,
    ) -> bool {
        let pr = &feature.pr;
        let owner = feature
            .workflow
            .as_deref()
            .and_then(|wf| WorkflowDef::load(self.project_root, wf).ok())
            .and_then(|def| def.summary_owner);
        let Some(owner) = owner else {
            lines.push(format!(
                "  {name}: PR #{pr} has {what}; no one told (its workflow names no summary_owner)"
            ));
            return true;
        };
        if !self.session_open(name) {
            lines.push(format!(
                "  {name}: PR #{pr} has {what}; '{owner}' told once the feature's session is open"
            ));
            return false;
        }
        let sender = Sender {
            name: SENDER,
            home: Some(Home {
                root: self.project_root,
                scope: name,
            }),
            shell: false,
        };
        match send_as(
            self.project_root,
            name,
            &owner,
            sender,
            body,
            self.tmux_server,
        ) {
            Ok(_) => {
                lines.push(format!("  {name}: PR #{pr} has {what}; told '{owner}'"));
                true
            }
            Err(e) => {
                lines.push(format!(
                    "  {name}: PR #{pr} has {what}; could not tell '{owner}': {e}"
                ));
                false
            }
        }
    }

    fn session_open(&self, feature: &str) -> bool {
        ProjectConfig::load(&paths::pm_dir(self.project_root))
            .ok()
            .is_some_and(|config| {
                let session = tmux::session_name(&config.project.name, feature);
                tmux::has_session(self.tmux_server, &session).unwrap_or(false)
            })
    }

    fn base(&self, feature: &FeatureState) -> String {
        match git::main_branch(self.repo) {
            Ok(main) => feature.base_branch(&main).to_string(),
            Err(_) => feature.base.clone(),
        }
    }
}

fn conflict_message(pr: &str, base: &str) -> String {
    format!(
        "PR #{pr} conflicts with `{base}`, so GitHub can't merge it. Merge `origin/{base}` into \
         the branch (`git fetch origin && git merge origin/{base}`), resolve the conflicts, \
         commit, and `git push` (never force-push). {READY}"
    )
}

const READY: &str = "If the feature is marked ready, run `pm feat status wip` first, and \
                     `pm feat status ready` again once CI is green.";

fn ci_message(pr: &str, head: &str, failing: &[String]) -> String {
    let short = &head[..head.len().min(7)];
    format!(
        "PR #{pr}'s checks fail on {short}: {}. `gh run view <run-id> --log-failed` shows why \
         (`gh pr checks {pr}` lists the runs). Fix it, commit, and `git push`. {READY}",
        failing.join(", ")
    )
}

/// What the last poll saw of `feature`, named `name`: `None` unless it saw
/// the feature's current PR.
pub fn watch_of<'a>(record: &'a PrPoll, name: &str, feature: &FeatureState) -> Option<&'a PrWatch> {
    record.features.get(name).filter(|w| w.pr == feature.pr)
}

/// What the attention views show of a watched PR: a conflict, else the
/// failing checks.
pub fn standing(watch: &PrWatch) -> Option<PrStanding> {
    if watch.conflicting {
        return Some(PrStanding::Conflicts {
            base: watch.base.clone(),
        });
    }
    (!watch.failing.is_empty()).then(|| PrStanding::CiFailing(watch.failing.clone()))
}

/// A watched PR's trouble, as the last poll saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrStanding {
    Conflicts {
        base: String,
    },
    /// The failing checks' names.
    CiFailing(Vec<String>),
}

#[cfg(test)]
mod tests;
