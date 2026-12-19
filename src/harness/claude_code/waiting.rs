//! What Claude Code's hooks say about an agent waiting on the user
//! (verified on 2.1.287, unless said).
//!
//! - `PermissionRequest` fires the moment any tool dialog opens,
//!   `AskUserQuestion` and `ExitPlanMode` included, and never for an
//!   auto-approved tool, including one the auto-mode classifier approves,
//!   which fires no `Notification` either (verified on 2.1.288). It carries
//!   no `tool_use_id`, so one marker stands for every open dialog.
//! - `PostToolUse` fires when a dialog is approved or answered. Hooks fired
//!   inside a subagent carry its `agent_id`: its `PostToolUse` resolves
//!   only a dialog of its own, never the main thread's or another
//!   subagent's.
//! - `Interrupt` (2.1.335 on) fires when Esc ends a turn (`reason: stop`)
//!   and when rejecting a dialog does (`permission_denied`), both verified
//!   on 2.1.353, and runs no Stop hook either way: the agent is marked
//!   interrupted, which [`hooks_waiting`](crate::commands::hooks_waiting)
//!   re-arms. It fires for no interrupt the turn carries on from, nor on
//!   exit. `async` and `asyncRewake` are ignored on it, so it cannot wake
//!   the agent itself.
//! - `Elicitation` and `ElicitationResult` open and close an MCP server's
//!   request for input, recorded as a dialog of its own
//!   ([`super::elicitation`]); a `Notification` for it leaves its marker be.
//! - `Notification` follows 6s after any dialog opens, tool or not (plan
//!   approval, MCP elicitation), and `idle_prompt` once the agent has sat at
//!   its prompt for 60s; it never replaces an idle marker. A host dialog
//!   with no type of its own (the auto-mode setup proposal, verified on
//!   2.1.296) reports `permission_prompt`, may open between turns, and fires
//!   nothing when it closes: the transcript says so
//!   ([`super::transcript::dialog_closed`]), unless a wake ran a turn
//!   through it or its scan was aborted; then the agent reads asking until
//!   its next prompt.
//! - Nothing fires for the "Teach auto mode about your environment?" offer
//!   (2.1.296). It opens as a turn ends, at most once a session, in auto
//!   mode once the global config counts five auto-mode denials and five
//!   startups, unless dismissed for good or in the last 7 days; opening it
//!   writes nothing. pm does not see it: the agent reads idle while it
//!   shows, and pm does not dismiss it for the user.
//! - `StopFailure` fires instead of Stop when an API error ends the turn.
//! - `PermissionDenied` fires when the auto-mode classifier refuses a tool
//!   call, and for nothing else: not a denial at a dialog, a PreToolUse
//!   block or a `deny` rule. The turn goes on, the model told of the
//!   refusal (code.claude.com/docs/en/hooks, 2.1.296).
//!
//! Its stdout is read as a decision by `PermissionRequest`, and as a retry
//! by `PermissionDenied`, so the handler prints nothing.

use serde_json::Value;

use crate::harness::WaitingEvent;
use crate::state::runtime::{Denial, Waiting, WaitingClass, WaitingKind};
use crate::text::one_line;

pub(in crate::harness) const EVENTS: &[&str] = &[
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "StopFailure",
    "Notification",
    "PermissionDenied",
    "Interrupt",
    "Elicitation",
    "ElicitationResult",
];

/// Notification types that stand for a dialog on screen.
const DIALOGS: &[&str] = &[
    "permission_prompt",
    "elicitation_dialog",
    "elicitation_url_dialog",
    "agent_needs_input",
];

