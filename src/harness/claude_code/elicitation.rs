//! An MCP server's request for input (an elicitation) as a dialog only the
//! terminal answers (verified on 2.1.353).
//!
//! The `Elicitation` hook fires as it opens, with `mcp_server_name`,
//! `message`, `mode` and `requested_schema`, and `ElicitationResult` as it
//! closes, accepted, declined or cancelled (Esc), with the server's name
//! and `action`. Neither carries `agent_id`, even for a background
//! subagent's, and the docs' optional `elicitation_id` was absent on a
//! form-mode request, so a result closes the oldest open request of its
//! server, or the one its id names when both carry one. A background
//! subagent's request stays up across the main thread's turns, and the
//! transcript records nothing when it closes.
//!
//! The `Elicitation` hook could answer it (`action` and `content` in its
//! output); pm does not.

use serde_json::{Value, json};

use crate::state::runtime::{Dialog, DialogRecord, WaitingKind};
use crate::text::one_line;

const OPENS: &str = "Elicitation";
const CLOSES: &str = "ElicitationResult";

const SERVER: &str = "mcp_server_name";
const ID: &str = "elicitation_id";

/// The dialog an `Elicitation` payload opens, with what [`resolved`] needs
/// to match its result.
pub(in crate::harness) fn dialog(payload: &Value) -> Option<(Dialog, Value)> {
    if payload.get("hook_event_name")?.as_str()? != OPENS {
        return None;
    }
    let server = payload.get(SERVER).and_then(Value::as_str).unwrap_or("");
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .map(one_line)
        .filter(|m| !m.is_empty());
    let detail = match (server, message) {
        ("", message) => message,
        (server, None) => Some(server.to_string()),
        (server, Some(message)) => Some(format!("{server}: {message}")),
    };
    let dialog = Dialog {
        detail,
        ..Dialog::new(WaitingKind::Elicitation)
    };
    Some((dialog, json!({SERVER: server, ID: payload.get(ID)})))
}

/// Whether `payload` is the `ElicitationResult` that closes `record`'s
/// request: of its server, and of its id when both name one.
pub(in crate::harness) fn resolved(record: &DialogRecord, payload: &Value) -> bool {
    if payload.get("hook_event_name").and_then(Value::as_str) != Some(CLOSES) {
        return false;
    }
    let context = &record.reply_context;
    let id = |v: &Value| v.get(ID).and_then(Value::as_str).map(str::to_string);
    let server = |v: &Value| {
        v.get(SERVER)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    server(context) == server(payload)
        && match (id(context), id(payload)) {
            (Some(asked), Some(result)) => asked == result,
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(payload: &Value) -> DialogRecord {
        let (dialog, reply_context) = dialog(payload).unwrap();
        DialogRecord {
            dialog,
            pid: None,
            started: None,
            terminal: true,
            reply_context,
        }
    }

    #[test]
    fn a_result_closes_only_a_request_of_its_server_and_id() {
        // The payloads 2.1.353 sent for a background subagent's form request.
        let asked = record(&json!({"hook_event_name": "Elicitation",
            "mcp_server_name": "elicit", "message": "Pick a colour", "mode": "form",
            "requested_schema": {"type": "object"}, "prompt_id": "p1"}));
        assert_eq!(asked.dialog.kind, WaitingKind::Elicitation);
        assert_eq!(asked.dialog.subagent, None);
        assert_eq!(asked.dialog.waiting().describe(), "elicit: Pick a colour");
        let result = |server: &str, id: Option<&str>| {
            let mut p = json!({"hook_event_name": "ElicitationResult",
                               "mcp_server_name": server, "mode": "form", "action": "cancel"});
            if let Some(id) = id {
                p[ID] = json!(id);
            }
            p
        };
        assert!(resolved(&asked, &result("elicit", None)));
        assert!(resolved(&asked, &result("elicit", Some("e1"))));
        assert!(!resolved(&asked, &result("other", None)));
        assert!(!resolved(
            &asked,
            &json!({"hook_event_name": "PostToolUse", "mcp_server_name": "elicit"})
        ));

        let with_id = record(&json!({"hook_event_name": "Elicitation",
            "mcp_server_name": "elicit", "message": "Pick", "elicitation_id": "e1"}));
        assert!(resolved(&with_id, &result("elicit", Some("e1"))));
        assert!(!resolved(&with_id, &result("elicit", Some("e2"))));
        assert!(dialog(&result("elicit", None)).is_none());

        let bare = record(&json!({"hook_event_name": "Elicitation", "message": " "}));
        assert_eq!(bare.dialog.detail, None);
        assert!(
            resolved(&bare, &json!({"hook_event_name": "ElicitationResult"})),
            "no server named on either side"
        );
        let unnamed = record(&json!({"hook_event_name": "Elicitation",
                                     "mcp_server_name": "elicit", "message": ""}));
        assert_eq!(unnamed.dialog.detail.as_deref(), Some("elicit"));
    }
}
