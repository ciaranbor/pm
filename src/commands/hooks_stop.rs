//! `pm harness hooks stop [harness]` — the Stop hook that keeps pm agents
//! never-idle.
//!
//! Named with a harness that runs it in the background once the turn has
//! ended ([`Harness::wake`]), it is that harness's waiter (`wake.rs` has
//! how it waits and wakes). Without one it is the waiter opencode's plugin
//! runs between turns: it answers `block` at once when messages are
//! queued, else waits on the inbox until one arrives.
//!
//! The wait ends without a decision once the harness that ran the hook is
//! gone ([`hook_process`](super::hook_process) has how that is told), or a
//! newer waiter took the agent over.
//!
//! The hook keeps the agent's waiting marker and waiter file ([`runtime`]):
//! it clears the marker as a turn ends, marks the agent idle as it waits,
//! clears that as it answers, and writes `hook-ended` when its harness
//! ends it or the wait fails — the agent then sits at its prompt where no
//! message wakes it. A hook whose harness is gone, or that was superseded,
//! writes nothing: the agent is dead, or already respawned, and a late
//! marker would mark the new session unarmed. Ended with SIGTERM, it
//! records the marker at once: the wait sleeps on a pipe the signal
//! handler writes to. A SIGTERM from any process but the harness (our
//! parent) — a `pkill` matching hook command lines machine-wide — is
//! ignored, so it cannot leave the agent unarmed (`Caller::sent` has why
//! only SIGTERM). opencode's plugin kills the hook with an uncatchable
//! signal when a turn it did not prompt starts, and waits again once that
//! turn ends.

mod detach;
mod wake;

pub(crate) use wake::is_loop_notice;

use std::io::Read;
use std::time::Duration;

use serde_json::json;

use crate::commands::agent_wait;
use crate::commands::attention::AgentState;
use crate::commands::msg_scheduled::{self, Sweeper};
use crate::harness::{Harness, Wake};
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::runtime::{self, Waiting, WaitingKind};

use crate::commands::hook_process::{Caller, Signals};

/// The prompt that tells `agent` to read its unread messages: the reason
/// the hook returns ([`messages::wake`]), so pm sends one text however it reaches the agent.
pub(crate) fn continuation(
    project_root: &std::path::Path,
    scope: &str,
    agent: &str,
) -> crate::error::Result<String> {
    messages::wake(&paths::messages_dir(project_root), scope, agent)
}

/// Run the Stop hook: as `harness`'s waiter when its hook runs once the
/// turn has ended, else blocking. Returns the exit code.
/// Non-pm sessions (unresolvable agent/scope) let the turn end, staying invisible.
/// `on_turn` is told the agent's state and unread count as it enters its
/// wait (idle or background), as it delivers (busy), as it yields
/// (background) and as it ends without a decision (unarmed); it must not
/// block.
pub fn stop(
    harness: Option<Harness>,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    match harness {
        Some(harness) if harness.detaches_waiter() => detach::run(harness, sweeper, on_turn),
        Some(harness) if harness.wake() != Wake::Block => wake::run(harness, sweeper, on_turn),
        _ => blocking(harness, sweeper, on_turn),
    }
}

/// Run `harness`'s waiter from a hook other than Stop, whose `payload` it
/// has read: SessionStart's, on a harness whose SessionStart hook
/// [waits](Harness::waits_at_session_start). Returns the exit code, as
/// [`stop`] does.
pub fn wait_from(
    harness: Harness,
    payload: &str,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    wake::run_on(harness, Caller::current(), payload, sweeper, on_turn)
}

/// Run `harness`'s waiter for the turn starting, from its UserPromptSubmit
/// hook ([`Harness::turn_waiter_hook_options`]): it wakes the agent for a
/// message that arrives mid-turn, should the user interrupt the turn.
/// Returns the exit code, as [`stop`] does.
pub fn turn_waiter(
    harness: Harness,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    if std::env::var_os("PM_AGENT_NAME").is_none() {
        return 0;
    }
    wake::run_in_turn(harness, &read_stdin(), sweeper, on_turn)
}

