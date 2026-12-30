//! Remote input seams: reading and preparing the harness's input line for
//! typed text, and the dialogs its hooks let the user answer remotely.

use std::path::Path;

use crate::harness::{Harness, antigravity, claude_code, codex, opencode};
use crate::state::runtime::{Answer, Dialog, DialogRecord, WaitingKind};

impl Harness {
    /// Whether the input line on this harness's `screen`, captured with its
    /// escape sequences, is empty and takes typed keys as text; `None` when
    /// it can't tell. `home` holds the harness's config.
    ///
    /// `config_dir` is the value the agent's environment gave
    /// [`config_dir_env`](Self::config_dir_env), if any.
    pub fn input_is_empty(
        self,
        screen: &str,
        home: &Path,
        config_dir: Option<&Path>,
    ) -> Option<bool> {
        match self {
            Harness::ClaudeCode => claude_code::input::is_empty(screen, home, config_dir),
            Harness::Codex => codex::input::is_empty(screen),
            Harness::OpenCode => opencode::input::is_empty(screen),
            Harness::Antigravity => antigravity::input::is_empty(screen, home),
        }
    }

    /// The tmux key that switches an input line on `screen` into a mode that
    /// takes typed keys as text, changing nothing else, and the one that
    /// erases it should the line have taken it as text; `None` when it
    /// already does or can't. Arguments as for
    /// [`input_is_empty`](Self::input_is_empty).
    pub fn text_mode_key(
        self,
        screen: &str,
        home: &Path,
        config_dir: Option<&Path>,
    ) -> Option<(&'static str, &'static str)> {
        match self {
            Harness::ClaudeCode => claude_code::input::text_mode_key(screen, home, config_dir),
            Harness::Codex => codex::input::text_mode_key(screen),
            Harness::Antigravity => antigravity::input::text_mode_key(screen, home),
            Harness::OpenCode => None,
        }
    }

