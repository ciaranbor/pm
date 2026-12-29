//! Claude Code's dialogs as remote-answerable [`Dialog`]s, and an answer as
//! the `PermissionRequest` decision that applies it (verified on 2.1.289;
//! hooks reference: code.claude.com/docs/en/hooks.md).
//!
//! - In the interactive REPL the dialog shows at once and the hook runs
//!   beside it; whichever answers first wins. A decision printed after the
//!   user answered at the terminal is ignored and the hook isn't killed;
//!   Esc at the terminal sends it SIGTERM.
//! - A tool call approved at the terminal fires `PostToolUse` only once it
//!   ends, but the main thread's transcript gets a `call-started` entry
//!   (`name`, `input` as the request's) the moment it begins, so that
//!   closes its dialog ([`started`]); verified on 2.1.357. A question or a
//!   plan gets none, but ends at once, so its `PostToolUse` comes in time.
//!   None was found in a subagent's transcript: a subagent's dialog closes
//!   only as its call ends. A long-running hook delays
//!   neither later hooks nor the TUI.
//! - `AskUserQuestion` is answered by `allow` with `updatedInput` holding
//!   its input plus `answers`, question text → label; a bare `allow` is
//!   ignored for it. Multi-select labels are joined with `", "`; an answer
//!   is any string, never checked against the labels. A question whose
//!   `kind` is `text` or `number` (newer builds) has no options.
//! - `ExitPlanMode` (`{plan, planFilePath}`) is approved by `allow` echoing
//!   its input, which restores the mode from before planning; a `setMode`
//!   in `updatedPermissions` picks another, as every approval here does
//!   ("manually approve edits" is `default`, whatever came before). "Keep planning" is `deny` with
//!   a message. The CLI's "clear context" option has no hook equivalent.
//!   Its "use auto mode" choice is offered as the CLI offers it: when no
//!   settings file pm can read sets `disableAutoMode` and the payload's
//!   `model` is one auto mode supports. Otherwise the CLI's "auto-accept
//!   edits" (`setMode acceptEdits`) takes its place. No payload says
//!   whether the account is entitled to auto mode, so that case goes
//!   unchecked. A hook's `setMode auto` switches the session to auto mode
//!   even with `disableAutoMode` set (2.1.353), so pm must not offer it
//!   where the CLI doesn't.
//! - A tool prompt's CLI row "Yes, and …" applies every entry of the
//!   payload's `permission_suggestions` (rules, directories, a mode switch)
//!   at once, its label their phrases joined by "; " (verified on
//!   2.1.353). For Bash the CLI may show and save a broader rule than the
//!   payload suggests (`python3 *` for a suggested `python3 -c "print(42)"`,
//!   2.1.353); pm applies and names the payload's. pm offers it as one choice, `allow` with them all as
//!   `updatedPermissions`, when there are any; the label approximates the
//!   CLI's. The CLI's "switch to auto mode" on a Bash prompt comes with no
//!   suggestion and is left out.
//! - The CLI's "No" denies and interrupts the turn; "No" with feedback
//!   (Tab to amend) denies with the feedback as a message and lets the
//!   agent carry on. A remote "No" does the same, by whether it has a
//!   message.

use serde_json::{Value, json};

use std::path::{Path, PathBuf};

use super::inbound::MANAGED_SETTINGS;
use super::waiting::{plan_title, target};
use crate::harness::transcript::jsonl;
use crate::state::runtime::{
    ANSWER_CHOICE, Answer, Choice, Dialog, DialogRecord, Question, QuestionOption, WaitingKind,
};
use crate::text::one_line;

const DECLINE: &str = "decline";
const ALLOW: &str = "allow";
const SUGGESTED: &str = "suggested";
const DENY: &str = "deny";
const AUTO: &str = "auto";
const ACCEPT_EDITS: &str = "accept-edits";
const MANUAL: &str = "manual";
const KEEP_PLANNING: &str = "keep-planning";

