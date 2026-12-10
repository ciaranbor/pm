//! The chat view of an agy transcript,
//! `brain/<conversation>/.system_generated/logs/transcript_full.jsonl`: one
//! step per line, with `step_index`, `type` and `created_at` (verified on
//! 1.5.21).
//!
//! - `USER_INPUT` wraps what was typed in `<USER_REQUEST>`, followed by
//!   metadata agy adds.
//! - `PLANNER_RESPONSE` is the model's: `thinking` its thought summary,
//!   often empty, `content` its reply, `tool_calls` its calls (`name`,
//!   `args`), which carry no id. Each call's output is a
//!   `GENERIC` step from the `MODEL`; a response's calls are paired with the
//!   steps that follow it in order, which holds for one call per response
//!   (verified) and is assumed for several.
//! - `SYSTEM_MESSAGE` wraps text in `<SYSTEM_MESSAGE>`: a post through
//!   `agentapi` reads `[Message] … content=<text>`, a Stop hook's
//!   continuation `Stop hook blocked termination: <reason>`; both are pm's
//!   wake-ups, except agy's own `[Notice]` posts. Anything else (a hook's
//!   injected prompt) is not shown.

use serde_json::Value;

use crate::harness::transcript::items::{Body, Item, summarize_input, timestamp};
use crate::harness::transcript::jsonl::Entry;

const POSTED: &str = "[Message] ";
const POSTED_CONTENT: &str = "content=";
const STOP_CONTINUATION: &str = "Stop hook blocked termination: ";
/// What agy's own posted notices start with (a server restart's).
const AGY_NOTICE: &str = "[Notice]";

