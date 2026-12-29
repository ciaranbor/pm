//! `pm harness hooks session-start` — the SessionStart hook handler.
//!
//! Called by the harness when a session starts, resumes, or is compacted.
//! Reads JSON from stdin, extracts the `session_id`, and writes it to
//! the agent registry so that dead agents can be resumed later. For a
//! harness with no launch-time role channel (codex), it also prints the
//! agent's composed prompt — definition body, baseline, notice boards — as
//! `additionalContext`, so the role re-applies on every start and resume.
//! A started session is past any startup dialog, so it also clears the
//! agent's waiting marker and end stamp and stamps its activity. On a
//! harness whose SessionStart hook [waits](Harness::waits_at_session_start)
//! it then runs the waiter ([`hooks_stop::wait_from`]) — in this hook, not an entry
//! of its own: the harness runs an event's hooks in parallel, and clearing
//! the marker could erase the idle one the waiter just wrote. It does not
//! run one for a session its spawn launched with a prompt
//! ([`runtime::set_launch_prompt`]): that turn's Stop starts the waiter,
//! and one started now would read the agent idle mid-turn.
//!
//! A compaction (`source: compact`) is no start: the session runs on, and
//! the hook neither clears the marker, stamps the start, nor starts a
//! waiter. Claude Code
//! compacts mid-turn, and idle too (2.1.294, "Compacted while idle"), where
//! the waiter of the last turn still holds the agent: clearing its idle
//! marker would leave an armed agent reading busy.
//!
//! On a harness whose start hook fires before every model call
//! ([`Harness::start_hook_repeats`], agy's PreInvocation), it records the
//! start only at the first call since the agent's launch; every later
//! call, a subagent's included, only stamps the agent's activity, which is
//! all that shows a long agy turn at work. A later call that opens
//! a turn the user typed ([`Harness::typed_prompt`]) in the agent's own
//! conversation does what UserPromptSubmit does on other harnesses
//! ([`hooks_user_prompt`]), which agy lacks; one no typed prompt opened
//! ends the idle or background marker its waiter left. A subagent's call
//! records the subagent running ([`Harness::subagent_event`]).
//!
//! Non-agent sessions (no `PM_AGENT_NAME` env var) are silently ignored.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::commands::hooks_dialog;
#[cfg(doc)]
use crate::commands::hooks_stop;
use crate::commands::hooks_user_prompt;
use crate::error::Result;
use crate::harness::Harness;
use crate::state::agent::AgentRegistry;
use crate::state::paths;
use crate::state::runtime::{self, SessionPath, WaitingKind};
use crate::state::workflow;

/// What is left to do once the start is recorded.
pub enum Started {
    /// Exit 0.
    Done,
    /// Exit 0: a [repeating](Harness::start_hook_repeats) start hook found
    /// the start already recorded, and only stamped the agent's activity.
    Repeated,
    /// Exit 0: a repeating start hook found the user typing a turn, and did
    /// for it what UserPromptSubmit does; the agent, with this many
    /// messages unread, is busy.
    Prompted(u32),
    /// Exit 0: a repeating start hook found the agent's own conversation
    /// running a turn no prompt opened while its waiter had it idle or in
    /// the background; the agent, with this many messages unread, is busy.
    Resumed(u32),
    /// Run `harness`'s waiter ([`hooks_stop::wait_from`]) on the hook's
    /// payload.
    Wait { harness: Harness, payload: String },
}

/// Run the SessionStart hook logic, which always succeeds.
///
/// Prints nothing unless the agent's harness takes its prompt through this
/// hook.
pub fn session_start() -> Started {
    // Non-agent sessions: silently succeed.
    if std::env::var("PM_AGENT_NAME").is_err() {
        return Started::Done;
    }
    // A failure — not a pm project, or malformed input — stays silent:
    // hooks should be invisible to non-pm sessions.
    let started = session_start_inner().and_then(|(project_root, feature, agent, input)| {
        start(&project_root, &feature, &agent, input)
    });
    match started {
        Ok((started, output)) => {
            if let Some(output) = output {
                print!("{output}");
            }
            started
        }
        Err(_) => Started::Done,
    }
}

fn session_start_inner() -> Result<(PathBuf, String, String, String)> {
    let agent_name = std::env::var("PM_AGENT_NAME")
        .map_err(|_| crate::error::PmError::Messaging("no PM_AGENT_NAME".into()))?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let (project_root, feature) = paths::agent_scope()?;
    Ok((project_root, feature, agent_name, input))
}

