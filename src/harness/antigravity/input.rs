//! Reading agy's input line off a screen captured with its escape
//! sequences (verified on 1.5.21). The line opens with a blue `>`; empty,
//! it holds nothing or a grey placeholder naming the mode (`Auto mode:
//! edits & safe commands…`). An approval dialog marks its current option
//! with the same `>` before a number, so a numbered line reads as unknown.
//!
//! With `editorMode: "vim"` in the user's `settings.json`, the footer
//! shows `-- INSERT --` in INSERT mode and nothing in NORMAL mode, where
//! typed keys are commands; `i` enters INSERT mode. pm's spawn sets
//! `vimInsertFirst`, so a session starts in INSERT mode and Enter submits.
//!
//! Input typed while a turn runs, or while a Stop hook blocks, is queued
//! above the line as `▸ … (alt+m to send immediately)`.

use std::path::Path;

use crate::harness::screen::{plain_text, visible_text};

const PROMPT: char = '>';
const PLACEHOLDER_COLOUR: &str = "\x1b[90m";
const VIM_INSERT: &str = "-- INSERT --";
const QUEUED: &str = "to send immediately)";
const SUBAGENTS: &str = "subagent(s)";
const TURN_RUNNING: &str = "esc to cancel";

/// One Escape ends the turn; a second offers to rewind.
pub(in crate::harness) const INTERRUPT_KEYS: &[&str] = &["Escape"];

/// Whether the input line at the bottom of `screen` is empty and takes
/// typed keys as text; `None` when none is found or it would not.
pub(in crate::harness) fn is_empty(screen: &str, home: &Path) -> Option<bool> {
    let empty = line_empty(screen)?;
    (!vim_normal(screen, home)).then_some(empty)
}

/// `i` for an empty line in vim NORMAL mode, and `BSpace` to erase it
/// should the line have taken it as text.
pub(in crate::harness) fn text_mode_key(
    screen: &str,
    home: &Path,
) -> Option<(&'static str, &'static str)> {
    (vim_normal(screen, home) && line_empty(screen) == Some(true)).then_some(("i", "BSpace"))
}

/// Whether agy's footer shows subagents still running (`subagent(s)`,
/// drawn dim), or a turn running (`esc to cancel`): the one agy starts
/// with a subagent's result, whose end fires Stop again.
pub(in crate::harness) fn subagents_or_turn_running(screen: &str) -> bool {
    screen
        .lines()
        .rev()
        .find(|line| !plain_text(line).trim().is_empty())
        .is_some_and(|footer| {
            let footer = plain_text(footer);
            footer.contains(SUBAGENTS) || footer.trim_start().starts_with(TURN_RUNNING)
        })
}

/// Whether input the user typed waits queued behind the running turn.
pub(in crate::harness) fn queued(screen: &str) -> bool {
    screen
        .lines()
        .any(|line| visible_text(line).trim_end().ends_with(QUEUED))
}

fn line_empty(screen: &str) -> Option<bool> {
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines
        .iter()
        .rposition(|line| visible_text(line).starts_with(PROMPT))?;
    let raw = lines[at];
    let rest = visible_text(raw);
    let rest = rest.trim_start_matches(PROMPT).trim();
    let numbered = rest
        .split_once(". ")
        .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if numbered {
        return None;
    }
    let after_prompt = raw.split_once(PROMPT).map_or("", |(_, r)| r);
    let placeholder = after_prompt
        .trim_start_matches("\x1b[39m")
        .trim_start()
        .starts_with(PLACEHOLDER_COLOUR);
    Some(rest.is_empty() || placeholder)
}

fn vim_normal(screen: &str, home: &Path) -> bool {
    vim_mode(home) && !screen.lines().any(|l| visible_text(l).contains(VIM_INSERT))
}

/// Whether the user's agy settings put the input line in vim mode.
fn vim_mode(home: &Path) -> bool {
    let file = super::cli_dir(home).join("settings.json");
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("editorMode")?.as_str().map(|m| m == "vim"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "\x1b[90m────────────\x1b[39m";

    fn screen(line: &str, footer: &str) -> String {
        format!(
            "\x1b[94m>\x1b[39m Say HELLO.\n  HELLO\n{RULE}\n{line}\n{RULE}\n{footer}\x1b[33mauto\x1b[2m\x1b[39m · Gemini\n"
        )
    }

    const EMPTY: &str = "\x1b[94m>\x1b[39m ";
    const PLACEHOLDER: &str = "\x1b[94m>\x1b[39m \x1b[90mAuto mode: edits & safe commands auto-approved (shift+tab to cycle)\x1b[39m";
    const DRAFT: &str = "\x1b[94m>\x1b[39m half a thought";
    const INSERT: &str = "\x1b[1m-- INSERT --\x1b[0m \x1b[90m? for shortcuts\x1b[39m ";

    fn vim_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let dir = super::super::cli_dir(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"editorMode": "vim"}"#).unwrap();
        home
    }

    #[test]
    fn an_empty_line_or_placeholder_reads_empty_and_a_draft_does_not() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(is_empty(&screen(EMPTY, ""), home), Some(true));
        assert_eq!(is_empty(&screen(PLACEHOLDER, ""), home), Some(true));
        assert_eq!(is_empty(&screen(DRAFT, ""), home), Some(false));
        assert_eq!(text_mode_key(&screen(EMPTY, ""), home), None);
        let dialog = "Run this command?\n\x1b[94m>\x1b[39m 1. Yes, run command\n  4. No, cancel\n";
        assert_eq!(is_empty(dialog, home), None);
        assert_eq!(is_empty("nothing drawn yet", home), None);
    }

    #[test]
    fn vim_normal_mode_takes_no_text_until_i() {
        let home = vim_home();
        let home = home.path();
        assert_eq!(is_empty(&screen(EMPTY, ""), home), None);
        assert_eq!(
            text_mode_key(&screen(EMPTY, ""), home),
            Some(("i", "BSpace"))
        );
        assert_eq!(text_mode_key(&screen(DRAFT, ""), home), None);
        assert_eq!(is_empty(&screen(EMPTY, INSERT), home), Some(true));
        assert_eq!(text_mode_key(&screen(EMPTY, INSERT), home), None);
    }

    #[test]
    fn running_subagents_or_a_turn_show_in_the_footer() {
        let footer = |hint: &str| {
            format!(
                "{RULE}\n\x1b[90m{hint}\x1b[39m   \x1b[33mauto\x1b[2m\x1b[39m · Gemini · low\n\n"
            )
        };
        let running = subagents_or_turn_running;
        assert!(running(&footer("? for shortcuts subagent(s)")));
        let dim = "\x1b[90m? for shortcuts\x1b[39m \x1b[2msubagent(s)\x1b[22m   auto\n";
        assert!(running(dim), "drawn dim");
        assert!(running(&footer("esc to cancel")), "the follow-up turn runs");
        assert!(!running(&footer("? for shortcuts")));
        let replied = format!("  the subagent(s) said KIWI\n{}", footer("? for shortcuts"));
        assert!(!running(&replied), "only the footer counts");
    }

    #[test]
    fn queued_input_is_seen() {
        let queued = "\x1b[90m▸ Say hi (alt+m to send immediately)\x1b[39m\n";
        assert!(super::queued(queued));
        assert!(!super::queued(&screen(EMPTY, "")));
    }
}