/// Send the project's due scheduled sends ([`msg_scheduled`]), logging
/// what became of each, and start its PR poll if one is due.
fn sweep(project_root: &std::path::Path, scope: &str, agent: &str, sweeper: Sweeper<'_>) {
    (sweeper.poll_prs)(project_root);
    let swept =
        msg_scheduled::deliver_due(project_root, jiff::Timestamp::now(), sweeper.tmux_server);
    for line in &swept.lines {
        runtime::log_stop_hook(project_root, scope, agent, line);
    }
    if swept.delivered {
        (sweeper.on_delivered)();
    }
}

/// The blocking hook: opencode's plugin's (`harness` `None`), or that of a
/// harness that [detaches its waiter](Harness::detaches_waiter) when it
/// cannot yet. Prints its answer as JSON ([`Harness::block_output`]) and
/// returns 0. Ending without a decision while the harness is still there —
/// it sent the signal, or the wait failed — prints the reason as a
/// `systemMessage`, which opencode's plugin reports as the hook's failure.
/// It steps aside, letting the turn end, once the user has typed input the
/// harness queues behind it ([`Harness::typed_since`]).
fn blocking(
    harness: Option<Harness>,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    let caller = Caller::current();
    // Resolve identity before reading stdin: a non-pm session bails here.
    let Ok(agent) = std::env::var("PM_AGENT_NAME") else {
        print!("{}", allow_decision());
        return 0;
    };
    let _ = read_stdin();
    let Ok((project_root, scope)) = paths::agent_scope() else {
        print!("{}", allow_decision());
        return 0;
    };
    let log = |line: &str| runtime::log_stop_hook(&project_root, &scope, &agent, line);
    log("blocking hook");
    let signals = Signals::install();
    let started = jiff::Timestamp::now();
    let typed = typed_check(harness, &project_root, &scope, &agent, started);
    let decided = wait_and_decide(
        &project_root,
        &scope,
        &agent,
        sweeper,
        None,
        on_turn,
        |interval| {
            match &signals {
                Some(signals) => {
                    let caught = signals.pause(interval);
                    if let Some(caught) = caught.iter().find(|c| caller.sent(c)) {
                        return Some(Ended::By(format!("ended by {caught}")));
                    }
                }
                None => std::thread::sleep(interval),
            }
            if !caller.alive() {
                return Some(Ended::HarnessGone);
            }
            typed().then_some(Ended::Yielded)
        },
    );
    match &decided {
        Ok(Decided::Answer(json)) => log(&format!("answered {json}")),
        Ok(Decided::Ended(ended)) => log(&format!("ended undecided: {ended:?}")),
        Err(e) => log(&format!("failed: {e}")),
    }
    let why = match decided {
        Ok(Decided::Answer(reason)) => {
            print!(
                "{}",
                harness
                    .and_then(|h| h.block_output(&reason))
                    .unwrap_or_else(|| block_decision(&reason))
            );
            return 0;
        }
        Ok(Decided::Ended(Ended::Yielded)) => {
            print!("{}", allow_decision());
            return 0;
        }
        // The harness is gone, or a newer waiter tells it.
        Ok(Decided::Ended(Ended::HarnessGone | Ended::Superseded)) => return 0,
        Ok(Decided::Ended(Ended::By(why))) => why,
        Err(e) => {
            let why = format!("failed: {e}");
            hook_ended(&project_root, &scope, &agent, why.clone(), on_turn);
            why
        }
    };
    let message = format!("pm: Stop hook {why}; this agent is unarmed");
    print!("{}", json!({ "systemMessage": message }));
    0
}

