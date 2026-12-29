//! `pm harness hooks user-prompt`: the user typing into an agent's window
//! answers a blocked scope, so the scope goes back to `wip`.
//!
//! Only the user's input resets it. pm's own prompts are ignored: the
//! launch prompts a codex agent starts with ([`is_launch_prompt`]), a
//! continuation however it came — posted or typed to re-arm the agent (see
//! `agent_rearm`), queued, or a rewake; the harness wraps a post and a
//! rewake ([`Harness::prompt_said`]) — and
//! the notice of a loop that stopped itself; so are prompts the harness
//! wrote itself ([`Harness::synthesized_prompt`]), a background task's end
//! among them. A `block` continuation runs no UserPromptSubmit. Blocked is
//! per scope, main included, so input to any of its agents resets it.
//!
//! A continuation that reaches an agent with nothing unread is dropped: it
//! is a duplicate — a re-arm, say — whose messages an earlier prompt took.
//! The hook blocks it (`{"decision":"block"}`), so no turn runs, and does
//! nothing else: the waiter that marked the agent idle still waits.
//!
//! Any other prompt, pm's own included, means the agent is working again,
//! so it closes the dialogs its harness drops on a prompt
//! ([`hooks_dialog::close_typed`]), clears the agent's waiting marker and
//! subagent set ([`runtime`]), claims a turn end its transcript recorded (an interrupt),
//! stamps its activity, and has its window published busy and its session
//! pushed. On a harness whose waiter runs beside the session
//! ([`Wake::Rewake`], [`Wake::Post`]: Claude Code, codex, and agy through
//! its PreInvocation hook) it also releases the waiter file: the
//! harness ends no waiter as a turn starts, so the last one would otherwise
//! wait through this turn and wake the agent in the middle of it, or keep
//! an interrupted agent reading idle with nothing to wake it.
//! The interrupt is claimed rather than left for the harness to bury under
//! the prompt: the push may read the transcript before the prompt reaches
//! it. A dialog the prompt does not close keeps it asking: a background
//! subagent's, or an MCP request only the terminal answers (a prompt posted
//! while one is up runs a whole turn beside it, verified on 2.1.353).
//!
//! The harness adds the hook's stdout to the model's context, so it prints
//! nothing but a block, and always exits 0.

use std::io::Read;
use std::path::Path;

use serde_json::json;

use crate::commands::agent_spawn::is_launch_prompt;
use crate::commands::attention::AgentState;
use crate::commands::feat_status::feat_status;
use crate::commands::hooks_dialog;
use crate::commands::hooks_stop;
use crate::commands::hooks_waiting;
use crate::commands::running_agents;
use crate::error::Result;
use crate::harness::{Harness, Wake};
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::feature::Progress;
use crate::state::paths;
use crate::state::runtime;
use crate::state::scope::TeamStatus;

/// What became of a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prompted {
    /// The agent works on it.
    Taken,
    /// A continuation with nothing unread, blocked.
    Dropped,
}

/// Run the hook. Always exit code 0, whatever happened. `on_prompt` gets
/// the agent's state and unread message count once it takes a prompt.
pub fn user_prompt(on_prompt: impl FnOnce(AgentState, u32)) -> i32 {
    match user_prompt_inner() {
        Ok(Some((Prompted::Taken, state, unread))) => on_prompt(state, unread),
        Ok(Some((Prompted::Dropped, ..))) => print!(
            "{}",
            json!({"decision": "block", "reason": "pm: dropped a wake for messages already read"})
        ),
        _ => {}
    }
    0
}

fn user_prompt_inner() -> Result<Option<(Prompted, AgentState, u32)>> {
    let Some(agent) = std::env::var("PM_AGENT_NAME")
        .ok()
        .filter(|a| !a.is_empty())
    else {
        return Ok(None);
    };
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&input) else {
        return Ok(None);
    };
    let Some(prompt) = payload.get("prompt").and_then(|p| p.as_str()) else {
        return Ok(None);
    };
    let (project_root, scope) = paths::agent_scope()?;
    let turn = AgentRegistry::load(&paths::agents_dir(&project_root), &scope)?
        .get(&agent)
        .and_then(|e| e.harness.turn_id(&payload));
    let prompted = on_prompt(&project_root, &scope, &agent, prompt, turn.as_deref())?;
    let state = runtime::read_waiting(&project_root, &scope, &agent)
        .map_or(AgentState::Busy, |w| hooks_waiting::state_of(&w));
    let unread = messages::unread_count(&paths::messages_dir(&project_root), &scope, &agent);
    Ok(Some((prompted, state, unread)))
}

