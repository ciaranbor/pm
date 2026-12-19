//! The **waiter** file names the process of pm's Stop hook that waits on
//! the agent's inbox: each one takes it over as it starts, so the newest
//! wins and an older one, finding another named, ends. Idle needs it alive
//! ([`running_agents`](crate::commands::running_agents)): a marker whose
//! waiter is gone leaves the agent at its prompt with nothing to wake it.
//!
//! The **prompt record** lists the ids of the agent's latest prompts, oldest
//! first ([`Harness::turn_id`](crate::harness::Harness::turn_id)), so a
//! waiter that starts only after the next turn's prompt was taken can tell
//! that turn is no longer the agent's newest ([`superseded_turn`]).
//!
//! The **breaker** counts the waiter's wakes in a row that found the inbox
//! unread since the last one; once it trips, the **stopped-loop** file
//! says why, and no waiter wakes the agent again until a spawn forgets both.
//!
//! The **Stop hook log** records each Stop hook's path and why it took it
//! — the payload's background work included — for diagnosing an agent
//! left waiting. Best-effort, and capped.

use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{agent_dir, agent_file, registered};
use crate::error::Result;
use crate::fs_utils::write_atomic;

const WAITER_FILE: &str = "waiter";
const BREAKER_FILE: &str = "breaker.json";
const TRIPPED_FILE: &str = "loop-tripped";
const STOP_LOG: &str = "stop-hook.log";
const PROMPTS_FILE: &str = "prompts";
const PROMPTS_KEPT: usize = 16;
/// The size past which the Stop hook's log keeps only its newer half.
const STOP_LOG_MAX: u64 = 64 * 1024;

/// Name `pid` as the agent's waiter, replacing whichever was;
/// `background` is when it began waiting on background work as well as the
/// inbox, if it does.
pub fn take_waiter(
    project_root: &Path,
    scope: &str,
    agent: &str,
    pid: u32,
    background: Option<Timestamp>,
) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(WAITER_FILE);
    let text = match background {
        Some(since) => format!("{pid} {since}"),
        None => pid.to_string(),
    };
    write_atomic(&file, text.as_bytes())
}

fn waiter_file(project_root: &Path, scope: &str, agent: &str) -> Option<String> {
    std::fs::read_to_string(agent_file(project_root, scope, agent, WAITER_FILE)).ok()
}

