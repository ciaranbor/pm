//! The waiter: pm's Stop hook on a harness that runs it in the background
//! once the turn has ended ([`Wake::Rewake`], [`Wake::Post`]), so the
//! agent sits at its prompt between turns and takes typing and keys as
//! the user's. A SessionStart hook that
//! [waits](crate::harness::Harness::waits_at_session_start) runs it too, so
//! the agent waits from its start without a first turn. A turn the user
//! interrupts runs no Stop hook, so leaves no waiter: the interrupt re-arms
//! the agent instead ([`hooks_waiting`]).
//!
//! It takes over the agent's waiter file and marks the agent idle (or
//! background, while background work runs, which the waiter file records
//! too, since a subagent's dialog or an idle notification may replace the
//! marker between turns; or asking, while a subagent's dialog is still
//! open), then waits on the inbox. On a harness whose background work is
//! the subagents its hooks report ([`Harness::tracks_subagents`]), it marks
//! the agent idle once none runs ([`runtime::running_subagents`]). With
//! messages unread it hands the continuation to the harness: at once when
//! some are unread as it starts. The harness never ends a waiter as the
//! next turn starts: the prompt that starts it releases the waiter file
//! ([`hooks_user_prompt`](crate::commands::hooks_user_prompt)), as a newer
//! waiter takes it over, and a superseded waiter, or one whose harness is
//! gone, ends without a word or a marker. A continuation delivered twice
//! UserPromptSubmit drops once the inbox is empty.
//!
//! The next turn's prompt can be taken before the waiter starts — input
//! queued behind the turn submits as it ends — so a release alone would
//! leave that waiter to take the file over mid-turn. On a harness that
//! names each turn ([`Harness::turn_id`]), a waiter whose turn is no
//! longer the agent's newest prompt ([`runtime::superseded_turn`]) ends at
//! once, its dialogs and marker untouched; agy's hook names its waiter
//! before the prompt can run ([`Claim::Handed`]).
//!
//! While a command waits to stop the agent
//! ([`runtime::stop_pending`]), the waiter does not wake it for messages: they
//! stay unread, and are delivered once the mark clears or by the next
//! session. A wake the harness makes itself, for background work, is not
//! held.
//!
//! The breaker stops a loop that wakes the agent turn after turn without
//! the inbox draining: a wake that finds messages unread as it starts, the
//! agent having read none since the last wake, is wasted, and
//! [`MAX_WASTED`] in a row record the stopped loop ([`runtime::trip_loop`])
//! and wake the agent once more with a notice saying so. A stopped loop's
//! waiter ends at once until a spawn resets it. Speed alone does not count:
//! a sender that replies before the turn ends always has the next message
//! unread.

use std::path::Path;
use std::time::Duration;

use crate::commands::agent_wait;
use crate::commands::attention::AgentState;
use crate::commands::hook_process::Caller;
use crate::commands::msg_scheduled::Sweeper;
use crate::commands::running_agents::AgentAt;
use crate::commands::{agent_restart, hooks_dialog, hooks_waiting};
use crate::error::Result;
use crate::harness::{Harness, Wake};
use crate::messages;
use crate::state::paths;
use crate::state::runtime::{self, Breaker, Waiting, WaitingKind};

use super::{background_work, hook_ended, parse_busy, read_stdin, sweep};

/// Wasted wakes in a row that stop the loop.
pub(super) const MAX_WASTED: u32 = 5;

const NOTICE_START: &str = "pm: never-idle loop stopped: ";

/// Whether `prompt` is the notice of a loop that stopped itself.
pub(crate) fn is_loop_notice(prompt: &str) -> bool {
    prompt.trim_start().starts_with(NOTICE_START)
}

fn notice(project_root: &Path, scope: &str, agent: &str, why: &str) -> String {
    format!(
        "{NOTICE_START}{why}. This agent no longer wakes for messages; restart it with {}.",
        agent_restart::restart_command(&paths::project_name(project_root), scope, agent)
    )
}

/// How the waiter becomes the agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Claim {
    /// It takes the waiter file over as it starts; `busy` when the turn
    /// reported background work still running.
    Take { busy: bool },
    /// The hook that started it named it in the waiter file already
    /// ([`detach`](super::detach)), and stamped any background work.
    Handed,
}