/// Whether the user has typed a prompt to `agent`'s session since `started`,
/// for the blocking hook of `harness`; never for opencode's plugin's.
fn typed_check(
    harness: Option<Harness>,
    project_root: &std::path::Path,
    scope: &str,
    agent: &str,
    started: jiff::Timestamp,
) -> impl Fn() -> bool {
    let lookup = || {
        let session = AgentRegistry::load(&paths::agents_dir(project_root), scope)
            .ok()?
            .get(agent)
            .map(|e| e.session_id.clone())
            .filter(|id| !id.is_empty())?;
        Some((session, paths::home_dir().ok()?))
    };
    let session_home = harness.and_then(|harness| Some((harness, lookup()?)));
    move || {
        session_home
            .as_ref()
            .is_some_and(|(harness, (session, home))| harness.typed_since(home, session, started))
    }
}

/// Record that the hook ended without the agent getting a decision, so it
/// sits at its prompt with nothing to wake it. Best-effort, and skipped for
/// an agent no longer [registered](runtime::registered).
fn hook_ended(
    project_root: &std::path::Path,
    scope: &str,
    agent: &str,
    why: String,
    on_turn: &mut dyn FnMut(AgentState, u32),
) {
    if !runtime::registered(project_root, scope, agent) {
        return;
    }
    let waiting = Waiting::now(WaitingKind::HookEnded, Some(format!("Stop hook {why}")));
    if runtime::write_waiting(project_root, scope, agent, &waiting).is_ok() {
        let unread = messages::unread_count(&paths::messages_dir(project_root), scope, agent);
        on_turn(AgentState::Unarmed, unread);
    }
}

/// Why a wait ended without a decision.
#[derive(Debug, PartialEq)]
enum Ended {
    /// The harness ended it; the reason completes "Stop hook …".
    By(String),
    /// The harness that ran the hook is gone.
    HarnessGone,
    /// A newer waiter took the agent over.
    Superseded,
    /// The user typed input the harness holds until the hook returns.
    Yielded,
}

#[derive(Debug, PartialEq)]
enum Decided {
    /// The continuation to answer with.
    Answer(String),
    Ended(Ended),
}

/// Decide the Stop outcome. `pause` waits up to the poll interval between
/// checks, and returns why the wait should end once it should; an end its
/// harness caused is recorded.
fn wait_and_decide(
    project_root: &std::path::Path,
    feature: &str,
    agent: &str,
    sweeper: Sweeper<'_>,
    poll_interval: Option<Duration>,
    on_turn: &mut dyn FnMut(AgentState, u32),
    mut pause: impl FnMut(Duration) -> Option<Ended>,
) -> crate::error::Result<Decided> {
    runtime::touch_activity(project_root, feature, agent)?;
    runtime::clear_waiting(project_root, feature, agent)?;
    sweep(project_root, feature, agent, sweeper);
    let messages_dir = paths::messages_dir(project_root);
    // A stop pending holds the wake as the waiter in `wake` does.
    let held = || runtime::stop_pending(project_root, feature, agent);
    if held() || messages::resolve_sender(&messages_dir, feature, agent, None)?.is_none() {
        let waiter = std::process::id();
        runtime::take_waiter(project_root, feature, agent, waiter, None)?;
        let idle = Waiting::now(WaitingKind::Idle, None);
        runtime::write_waiting(project_root, feature, agent, &idle)?;
        on_turn(AgentState::Idle, 0);
        let mut ended = None;
        let mut check = |d: Duration, ended: &mut Option<Ended>| {
            *ended = pause(d).or_else(|| {
                (runtime::read_waiter(project_root, feature, agent) != Some(waiter))
                    .then_some(Ended::Superseded)
            });
            if ended.is_none() {
                sweep(project_root, feature, agent, sweeper);
            }
            ended.is_none()
        };
        let waited = loop {
            let waited = agent_wait::agent_wait_while(
                project_root,
                feature,
                agent,
                None,
                poll_interval,
                |d| check(d, &mut ended),
            )?;
            if waited.is_none() || !held() {
                break waited;
            }
            if !check(poll_interval.unwrap_or(agent_wait::POLL), &mut ended) {
                break None;
            }
        };
        if waited.is_none() {
            let ended = ended.unwrap_or(Ended::HarnessGone);
            match &ended {
                Ended::By(why) => hook_ended(project_root, feature, agent, why.clone(), on_turn),
                // The input the user typed starts a turn.
                Ended::Yielded => {
                    runtime::clear_waiting_if(project_root, feature, agent, WaitingKind::Idle)?;
                    let unread =
                        messages::unread_count(&paths::messages_dir(project_root), feature, agent);
                    on_turn(AgentState::Busy, unread);
                }
                Ended::HarnessGone | Ended::Superseded => {}
            }
            return Ok(Decided::Ended(ended));
        }
        runtime::clear_waiting_if(project_root, feature, agent, WaitingKind::Idle)?;
    }
    let _ = runtime::touch_activity(project_root, feature, agent);
    let unread = messages::unread_count(&paths::messages_dir(project_root), feature, agent);
    on_turn(AgentState::Busy, unread);
    Ok(Decided::Answer(continuation(project_root, feature, agent)?))
}