/// The pid of the agent's waiter; `None` when none was named.
pub fn read_waiter(project_root: &Path, scope: &str, agent: &str) -> Option<u32> {
    waiter_file(project_root, scope, agent)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Name no process as the agent's waiter, so the one named ends as
/// superseded.
pub fn release_waiter(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    match std::fs::remove_file(agent_file(project_root, scope, agent, WAITER_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// When the agent's waiter began waiting on background work, if it does.
pub fn waiter_background(project_root: &Path, scope: &str, agent: &str) -> Option<Timestamp> {
    let text = waiter_file(project_root, scope, agent)?;
    let since = text.split_whitespace().nth(1)?;
    since.parse().ok()
}

fn recorded_prompts(project_root: &Path, scope: &str, agent: &str) -> Vec<String> {
    std::fs::read_to_string(agent_file(project_root, scope, agent, PROMPTS_FILE))
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Record `id` as the agent's newest prompt.
pub fn record_prompt(project_root: &Path, scope: &str, agent: &str, id: &str) -> Result<()> {
    let mut ids = recorded_prompts(project_root, scope, agent);
    ids.retain(|kept| kept != id);
    ids.push(id.to_string());
    let start = ids.len().saturating_sub(PROMPTS_KEPT);
    let file = agent_dir(project_root, scope, agent)?.join(PROMPTS_FILE);
    write_atomic(&file, (ids[start..].join("\n") + "\n").as_bytes())
}

/// Whether the turn on prompt `id` was followed by a newer prompt. An id
/// never recorded is not: its turn had no prompt pm saw.
pub fn superseded_turn(project_root: &Path, scope: &str, agent: &str, id: &str) -> bool {
    let ids = recorded_prompts(project_root, scope, agent);
    ids.iter().any(|kept| kept == id) && ids.last().is_some_and(|newest| newest != id)
}

/// What the waiter's breaker knew at its last wake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Breaker {
    /// Wakes in a row that read nothing since the one before.
    pub wasted: u32,
    /// How many of its messages the agent had read at the last wake.
    pub read: u32,
}

pub fn read_breaker(project_root: &Path, scope: &str, agent: &str) -> Option<Breaker> {
    let text =
        std::fs::read_to_string(agent_file(project_root, scope, agent, BREAKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_breaker(
    project_root: &Path,
    scope: &str,
    agent: &str,
    breaker: &Breaker,
) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(BREAKER_FILE);
    write_atomic(&file, serde_json::to_string(breaker)?.as_bytes())
}

/// Record that the agent's never-idle loop stopped itself, and why.
pub fn trip_loop(project_root: &Path, scope: &str, agent: &str, reason: &str) -> Result<()> {
    let file = agent_dir(project_root, scope, agent)?.join(TRIPPED_FILE);
    write_atomic(&file, reason.as_bytes())
}

/// Why the agent's never-idle loop stopped itself, if it did.
pub fn loop_tripped(project_root: &Path, scope: &str, agent: &str) -> Option<String> {
    let text =
        std::fs::read_to_string(agent_file(project_root, scope, agent, TRIPPED_FILE)).ok()?;
    Some(text.trim().to_string())
}

/// Forget the breaker and a stopped loop, for a new session.
pub fn reset_loop(project_root: &Path, scope: &str, agent: &str) -> Result<()> {
    for name in [BREAKER_FILE, TRIPPED_FILE] {
        match std::fs::remove_file(agent_file(project_root, scope, agent, name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Append `line` to the agent's Stop hook log, stamped with the time and
/// this process's pid. Best-effort: a log that can't be written is skipped,
/// as is one for an agent no longer [registered].
pub fn log_stop_hook(project_root: &Path, scope: &str, agent: &str, line: &str) {
    if !registered(project_root, scope, agent) {
        return;
    }
    let Ok(dir) = agent_dir(project_root, scope, agent) else {
        return;
    };
    let file = dir.join(STOP_LOG);
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > STOP_LOG_MAX)
        && let Ok(text) = std::fs::read_to_string(&file)
    {
        let bytes = text.as_bytes();
        let half = bytes.len() / 2;
        let start = bytes[half..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| half + i + 1);
        let _ = write_atomic(&file, &bytes[start..]);
    }
    let line = format!(
        "{} [{}] {line}\n",
        Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ"),
        std::process::id()
    );
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn only_a_recorded_prompt_followed_by_another_is_superseded() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let superseded = |id| superseded_turn(root, "login", "reviewer", id);
        record_prompt(root, "login", "reviewer", "a").unwrap();
        assert!(!superseded("a"));
        record_prompt(root, "login", "reviewer", "b").unwrap();
        assert!(superseded("a"));
        assert!(!superseded("b"));
        assert!(!superseded("never-seen"));
        record_prompt(root, "login", "reviewer", "a").unwrap();
        assert!(!superseded("a"), "a prompt recorded again is the newest");
        assert!(superseded("b"));
        for i in 0..PROMPTS_KEPT {
            record_prompt(root, "login", "reviewer", &i.to_string()).unwrap();
        }
        assert!(
            !superseded("b"),
            "dropped from the record, so never refused"
        );
    }

    #[test]
    fn a_waiters_background_start_reads_back_in_either_offset_form() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let since: Timestamp = "2026-11-25T15:51:02.760427Z".parse().unwrap();
        take_waiter(root, "login", "reviewer", 42, Some(since)).unwrap();
        assert_eq!(waiter_background(root, "login", "reviewer"), Some(since));

        // The `+00:00` form older pm wrote, still on disk under a running waiter.
        let file = agent_dir(root, "login", "reviewer")
            .unwrap()
            .join(WAITER_FILE);
        std::fs::write(file, "42 2026-11-25T15:51:02.760427+00:00").unwrap();
        assert_eq!(waiter_background(root, "login", "reviewer"), Some(since));
        assert_eq!(read_waiter(root, "login", "reviewer"), Some(42));
    }
}