/// Whether `prompt` to `agent`, running `harness`, is a continuation with
/// nothing unread, which the hook drops.
pub(crate) fn is_duplicate(
    harness: Option<Harness>,
    project_root: &Path,
    scope: &str,
    agent: &str,
    prompt: &str,
) -> bool {
    crate::messages::is_continuation(harness.map_or(prompt, |h| h.prompt_said(prompt)))
        && messages::unread_count(&paths::messages_dir(project_root), scope, agent) == 0
}

/// Any prompt to `agent`, starting the turn `turn` if its harness names
/// one: drop a continuation with nothing unread, else unblock its scope if
/// the prompt is the user's, then clear its marker, end stamp and denial
/// and claim its transcript's turn end. A dialog a prompt leaves up — a
/// subagent's, or one only the terminal answers — re-marks it asking, the
/// oldest first.
pub(crate) fn on_prompt(
    project_root: &Path,
    scope: &str,
    agent: &str,
    prompt: &str,
    turn: Option<&str>,
) -> Result<Prompted> {
    let registry = AgentRegistry::load(&paths::agents_dir(project_root), scope)?;
    let harness = registry.get(agent).map(|e| e.harness);
    if is_duplicate(harness, project_root, scope, agent, prompt) {
        return Ok(Prompted::Dropped);
    }
    on_user_prompt(project_root, scope, prompt, harness)?;
    if let Some(harness) = harness {
        hooks_dialog::close_typed(project_root, scope, agent, harness, prompt)?;
    }
    runtime::touch_activity(project_root, scope, agent)?;
    runtime::clear_waiting(project_root, scope, agent)?;
    runtime::clear_ended(project_root, scope, agent)?;
    runtime::clear_denial(project_root, scope, agent)?;
    runtime::clear_subagents(project_root, scope, agent)?;
    if let Some(turn) = turn {
        runtime::record_prompt(project_root, scope, agent, turn)?;
    }
    if harness.is_some_and(|h| h.wake() != Wake::Block) {
        runtime::release_waiter(project_root, scope, agent)?;
    }
    if let Some(harness) = harness
        && let Some(ended) = running_agents::waiting(project_root, scope, agent, harness)
        && let Some(id) = ended.entry
    {
        runtime::claim_turn_end(project_root, scope, agent, &id)?;
    }
    if let Some(harness) = harness
        && let Some(open) = hooks_dialog::on_screen(project_root, scope, agent, harness)
            .into_iter()
            .find(|r| r.terminal || r.dialog.subagent.is_some())
    {
        runtime::write_waiting(project_root, scope, agent, &open.dialog.waiting())?;
    }
    Ok(Prompted::Taken)
}

/// Whether `prompt` to an agent running `harness` is the user's: neither
/// one pm sent — a launch prompt, a continuation however it came, a stopped
/// loop's notice — nor one the harness wrote.
fn is_users(prompt: &str, harness: Option<Harness>) -> bool {
    let said = harness.map_or(prompt, |h| h.prompt_said(prompt));
    !is_launch_prompt(said)
        && !crate::messages::is_continuation(said)
        && !hooks_stop::is_loop_notice(said)
        && !harness.is_some_and(|h| h.synthesized_prompt(prompt))
}