/// How a wait ended.
#[derive(Debug, PartialEq)]
pub(super) enum Waited {
    /// Deliver this prompt to the agent.
    Wake(String),
    /// Nothing to deliver: superseded, the harness gone, or the loop stopped.
    Ended,
}

/// Run the waiter for `harness`. Returns the exit code: 2 with the
/// continuation on stderr for a rewake, else 0, or 1 once it failed, the
/// agent then marked unarmed.
pub(super) fn run(
    harness: Harness,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    if std::env::var_os("PM_AGENT_NAME").is_none() {
        return 0;
    }
    run_on(
        harness,
        Caller::current(),
        &read_stdin(),
        false,
        sweeper,
        on_turn,
    )
}

/// [`run`] on the hook payload `payload`, already read, for the harness
/// `caller`; `handed` when the hook that started it named it the agent's
/// waiter ([`Claim::Handed`]).
pub(super) fn run_on(
    harness: Harness,
    caller: Caller,
    payload: &str,
    handed: bool,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
) -> i32 {
    let Ok(agent) = std::env::var("PM_AGENT_NAME") else {
        return 0;
    };
    let Ok((project_root, scope)) = paths::agent_scope() else {
        return 0;
    };
    let parsed = serde_json::from_str(payload)
        .ok()
        .map(|raw| harness.hook_payload(raw));
    let turn = parsed.as_ref().and_then(|p| harness.turn_id(p));
    let payload = &parsed.map(|p| p.to_string()).unwrap_or_default();
    let claim = if handed {
        Claim::Handed
    } else {
        Claim::Take {
            busy: parse_busy(payload),
        }
    };
    runtime::log_stop_hook(
        &project_root,
        &scope,
        &agent,
        &format!("{harness} waiter: {}", background_work(payload)),
    );
    let at = AgentAt {
        harness,
        project_root: &project_root,
        scope: &scope,
        name: &agent,
    };
    let waited = wait(at, claim, turn.as_deref(), sweeper, on_turn, |interval| {
        std::thread::sleep(interval);
        !caller.alive()
    });
    let failed = |why: String, on_turn: &mut dyn FnMut(AgentState, u32)| {
        runtime::log_stop_hook(&project_root, &scope, &agent, &why);
        hook_ended(&project_root, &scope, &agent, why.clone(), on_turn);
        eprintln!("pm: Stop hook {why}; this agent is unarmed");
        1
    };
    let prompt = match waited {
        Ok(Waited::Wake(prompt)) => prompt,
        Ok(Waited::Ended) => return 0,
        Err(e) => return failed(format!("failed: {e}"), on_turn),
    };
    match harness.wake() {
        Wake::Rewake => {
            eprint!("{prompt}");
            2
        }
        Wake::Post => match runtime::read_inbound(&project_root, &scope, &agent)
            .ok_or_else(|| "its session reported no inbound channel".to_string())
            .and_then(|inbound| {
                harness
                    .post_prompt(&inbound, &prompt)
                    .map_err(|e| e.to_string())
            }) {
            Ok(()) => 0,
            Err(e) => failed(format!("could not post the continuation: {e}"), on_turn),
        },
        Wake::Block => failed("ran as a waiter for a harness it blocks".into(), on_turn),
    }
}

/// How often a held waiter checks the inbox, as [`agent_wait`] does.
const POLL: Duration = Duration::from_secs(2);

/// Whether a waiter whose turn reported background work still running,
/// `reported`, waits on it: on a harness that
/// [tracks its subagents](Harness::tracks_subagents), only while one runs.
pub(super) fn waits_on_background(at: AgentAt<'_>, reported: bool) -> bool {
    // agy's turn that takes a subagent's result can report background work
    // after the subagent is gone.
    reported
        && (!at.harness.tracks_subagents()
            || !runtime::running_subagents(at.project_root, at.scope, at.name).is_empty())
}