const EVENT: &str = "PermissionRequest";
/// The transcript entry written as an approved tool call begins.
const CALL_STARTED: &str = "call-started";
const TRANSCRIPT: &str = "transcript_path";
/// The transcript's length as the dialog opened: only what follows can
/// start its call.
const TRANSCRIPT_FROM: &str = "transcript_from";
const QUESTION_TOOL: &str = "AskUserQuestion";
/// The hook events whose payloads open a dialog.
pub(in crate::harness) const EVENTS: &[&str] = &[EVENT];

/// The dialog a `PermissionRequest` payload opens, with what its decision
/// needs: the tool's input and the permission suggestions.
pub(in crate::harness) fn dialog(payload: &Value) -> Option<(Dialog, Value)> {
    let auto = || {
        let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);
        let user = crate::state::paths::home_dir()
            .ok()
            .map(|home| super::inbound::user_dir(&home));
        let files: Vec<PathBuf> = MANAGED_SETTINGS
            .iter()
            .map(PathBuf::from)
            .chain(user.map(|dir| dir.join(super::USER_SETTINGS_FILE)))
            .chain(cwd.into_iter().flat_map(|dir| {
                ["settings.json", "settings.local.json"]
                    .map(|f| dir.join(super::CONFIG_DIR).join(f))
            }))
            .collect();
        auto_mode_offered(payload, &files)
    };
    let (dialog, mut context) = dialog_with(payload, auto)?;
    let transcript = payload.get("transcript_path").and_then(Value::as_str);
    if dialog.subagent.is_none()
        && let Some(path) = transcript
        && let Ok(from) = jsonl::complete_len(Path::new(path))
    {
        context[TRANSCRIPT] = json!(path);
        context[TRANSCRIPT_FROM] = json!(from);
    }
    Some((dialog, context))
}

/// Whether `record`'s tool call has started since its dialog opened, by the
/// main thread's transcript: approved at the terminal.
pub(in crate::harness) fn started(record: &DialogRecord) -> bool {
    let context = &record.reply_context;
    let (Some(path), Some(from)) = (
        context.get(TRANSCRIPT).and_then(Value::as_str),
        context.get(TRANSCRIPT_FROM).and_then(Value::as_u64),
    ) else {
        return false;
    };
    let Ok(Some(entries)) = jsonl::lines_after(Path::new(path), from) else {
        return false;
    };
    entries.iter().any(|entry| {
        entry.get("type").and_then(Value::as_str) == Some(CALL_STARTED)
            && entry.get("name") == context.get("tool_name")
            && entry.get("input") == context.get("tool_input")
    })
}

/// [`dialog`], with `auto` saying whether the plan dialog offers auto mode.
fn dialog_with(payload: &Value, auto: impl FnOnce() -> bool) -> Option<(Dialog, Value)> {
    if payload.get("hook_event_name")?.as_str()? != EVENT {
        return None;
    }
    let tool = payload.get("tool_name")?.as_str()?;
    let input = payload.get("tool_input").cloned().unwrap_or(json!({}));
    let mut dialog = match tool {
        QUESTION_TOOL => questions(&input)?,
        "ExitPlanMode" => {
            let plan = input.get("plan").and_then(Value::as_str).unwrap_or("");
            Dialog {
                detail: plan_title(plan),
                plan: Some(plan.to_string()),
                choices: vec![
                    match auto() {
                        true => Choice::new(AUTO, "Yes, and use auto mode", false),
                        false => Choice::new(ACCEPT_EDITS, "Yes, auto-accept edits", false),
                    },
                    Choice::new(MANUAL, "Yes, manually approve edits", false),
                    Choice::new(KEEP_PLANNING, "No, keep planning", true),
                ],
                ..Dialog::new(WaitingKind::Plan)
            }
        }
        _ => {
            let mut choices = vec![Choice::new(ALLOW, "Yes", false)];
            if let Some(label) = suggestions_label(suggestions(payload)) {
                choices.push(Choice::new(SUGGESTED, label, false));
            }
            choices.push(Choice::new(DENY, "No", true));
            Dialog {
                tool: Some(tool.to_string()),
                detail: target(&input).map(str::to_string),
                choices,
                ..Dialog::new(WaitingKind::Permission)
            }
        }
    };
    dialog.subagent = payload
        .get("agent_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let suggestions = payload
        .get("permission_suggestions")
        .cloned()
        .unwrap_or(json!([]));
    Some((
        dialog,
        json!({"tool_name": tool, "tool_input": input, "permission_suggestions": suggestions}),
    ))
}

/// Whether the plan dialog offers auto mode, as the CLI does where it is
/// available: no settings file in `files` turns it off, and the payload's
/// model is one auto mode supports.
fn auto_mode_offered(payload: &Value, files: &[PathBuf]) -> bool {
    let model = payload
        .get("model")
        .and_then(|m| m.as_str().or_else(|| m.get("id")?.as_str()));
    model.is_some_and(auto_mode_model) && !files.iter().any(|f| disables_auto_mode(f))
}

/// Whether the settings file at `path` sets `disableAutoMode`, which the
/// docs place both at the top level and under `permissions`.
fn disables_auto_mode(path: &Path) -> bool {
    let Some(settings) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return false;
    };
    [&settings, &settings["permissions"]].iter().any(|v| {
        v.get("disableAutoMode")
            .is_some_and(|d| d == "disable" || d == true)
    })
}