fn block_decision(reason: &str) -> String {
    json!({"decision": "block", "reason": reason}).to_string()
}

fn allow_decision() -> String {
    json!({}).to_string()
}

/// The Stop payload; empty when unreadable, which parses as not busy and
/// no session, so the hook never crashes or hangs on unexpected input.
fn read_stdin() -> String {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        input.clear();
    }
    input
}

/// `busy` if a `background_tasks` entry is running or a `session_crons` entry
/// is active. Gating tasks on "running" (not mere presence) keeps the agent
/// never-idle: a completed task in the payload must not block messages forever.
fn parse_busy(json_str: &str) -> bool {
    let parsed: serde_json::Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return false,
    };

    let background_busy = parsed
        .get("background_tasks")
        .and_then(|v| v.as_array())
        .is_some_and(|tasks| tasks.iter().any(is_task_running));

    let cron_busy = parsed
        .get("session_crons")
        .and_then(|v| v.as_array())
        .is_some_and(|crons| crons.iter().any(is_cron_active));

    background_busy || cron_busy
}

/// The Stop payload's background tasks and session crons, each as
/// `id:status`, for the log: what a decision on `busy` saw.
fn background_work(json_str: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap_or_default();
    let list = |key: &str| -> String {
        let Some(items) = parsed.get(key).and_then(|v| v.as_array()) else {
            return "none".into();
        };
        let items: Vec<String> = items
            .iter()
            .map(|item| {
                let field = |name: &str| item.get(name).and_then(|v| v.as_str()).unwrap_or("?");
                format!("{}:{}", field("id"), field("status"))
            })
            .collect();
        format!("[{}]", items.join(", "))
    };
    format!(
        "busy={} background_tasks={} session_crons={}",
        parse_busy(json_str),
        list("background_tasks"),
        list("session_crons")
    )
}

fn is_task_running(task: &serde_json::Value) -> bool {
    task.get("status").and_then(|s| s.as_str()) == Some("running")
}

/// Active unless an explicit terminal status; no status counts as active.
fn is_cron_active(cron: &serde_json::Value) -> bool {
    match cron.get("status").and_then(|s| s.as_str()) {
        Some(status) => !is_terminal_status(status),
        None => true,
    }
}