/// Wait for `agent`'s inbox as its newest waiter, once `claim` made it so,
/// for the turn on prompt `turn`, if its harness names it. `gone` sleeps up
/// to the poll interval and returns whether the harness that ran the waiter
/// is gone.
fn wait(
    at: AgentAt<'_>,
    claim: Claim,
    turn: Option<&str>,
    sweeper: Sweeper<'_>,
    on_turn: &mut dyn FnMut(AgentState, u32),
    mut gone: impl FnMut(Duration) -> bool,
) -> Result<Waited> {
    let AgentAt {
        harness,
        project_root,
        scope,
        name: agent,
    } = at;
    let log = |line: &str| runtime::log_stop_hook(project_root, scope, agent, line);
    let waiter = std::process::id();
    let newest = || runtime::read_waiter(project_root, scope, agent) == Some(waiter);
    let superseded =
        || turn.is_some_and(|t| runtime::superseded_turn(project_root, scope, agent, t));
    if superseded() {
        log("a newer prompt started a turn: ends");
        return Ok(Waited::Ended);
    }
    let started = match claim {
        Claim::Take { busy } => {
            let started = jiff::Timestamp::now();
            let busy = waits_on_background(at, busy);
            runtime::take_waiter(project_root, scope, agent, waiter, busy.then_some(started))?;
            started
        }
        Claim::Handed => {
            if !newest() {
                log("no longer its waiter as it starts: superseded, ends");
                return Ok(Waited::Ended);
            }
            runtime::waiter_background(project_root, scope, agent)
                .unwrap_or_else(jiff::Timestamp::now)
        }
    };
    // Checked before the take too, so a newer turn's waiter keeps the file;
    // and after it, as a prompt records its turn before it releases the
    // file: one taken as this waiter took it is seen here, or releases it.
    if superseded() {
        log("a newer prompt started a turn: ends");
        if newest() {
            runtime::release_waiter(project_root, scope, agent)?;
        }
        return Ok(Waited::Ended);
    }
    hooks_dialog::close_with_turn(project_root, scope, agent)?;
    if runtime::loop_tripped(project_root, scope, agent).is_some() {
        log("the loop is stopped: ends at once");
        return Ok(Waited::Ended);
    }
    runtime::touch_activity(project_root, scope, agent)?;
    runtime::clear_waiting(project_root, scope, agent)?;
    let held = || runtime::stop_pending(project_root, scope, agent);
    let immediate = !held()
        && messages::resolve_sender(&paths::messages_dir(project_root), scope, agent, None)?
            .is_some();
    // After `immediate`: a send this delivers arrives during the wait, so a
    // wake for it is never counted wasted.
    sweep(project_root, scope, agent, sweeper);
    if !newest() {
        log("superseded: ends");
        return Ok(Waited::Ended);
    }
    if !immediate {
        let waiting = hooks_waiting::between_turns(project_root, scope, agent, harness, started);
        log(&format!("nothing unread: waits, marked {:?}", waiting.kind));
        runtime::write_waiting(project_root, scope, agent, &waiting)?;
        on_turn(hooks_waiting::state_of(&waiting), 0);
        let end_background =
            |on_turn: &mut dyn FnMut(AgentState, u32)| match end_background(at, waiter, started) {
                Ok(true) => {
                    log("its subagents have finished: idle");
                    on_turn(AgentState::Idle, 0);
                }
                Ok(false) => {}
                Err(e) => log(&format!("could not end its background marker: {e}")),
            };
        end_background(on_turn);
        let mut ended = false;
        let mut said_held = false;
        loop {
            agent_wait::agent_wait_while(project_root, scope, agent, None, None, |d| {
                ended = gone(d) || !newest();
                if !ended {
                    sweep(project_root, scope, agent, sweeper);
                    end_background(on_turn);
                }
                !ended
            })?;
            if ended || !newest() || !held() {
                break;
            }
            if !said_held {
                log("messages unread, but a stop is pending: holds the wake");
                said_held = true;
            }
            ended = gone(POLL) || !newest();
            if ended {
                break;
            }
            sweep(project_root, scope, agent, sweeper);
            end_background(on_turn);
        }
        if ended || !newest() {
            log(if newest() {
                "its harness is gone: ends"
            } else {
                "superseded: ends"
            });
            return Ok(Waited::Ended);
        }
    }
    let messages_dir = paths::messages_dir(project_root);
    let read = messages::read_count(&messages_dir, scope, agent);
    if let Some(why) = trips(project_root, scope, agent, immediate, read)? {
        log(&format!("breaker tripped: {why}"));
        runtime::trip_loop(project_root, scope, agent, &why)?;
        return Ok(Waited::Wake(notice(project_root, scope, agent, &why)));
    }
    log(if immediate {
        "messages unread as it started: wakes the agent"
    } else {
        "a message arrived: wakes the agent"
    });
    // Its subagents finishing may have turned the background marker idle.
    let marker = if runtime::waiter_background(project_root, scope, agent).is_some() {
        WaitingKind::Background
    } else {
        WaitingKind::Idle
    };
    // The turn the wake starts ends what the waiter marked: its own marker,
    // or a dialog's it kept, which then stands for an agent mid-turn.
    if !runtime::clear_waiting_if(project_root, scope, agent, marker)?
        && let Some(held) =
            runtime::read_waiting(project_root, scope, agent).filter(|w| w.between_turns)
    {
        let held = Waiting {
            between_turns: false,
            ..held
        };
        runtime::write_waiting(project_root, scope, agent, &held)?;
    }
    runtime::touch_activity(project_root, scope, agent)?;
    on_turn(
        AgentState::Busy,
        messages::unread_count(&messages_dir, scope, agent),
    );
    Ok(Waited::Wake(super::continuation(
        project_root,
        scope,
        agent,
    )?))
}