pub(in crate::harness) fn event(payload: &Value) -> Option<WaitingEvent> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str).map(one_line);
    match payload.get("hook_event_name")?.as_str()? {
        "PermissionRequest" => Some(WaitingEvent::Set(Waiting {
            subagent: text("agent_id"),
            ..permission(payload)
        })),
        "PostToolUse" | "PostToolUseFailure" => Some(match text("agent_id") {
            Some(subagent) => WaitingEvent::ClearSubagent(subagent),
            None => WaitingEvent::Clear,
        }),
        "StopFailure" => Some(WaitingEvent::Set(Waiting::now(
            WaitingKind::Error,
            text("error").map(|e| format!("API error: {e}")),
        ))),
        "Interrupt" => Some(WaitingEvent::Set(Waiting::now(
            WaitingKind::Interrupted,
            None,
        ))),
        "Notification" => {
            let kind = payload.get("notification_type")?.as_str()?;
            if DIALOGS.contains(&kind) {
                Some(WaitingEvent::Fill {
                    waiting: Waiting::now(WaitingKind::Dialog, text("message")),
                    over: &[WaitingClass::Unarmed, WaitingClass::Background],
                })
            } else if kind == "idle_prompt" {
                Some(WaitingEvent::Fill {
                    waiting: Waiting::now(WaitingKind::Prompt, None),
                    over: &[WaitingClass::Asking],
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(in crate::harness) fn denial(payload: &Value) -> Option<Denial> {
    if payload.get("hook_event_name")?.as_str()? != "PermissionDenied" {
        return None;
    }
    let text = |key: &str| payload.get(key).and_then(Value::as_str).map(one_line);
    Some(Denial {
        detail: tool_detail(payload),
        reason: text("reason").filter(|r| !r.is_empty()),
        since: jiff::Timestamp::now(),
        command: (payload.get("tool_name").and_then(Value::as_str) == Some("Bash"))
            .then(|| payload.pointer("/tool_input/command")?.as_str())
            .flatten()
            .map(str::to_string),
    })
}

/// The tool a payload names and what it acts on.
fn tool_detail(payload: &Value) -> String {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match payload.get("tool_input").and_then(target) {
        Some(target) => format!("{tool}: {}", one_line(target)),
        None => tool.to_string(),
    }
}

fn permission(payload: &Value) -> Waiting {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let input = payload.get("tool_input");
    match tool {
        "AskUserQuestion" => Waiting::now(
            WaitingKind::Question,
            input
                .and_then(|i| i.pointer("/questions/0/question"))
                .and_then(Value::as_str)
                .map(one_line),
        ),
        "ExitPlanMode" => Waiting::now(
            WaitingKind::Plan,
            input
                .and_then(|i| i.get("plan"))
                .and_then(Value::as_str)
                .and_then(plan_title),
        ),
        _ => Waiting::now(WaitingKind::Permission, Some(tool_detail(payload))),
    }
}

/// What a tool's input says it acts on: the command, the file, the URL.
pub(super) fn target(input: &Value) -> Option<&str> {
    ["command", "file_path", "url", "path", "pattern"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
}

/// A plan's first Markdown heading, without its `#`s.
pub(super) fn plan_title(plan: &str) -> Option<String> {
    plan.lines()
        .find_map(|line| line.trim_start().strip_prefix('#'))
        .map(|heading| one_line(heading.trim_start_matches('#')))
        .filter(|title| !title.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(payload: Value) -> (WaitingKind, Option<String>) {
        match event(&payload) {
            Some(WaitingEvent::Set(w)) => (w.kind, w.detail),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_permission_request_says_which_dialog_and_what_it_is_about() {
        let request = |tool: &str, input: Value| {
            json!({"hook_event_name": "PermissionRequest", "permission_mode": "default",
                   "tool_name": tool, "tool_input": input})
        };
        assert_eq!(
            set(request(
                "AskUserQuestion",
                json!({"questions": [{"question": "Which DB?\nPick one", "header": "DB",
                       "options": [], "multiSelect": false}]})
            )),
            (WaitingKind::Question, Some("Which DB?".into()))
        );
        assert_eq!(
            set(request("ExitPlanMode", json!({}))),
            (WaitingKind::Plan, None)
        );
        assert_eq!(
            set(request(
                "ExitPlanMode",
                json!({"plan": "Context first.\n\n## Add login\n- step"})
            )),
            (WaitingKind::Plan, Some("Add login".into()))
        );
        assert_eq!(
            set(request(
                "ExitPlanMode",
                json!({"plan": "No heading at all"})
            )),
            (WaitingKind::Plan, None)
        );
        assert_eq!(
            set(request(
                "Bash",
                json!({"command": "rm -rf build", "description": "x"})
            )),
            (WaitingKind::Permission, Some("Bash: rm -rf build".into()))
        );
        assert_eq!(
            set(request("Edit", json!({"file_path": "/src/a.rs"}))),
            (WaitingKind::Permission, Some("Edit: /src/a.rs".into()))
        );
    }

    #[test]
    fn a_resolved_tool_clears_and_an_api_error_unarms() {
        for name in ["PostToolUse", "PostToolUseFailure"] {
            assert_eq!(
                event(&json!({"hook_event_name": name, "tool_use_id": "t1"})),
                Some(WaitingEvent::Clear)
            );
            assert_eq!(
                event(&json!({"hook_event_name": name, "tool_use_id": "t2",
                              "agent_id": "a1", "agent_type": "general-purpose"})),
                Some(WaitingEvent::ClearSubagent("a1".into())),
                "a subagent's tool"
            );
        }
        assert_eq!(
            set(
                json!({"hook_event_name": "StopFailure", "error": "rate_limit",
                       "error_details": "429"})
            ),
            (WaitingKind::Error, Some("API error: rate_limit".into()))
        );
    }

    #[test]
    fn an_interrupt_unarms() {
        assert_eq!(
            set(json!({"hook_event_name": "Interrupt", "source": "user",
                       "reason": "stop", "via": "terminal"})),
            (WaitingKind::Interrupted, None)
        );
    }

    #[test]
    fn a_classifier_refusal_is_a_denial_of_that_tool() {
        let refused = denial(
            &json!({"hook_event_name": "PermissionDenied", "tool_name": "Bash",
            "tool_input": {"command": "git clean -fdx"}, "tool_use_id": "t1",
            "reason": "[Irreversible Local Destruction]", "agent_id": "a1"}),
        )
        .unwrap();
        assert_eq!(
            refused.describe(),
            "Bash: git clean -fdx [Irreversible Local Destruction]"
        );
        assert_eq!(
            denial(&json!({"hook_event_name": "PostToolUse", "tool_use_id": "t2"})),
            None
        );
    }

    #[test]
    fn notifications_fill_in_without_hiding_a_more_specific_marker() {
        let notification = |kind: &str| {
            event(
                &json!({"hook_event_name": "Notification", "notification_type": kind,
                          "message": "Claude Code needs your approval for the plan"}),
            )
        };
        match notification("permission_prompt") {
            Some(WaitingEvent::Fill { waiting, over }) => {
                assert_eq!(waiting.kind, WaitingKind::Dialog);
                assert_eq!(
                    waiting.detail.as_deref(),
                    Some("Claude Code needs your approval for the plan")
                );
                assert_eq!(over, [WaitingClass::Unarmed, WaitingClass::Background]);
            }
            other => panic!("{other:?}"),
        }
        match notification("idle_prompt") {
            Some(WaitingEvent::Fill { waiting, over }) => {
                assert_eq!(waiting.kind, WaitingKind::Prompt);
                assert_eq!(over, [WaitingClass::Asking]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(notification("auth_success"), None);
        assert_eq!(event(&json!({"hook_event_name": "PreToolUse"})), None);
    }
}