/// Whether auto mode supports `model` (Opus and Sonnet 4.6 on, Haiku 5.5
/// on, any Fable), read loosely from ids like `claude-sonnet-5-5[1m]` or
/// `us.anthropic.claude-opus-4-6-v1:0`; anything unrecognised does not.
fn auto_mode_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    let words: Vec<&str> = model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let Some(at) = words
        .iter()
        .position(|w| matches!(*w, "opus" | "sonnet" | "haiku" | "fable"))
    else {
        return false;
    };
    let number = |i: usize| {
        words
            .get(i)
            .filter(|w| w.len() <= 2)
            .and_then(|w| w.parse::<u32>().ok())
    };
    let Some(major) = number(at + 1) else {
        return words[at] == "fable";
    };
    let version = (major, number(at + 2).unwrap_or(0));
    match words[at] {
        "fable" => true,
        "haiku" => version >= (5, 5),
        _ => version >= (4, 6),
    }
}

fn questions(input: &Value) -> Option<Dialog> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let questions: Vec<Question> = input
        .get("questions")?
        .as_array()?
        .iter()
        .map(|q| {
            let free = matches!(
                q.get("kind").and_then(Value::as_str),
                Some("text" | "number")
            );
            let options = q.get("options").and_then(Value::as_array);
            Question {
                question: text(q, "question"),
                header: text(q, "header"),
                options: options
                    .filter(|_| !free)
                    .into_iter()
                    .flatten()
                    .map(|o| QuestionOption {
                        label: text(o, "label"),
                        description: text(o, "description"),
                        preview: Some(text(o, "preview")).filter(|p| !p.is_empty()),
                    })
                    .collect(),
                multi_select: !free && q.get("multiSelect").and_then(Value::as_bool) == Some(true),
                custom: true,
            }
        })
        .collect();
    if questions.is_empty() {
        return None;
    }
    Some(Dialog {
        detail: Some(one_line(&questions[0].question)),
        questions,
        choices: vec![
            Choice::new(ANSWER_CHOICE, "Submit answers", false),
            Choice::new(DECLINE, "Decline to answer", false),
        ],
        ..Dialog::new(WaitingKind::Question)
    })
}

/// The CLI's name for a permission mode.
fn mode_label(mode: &str) -> &str {
    match mode {
        "acceptEdits" => "accept edits",
        "auto" => "auto mode",
        "plan" => "plan mode",
        "default" => "default mode",
        "dontAsk" => "don't ask",
        "bypassPermissions" => "bypass permissions",
        other => other,
    }
}