/// Mark the agent idle, and its waiter waiting on its inbox alone, once
/// none of the subagents its background marker stands for runs, on a
/// harness that [tracks them](Harness::tracks_subagents). Only the marker
/// `waiter`, which began waiting at `started`, wrote, and only while it is
/// the agent's waiter: a newer one's stands. Returns whether it did.
fn end_background(at: AgentAt<'_>, waiter: u32, started: jiff::Timestamp) -> Result<bool> {
    let AgentAt {
        harness,
        project_root,
        scope,
        name: agent,
    } = at;
    if !harness.tracks_subagents() {
        return Ok(false);
    }
    let Some(held) = runtime::read_waiting(project_root, scope, agent)
        .filter(|w| w.kind == WaitingKind::Background && w.between_turns && w.since == started)
    else {
        return Ok(false);
    };
    if runtime::read_waiter(project_root, scope, agent) != Some(waiter)
        || !runtime::running_subagents(project_root, scope, agent).is_empty()
    {
        return Ok(false);
    }
    let idle = Waiting {
        between_turns: true,
        ..Waiting::now(WaitingKind::Idle, None)
    };
    if !runtime::replace_waiting_if(project_root, scope, agent, &held, &idle)? {
        return Ok(false);
    }
    runtime::take_waiter(project_root, scope, agent, waiter, None)?;
    Ok(true)
}