/// The hook for `agent_name` of `feature` on payload `input`: what is left
/// to do, and what to print.
fn start(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    input: String,
) -> Result<(Started, Option<String>)> {
    let registry = AgentRegistry::load(&paths::agents_dir(project_root), feature)?;
    let Some(entry) = registry.get(agent_name) else {
        return Ok((Started::Done, None));
    };
    let harness = entry.harness;
    let raw: serde_json::Value = serde_json::from_str(&input)
        .map_err(|e| crate::error::PmError::Messaging(format!("invalid JSON from stdin: {e}")))?;
    let normalized = harness.hook_payload(raw);
    let payload = parse_payload(&normalized.to_string())?;
    if repeated(project_root, feature, agent_name, harness) {
        if payload.session_id != entry.session_id {
            runtime::touch_activity(project_root, feature, agent_name)?;
            if let Some(event) = harness.subagent_event(&normalized, &entry.session_id) {
                runtime::record_subagent(project_root, feature, agent_name, &event)?;
            }
            return Ok((Started::Repeated, None));
        }
        let Some(prompt) = harness.typed_prompt(&normalized) else {
            return Ok((resumed(project_root, feature, agent_name)?, None));
        };
        hooks_user_prompt::on_prompt(project_root, feature, agent_name, &prompt, None)?;
        let unread =
            crate::messages::unread_count(&paths::messages_dir(project_root), feature, agent_name);
        return Ok((Started::Prompted(unread), None));
    }

    let Some((harness, definition)) = record_start(project_root, feature, agent_name, &payload)?
    else {
        return Ok((Started::Done, None));
    };
    let output = hook_output(project_root, harness, &definition)?;
    let waits = harness.waits_at_session_start()
        && !compacted(&payload)
        && !runtime::take_launch_prompt(project_root, feature, agent_name);
    let started = if waits {
        Started::Wait {
            harness,
            payload: input,
        }
    } else {
        Started::Done
    };
    Ok((started, output))
}

/// A model call of the agent's own conversation that no typed prompt
/// opened, on a [repeating](Harness::start_hook_repeats) start hook: a turn
/// pm's wake started, which cleared the marker already, or one the harness
/// started with a subagent's result. Either way the agent is busy, not at
/// the idle or background marker its waiter left, and that waiter, which
/// the harness keeps running, is done.
fn resumed(project_root: &Path, feature: &str, agent: &str) -> Result<Started> {
    runtime::touch_activity(project_root, feature, agent)?;
    runtime::release_waiter(project_root, feature, agent)?;
    let mut cleared = false;
    for kind in [WaitingKind::Idle, WaitingKind::Background] {
        cleared |= runtime::clear_waiting_if(project_root, feature, agent, kind)?;
    }
    if !cleared {
        return Ok(Started::Repeated);
    }
    let unread = crate::messages::unread_count(&paths::messages_dir(project_root), feature, agent);
    Ok(Started::Resumed(unread))
}

/// Whether this run of a [repeating](Harness::start_hook_repeats) start
/// hook comes after the agent's start was recorded since its launch: a
/// later model call of its conversation, or any of a subagent's, whose
/// hooks run with the agent's environment.
fn repeated(project_root: &Path, feature: &str, agent: &str, harness: Harness) -> bool {
    harness.start_hook_repeats() && runtime::started_at(project_root, feature, agent).is_some()
}

fn compacted(payload: &Payload) -> bool {
    payload.source.as_deref() == Some("compact")
}

/// What the hook prints for this agent's harness: the composed prompt for
/// a harness that injects it here, nothing otherwise.
fn hook_output(project_root: &Path, harness: Harness, definition: &str) -> Result<Option<String>> {
    if !harness.injects_prompt_at_session_start() {
        return Ok(None);
    }
    let context = injected_context(project_root, definition)?;
    Ok(context.and_then(|c| harness.session_start_output(&c)))
}

/// The agent's definition body (unless it is the vanilla agent) followed by
/// the baseline-and-notices text — what Claude Code gets from `--agent` and
/// `--append-system-prompt-file`. `None` when neither exists.
fn injected_context(project_root: &Path, definition: &str) -> Result<Option<String>> {
    let home = paths::home_dir().ok();
    let body = if workflow::is_vanilla(definition) {
        None
    } else {
        workflow::definition_body(project_root, definition, home.as_deref())?
    };
    let baseline = crate::notice::compose_spawn_prompt_text(project_root)?;
    Ok(match (body, baseline) {
        (None, None) => None,
        (Some(b), None) => Some(b),
        (None, Some(t)) => Some(t),
        (Some(b), Some(t)) => Some(format!("{}\n\n{t}", b.trim_end())),
    })
}