/// The label of the choice that applies every suggestion: each one's
/// phrase, joined as the CLI joins them; `None` when there are none.
fn suggestions_label(suggestions: &[Value]) -> Option<String> {
    let strings = |s: &Value, key: &str| -> Vec<String> {
        s.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    let phrase = |s: &Value| match s.get("type").and_then(Value::as_str) {
        Some("setMode") => {
            let mode = s.get("mode").and_then(Value::as_str).unwrap_or("");
            format!("Yes, and switch to {} for this session", mode_label(mode))
        }
        Some("addDirectories") => format!(
            "Yes, and always allow access to {} for this session",
            strings(s, "directories").join(", ")
        ),
        _ => {
            let rules: Vec<String> = s
                .get("rules")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let tool = r.get("toolName")?.as_str()?;
                    Some(
                        r.get("ruleContent")
                            .and_then(Value::as_str)
                            .unwrap_or(tool)
                            .to_string(),
                    )
                })
                .collect();
            match rules.is_empty() {
                true => "Yes, and don't ask again".to_string(),
                false => format!("Yes, and don't ask again for: {}", rules.join(", ")),
            }
        }
    };
    let phrases: Vec<String> = suggestions.iter().map(phrase).collect();
    (!phrases.is_empty()).then(|| phrases.join("; "))
}