    /// The tmux keys that interrupt a turn on this harness, its pane showing
    /// `screen`, pressed in order, each on its own.
    pub fn interrupt_keys(self, screen: &str) -> &'static [&'static str] {
        match self {
            Harness::ClaudeCode => claude_code::input::interrupt_keys(screen),
            Harness::Codex => codex::input::INTERRUPT_KEYS,
            Harness::OpenCode => opencode::input::INTERRUPT_KEYS,
            Harness::Antigravity => antigravity::input::INTERRUPT_KEYS,
        }
    }

    /// The key that closes an open dialog of `kind` that takes an
    /// interrupt's keys without ending the turn, so an interrupt must close
    /// it first; `None` when an interrupt's keys reach the turn through it.
    pub fn interrupt_held_by(self, kind: WaitingKind) -> Option<&'static str> {
        match self {
            Harness::ClaudeCode => claude_code::input::interrupt_held_by(kind),
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => None,
        }
    }

    /// The environment variable that moves the harness's config away from
    /// its default, where the input line's settings are read, for the
    /// SessionStart hook to record from the agent's own environment.
    pub fn config_dir_env(self) -> Option<&'static str> {
        match self {
            Harness::ClaudeCode => Some(claude_code::input::CONFIG_DIR_ENV),
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => None,
        }
    }

    /// The hook events whose payloads open a dialog the user can answer
    /// remotely ([`dialog`](Self::dialog)), for `pm harness hooks dialog`.
    /// Empty for a harness whose loop is a plugin, which calls it itself,
    /// and for codex, which runs its hooks before showing a dialog, so a
    /// hook waiting on the phone would hide the terminal's (its async
    /// questions are [`typed_dialog`](Self::typed_dialog)s).
    pub fn dialog_events(self) -> &'static [&'static str] {
        match self {
            Harness::ClaudeCode => claude_code::dialog::EVENTS,
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => &[],
        }
    }

    /// The dialog a payload of `pm harness hooks dialog` opens, with what
    /// [`dialog_decision`](Self::dialog_decision) will need; `None` when
    /// none the user can answer remotely.
    pub fn dialog(self, payload: &serde_json::Value) -> Option<(Dialog, serde_json::Value)> {
        match self {
            Harness::ClaudeCode => claude_code::dialog::dialog(payload),
            Harness::Codex => None,
            Harness::OpenCode => opencode::dialog::dialog(payload),
            Harness::Antigravity => None,
        }
    }

    /// Whether a payload of `pm harness hooks waiting` says `record`'s
    /// dialog was answered at the terminal. Only Claude Code needs it: it
    /// leaves the hook of a dialog approved there running, while opencode's
    /// plugin ends the hook of an ask settled at the TUI.
    pub fn dialog_resolved(self, record: &DialogRecord, payload: &serde_json::Value) -> bool {
        match self {
            Harness::ClaudeCode => {
                claude_code::dialog::resolved(record, payload)
                    || claude_code::elicitation::resolved(record, payload)
            }
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => false,
        }
    }

    /// Whether the harness's own record says `record`'s dialog was answered
    /// at the terminal, before any hook event does. Only Claude Code: an
    /// approved tool call fires `PostToolUse` only once it ends, but its
    /// transcript says the call started at once.
    pub fn dialog_started(self, record: &DialogRecord) -> bool {
        match self {
            Harness::ClaudeCode => claude_code::dialog::started(record),
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => false,
        }
    }

    /// The dialog a payload of `pm harness hooks waiting` opens that no
    /// hook holds, answered by typing [`typed_reply`](Self::typed_reply),
    /// with what that needs; `None` when none. Only codex's async
    /// questions: the tool returns at once, leaving the question pending in
    /// the TUI until a prompt is submitted or the turn ends.
    pub fn typed_dialog(self, payload: &serde_json::Value) -> Option<(Dialog, serde_json::Value)> {
        match self {
            Harness::Codex => codex::dialog::dialog(payload),
            Harness::ClaudeCode | Harness::OpenCode | Harness::Antigravity => None,
        }
    }

    /// The dialog a payload of `pm harness hooks waiting` opens that only
    /// the terminal answers, with what [`dialog_resolved`](Self::dialog_resolved)
    /// needs to match the event that closes it; `None` when none. Only
    /// Claude Code's MCP elicitations, which no hook holds and nothing else
    /// reports closing.
    pub fn terminal_dialog(
        self,
        payload: &serde_json::Value,
    ) -> Option<(Dialog, serde_json::Value)> {
        match self {
            Harness::ClaudeCode => claude_code::elicitation::dialog(payload),
            Harness::Codex | Harness::OpenCode | Harness::Antigravity => None,
        }
    }

    /// The prompt that gives `answer`, which `record` accepts, to the
    /// [`typed_dialog`](Self::typed_dialog) it records.
    pub fn typed_reply(self, record: &DialogRecord, answer: &Answer) -> String {
        match self {
            Harness::Codex => codex::dialog::reply(record, answer),
            // Never opens one.
            Harness::ClaudeCode | Harness::OpenCode | Harness::Antigravity => String::new(),
        }
    }

    /// Whether `prompt` answers `record`'s [`typed_dialog`](Self::typed_dialog),
    /// typed by [`typed_reply`](Self::typed_reply) or at the terminal.
    pub fn typed_reply_answers(self, record: &DialogRecord, prompt: &str) -> bool {
        match self {
            Harness::Codex => codex::dialog::answered_by(record, prompt),
            Harness::ClaudeCode | Harness::OpenCode | Harness::Antigravity => false,
        }
    }

    /// What the dialog hook prints for `answer`, which `record` accepts: the
    /// decision its harness, or plugin, applies.
    pub fn dialog_decision(self, record: &DialogRecord, answer: &Answer) -> serde_json::Value {
        match self {
            Harness::ClaudeCode => claude_code::dialog::decision(record, answer),
            // Never opens one.
            Harness::Codex | Harness::Antigravity => serde_json::Value::Null,
            Harness::OpenCode => opencode::dialog::decision(answer),
        }
    }
}