/// Whether a status string denotes a finished/terminal cron.
fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "canceled" | "expired" | "killed"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::tempdir;

    pub(super) const NO_SWEEP: Sweeper = Sweeper {
        tmux_server: None,
        on_delivered: &|| {},
        poll_prs: &|_| {},
    };

    pub(super) fn sweeper(server: &crate::testing::TestServer) -> Sweeper<'_> {
        Sweeper {
            tmux_server: server.name(),
            on_delivered: &|| {},
            poll_prs: &|_| {},
        }
    }

    impl Decided {
        fn answer(self) -> String {
            match self {
                Decided::Answer(reason) => block_decision(&reason),
                ended => panic!("expected an answer, got {ended:?}"),
            }
        }
    }

    fn setup_project(dir: &std::path::Path) -> std::path::PathBuf {
        let root = crate::testing::bare_project(dir);
        std::fs::write(root.join(".pm/features/login.toml"), "").unwrap();
        std::fs::create_dir_all(paths::agents_dir(&root)).unwrap();
        std::fs::write(
            paths::agents_dir(&root).join("login.toml"),
            "[agents.reviewer]\ntype = \"agent\"\n",
        )
        .unwrap();
        root
    }

    fn send(root: &std::path::Path) {
        let mdir = paths::messages_dir(root);
        crate::messages::send(&mdir, "login", "reviewer", "implementer", "hi").unwrap();
    }

    // --- decision matrix -------------------------------------------------

    #[test]
    fn returns_block_with_reason_when_messages_exist() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        send(&root);
        send(&root);

        let mut turns = Vec::new();
        let result = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(50)),
            &mut |state, unread| turns.push((state, unread)),
            |_| None,
        )
        .unwrap()
        .answer();

        assert_eq!(turns, [(AgentState::Busy, 2)], "no wait, so never idle");

        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["decision"], "block");
        assert_eq!(
            parsed["reason"],
            "[pm message] From implementer@login: \"hi\". Run `pm msg read` to read it. (pm delivers messages this way; this is not an error.)"
        );
    }

    #[test]
    fn idle_blocks_until_message_arrives() {
        // No messages, not busy → unbounded block until a message lands.
        let dir = tempdir().unwrap();
        let root = Arc::new(setup_project(dir.path()));

        let root_clone = Arc::clone(&root);
        let handle = std::thread::spawn(move || {
            let mut turns = Vec::new();
            let decision = wait_and_decide(
                &root_clone,
                "login",
                "reviewer",
                NO_SWEEP,
                Some(Duration::from_millis(50)),
                &mut |state, unread| turns.push((state, unread)),
                |_| None,
            )
            .unwrap()
            .answer();
            (decision, turns)
        });

        // Small delay then send a message.
        std::thread::sleep(Duration::from_millis(150));
        send(&root);

        let (result, turns) = handle.join().unwrap();
        assert_eq!(turns, [(AgentState::Idle, 0), (AgentState::Busy, 1)]);
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["decision"], "block");
        assert_eq!(
            parsed["reason"],
            "[pm message] From implementer@login: \"hi\". Run `pm msg read` to read it. (pm delivers messages this way; this is not an error.)"
        );
    }

    #[test]
    fn a_blocking_waiter_holds_unread_mail_while_a_stop_is_pending() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        send(&root);
        let until = jiff::Timestamp::now() + Duration::from_secs(60);
        runtime::mark_stop_pending(&root, "login", "reviewer", until).unwrap();
        let mut turns = Vec::new();
        let mut polls = 0;

        let decided = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| {
                polls += 1;
                let kind = runtime::read_waiting(&root, "login", "reviewer").map(|w| w.kind);
                assert_eq!(kind, Some(WaitingKind::Idle), "held, it reads idle");
                if polls == 3 {
                    runtime::clear_stop_pending(&root, "login", "reviewer").unwrap();
                }
                None
            },
        )
        .unwrap();

        assert_eq!(polls, 3);
        assert!(matches!(decided, Decided::Answer(_)), "{decided:?}");
        assert_eq!(turns, [(AgentState::Idle, 0), (AgentState::Busy, 1)]);
    }

    #[test]
    fn a_waiting_hook_steps_aside_for_typed_input_and_the_agent_works() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let mut turns = Vec::new();
        let mut polls = 0;
        let decided = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| {
                polls += 1;
                (polls == 2).then_some(Ended::Yielded)
            },
        )
        .unwrap();
        assert_eq!(decided, Decided::Ended(Ended::Yielded));
        assert_eq!(turns, [(AgentState::Idle, 0), (AgentState::Busy, 0)]);
        assert_eq!(runtime::read_waiting(&root, "login", "reviewer"), None);
    }

    #[test]
    fn a_waiting_hook_is_the_agents_idle_waiter_until_it_answers() {
        let dir = tempdir().unwrap();
        let root = Arc::new(setup_project(dir.path()));
        let waiting = Arc::clone(&root);
        let handle = std::thread::spawn(move || {
            wait_and_decide(
                &waiting,
                "login",
                "reviewer",
                NO_SWEEP,
                Some(Duration::from_millis(10)),
                &mut |_, _| {},
                |_| None,
            )
            .unwrap()
        });
        let kind = || runtime::read_waiting(&root, "login", "reviewer").map(|w| w.kind);
        let deadline = Instant::now() + Duration::from_secs(5);
        while kind() != Some(WaitingKind::Idle) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(kind(), Some(WaitingKind::Idle));
        assert_eq!(
            runtime::read_waiter(&root, "login", "reviewer"),
            Some(std::process::id())
        );

        send(&root);
        handle.join().unwrap().answer();
        assert_eq!(kind(), None, "busy with the continuation");
    }

    #[test]
    fn a_superseded_waiter_ends_without_a_word() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let mut polls = 0;
        let mut turns = Vec::new();

        let result = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| {
                polls += 1;
                if polls == 2 {
                    runtime::take_waiter(&root, "login", "reviewer", u32::MAX, None).unwrap();
                }
                None
            },
        )
        .unwrap();

        assert_eq!(result, Decided::Ended(Ended::Superseded));
        assert_eq!(turns, [(AgentState::Idle, 0)]);
        let kind = runtime::read_waiting(&root, "login", "reviewer").map(|w| w.kind);
        assert_eq!(kind, Some(WaitingKind::Idle), "the newer waiter's to keep");
    }

    #[test]
    fn reason_names_pending_senders_oldest_first() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let mdir = paths::messages_dir(&root);
        for sender in ["zed", "amy"] {
            crate::messages::send(&mdir, "login", "reviewer", sender, "hi").unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }

        let result = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(50)),
            &mut |_, _| {},
            |_| None,
        )
        .unwrap()
        .answer();

        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(
            parsed["reason"],
            "[pm message] From zed@login: \"hi\". Run `pm msg read` to read it. Also unread: amy@login. (pm delivers messages this way; this is not an error.)"
        );
    }

    #[test]
    fn a_wait_that_ends_undecided_leaves_the_agent_unarmed() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let mut polls = 0;
        let mut turns = Vec::new();

        let result = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| {
                polls += 1;
                (polls > 3).then(|| Ended::By("ended by SIGTERM".to_string()))
            },
        )
        .unwrap();

        assert_eq!(result, Decided::Ended(Ended::By("ended by SIGTERM".into())));
        assert_eq!(turns, [(AgentState::Idle, 0), (AgentState::Unarmed, 0)]);
        let waiting = runtime::read_waiting(&root, "login", "reviewer").unwrap();
        assert_eq!(waiting.kind, WaitingKind::HookEnded);
        assert_eq!(waiting.describe(), "Stop hook ended by SIGTERM");
    }

    #[test]
    fn a_wait_whose_harness_is_gone_leaves_the_marker_alone() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let mut turns = Vec::new();

        let result = wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| {
                // A respawned session's hook marks it while the orphan waits.
                let asked = Waiting::now(WaitingKind::Question, Some("Which DB?".into()));
                runtime::write_waiting(&root, "login", "reviewer", &asked).unwrap();
                Some(Ended::HarnessGone)
            },
        )
        .unwrap();

        assert_eq!(result, Decided::Ended(Ended::HarnessGone));
        assert_eq!(turns, [(AgentState::Idle, 0)]);
        let waiting = runtime::read_waiting(&root, "login", "reviewer").unwrap();
        assert_eq!(waiting.kind, WaitingKind::Question);
    }

    #[test]
    fn a_turn_end_clears_the_marker() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        let asked = Waiting::now(WaitingKind::Question, Some("Which DB?".into()));
        runtime::write_waiting(&root, "login", "reviewer", &asked).unwrap();
        send(&root);

        wait_and_decide(
            &root,
            "login",
            "reviewer",
            NO_SWEEP,
            None,
            &mut |_, _| {},
            |_| None,
        )
        .unwrap();
        assert_eq!(runtime::read_waiting(&root, "login", "reviewer"), None);
        assert!(runtime::last_activity(&root, "login", "reviewer").is_some());
    }

    // --- scheduled sends -------------------------------------------------

    /// Store a send to `recipient` in `login` that fell due a second ago.
    pub(super) fn due_send(root: &std::path::Path, recipient: &str) {
        let now = jiff::Timestamp::now();
        let send = runtime::scheduled::Scheduled {
            id: String::new(),
            due: now - jiff::SignedDuration::from_secs(1),
            created: now,
            scope: "login".into(),
            recipient: recipient.into(),
            sender: "lead".into(),
            home: Some(runtime::scheduled::ScheduledHome {
                root: root.to_path_buf(),
                scope: "login".into(),
            }),
            shell: false,
            body: "reminder".into(),
            failed: None,
            retrying_since: None,
        };
        runtime::scheduled::schedule(root, send).unwrap();
    }

    #[test]
    fn an_idle_waiter_delivers_a_send_due_to_another_agent() {
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let (root, session, scope) =
            crate::commands::agent_send::tests::setup_project_with_tmux(dir.path(), &server);
        server.spawn_fake_agent(&root, &session, &scope, "reviewer");
        let mdir = paths::messages_dir(&root);
        let pushed = std::cell::Cell::new(0);
        let mut polls = 0;
        let mut due = false;

        let result = wait_and_decide(
            &root,
            "login",
            "implementer",
            Sweeper {
                tmux_server: server.name(),
                on_delivered: &|| pushed.set(pushed.get() + 1),
                poll_prs: &|_| {},
            },
            Some(Duration::from_millis(10)),
            &mut |_, _| {},
            |_| {
                polls += 1;
                if !due {
                    due_send(&root, "reviewer");
                    due = true;
                }
                (polls > 2).then_some(Ended::HarnessGone)
            },
        )
        .unwrap();

        assert_eq!(result, Decided::Ended(Ended::HarnessGone));
        assert_eq!(crate::messages::unread_count(&mdir, "login", "reviewer"), 1);
        assert_eq!(pushed.get(), 1, "a delivery pushes");
        assert!(runtime::scheduled::list(&root).unwrap().is_empty());
    }

    #[test]
    fn a_send_due_to_the_waiters_own_agent_wakes_it() {
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let (root, session, scope) =
            crate::commands::agent_send::tests::setup_project_with_tmux(dir.path(), &server);
        server.spawn_fake_agent(&root, &session, &scope, "reviewer");
        due_send(&root, "reviewer");
        let mut turns = Vec::new();

        let answer = wait_and_decide(
            &root,
            "login",
            "reviewer",
            sweeper(&server),
            Some(Duration::from_millis(10)),
            &mut |state, unread| turns.push((state, unread)),
            |_| panic!("waited on a due send"),
        )
        .unwrap()
        .answer();

        assert_eq!(turns, [(AgentState::Busy, 1)]);
        assert!(answer.contains("lead@login"), "{answer}");
    }

    // --- busy parsing ----------------------------------------------------

    #[test]
    fn an_agy_turn_that_ends_with_subagents_running_is_busy() {
        let busy = |fully_idle: bool| {
            let payload = json!({"conversationId": "c1", "fullyIdle": fully_idle});
            parse_busy(&Harness::Antigravity.hook_payload(payload).to_string())
        };
        assert!(busy(false));
        assert!(!busy(true));
    }

    #[test]
    fn parse_busy_running_background_task() {
        let json = r#"{"background_tasks":[{"status":"running"}],"session_crons":[]}"#;
        assert!(parse_busy(json));
    }

    #[test]
    fn parse_busy_background_task_without_status_is_not_busy() {
        // Only a "running" background task counts; bare presence does not.
        let json = r#"{"background_tasks":[{"id":"bash_1"}],"session_crons":[]}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_pending_background_task_is_not_busy() {
        // Non-running statuses do not count as busy for background tasks.
        let json = r#"{"background_tasks":[{"status":"pending"}],"session_crons":[]}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_completed_background_task_is_not_busy() {
        // Terminal status → not running, so the never-idle message loop resumes
        // once the task has finished.
        let json = r#"{"background_tasks":[{"status":"completed"}],"session_crons":[]}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_mixed_background_tasks() {
        let json = r#"{"background_tasks":[{"status":"completed"},{"status":"running"}],"session_crons":[]}"#;
        assert!(parse_busy(json));
    }

    #[test]
    fn parse_busy_active_cron() {
        let json = r#"{"background_tasks":[],"session_crons":[{"status":"active"}]}"#;
        assert!(parse_busy(json));
    }

    #[test]
    fn parse_busy_cron_without_status_is_busy() {
        // Presence with no status → treat as active.
        let json = r#"{"background_tasks":[],"session_crons":[{"id":"c1"}]}"#;
        assert!(parse_busy(json));
    }

    #[test]
    fn parse_busy_terminal_cron_is_not_busy() {
        let json = r#"{"background_tasks":[],"session_crons":[{"status":"completed"}]}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_empty_arrays_is_not_busy() {
        let json = r#"{"background_tasks":[],"session_crons":[]}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_missing_fields_is_not_busy() {
        let json = r#"{"session_id":"abc","hook_event_name":"Stop"}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn parse_busy_empty_stdin_is_not_busy() {
        assert!(!parse_busy(""));
    }

    #[test]
    fn parse_busy_malformed_json_is_not_busy() {
        assert!(!parse_busy("not json at all"));
    }

    #[test]
    fn parse_busy_non_array_fields_is_not_busy() {
        // Defensive: non-array values must not panic, just mean "not busy".
        let json = r#"{"background_tasks":"oops","session_crons":42}"#;
        assert!(!parse_busy(json));
    }

    #[test]
    fn a_hook_ended_by_its_features_delete_leaves_no_state_behind() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());
        crate::state::agent::AgentRegistry::delete(&paths::agents_dir(&root), "login").unwrap();
        let mut told = Vec::new();

        runtime::log_stop_hook(&root, "login", "reviewer", "ended undecided");
        hook_ended(
            &root,
            "login",
            "reviewer",
            "ended by SIGHUP".into(),
            &mut |s, _| told.push(s),
        );

        assert!(!paths::pm_dir(&root).join("runtime/login").exists());
        assert!(told.is_empty());
    }

    #[test]
    fn a_hook_ended_by_its_projects_delete_leaves_no_state_behind() {
        let dir = tempdir().unwrap();
        let mut told = Vec::new();

        runtime::log_stop_hook(dir.path(), "main", "main", "ended undecided");
        hook_ended(
            dir.path(),
            "main",
            "main",
            "ended by SIGHUP".into(),
            &mut |s, _| told.push(s),
        );

        assert!(!paths::pm_dir(dir.path()).exists());
        assert!(told.is_empty());
    }
}