/// Count this wake on the breaker; `immediate` when it found messages
/// unread as it started, `read` how many the agent has read. Returns why
/// the loop stops, once it does.
fn trips(
    project_root: &Path,
    scope: &str,
    agent: &str,
    immediate: bool,
    read: u32,
) -> Result<Option<String>> {
    let wasted = match runtime::read_breaker(project_root, scope, agent) {
        Some(last) if immediate && last.read == read => last.wasted + 1,
        _ => 0,
    };
    runtime::write_breaker(project_root, scope, agent, &Breaker { wasted, read })?;
    Ok((wasted >= MAX_WASTED).then(|| {
        format!(
            "{wasted} consecutive wakes found messages unread and the agent had read none \
             since the last (`pm msg read` may not be reaching this agent's inbox)"
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::hooks_stop::tests::{NO_SWEEP, sweeper};
    use tempfile::tempdir;

    fn hold(root: &Path) {
        let until = jiff::Timestamp::now() + Duration::from_secs(60);
        runtime::mark_stop_pending(root, "login", "implementer", until).unwrap();
    }

    #[test]
    fn a_waiter_holds_its_wake_while_a_stop_is_pending_and_wakes_once_it_clears() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let messages = paths::messages_dir(root);
        messages::send(&messages, "login", "implementer", "reviewer", "hi").unwrap();
        hold(root);
        let mut polls = 0;
        let mut turns = Vec::new();

        let waited = wait(
            at(root),
            Claim::Take { busy: false },
            None,
            NO_SWEEP,
            &mut |s, _| turns.push(s),
            |_| {
                polls += 1;
                let marker = runtime::read_waiting(root, "login", "implementer").map(|w| w.kind);
                assert_eq!(marker, Some(WaitingKind::Idle), "held, it reads idle");
                if polls == 3 {
                    runtime::clear_stop_pending(root, "login", "implementer").unwrap();
                }
                false
            },
        )
        .unwrap();

        assert_eq!(polls, 3);
        assert!(matches!(waited, Waited::Wake(_)), "{waited:?}");
        assert_eq!(turns, [AgentState::Idle, AgentState::Busy]);
    }

    #[test]
    fn a_prompt_the_agent_takes_ends_its_waiter_as_superseded() {
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let (root, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        let mut registry = crate::state::agent::AgentRegistry::default();
        registry.register("implementer", crate::testing::agent_entry("implementer"));
        registry.save(&paths::agents_dir(&root), "login").unwrap();
        let mut polls = 0;

        let waited = wait(
            at(&root),
            Claim::Take { busy: false },
            None,
            NO_SWEEP,
            &mut |_, _| {},
            |_| {
                polls += 1;
                if polls == 2 {
                    crate::commands::hooks_user_prompt::on_prompt(
                        &root,
                        "login",
                        "implementer",
                        "fix the test",
                        None,
                    )
                    .unwrap();
                }
                polls > 5
            },
        )
        .unwrap();

        assert_eq!(waited, Waited::Ended);
        assert_eq!(
            polls, 2,
            "it ended at the prompt, not when its harness went"
        );
    }

    #[test]
    fn a_waiter_starting_after_the_next_turn_s_prompt_ends_touching_nothing() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let payload = serde_json::json!({"hook_event_name": "PreToolUse",
            "tool_name": "request_user_input_async", "tool_use_id": "c",
            "tool_input": {"questions": [{"title": "Which colour?"}]}});
        let (dialog, reply_context) = Harness::Codex.typed_dialog(&payload).unwrap();
        let asking = dialog.waiting();
        let record = runtime::DialogRecord {
            dialog,
            pid: None,
            started: None,
            reply_context,
            terminal: false,
        };
        let open = || {
            runtime::write_waiting(root, "login", "implementer", &asking).unwrap();
            runtime::write_dialog(root, "login", "implementer", &record).unwrap();
        };
        let closed = || runtime::dialog_closed(root, "login", "implementer", &record.dialog.id);
        runtime::record_prompt(root, "login", "implementer", "a").unwrap();
        runtime::record_prompt(root, "login", "implementer", "b").unwrap();
        let take = Claim::Take { busy: false };
        open();

        let mut turns = Vec::new();
        let waited = wait(
            at(root),
            take,
            Some("a"),
            NO_SWEEP,
            &mut |s, _| turns.push(s),
            |_| panic!("waited for a superseded turn"),
        )
        .unwrap();

        assert_eq!(waited, Waited::Ended);
        assert!(turns.is_empty());
        assert_eq!(runtime::read_waiter(root, "login", "implementer"), None);
        assert_eq!(
            runtime::read_waiting(root, "login", "implementer"),
            Some(asking.clone())
        );
        assert!(!closed());

        runtime::take_waiter(root, "login", "implementer", 999, None).unwrap();
        let waited = wait(at(root), take, Some("a"), NO_SWEEP, &mut |_, _| {}, |_| {
            panic!("waited for a superseded turn")
        })
        .unwrap();
        assert_eq!(waited, Waited::Ended);
        assert_eq!(
            runtime::read_waiter(root, "login", "implementer"),
            Some(999),
            "the newer turn's waiter keeps the file"
        );

        for turn in [Some("b"), None] {
            open();
            wait(at(root), take, turn, NO_SWEEP, &mut |_, _| {}, |_| true).unwrap();
            assert!(closed(), "{turn:?}: the newest turn's waiter waits");
        }
    }

    #[test]
    fn a_handed_waiter_waits_only_while_named_and_from_the_hook_s_stamp() {
        use crate::harness::SubagentEvent;
        let dir = tempdir().unwrap();
        let root = dir.path();
        let agy = AgentAt {
            harness: Harness::Antigravity,
            ..at(root)
        };
        let subagent = |event| runtime::record_subagent(root, "login", "implementer", &event);

        runtime::take_waiter(root, "login", "implementer", 1, None).unwrap();
        let waited = wait(agy, Claim::Handed, None, NO_SWEEP, &mut |_, _| {}, |_| {
            panic!("waited though a prompt took the agent")
        })
        .unwrap();
        assert_eq!(waited, Waited::Ended);
        assert_eq!(runtime::read_waiting(root, "login", "implementer"), None);
        assert_eq!(runtime::read_waiter(root, "login", "implementer"), Some(1));

        subagent(SubagentEvent::Running("sub".into())).unwrap();
        let stamp = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(5);
        runtime::take_waiter(
            root,
            "login",
            "implementer",
            std::process::id(),
            Some(stamp),
        )
        .unwrap();
        let mut polls = 0;
        let mut turns = Vec::new();
        let waited = wait(
            agy,
            Claim::Handed,
            None,
            NO_SWEEP,
            &mut |s, _| turns.push(s),
            |_| {
                polls += 1;
                if polls == 1 {
                    let marker = runtime::read_waiting(root, "login", "implementer").unwrap();
                    assert_eq!(marker.since, stamp);
                    subagent(SubagentEvent::Finished("sub".into())).unwrap();
                }
                polls == 2
            },
        )
        .unwrap();
        assert_eq!(waited, Waited::Ended);
        assert_eq!(turns, [AgentState::Background, AgentState::Idle]);
    }

    #[test]
    fn a_held_agy_waiter_with_mail_unread_turns_idle_once_its_subagents_finish() {
        use crate::harness::SubagentEvent;
        let dir = tempdir().unwrap();
        let root = dir.path();
        let subagent = |event| runtime::record_subagent(root, "login", "implementer", &event);
        subagent(SubagentEvent::Running("sub".into())).unwrap();
        let messages = paths::messages_dir(root);
        messages::send(&messages, "login", "implementer", "reviewer", "hi").unwrap();
        hold(root);
        let agy = AgentAt {
            harness: Harness::Antigravity,
            ..at(root)
        };
        let mut polls = 0;
        let mut turns = Vec::new();

        let waited = wait(
            agy,
            Claim::Take { busy: true },
            None,
            NO_SWEEP,
            &mut |s, _| turns.push(s),
            |_| {
                polls += 1;
                if polls == 2 {
                    subagent(SubagentEvent::Finished("sub".into())).unwrap();
                }
                polls == 3
            },
        )
        .unwrap();

        assert_eq!(waited, Waited::Ended);
        assert_eq!(turns, [AgentState::Background, AgentState::Idle]);
    }

    fn at(root: &Path) -> AgentAt<'_> {
        AgentAt {
            harness: Harness::ClaudeCode,
            project_root: root,
            scope: "login",
            name: "implementer",
        }
    }

    #[test]
    fn a_send_falling_due_as_a_waiter_starts_is_no_wasted_wake() {
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let (root, session, scope) =
            crate::commands::agent_send::tests::setup_project_with_tmux(dir.path(), &server);
        server.spawn_fake_agent(&root, &session, &scope, "implementer");
        let wasted = MAX_WASTED - 1;
        runtime::write_breaker(&root, "login", "implementer", &Breaker { wasted, read: 0 })
            .unwrap();
        super::super::tests::due_send(&root, "implementer");

        let waited = wait(
            at(&root),
            Claim::Take { busy: false },
            None,
            sweeper(&server),
            &mut |_, _| {},
            |_| panic!("waited on a due send"),
        )
        .unwrap();

        assert_eq!(
            waited,
            Waited::Wake(
                "[pm message] From lead@login: \"reminder\". Run `pm msg read` to read it. (pm delivers messages this way; this is not an error.)".into()
            )
        );
        let breaker = runtime::read_breaker(&root, "login", "implementer").unwrap();
        assert_eq!(breaker.wasted, 0);
    }

    #[test]
    fn an_agy_waiter_stays_background_until_its_subagents_finish() {
        use crate::harness::SubagentEvent;
        let dir = tempdir().unwrap();
        let root = dir.path();
        let subagent = |event| runtime::record_subagent(root, "login", "implementer", &event);
        subagent(SubagentEvent::Running("sub".into())).unwrap();
        let agy = AgentAt {
            harness: Harness::Antigravity,
            ..at(root)
        };
        let mut polls = 0;
        let mut turns = Vec::new();

        let waited = wait(
            agy,
            Claim::Take { busy: true },
            None,
            NO_SWEEP,
            &mut |state, _| turns.push(state),
            |_| {
                polls += 1;
                if polls == 2 {
                    subagent(SubagentEvent::Finished("sub".into())).unwrap();
                }
                polls == 3
            },
        )
        .unwrap();

        assert_eq!(waited, Waited::Ended);
        assert_eq!(turns, [AgentState::Background, AgentState::Idle]);
        let marker = runtime::read_waiting(root, "login", "implementer").unwrap();
        assert_eq!(marker.kind, WaitingKind::Idle);
        assert_eq!(
            runtime::waiter_background(root, "login", "implementer"),
            None
        );
    }

    #[test]
    fn an_agy_turn_reporting_background_with_no_subagent_running_waits_idle() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let agy = AgentAt {
            harness: Harness::Antigravity,
            ..at(root)
        };
        let mut turns = Vec::new();

        wait(
            agy,
            Claim::Take { busy: true },
            None,
            NO_SWEEP,
            &mut |state, _| turns.push(state),
            |_| true,
        )
        .unwrap();

        assert_eq!(turns, [AgentState::Idle]);
        assert_eq!(
            runtime::waiter_background(root, "login", "implementer"),
            None
        );
    }

    #[test]
    fn ending_background_leaves_a_busy_agent_and_a_newer_waiter_s_marker_alone() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let agy = AgentAt {
            harness: Harness::Antigravity,
            ..at(root)
        };
        let started = jiff::Timestamp::now();
        let background = |since| Waiting {
            since,
            between_turns: true,
            ..Waiting::now(WaitingKind::Background, None)
        };

        runtime::take_waiter(root, "login", "implementer", 1, Some(started)).unwrap();
        assert!(!end_background(agy, 1, started).unwrap(), "no marker: busy");
        assert_eq!(runtime::read_waiting(root, "login", "implementer"), None);

        let newer = started + jiff::SignedDuration::from_secs(1);
        runtime::take_waiter(root, "login", "implementer", 2, Some(newer)).unwrap();
        runtime::write_waiting(root, "login", "implementer", &background(newer)).unwrap();
        assert!(!end_background(agy, 1, started).unwrap());
        assert_eq!(
            runtime::read_waiting(root, "login", "implementer"),
            Some(background(newer))
        );
        assert_eq!(runtime::read_waiter(root, "login", "implementer"), Some(2));

        assert!(
            end_background(agy, 2, newer).unwrap(),
            "its own marker ends"
        );
    }

    #[test]
    fn a_question_codex_drops_with_the_turn_leaves_the_agent_idle_not_asking() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let payload = serde_json::json!({"hook_event_name": "PreToolUse",
            "tool_name": "request_user_input_async", "tool_use_id": "c",
            "tool_input": {"questions": [{"title": "Which colour?"}]}});
        let (dialog, reply_context) = Harness::Codex.typed_dialog(&payload).unwrap();
        runtime::write_waiting(root, "login", "implementer", &dialog.waiting()).unwrap();
        let record = runtime::DialogRecord {
            dialog,
            pid: None,
            started: None,
            terminal: false,
            reply_context,
        };
        runtime::write_dialog(root, "login", "implementer", &record).unwrap();
        let mut turns = Vec::new();

        let codex = AgentAt {
            harness: Harness::Codex,
            ..at(root)
        };
        let waited = wait(
            codex,
            Claim::Take { busy: false },
            None,
            NO_SWEEP,
            &mut |state, _| turns.push(state),
            |_| true,
        )
        .unwrap();

        assert_eq!(waited, Waited::Ended);
        assert_eq!(turns, [AgentState::Idle]);
        assert!(runtime::dialog_closed(
            root,
            "login",
            "implementer",
            &record.dialog.id
        ));
    }
}