/// Set `scope` back to `wip` if it is blocked and `prompt`, to an
/// agent running `harness`, is the user's. Returns whether it did.
fn on_user_prompt(
    project_root: &Path,
    scope: &str,
    prompt: &str,
    harness: Option<Harness>,
) -> Result<bool> {
    if !is_users(prompt, harness) {
        return Ok(false);
    }
    if TeamStatus::load(project_root, scope)?.progress != Progress::Blocked {
        return Ok(false);
    }
    feat_status(project_root, scope, Progress::Wip, None, None, None)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_spawn::{RESUME_PROMPT, SPAWN_PROMPT};
    use crate::testing::{TestServer, agent_entry};
    use tempfile::tempdir;

    fn state(project: &Path) -> TeamStatus {
        TeamStatus::load(project, "login").unwrap()
    }

    fn blocked_feature(dir: &Path) -> std::path::PathBuf {
        let (project, _, _) = TestServer::new().setup_project_with_feature_no_tmux(dir, "login");
        feat_status(
            &project,
            "login",
            Progress::Blocked,
            Some("which DB?"),
            Some("implementer"),
            crate::testing::NO_SERVER,
        )
        .unwrap();
        project
    }

    #[test]
    fn the_users_prompt_unblocks_the_feature_and_drops_the_reason_and_agent() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());

        assert!(on_user_prompt(&project, "login", "use postgres", None).unwrap());

        let state = state(&project);
        assert_eq!(state.progress, Progress::Wip);
        assert_eq!(state.blocked_reason, None);
        assert_eq!(state.blocked_by, None);
    }

    #[test]
    fn the_launch_prompts_leave_the_feature_blocked() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());

        assert!(!on_user_prompt(&project, "login", SPAWN_PROMPT, None).unwrap());
        assert!(!on_user_prompt(&project, "login", RESUME_PROMPT, None).unwrap());

        let state = state(&project);
        assert_eq!(state.progress, Progress::Blocked);
        assert_eq!(state.blocked_reason.as_deref(), Some("which DB?"));
    }

    #[test]
    fn a_re_arm_prompt_leaves_the_feature_blocked() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        crate::messages::send(
            &paths::messages_dir(&project),
            "login",
            "implementer",
            "reviewer",
            "hi",
        )
        .unwrap();
        let rearm = hooks_stop::continuation(&project, "login", "implementer").unwrap();

        assert!(!on_user_prompt(&project, "login", &rearm, None).unwrap());
        assert_eq!(state(&project).progress, Progress::Blocked);
        // The user quoting it in a longer prompt is still the user.
        let quoted = format!("why did you get \"{rearm}\"?");
        assert!(on_user_prompt(&project, "login", &quoted, None).unwrap());
    }

    #[test]
    fn a_feature_that_is_not_blocked_is_left_alone() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        std::fs::write(
            crate::commands::feat_summary::path(&project, "login").unwrap(),
            "notes",
        )
        .unwrap();
        feat_status(
            &project,
            "login",
            Progress::Ready,
            None,
            None,
            crate::testing::NO_SERVER,
        )
        .unwrap();

        assert!(!on_user_prompt(&project, "login", "one more thing", None).unwrap());
        assert_eq!(state(&project).progress, Progress::Ready);
    }

    #[test]
    fn the_users_prompt_in_main_unblocks_main_alone_and_pms_own_does_not() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        assert!(
            !on_user_prompt(&project, "main", "use postgres", None).unwrap(),
            "an unblocked main, which has no status file"
        );

        feat_status(
            &project,
            "main",
            Progress::Blocked,
            Some("next?"),
            Some("main"),
            crate::testing::NO_SERVER,
        )
        .unwrap();
        crate::messages::send(
            &paths::messages_dir(&project),
            "main",
            "main",
            "login",
            "ready",
        )
        .unwrap();
        let wake = hooks_stop::continuation(&project, "main", "main").unwrap();
        assert!(!on_user_prompt(&project, "main", &wake, None).unwrap());
        assert_eq!(
            TeamStatus::load(&project, "main").unwrap().progress,
            Progress::Blocked,
            "a notice that wakes main is pm's, not the user's"
        );

        assert!(on_user_prompt(&project, "main", "do search next", None).unwrap());
        assert_eq!(
            TeamStatus::load(&project, "main").unwrap(),
            TeamStatus::default()
        );
        assert_eq!(state(&project).progress, Progress::Blocked);
    }

    #[test]
    fn any_prompt_clears_the_agents_marker_end_and_denial_in_main_too() {
        use crate::state::runtime::{Waiting, WaitingKind};
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        let interrupted = Waiting::now(WaitingKind::Interrupted, None);

        runtime::write_waiting(&project, "main", "main", &interrupted).unwrap();
        runtime::mark_ended(&project, "main", "main", 4242).unwrap();
        let denial = runtime::Denial {
            detail: "Bash: git clean -fdx".into(),
            reason: None,
            since: jiff::Timestamp::now(),
            command: Some("git clean -fdx".into()),
        };
        runtime::write_denial(&project, "main", "main", &denial).unwrap();
        on_prompt(&project, "main", "main", "go on", None).unwrap();
        assert_eq!(runtime::read_waiting(&project, "main", "main"), None);
        assert_eq!(runtime::read_ended(&project, "main", "main"), None);
        assert_eq!(runtime::read_denial(&project, "main", "main"), None);

        runtime::write_waiting(&project, "login", "implementer", &interrupted).unwrap();
        on_prompt(&project, "login", "implementer", SPAWN_PROMPT, None).unwrap();
        assert_eq!(
            runtime::read_waiting(&project, "login", "implementer"),
            None
        );
        assert_eq!(state(&project).progress, Progress::Blocked);
    }

    #[test]
    fn a_prompt_ends_an_interrupt_the_transcript_still_shows() {
        use crate::commands::running_agents::waiting;
        use crate::state::runtime::{SessionPath, WaitingKind};
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        let mut registry = AgentRegistry::default();
        registry.register("implementer", agent_entry("implementer"));
        registry
            .save(&paths::agents_dir(&project), "login")
            .unwrap();
        let transcript = dir.path().join("session.jsonl");
        let interrupt =
            r#"{"type":"user","uuid":"u1","message":{"content":"[Request interrupted by user]"}}"#;
        std::fs::write(&transcript, format!("{interrupt}\n")).unwrap();
        runtime::write_session_path(
            &project,
            "login",
            "implementer",
            SessionPath::Transcript,
            Some(&transcript),
        )
        .unwrap();
        let at = || waiting(&project, "login", "implementer", Harness::ClaudeCode).map(|w| w.kind);
        assert_eq!(at(), Some(WaitingKind::Interrupted));

        on_prompt(&project, "login", "implementer", "keep going", None).unwrap();
        assert_eq!(at(), None, "busy before the prompt reaches the transcript");
    }

    fn register(project: &Path, harness: Harness) {
        use crate::state::agent::AgentEntry;
        let mut registry = AgentRegistry::default();
        registry.register(
            "implementer",
            AgentEntry {
                harness,
                ..agent_entry("implementer")
            },
        );
        registry.save(&paths::agents_dir(project), "login").unwrap();
    }

    /// Claude Code's prompts for a rewake carrying `reason`, naming the
    /// hook by its event, by pm's own command, whose quotes the reason must
    /// be found past (2.1.289), and as SessionStart's waiter (2.1.294).
    fn rewakes(reason: &str) -> Vec<String> {
        let command = crate::commands::hooks_install::stop_hook_command(Harness::ClaudeCode);
        [
            "\"Stop\"".to_string(),
            format!(": \"{command}\""),
            "\"SessionStart:startup\"".to_string(),
            "\"SessionStart:resume\"".to_string(),
        ]
        .iter()
        .map(|named| {
            format!(
                "<task-notification>\n<summary>Stop hook feedback</summary>\n<system-reminder>\n\
                 Stop hook blocking error from command{}{named}: {reason}\n</system-reminder>\n\
                 </task-notification>",
                if named.starts_with(':') { "" } else { " " }
            )
        })
        .collect()
    }

    #[test]
    fn a_continuation_with_nothing_unread_is_dropped_and_leaves_the_agent_idle() {
        use crate::state::runtime::{Waiting, WaitingKind};
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::ClaudeCode);
        let messages = paths::messages_dir(&project);
        crate::messages::send(&messages, "login", "implementer", "reviewer", "hi").unwrap();
        let continuation = hooks_stop::continuation(&project, "login", "implementer").unwrap();
        crate::messages::next(&messages, "login", "implementer", "reviewer@login").unwrap();
        let idle = Waiting::now(WaitingKind::Idle, None);
        runtime::write_waiting(&project, "login", "implementer", &idle).unwrap();
        runtime::take_waiter(&project, "login", "implementer", 7, None).unwrap();

        for prompt in std::iter::once(continuation.clone()).chain(rewakes(&continuation)) {
            assert_eq!(
                on_prompt(&project, "login", "implementer", &prompt, None).unwrap(),
                Prompted::Dropped
            );
            assert_eq!(
                runtime::read_waiting(&project, "login", "implementer"),
                Some(idle.clone())
            );
            assert_eq!(
                runtime::read_waiter(&project, "login", "implementer"),
                Some(7)
            );
        }
        assert_eq!(state(&project).progress, Progress::Blocked);
    }

    #[test]
    fn a_taken_prompt_supersedes_the_turn_before_and_a_dropped_one_does_not() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::ClaudeCode);
        let superseded = |turn| runtime::superseded_turn(&project, "login", "implementer", turn);
        on_prompt(&project, "login", "implementer", "go on", Some("t1")).unwrap();

        let messages = paths::messages_dir(&project);
        crate::messages::send(&messages, "login", "implementer", "reviewer", "hi").unwrap();
        let continuation = hooks_stop::continuation(&project, "login", "implementer").unwrap();
        crate::messages::next(&messages, "login", "implementer", "reviewer@login").unwrap();
        let dropped = on_prompt(&project, "login", "implementer", &continuation, Some("t2"));
        assert_eq!(dropped.unwrap(), Prompted::Dropped);
        assert!(!superseded("t1"));

        on_prompt(&project, "login", "implementer", "and this", Some("t2")).unwrap();
        assert!(superseded("t1"));
        assert!(!superseded("t2"));
    }

    #[test]
    fn a_taken_prompt_retires_the_waiter_only_where_it_runs_beside_the_session() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        for (harness, retired) in [
            (Harness::ClaudeCode, true),
            (Harness::Codex, true),
            (Harness::Antigravity, true),
            (Harness::OpenCode, false),
        ] {
            register(&project, harness);
            runtime::take_waiter(&project, "login", "implementer", 7, None).unwrap();
            on_prompt(&project, "login", "implementer", "go on", None).unwrap();
            assert_eq!(
                runtime::read_waiter(&project, "login", "implementer"),
                (!retired).then_some(7),
                "{harness}"
            );
        }
    }

    #[test]
    fn a_background_tasks_end_is_not_the_user() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::ClaudeCode);
        let notification = "<task-notification>\n<task-id>bdfpbsu9n</task-id>\n\
            <status>completed</status>\n<summary>Background command \"Run tests\" \
            completed (exit code 0)</summary>\n</task-notification>";

        assert_eq!(
            on_prompt(&project, "login", "implementer", notification, None).unwrap(),
            Prompted::Taken
        );
        assert_eq!(state(&project).progress, Progress::Blocked);
    }

    #[test]
    fn a_wake_with_messages_unread_is_taken_and_leaves_the_feature_blocked() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::ClaudeCode);
        let messages = paths::messages_dir(&project);
        crate::messages::send(&messages, "login", "implementer", "reviewer", "hi").unwrap();
        let continuation = hooks_stop::continuation(&project, "login", "implementer").unwrap();

        for prompt in std::iter::once(continuation.clone()).chain(rewakes(&continuation)) {
            assert_eq!(
                on_prompt(&project, "login", "implementer", &prompt, None).unwrap(),
                Prompted::Taken
            );
        }
        let notice = "pm: never-idle loop stopped: 5 wakes read nothing. This agent no longer \
                      wakes for messages; restart it with `pm agent restart implementer`.";
        for prompt in rewakes(notice) {
            assert_eq!(
                on_prompt(&project, "login", "implementer", &prompt, None).unwrap(),
                Prompted::Taken
            );
        }
        assert_eq!(state(&project).progress, Progress::Blocked);

        // On a harness that wraps no wake, the wrapping is the user's text.
        register(&project, Harness::Codex);
        on_prompt(
            &project,
            "login",
            "implementer",
            &rewakes(&continuation)[1],
            None,
        )
        .unwrap();
        assert_eq!(state(&project).progress, Progress::Wip);
    }

    #[test]
    fn a_prompt_closes_a_codex_question_answering_it_only_when_it_is_the_reply() {
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::Codex);
        let ask = || {
            let payload = json!({"hook_event_name": "PreToolUse",
                "tool_name": "request_user_input_async", "tool_use_id": "call_9Xk2",
                "tool_input": {"questions": [{"title": "Which colour?"}]}});
            let (dialog, reply_context) = Harness::Codex.typed_dialog(&payload).unwrap();
            runtime::write_waiting(&project, "login", "implementer", &dialog.waiting()).unwrap();
            let record = runtime::DialogRecord {
                dialog,
                pid: None,
                started: None,
                terminal: false,
                reply_context,
            };
            runtime::write_dialog(&project, "login", "implementer", &record).unwrap();
            record
        };
        // As codex's panel submitted it, live.
        let reply = "<send_user_message_question_reply>\n[{\"answer\":\"Blue\",\
            \"question\":\"Which colour?\",\
            \"questionItemId\":\"[\\\"request_user_input_async\\\",\\\"call_9Xk2\\\",0]\"}]\n\
            </send_user_message_question_reply>";

        let answered = ask();
        assert_eq!(
            on_prompt(&project, "login", "implementer", reply, None).unwrap(),
            Prompted::Taken
        );
        assert!(runtime::dialog_answer_taken(
            &project,
            "login",
            "implementer",
            &answered.dialog.id
        ));
        assert_eq!(
            runtime::read_waiting(&project, "login", "implementer"),
            None
        );
        assert_eq!(state(&project).progress, Progress::Wip, "the user's answer");

        let dropped = ask();
        on_prompt(&project, "login", "implementer", "skip that", None).unwrap();
        assert!(runtime::dialog_closed(
            &project,
            "login",
            "implementer",
            &dropped.dialog.id
        ));
        assert!(!runtime::dialog_answer_taken(
            &project,
            "login",
            "implementer",
            &dropped.dialog.id
        ));
    }

    #[test]
    fn a_prompt_leaves_the_agent_asking_for_a_dialog_it_does_not_close() {
        use crate::state::runtime::WaitingKind;
        let dir = tempdir().unwrap();
        let project = blocked_feature(dir.path());
        register(&project, Harness::ClaudeCode);
        let open = |payload: serde_json::Value, terminal: bool| {
            let (dialog, reply_context) = match terminal {
                true => Harness::ClaudeCode.terminal_dialog(&payload),
                false => Harness::ClaudeCode.dialog(&payload),
            }
            .unwrap();
            runtime::write_waiting(&project, "login", "implementer", &dialog.waiting()).unwrap();
            let record = runtime::DialogRecord {
                dialog,
                pid: (!terminal).then(std::process::id),
                started: None,
                terminal,
                reply_context,
            };
            runtime::write_dialog(&project, "login", "implementer", &record).unwrap();
            record
        };
        let marker = || runtime::read_waiting(&project, "login", "implementer");

        open(
            json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash",
                   "tool_input": {"command": "ls"}}),
            false,
        );
        on_prompt(&project, "login", "implementer", "go on", None).unwrap();
        assert_eq!(marker(), None, "the main thread's dialog: busy");

        let subagents = open(
            json!({"hook_event_name": "PermissionRequest", "agent_id": "a1",
                   "tool_name": "Bash", "tool_input": {"command": "touch a"}}),
            false,
        );
        let mut idle = runtime::Waiting::now(WaitingKind::Idle, None);
        idle.between_turns = true;
        runtime::write_waiting(&project, "login", "implementer", &idle).unwrap();
        on_prompt(&project, "login", "implementer", "go on", None).unwrap();
        let at = marker().expect("asking");
        assert_eq!(at, subagents.dialog.waiting());
        assert!(!at.between_turns, "the prompt runs a turn");

        runtime::close_dialog(
            &project,
            "login",
            "implementer",
            &subagents.dialog.id,
            false,
        )
        .unwrap();
        let elicitation = open(
            json!({"hook_event_name": "Elicitation", "mcp_server_name": "elicit",
                   "message": "Pick a colour", "mode": "form"}),
            true,
        );
        on_prompt(&project, "login", "implementer", "go on", None).unwrap();
        assert_eq!(marker(), Some(elicitation.dialog.waiting()));
    }
}