pub(in crate::harness) fn parse(line: &Value, offset: u64) -> Vec<Entry> {
    let at = timestamp(line.get("created_at"));
    let step = line.get("step_index").and_then(Value::as_u64);
    let id = step.map_or_else(|| format!("@{offset}"), |s| format!("step-{s}"));
    let content = line.get("content").and_then(Value::as_str).unwrap_or("");
    let item = |id: String, body| Entry::Item(Item::new(id, at, body));
    match line.get("type").and_then(Value::as_str) {
        Some("USER_INPUT") => vec![item(
            id,
            Body::User {
                text: between(content, "<USER_REQUEST>", "</USER_REQUEST>")
                    .unwrap_or(content)
                    .trim()
                    .to_string(),
            },
        )],
        Some("PLANNER_RESPONSE") => {
            let mut out = Vec::new();
            let thinking = line.get("thinking").and_then(Value::as_str).unwrap_or("");
            if !thinking.trim().is_empty() {
                out.push(item(
                    format!("{id}-thinking"),
                    Body::Thinking {
                        text: thinking.trim().to_string(),
                    },
                ));
            }
            if !content.trim().is_empty() {
                out.push(item(
                    id,
                    Body::Assistant {
                        text: content.to_string(),
                    },
                ));
            }
            let calls = line.get("tool_calls").and_then(Value::as_array);
            for (k, call) in calls.into_iter().flatten().enumerate() {
                let Some(step) = step else { break };
                out.push(item(
                    call_id(step + 1 + k as u64),
                    Body::Tool {
                        name: call
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string(),
                        input: tool_input(call.get("args").unwrap_or(&Value::Null)),
                        result: None,
                        unfinished: false,
                    },
                ));
            }
            out
        }
        Some("GENERIC") if line.get("source").and_then(Value::as_str) == Some("MODEL") => step
            .map(|step| Entry::Result {
                call: call_id(step),
                text: content.to_string(),
                error: false,
                at,
            })
            .into_iter()
            .collect(),
        Some("SYSTEM_MESSAGE") => continuation(content)
            .map(|text| item(id, Body::Continuation { text }))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether the latest line may be made of `body`: a reply, or, as an agy
/// turn often writes none until its end, the thought or tool call it is at.
pub(in crate::harness) fn in_latest_line(body: &Body) -> bool {
    matches!(
        body,
        Body::Assistant { .. } | Body::Thinking { .. } | Body::Tool { .. }
    )
}

fn call_id(step: u64) -> String {
    format!("call-{step}")
}

fn tool_input(args: &Value) -> String {
    ["CommandLine", "Path", "toolSummary"]
        .iter()
        .find_map(|key| args.get(*key)?.as_str().filter(|s| !s.trim().is_empty()))
        .map(crate::text::one_line)
        .unwrap_or_else(|| summarize_input(args))
}

/// pm's wake-up in a system message's `content`, if it is one.
fn continuation(content: &str) -> Option<String> {
    // agy's preamble names the tag before the tag itself opens.
    let (_, body) = content.rsplit_once("<SYSTEM_MESSAGE>")?;
    let body = body
        .split_once("</SYSTEM_MESSAGE>")
        .map_or(body, |(b, _)| b)
        .trim();
    if let Some(reason) = body.strip_prefix(STOP_CONTINUATION) {
        return Some(reason.trim().to_string());
    }
    let posted = body.strip_prefix(POSTED)?;
    let (_, text) = posted.split_once(POSTED_CONTENT)?;
    (!text.starts_with(AGY_NOTICE)).then(|| text.trim().to_string())
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(open)?;
    Some(rest.split_once(close).map_or(rest, |(inside, _)| inside))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn items(line: Value) -> Vec<Body> {
        parse(&line, 0)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Item(item) => Some(item.body),
                Entry::Result { .. } => None,
            })
            .collect()
    }

    const WRAP: &str = "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is \
        provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n";

    #[test]
    fn typed_input_is_unwrapped() {
        let line = json!({"step_index": 0, "type": "USER_INPUT", "created_at": "2026-12-01T15:14:46Z",
            "content": "<USER_REQUEST>\nReply with just OK.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: x.\n</ADDITIONAL_METADATA>"});
        let parsed = parse(&line, 0);
        let Entry::Item(item) = &parsed[0] else {
            panic!()
        };
        assert_eq!(item.id, "step-0");
        assert!(item.at.is_some());
        assert_eq!(
            item.body,
            Body::User {
                text: "Reply with just OK.".into()
            }
        );
    }

    #[test]
    fn a_call_pairs_with_the_step_after_it() {
        let call = json!({"step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "pm msg read", "toolSummary": "Read"}}]});
        assert_eq!(
            items(call),
            [Body::Tool {
                name: "run_command".into(),
                input: "pm msg read".into(),
                result: None,
                unfinished: false
            }]
        );
        let Entry::Item(item) = &parse(
            &json!({"step_index": 2, "type": "PLANNER_RESPONSE",
            "tool_calls": [{"name": "x", "args": {}}]}),
            0,
        )[0] else {
            panic!()
        };
        let output = json!({"step_index": 3, "source": "MODEL", "type": "GENERIC",
            "content": "Command exited with code 0."});
        match &parse(&output, 0)[..] {
            [Entry::Result { call, text, .. }] => {
                assert_eq!(call, &item.id);
                assert_eq!(text, "Command exited with code 0.");
            }
            _ => panic!("no result"),
        }
    }

    #[test]
    fn a_call_reads_as_its_command_or_path_not_its_content() {
        let input = |args: Value| tool_input(&args);
        assert_eq!(
            input(json!({"Path": "/w/src/a.rs", "Content": "fn main() {}"})),
            "/w/src/a.rs"
        );
        assert_eq!(
            input(json!({"CommandLine": " ", "toolSummary": "List files"})),
            "List files"
        );
    }

    #[test]
    fn a_reply_is_the_assistant_s() {
        let reply = json!({"step_index": 1, "type": "PLANNER_RESPONSE", "content": "OK"});
        assert_eq!(items(reply), [Body::Assistant { text: "OK".into() }]);
    }

    #[test]
    fn a_thought_comes_before_the_reply_and_calls_it_led_to() {
        let step = json!({"step_index": 3, "type": "PLANNER_RESPONSE", "thinking": "Checking.\n\n",
            "content": "Running it.", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "ls"}}]});
        assert_eq!(
            items(step),
            [
                Body::Thinking {
                    text: "Checking.".into()
                },
                Body::Assistant {
                    text: "Running it.".into()
                },
                Body::Tool {
                    name: "run_command".into(),
                    input: "ls".into(),
                    result: None,
                    unfinished: false
                }
            ]
        );
        let blank =
            json!({"step_index": 4, "type": "PLANNER_RESPONSE", "thinking": " ", "content": "OK"});
        assert_eq!(items(blank), [Body::Assistant { text: "OK".into() }]);
    }

    #[test]
    fn only_pm_s_wake_ups_show_among_system_messages() {
        let posted = json!({"step_index": 4, "type": "SYSTEM_MESSAGE", "content": format!(
            "{WRAP}[Message] timestamp=2026-12-01T15:15:04Z sender=system priority=MESSAGE_PRIORITY_HIGH content=[pm message] From qa@x\n</SYSTEM_MESSAGE>")});
        assert_eq!(
            items(posted),
            [Body::Continuation {
                text: "[pm message] From qa@x".into()
            }]
        );
        let blocked = json!({"step_index": 5, "type": "SYSTEM_MESSAGE", "content": format!(
            "{WRAP}Stop hook blocked termination: [pm message] From qa@x\n</SYSTEM_MESSAGE>")});
        assert_eq!(
            items(blocked),
            [Body::Continuation {
                text: "[pm message] From qa@x".into()
            }]
        );
        let injected = json!({"step_index": 6, "type": "SYSTEM_MESSAGE", "content": format!(
            "{WRAP}The following system message was injected by a PreInvocation hook:\nrole\n</SYSTEM_MESSAGE>")});
        assert!(items(injected).is_empty());
        let notice = json!({"step_index": 7, "type": "SYSTEM_MESSAGE", "content": format!(
            "{WRAP}[Message] timestamp=x sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] All your subagents stopped.\n</SYSTEM_MESSAGE>")});
        assert!(items(notice).is_empty());
    }
}