fn suggestions(context: &Value) -> &[Value] {
    context
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Whether `payload` is the `PostToolUse` (or `PostToolUseFailure`) of
/// `record`'s tool call: the same thread, tool and input, as the payloads
/// carry no id that ties them. An `AskUserQuestion` answered at the
/// terminal comes back with its answers added to its input, so only its
/// questions are compared.
pub(in crate::harness) fn resolved(record: &DialogRecord, payload: &Value) -> bool {
    let event = payload.get("hook_event_name").and_then(Value::as_str);
    if !matches!(event, Some("PostToolUse" | "PostToolUseFailure")) {
        return false;
    }
    let context = &record.reply_context;
    let Some(tool) = context
        .get("tool_name")
        .filter(|t| payload.get("tool_name") == Some(t))
    else {
        return false;
    };
    let asked = context.get("tool_input");
    let done = payload.get("tool_input");
    let same_input = match tool.as_str() {
        Some(QUESTION_TOOL) => {
            asked.and_then(|i| i.get("questions")) == done.and_then(|i| i.get("questions"))
        }
        _ => asked == done,
    };
    payload.get("agent_id").and_then(Value::as_str) == record.dialog.subagent.as_deref()
        && same_input
}

/// The `PermissionRequest` output that applies `answer` to `record`'s
/// dialog, which [`Dialog::invalid`] has accepted it for.
pub(in crate::harness) fn decision(record: &DialogRecord, answer: &Answer) -> Value {
    let context = &record.reply_context;
    let input = context.get("tool_input").cloned().unwrap_or(json!({}));
    // With a message the agent is told why and carries on; without, a
    // denial that interrupts stops the turn.
    let deny = |interrupt: bool| match &answer.message {
        Some(message) => json!({"behavior": "deny", "message": message}),
        None if interrupt => json!({"behavior": "deny", "interrupt": true}),
        None => json!({"behavior": "deny"}),
    };
    let decision = match answer.choice.as_str() {
        ANSWER_CHOICE => {
            let answers: serde_json::Map<String, Value> = answer
                .answers
                .iter()
                .map(|(q, picked)| (q.clone(), json!(picked.join(", "))))
                .collect();
            let mut updated = input;
            updated["answers"] = Value::Object(answers);
            json!({"behavior": "allow", "updatedInput": updated})
        }
        DECLINE => json!({"behavior": "deny", "message": "The user declined to answer."}),
        AUTO | ACCEPT_EDITS | MANUAL => json!({
            "behavior": "allow",
            "updatedInput": input,
            "updatedPermissions": [{
                "type": "setMode",
                "mode": match answer.choice.as_str() {
                    AUTO => "auto",
                    ACCEPT_EDITS => "acceptEdits",
                    _ => "default",
                },
                "destination": "session",
            }],
        }),
        SUGGESTED => json!({"behavior": "allow", "updatedPermissions": suggestions(context)}),
        ALLOW => json!({"behavior": "allow"}),
        KEEP_PLANNING => deny(false),
        _ => deny(true),
    };
    json!({
        "hookSpecificOutput": {"hookEventName": EVENT, "decision": decision}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::transcript::testing::append;
    use std::collections::BTreeMap;

    fn request(tool: &str, input: Value) -> Value {
        json!({"hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": input})
    }

    fn record(payload: &Value) -> DialogRecord {
        let (dialog, reply_context) = dialog_with(payload, || true).unwrap();
        DialogRecord {
            dialog,
            pid: Some(1),
            started: None,
            terminal: false,
            reply_context,
        }
    }

    fn answer(record: &DialogRecord, choice: &str, answers: &[(&str, &[&str])]) -> Answer {
        Answer {
            id: record.dialog.id.clone(),
            choice: choice.into(),
            answers: answers
                .iter()
                .map(|(q, a)| (q.to_string(), a.iter().map(|s| s.to_string()).collect()))
                .collect::<BTreeMap<_, _>>(),
            message: None,
        }
    }

    fn decided(record: &DialogRecord, answer: &Answer) -> Value {
        let out = decision(record, answer);
        assert_eq!(
            out["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
        out["hookSpecificOutput"]["decision"].clone()
    }

    fn ids(dialog: &Dialog) -> Vec<&str> {
        dialog.choices.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn questions_are_answered_with_their_input_echoed_and_labels_joined() {
        let input = json!({"questions": [
            {"question": "Which DB?", "header": "DB", "multiSelect": false,
             "options": [{"label": "Postgres", "description": "server"},
                         {"label": "SQLite", "description": "file", "preview": "db.sqlite"}]},
            {"question": "Which features?", "header": "Features", "multiSelect": true,
             "options": [{"label": "Auth", "description": ""},
                         {"label": "Search", "description": ""}]},
            {"question": "How many users?", "header": "Users", "kind": "number",
             "options": [{"label": "ignored", "description": ""}]}
        ], "metadata": {"source": "x"}});
        let r = record(&json!({
            "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
            "tool_input": input, "agent_id": "a1"
        }));
        let d = &r.dialog;
        assert_eq!(d.kind, WaitingKind::Question);
        assert_eq!(d.subagent.as_deref(), Some("a1"));
        assert_eq!(d.detail.as_deref(), Some("Which DB?"));
        assert_eq!(ids(d), [ANSWER_CHOICE, DECLINE]);
        assert!(!d.questions[0].multi_select && d.questions[1].multi_select);
        assert_eq!(d.questions[0].options[1].label, "SQLite");
        assert_eq!(
            d.questions[0].options[1].preview.as_deref(),
            Some("db.sqlite")
        );
        assert_eq!(d.questions[0].options[0].preview, None);
        assert!(d.questions[2].options.is_empty(), "a number question");
        assert!(d.questions.iter().all(|q| q.custom));

        let a = answer(
            &r,
            ANSWER_CHOICE,
            &[
                ("Which DB?", &["SQLite"]),
                ("Which features?", &["Auth", "Search"]),
                ("How many users?", &["about 40"]),
            ],
        );
        assert_eq!(d.invalid(&a), None);
        let mut expected = input.clone();
        expected["answers"] = json!({
            "Which DB?": "SQLite",
            "Which features?": "Auth, Search",
            "How many users?": "about 40",
        });
        assert_eq!(
            decided(&r, &a),
            json!({"behavior": "allow", "updatedInput": expected})
        );
        assert_eq!(decided(&r, &answer(&r, DECLINE, &[]))["behavior"], "deny");
    }

    #[test]
    fn a_tool_prompt_applies_every_suggestion_in_one_choice_and_no_interrupts_unless_told_why() {
        let bare = record(&request("Bash", json!({"command": "rm -rf build"})));
        assert_eq!(bare.dialog.kind, WaitingKind::Permission);
        assert_eq!(bare.dialog.tool.as_deref(), Some("Bash"));
        assert_eq!(bare.dialog.detail.as_deref(), Some("rm -rf build"));
        assert_eq!(ids(&bare.dialog), [ALLOW, DENY]);
        assert_eq!(
            decided(&bare, &answer(&bare, DENY, &[])),
            json!({"behavior": "deny", "interrupt": true})
        );

        let mode = json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"});
        let dirs = json!({"type": "addDirectories", "destination": "session",
                          "directories": ["/tmp/x", "/private/tmp/x"]});
        let mut payload = request("Write", json!({"file_path": "/tmp/x/f"}));
        payload["permission_suggestions"] = json!([mode, dirs]);
        let r = record(&payload);
        assert_eq!(ids(&r.dialog), [ALLOW, SUGGESTED, DENY]);
        assert_eq!(
            r.dialog.choices[1].label,
            "Yes, and switch to accept edits for this session; \
             Yes, and always allow access to /tmp/x, /private/tmp/x for this session"
        );
        assert_eq!(
            decided(&r, &answer(&r, SUGGESTED, &[])),
            json!({"behavior": "allow", "updatedPermissions": [mode, dirs]})
        );
        assert_eq!(
            decided(&r, &answer(&r, ALLOW, &[])),
            json!({"behavior": "allow"})
        );

        let rules = json!({"type": "addRules", "behavior": "allow", "destination": "localSettings",
                           "rules": [{"toolName": "Bash", "ruleContent": "npm view *"},
                                     {"toolName": "Bash", "ruleContent": "npm ls *"}]});
        let mut payload = request("Bash", json!({"command": "npm view x"}));
        payload["permission_suggestions"] = json!([rules]);
        let r = record(&payload);
        assert_eq!(
            r.dialog.choices[1].label,
            "Yes, and don't ask again for: npm view *, npm ls *"
        );
        assert_eq!(
            decided(&r, &answer(&r, SUGGESTED, &[])),
            json!({"behavior": "allow", "updatedPermissions": [rules]})
        );

        let mut only_mode = request("Write", json!({"file_path": "/a"}));
        only_mode["permission_suggestions"] = json!([mode]);
        let r = record(&only_mode);
        assert_eq!(
            r.dialog.choices[1].label,
            "Yes, and switch to accept edits for this session"
        );

        let mut no = answer(&r, DENY, &[]);
        no.message = Some("use cargo instead".into());
        assert_eq!(
            decided(&r, &no),
            json!({"behavior": "deny", "message": "use cargo instead"})
        );
    }

    #[test]
    fn only_the_same_threads_call_of_the_same_tool_and_input_resolves_a_dialog() {
        let input = json!({"command": "cargo test"});
        let mut payload = request("Bash", input.clone());
        payload["agent_id"] = json!("a1");
        let r = record(&payload);
        let post = |event: &str, agent: Option<&str>, tool: &str, input: &Value| {
            let mut p = json!({"hook_event_name": event, "tool_name": tool,
                               "tool_input": input, "tool_use_id": "t"});
            if let Some(agent) = agent {
                p["agent_id"] = json!(agent);
            }
            resolved(&r, &p)
        };
        assert!(post("PostToolUse", Some("a1"), "Bash", &input));
        assert!(post("PostToolUseFailure", Some("a1"), "Bash", &input));
        assert!(
            !post("PostToolUse", None, "Bash", &input),
            "the main thread"
        );
        assert!(!post("PostToolUse", Some("a2"), "Bash", &input));
        assert!(!post(
            "PostToolUse",
            Some("a1"),
            "Bash",
            &json!({"command": "ls"})
        ));
        assert!(!post("PostToolUse", Some("a1"), "Read", &input));
        assert!(!post("PermissionRequest", Some("a1"), "Bash", &input));
    }

    #[test]
    fn a_plan_is_approved_with_or_without_a_mode_or_sent_back() {
        let input = json!({"plan": "# Add login\n- form", "planFilePath": "/p/plan.md"});
        let r = record(&request("ExitPlanMode", input.clone()));
        assert_eq!(r.dialog.kind, WaitingKind::Plan);
        assert_eq!(r.dialog.detail.as_deref(), Some("Add login"));
        assert_eq!(r.dialog.plan.as_deref(), Some("# Add login\n- form"));
        assert_eq!(ids(&r.dialog), [AUTO, MANUAL, KEEP_PLANNING]);

        assert_eq!(
            decided(&r, &answer(&r, MANUAL, &[])),
            json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": [
                {"type": "setMode", "mode": "default", "destination": "session"}]})
        );
        assert_eq!(
            decided(&r, &answer(&r, AUTO, &[])),
            json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": [
                {"type": "setMode", "mode": "auto", "destination": "session"}]})
        );
        assert_eq!(
            decided(&r, &answer(&r, KEEP_PLANNING, &[])),
            json!({"behavior": "deny"}),
            "keeps planning: no interrupt"
        );
        let mut keep = answer(&r, KEEP_PLANNING, &[]);
        keep.message = Some("split step 2".into());
        assert_eq!(
            decided(&r, &keep),
            json!({"behavior": "deny", "message": "split step 2"})
        );

        let (dialog, reply_context) =
            dialog_with(&request("ExitPlanMode", input.clone()), || false).unwrap();
        assert_eq!(ids(&dialog), [ACCEPT_EDITS, MANUAL, KEEP_PLANNING]);
        let r = DialogRecord {
            dialog,
            pid: Some(1),
            started: None,
            terminal: false,
            reply_context,
        };
        assert_eq!(
            decided(&r, &answer(&r, ACCEPT_EDITS, &[])),
            json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": [
                {"type": "setMode", "mode": "acceptEdits", "destination": "session"}]})
        );
    }

    #[test]
    fn auto_mode_is_offered_only_for_a_supported_model_and_no_settings_file_turning_it_off() {
        for (model, offered) in [
            ("claude-sonnet-5-5", true),
            ("claude-opus-4-6[1m]", true),
            ("us.anthropic.claude-opus-4-6-v1:0", true),
            ("claude-sonnet-4-6", true),
            ("claude-opus-4-5-20251101", false),
            ("claude-sonnet-4-20250514", false),
            ("claude-haiku-4-5", false),
            ("claude-haiku-5-5", true),
            ("claude-fable-1", true),
            ("claude-3-5-sonnet-20241022", false),
            ("gpt-5", false),
        ] {
            let payload = json!({"model": model});
            assert_eq!(auto_mode_offered(&payload, &[]), offered, "{model}");
        }
        assert!(!auto_mode_offered(&json!({}), &[]), "no model");

        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let payload = json!({"model": "claude-sonnet-5-5"});
        let plain = file("plain.json", r#"{"model": "opus"}"#);
        let broken = file("broken.json", "{");
        let missing = dir.path().join("missing.json");
        let other = file("other.json", r#"{"disableAutoMode": "enable"}"#);
        assert!(auto_mode_offered(
            &payload,
            &[plain.clone(), broken, missing, other]
        ));
        for (name, text) in [
            ("top.json", r#"{"disableAutoMode": "disable"}"#),
            (
                "nested.json",
                r#"{"permissions": {"disableAutoMode": "disable"}}"#,
            ),
        ] {
            let off = file(name, text);
            assert!(
                !auto_mode_offered(&payload, &[plain.clone(), off]),
                "{name}"
            );
        }
    }

    #[test]
    fn other_events_open_no_dialog() {
        assert!(dialog(&json!({"hook_event_name": "PostToolUse", "tool_name": "Bash"})).is_none());
        assert!(
            dialog(&request("AskUserQuestion", json!({"questions": []}))).is_none(),
            "no questions to answer"
        );
    }

    #[test]
    fn a_tool_call_starting_after_its_prompt_opened_says_it_was_approved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let input = json!({"command": "sleep 20", "description": "Wait"});
        let started = |input: &Value| {
            json!({"type": "call-started", "name": "Bash", "input": input, "toolUseId": "t"})
                .to_string()
        };
        // The same call run before the prompt opened says nothing of it.
        append(&path, &[started(&input)]);
        let mut payload = request("Bash", input.clone());
        payload["transcript_path"] = json!(path);
        let (dialog, reply_context) = dialog(&payload).unwrap();
        let record = DialogRecord {
            dialog,
            pid: Some(1),
            started: None,
            terminal: false,
            reply_context,
        };
        assert!(!super::started(&record));

        append(&path, &[started(&json!({"command": "ls"}))]);
        assert!(!super::started(&record));

        append(&path, &[started(&input)]);
        assert!(super::started(&record));
    }
}