/// What the hook reads of its payload.
#[derive(Debug, PartialEq, Eq)]
struct Payload {
    session_id: String,
    transcript: Option<PathBuf>,
    /// Why the session started: `startup`, `resume`, `clear`, `compact`.
    source: Option<String>,
}

fn parse_payload(json_str: &str) -> crate::error::Result<Payload> {
    let parsed: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|e| crate::error::PmError::Messaging(format!("invalid JSON from stdin: {e}")))?;

    let session_id = parsed
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            crate::error::PmError::Messaging("missing or non-string session_id in input".into())
        })?;

    if session_id.is_empty() {
        return Err(crate::error::PmError::Messaging(
            "empty session_id in input".into(),
        ));
    }

    Ok(Payload {
        session_id: session_id.to_string(),
        transcript: parsed
            .get("transcript_path")
            .and_then(|v| v.as_str())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from),
        source: parsed
            .get("source")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

/// Stamp the agent's activity and, unless the session was compacted, its
/// start, clearing its waiting marker; record its session paths and inbound
/// channel, and update its
/// session_id in the registry, returning the harness and effective definition its entry records. An
/// unregistered agent is left alone (`None`): the spawn registers before
/// launching, so this is a non-pm session.
fn record_start(
    project_root: &Path,
    feature: &str,
    agent_name: &str,
    payload: &Payload,
) -> Result<Option<(Harness, String)>> {
    let recorded = AgentRegistry::update(&paths::agents_dir(project_root), feature, |registry| {
        Ok(registry.get_mut(agent_name).map(|entry| {
            entry.session_id = payload.session_id.clone();
            (
                entry.harness,
                entry.effective_definition(agent_name).to_string(),
            )
        }))
    })?;
    let Some((harness, _)) = &recorded else {
        return Ok(None);
    };
    runtime::touch_activity(project_root, feature, agent_name)?;
    if !compacted(payload) {
        runtime::mark_started(project_root, feature, agent_name)?;
        runtime::clear_waiting(project_root, feature, agent_name)?;
        runtime::clear_ended(project_root, feature, agent_name)?;
        hooks_dialog::close_terminal(project_root, feature, agent_name)?;
    }
    let session_path = |which, path: Option<&Path>| {
        runtime::write_session_path(project_root, feature, agent_name, which, path)
    };
    session_path(SessionPath::Transcript, payload.transcript.as_deref())?;
    let config_dir = harness
        .config_dir_env()
        .and_then(std::env::var_os)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    session_path(SessionPath::ConfigDir, config_dir.as_deref())?;
    runtime::write_inbound(
        project_root,
        feature,
        agent_name,
        harness
            .inbound(project_root, feature, agent_name, &payload.session_id)
            .as_ref(),
    )?;
    Ok(recorded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Harness;
    use crate::state::agent::AgentEntry;
    use crate::testing::agent_entry;
    use tempfile::tempdir;

    fn started(session_id: &str) -> Payload {
        Payload {
            session_id: session_id.to_string(),
            transcript: None,
            source: None,
        }
    }

    fn setup_project_with_agent(
        dir: &std::path::Path,
        feature: &str,
        agent_name: &str,
    ) -> std::path::PathBuf {
        setup_project_with_agent_on(dir, feature, agent_name, None, Harness::ClaudeCode)
    }

    fn setup_project_with_agent_on(
        dir: &std::path::Path,
        feature: &str,
        agent_name: &str,
        agent_definition: Option<&str>,
        harness: Harness,
    ) -> std::path::PathBuf {
        let root = dir.to_path_buf();
        std::fs::create_dir_all(root.join(".pm/features")).unwrap();
        std::fs::write(root.join(format!(".pm/features/{feature}.toml")), "").unwrap();

        let agents_dir = root.join(".pm/agents");
        let mut registry = AgentRegistry::default();
        registry.register(
            agent_name,
            AgentEntry {
                agent_definition: agent_definition.map(String::from),
                harness,
                ..agent_entry(agent_name)
            },
        );
        registry.save(&agents_dir, feature).unwrap();

        root
    }

    fn write_project_def(root: &std::path::Path, name: &str, body: &str) {
        let dir = paths::main_worktree(root).join(".agents/agents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.md")), body).unwrap();
    }

    fn additional_context(output: &str) -> String {
        let parsed: serde_json::Value = serde_json::from_str(output).unwrap();
        assert_eq!(
            parsed["hookSpecificOutput"]["hookEventName"], "SessionStart",
            "{output}"
        );
        parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn claude_code_agent_prints_nothing() {
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent(dir.path(), "login", "reviewer");
        write_project_def(&root, "reviewer", "# Reviewer");
        let (harness, definition) = record_start(&root, "login", "reviewer", &started("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (harness, definition.as_str()),
            (Harness::ClaudeCode, "reviewer")
        );
        assert_eq!(hook_output(&root, harness, &definition).unwrap(), None);
        // An unregistered agent is not a pm agent at all.
        assert_eq!(
            record_start(&root, "login", "ghost", &started("s1")).unwrap(),
            None
        );
    }

    #[test]
    fn a_started_session_is_up_and_past_its_startup_dialog() {
        use crate::state::runtime::{Waiting, WaitingKind};
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent(dir.path(), "login", "reviewer");
        let startup = Waiting::now(WaitingKind::Startup, None);
        runtime::write_waiting(&root, "login", "reviewer", &startup).unwrap();
        assert_eq!(runtime::started_at(&root, "login", "reviewer"), None);

        record_start(&root, "login", "reviewer", &started("s1")).unwrap();

        assert_eq!(runtime::read_waiting(&root, "login", "reviewer"), None);
        assert!(runtime::last_activity(&root, "login", "reviewer").is_some());
        assert!(
            runtime::started_at(&root, "login", "reviewer").is_some(),
            "the launch check reads the session as up"
        );

        runtime::mark_ended(&root, "login", "reviewer", 4242).unwrap();
        let payload = serde_json::json!({"hook_event_name": "Elicitation",
                                         "mcp_server_name": "elicit", "message": "Pick"});
        let (dialog, reply_context) = Harness::ClaudeCode.terminal_dialog(&payload).unwrap();
        let elicitation = runtime::DialogRecord {
            dialog,
            pid: None,
            started: None,
            terminal: true,
            reply_context,
        };
        runtime::write_dialog(&root, "login", "reviewer", &elicitation).unwrap();
        let compact = Payload {
            source: Some("compact".into()),
            ..started("s1")
        };
        record_start(&root, "login", "reviewer", &compact).unwrap();
        assert_eq!(
            runtime::read_ended(&root, "login", "reviewer"),
            Some(4242),
            "a compaction is no start"
        );
        assert_eq!(
            runtime::read_dialogs(&root, "login", "reviewer"),
            std::slice::from_ref(&elicitation),
            "an MCP request outlives a compaction"
        );
        record_start(&root, "login", "reviewer", &started("s2")).unwrap();
        assert_eq!(runtime::read_ended(&root, "login", "reviewer"), None);
        assert!(runtime::dialog_closed(
            &root,
            "login",
            "reviewer",
            &elicitation.dialog.id
        ));
    }

    #[test]
    fn codex_agent_gets_its_definition_body_and_baseline_as_context() {
        crate::commands::skills::install_global().unwrap();
        let baseline =
            std::fs::read_to_string(paths::home_dir().unwrap().join(".agents/pm-baseline.md"))
                .unwrap();
        let dir = tempdir().unwrap();
        // A named agent: the alias `backend` runs the `implementer` definition.
        let root = setup_project_with_agent_on(
            dir.path(),
            "login",
            "backend",
            Some("implementer"),
            Harness::Codex,
        );
        write_project_def(
            &root,
            "implementer",
            "---\nname: implementer\n---\n# Implementer\n\nBuild things.\n",
        );

        let (harness, definition) = record_start(&root, "login", "backend", &started("s1"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (harness, definition.as_str()),
            (Harness::Codex, "implementer")
        );
        let out = hook_output(&root, harness, &definition)
            .unwrap()
            .expect("codex agents get context");
        assert_eq!(
            additional_context(&out),
            format!("# Implementer\n\nBuild things.\n\n{baseline}")
        );

        // With a project notice board the same composed text Claude Code
        // gets as a prompt file follows the definition body.
        std::fs::write(root.join(".pm/notices.md"), "Never force-push.\n").unwrap();
        let composed = crate::notice::compose_spawn_prompt_text(&root)
            .unwrap()
            .unwrap();
        assert_ne!(composed, baseline);
        assert!(composed.starts_with(baseline.trim_end()), "{composed}");
        assert!(
            composed.ends_with("# Notice board — project\nNever force-push.\n"),
            "{composed}"
        );
        let out = hook_output(&root, harness, &definition).unwrap().unwrap();
        assert_eq!(
            additional_context(&out),
            format!("# Implementer\n\nBuild things.\n\n{composed}")
        );
    }

    #[test]
    fn codex_vanilla_agent_gets_the_baseline_only() {
        crate::commands::skills::install_global().unwrap();
        let baseline =
            std::fs::read_to_string(paths::home_dir().unwrap().join(".agents/pm-baseline.md"))
                .unwrap();
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent_on(dir.path(), "login", "plain", None, Harness::Codex);
        // Even a same-named definition file is ignored for the vanilla agent.
        write_project_def(&root, "plain", "# should not appear");
        let out = hook_output(&root, Harness::Codex, "plain")
            .unwrap()
            .unwrap();
        assert_eq!(additional_context(&out), baseline);
    }

    #[test]
    fn parse_session_id_from_valid_json() {
        let json = r#"{"session_id":"abc123","cwd":"/tmp","hook_event_name":"SessionStart"}"#;
        assert_eq!(parse_payload(json).unwrap(), started("abc123"));
        let json = r#"{"session_id":"abc123","transcript_path":"/t/abc123.jsonl"}"#;
        assert_eq!(
            parse_payload(json).unwrap().transcript,
            Some(PathBuf::from("/t/abc123.jsonl"))
        );
    }

    #[test]
    fn a_recorded_transcript_is_forgotten_by_the_next_spawn() {
        use crate::commands::agent_spawn::agent_spawn;
        let server = crate::testing::TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        agent_spawn(&project, "login", "reviewer", None, None, server.name()).unwrap();
        let transcript =
            || runtime::read_session_path(&project, "login", "reviewer", SessionPath::Transcript);

        let payload = Payload {
            transcript: Some(dir.path().join("old.jsonl")),
            ..started("s1")
        };
        record_start(&project, "login", "reviewer", &payload).unwrap();
        assert_eq!(transcript(), Some(dir.path().join("old.jsonl")));

        let session = crate::tmux::session_name(&project_name, "login");
        let window = crate::tmux::find_window(server.name(), &session, "reviewer")
            .unwrap()
            .unwrap();
        crate::tmux::kill_window(server.name(), &window).unwrap();
        agent_spawn(&project, "login", "reviewer", None, None, server.name()).unwrap();
        assert_eq!(transcript(), None);
    }

    #[test]
    fn parse_session_id_missing_field() {
        let json = r#"{"cwd":"/tmp"}"#;
        assert!(parse_payload(json).is_err());
    }

    #[test]
    fn parse_session_id_empty_string() {
        let json = r#"{"session_id":""}"#;
        assert!(parse_payload(json).is_err());
    }

    #[test]
    fn parse_session_id_invalid_json() {
        assert!(parse_payload("not json").is_err());
    }

    #[test]
    fn update_agent_session_id_writes_registry() {
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent(dir.path(), "login", "reviewer");

        record_start(&root, "login", "reviewer", &started("sess-42")).unwrap();

        let agents_dir = root.join(".pm/agents");
        let registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert_eq!(registry.get("reviewer").unwrap().session_id, "sess-42");
    }

    #[test]
    fn update_agent_session_id_idempotent() {
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent(dir.path(), "login", "reviewer");

        record_start(&root, "login", "reviewer", &started("sess-42")).unwrap();
        record_start(&root, "login", "reviewer", &started("sess-42")).unwrap();

        let agents_dir = root.join(".pm/agents");
        let registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert_eq!(registry.get("reviewer").unwrap().session_id, "sess-42");
    }

    #[test]
    fn update_agent_session_id_unknown_agent_is_noop() {
        let dir = tempdir().unwrap();
        let root = setup_project_with_agent(dir.path(), "login", "reviewer");

        // Should not error for unknown agent
        record_start(&root, "login", "unknown-agent", &started("sess-42")).unwrap();

        // Original agent unchanged
        let agents_dir = root.join(".pm/agents");
        let registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert_eq!(registry.get("reviewer").unwrap().session_id, "");
    }

    #[test]
    fn agy_s_start_hook_records_once_and_treats_a_typed_turn_as_a_prompt() {
        use crate::state::runtime::{Waiting, WaitingKind};
        let dir = tempdir().unwrap();
        let root =
            setup_project_with_agent_on(dir.path(), "main", "reviewer", None, Harness::Antigravity);
        write_project_def(&root, "reviewer", "# Reviewer\n\nReview.");
        let transcript = dir.path().join("transcript_full.jsonl");
        let call = |conversation: &str, invocation: u32, last_step: &str| {
            std::fs::write(&transcript, format!("{{\"type\": \"{last_step}\"}}\n")).unwrap();
            let payload = serde_json::json!({
                "conversationId": conversation,
                "rootConversationId": "c1",
                "hookEventName": "PreInvocation",
                "transcriptPath": transcript,
                "invocationNum": invocation,
                "lastUserInput": "look at this",
            });
            start(&root, "main", "reviewer", payload.to_string()).unwrap()
        };
        let recorded = || {
            AgentRegistry::load(&paths::agents_dir(&root), "main")
                .unwrap()
                .get("reviewer")
                .unwrap()
                .session_id
                .clone()
        };
        let mark = |kind| {
            let marker = Waiting {
                between_turns: true,
                ..Waiting::now(kind, None)
            };
            runtime::write_waiting(&root, "main", "reviewer", &marker).unwrap();
        };
        let idle = || mark(WaitingKind::Idle);

        // The first model call records the start and injects the role.
        let (started, output) = call("c1", 0, "USER_INPUT");
        assert!(matches!(started, Started::Done));
        let out: serde_json::Value = serde_json::from_str(&output.unwrap()).unwrap();
        let injected = out["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(injected.starts_with("# Reviewer\n\nReview."), "{injected}");
        assert_eq!(recorded(), "c1");

        // Later calls, and a subagent's, record and print nothing but the
        // agent at work, and a subagent's leaves the agent idle.
        let long_ago: jiff::Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        for (conversation, invocation, last) in [
            ("c1", 1, "GENERIC"),
            ("sub", 0, "USER_INPUT"),
            // A turn pm's post opened: its step is not written yet.
            ("c1", 0, "PLANNER_RESPONSE"),
        ] {
            runtime::set_activity(&root, "main", "reviewer", long_ago);
            let (started, output) = call(conversation, invocation, last);
            assert!(matches!(started, Started::Repeated), "{conversation}");
            assert_eq!(output, None);
            let active = runtime::last_activity(&root, "main", "reviewer").unwrap();
            assert!(active > long_ago, "{conversation}");
        }
        assert_eq!(recorded(), "c1");
        assert_eq!(
            runtime::running_subagents(&root, "main", "reviewer"),
            ["sub".to_string()].into(),
            "a subagent's call records it running"
        );
        mark(WaitingKind::Background);
        runtime::take_waiter(&root, "main", "reviewer", 7, None).unwrap();
        let (started, _) = call("sub", 1, "GENERIC");
        assert!(matches!(started, Started::Repeated));
        assert!(runtime::read_waiting(&root, "main", "reviewer").is_some());
        assert_eq!(runtime::read_waiter(&root, "main", "reviewer"), Some(7));

        // A turn of its own no prompt opened, as agy runs one with a
        // subagent's result, ends the waiter and its background or idle
        // marker: it is busy.
        for kind in [WaitingKind::Background, WaitingKind::Idle] {
            mark(kind);
            runtime::take_waiter(&root, "main", "reviewer", 7, None).unwrap();
            let (started, _) = call("c1", 0, "PLANNER_RESPONSE");
            assert!(matches!(started, Started::Resumed(0)), "{kind:?}");
            assert_eq!(runtime::read_waiting(&root, "main", "reviewer"), None);
            assert_eq!(runtime::read_waiter(&root, "main", "reviewer"), None);
        }
        idle();

        // A turn the user typed is a prompt, as UserPromptSubmit reports
        // one elsewhere: the agent is busy again.
        let (started, output) = call("c1", 0, "USER_INPUT");
        assert!(matches!(started, Started::Prompted(0)));
        assert_eq!(output, None);
        assert_eq!(runtime::read_waiting(&root, "main", "reviewer"), None);
    }
}
