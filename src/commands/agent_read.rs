//! `pm msg read`: one message from the agent's inbox. A bare read (no
//! `--index`) is the read every wake prompt asks for, so it must never
//! error over which sender to take when several have unread messages: it
//! takes the one [`messages::resolve_sender`] picks and names the others in
//! a footer.

use std::path::Path;

use crate::error::{PmError, Result};
use crate::messages::{self, Message};
use crate::state::paths;

/// Parsed `--index` spec from the CLI. `None` means "no --index given".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexSpec {
    /// Absolute: `--index 3` → message 3.
    Absolute(u32),
    /// Relative to the cursor: `--index +2` → cursor + 2.
    RelativePlus(u32),
    /// Relative to the cursor: `--index -1` → cursor - 1.
    RelativeMinus(u32),
}

impl IndexSpec {
    /// Parse the CLI string form: "3", "+2", "-1".
    pub fn parse(s: &str) -> Result<Self> {
        if let Some(rest) = s.strip_prefix('+') {
            let n: u32 = rest.parse().map_err(|_| {
                PmError::Messaging(format!(
                    "invalid --index '{s}': expected a number after '+'"
                ))
            })?;
            if n == 0 {
                return Err(PmError::Messaging(
                    "invalid --index '+0': use --index (no flag) to read the next message"
                        .to_string(),
                ));
            }
            Ok(IndexSpec::RelativePlus(n))
        } else if let Some(rest) = s.strip_prefix('-') {
            let n: u32 = rest.parse().map_err(|_| {
                PmError::Messaging(format!(
                    "invalid --index '{s}': expected a number after '-'"
                ))
            })?;
            if n == 0 {
                return Err(PmError::Messaging(
                    "invalid --index '-0': use a positive offset".to_string(),
                ));
            }
            Ok(IndexSpec::RelativeMinus(n))
        } else {
            let n: u32 = s.parse().map_err(|_| {
                PmError::Messaging(format!(
                    "invalid --index '{s}': expected an absolute number, '+N', or '-N'"
                ))
            })?;
            if n == 0 {
                return Err(PmError::Messaging(
                    "invalid --index '0': message indices start at 1".to_string(),
                ));
            }
            Ok(IndexSpec::Absolute(n))
        }
    }

    /// Resolve this spec to an absolute message index for the given cursor.
    ///
    /// Conventions (with cursor = "last processed index"):
    /// - `+N` addresses `cursor + N`, so `+1` is the next unread message.
    /// - `-N` addresses `cursor + 1 - N`, so `-1` is the last-processed
    ///   message (i.e. the cursor itself), `-2` is one before, etc.
    /// - `N` (absolute) addresses message N directly.
    fn resolve(self, cursor: u32) -> Result<u32> {
        match self {
            IndexSpec::Absolute(n) => Ok(n),
            IndexSpec::RelativePlus(n) => Ok(cursor + n),
            IndexSpec::RelativeMinus(n) => {
                // `-1` → cursor (last processed); `-N` → cursor + 1 - N.
                if n > cursor {
                    Err(PmError::Messaging(format!(
                        "--index -{n} goes before the start of the inbox (cursor is at {cursor})"
                    )))
                } else {
                    Ok(cursor + 1 - n)
                }
            }
        }
    }
}

/// Read a single message from an agent's inbox.
///
/// Without `--index`: reads the next unread message (cursor + 1) and
/// **advances the cursor** so that repeated calls walk through the queue.
///
/// With `--index`: reads a specific message without touching the cursor
/// (pure historical lookup). `--from` must be explicit in this case.
///
/// Returns formatted output lines suitable for printing.
pub fn agent_read(
    project_root: &Path,
    feature: &str,
    agent: &str,
    from: Option<&str>,
    index: Option<IndexSpec>,
) -> Result<Vec<String>> {
    let messages_dir = paths::messages_dir(project_root);

    match index {
        None => {
            // Next-unread mode: resolve sender, read cursor + 1, then
            // advance the cursor so the next call returns the following
            // message. One sender per read: other senders with unread
            // messages are only named in the footer.
            let Some(choice) = messages::resolve_sender(&messages_dir, feature, agent, from)?
            else {
                return Ok(vec!["No new messages".to_string()]);
            };
            let sender = choice.sender;
            let cur = messages::cursor_for(&messages_dir, feature, agent, &sender)?;
            let msg = messages::read_at(&messages_dir, feature, agent, &sender, cur + 1)?;
            let mut lines = match msg {
                Some(m) => {
                    messages::next(&messages_dir, feature, agent, &sender)?;
                    messages::save_last_read(
                        &messages_dir,
                        feature,
                        agent,
                        &messages::LastRead {
                            sender: m.meta.sender.clone(),
                            sender_scope: m.meta.sender_scope.clone(),
                            sender_project: m.meta.sender_project.clone(),
                            from_outside: m.meta.from_outside,
                            from_shell: m.meta.from_shell,
                            index: m.index,
                        },
                    )?;
                    format_message(&m, Some(feature))
                }
                None => vec![format!("No new messages from {sender}")],
            };
            if !choice.pending.is_empty() {
                lines.push(String::new());
                lines.push(pending_footer(&choice.pending));
            }
            Ok(lines)
        }
        Some(spec) => {
            // --index requires explicit --from: the caller is deliberately
            // addressing a historical message, not "the next unread".
            // Does NOT advance the cursor.
            let from = from.ok_or_else(|| {
                PmError::Messaging("--index requires --from <sender>".to_string())
            })?;
            let sender = &messages::resolve_from(&messages_dir, feature, agent, from)?;
            let cur = messages::cursor_for(&messages_dir, feature, agent, sender)?;
            let resolved = spec.resolve(cur)?;
            let msg = messages::read_at(&messages_dir, feature, agent, sender, resolved)?;
            match msg {
                Some(m) => Ok(format_message(&m, Some(feature))),
                None => Ok(vec![format!("No message [{resolved:03}] from {sender}")]),
            }
        }
    }
}

/// `pending` is oldest first, so the hint names the sender a bare read
/// would pick next.
fn pending_footer(pending: &[String]) -> String {
    let noun = if pending.len() == 1 {
        "sender"
    } else {
        "senders"
    };
    format!(
        "{} more {noun} pending: {} — pm msg read --from {}",
        pending.len(),
        pending.join(", "),
        pending[0]
    )
}

fn format_message(m: &Message, current_scope: Option<&str>) -> Vec<String> {
    let is_cross_scope = match (&m.meta.sender_scope, current_scope) {
        (Some(scope), Some(cs)) => scope != cs,
        _ => false,
    };
    let is_cross_project = m.meta.sender_project.is_some();

    let timestamp = m.meta.timestamp.strftime("%Y-%m-%d %H:%M:%S UTC");
    let note = if messages::is_no_reply(&m.sender) {
        " (sent by pm, not an agent: no one to reply to; report as `pm workflow show` says)"
    } else if m.meta.from_outside {
        " (sent from outside every project: no one to reply to)"
    } else if m.meta.from_shell {
        " (sent from a shell, not by an agent: no one to reply to; report in your own session)"
    } else {
        ""
    };
    // The opencode never-idle plugin's MESSAGE_HEADER matches this prefix to
    // tell that a read took a message.
    let header = format!(
        "--- from {} [{:03}] {timestamp}{note} ---",
        m.sender, m.index
    );
    let mut lines = vec![header, m.body.clone()];

    if note.is_empty() && (is_cross_scope || is_cross_project) {
        lines.push(String::new());
        lines.push("Reply: pm msg reply <<'EOF' ... EOF".to_string());
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages;
    use crate::testing::bare_project;
    use tempfile::tempdir;

    // --- IndexSpec parsing ---

    #[test]
    fn index_spec_parse_absolute() {
        assert_eq!(IndexSpec::parse("3").unwrap(), IndexSpec::Absolute(3));
        assert_eq!(IndexSpec::parse("12").unwrap(), IndexSpec::Absolute(12));
    }

    #[test]
    fn index_spec_rejects_absolute_zero() {
        // Message indices start at 1; absolute 0 is nonsensical and should
        // be rejected at parse time, not silently resolve to "no message".
        let err = IndexSpec::parse("0").unwrap_err();
        assert!(format!("{err}").contains("indices start at 1"));
    }

    #[test]
    fn index_spec_parse_relative_plus() {
        assert_eq!(IndexSpec::parse("+2").unwrap(), IndexSpec::RelativePlus(2));
    }

    #[test]
    fn index_spec_parse_relative_minus() {
        assert_eq!(IndexSpec::parse("-1").unwrap(), IndexSpec::RelativeMinus(1));
    }

    #[test]
    fn index_spec_rejects_garbage() {
        assert!(IndexSpec::parse("abc").is_err());
        assert!(IndexSpec::parse("+abc").is_err());
        assert!(IndexSpec::parse("-").is_err());
        assert!(IndexSpec::parse("+0").is_err());
        assert!(IndexSpec::parse("-0").is_err());
    }

    #[test]
    fn index_spec_resolve_relative_minus_past_start_errors() {
        // cursor=2, -3 → 2 + 1 - 3 = 0, which is before the start.
        let err = IndexSpec::RelativeMinus(3).resolve(2).unwrap_err();
        assert!(format!("{err}").contains("before the start"));
    }

    #[test]
    fn index_spec_resolve_cursor_plus_one_minus_n() {
        // +1 is the next unread (cursor + 1).
        assert_eq!(IndexSpec::RelativePlus(1).resolve(3).unwrap(), 4);
        // -1 is the last processed (cursor).
        assert_eq!(IndexSpec::RelativeMinus(1).resolve(3).unwrap(), 3);
        // -2 is one back from the last processed.
        assert_eq!(IndexSpec::RelativeMinus(2).resolve(3).unwrap(), 2);
        // -N with N == cursor hits index 1 (the earliest message).
        assert_eq!(IndexSpec::RelativeMinus(3).resolve(3).unwrap(), 1);
    }

    // --- agent_read ---

    #[test]
    fn read_next_unread_implicit_sender() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "fix the bug").unwrap();

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [001]"));
        assert_eq!(lines[1], "fix the bug");
    }

    #[test]
    fn a_brief_reads_as_from_pm_with_nothing_to_reply_to() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        crate::commands::feat_common::enqueue_initial_context(
            &root,
            "login",
            &["implementer".to_string()],
            "the task",
        )
        .unwrap();

        let lines = agent_read(&root, "login", "implementer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from no-reply-brief [001] "));
        assert!(lines[0].contains("no one to reply to"), "{}", lines[0]);
        assert_eq!(lines[1..], ["the task"]);
    }

    #[test]
    fn read_no_messages() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert_eq!(lines, vec!["No new messages"]);
    }

    #[test]
    fn read_advances_cursor() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "three").unwrap();

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[1].contains("one"));
        assert_eq!(
            messages::cursor_for(&mdir, "login", "reviewer", "implementer@login").unwrap(),
            1
        );

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[1].contains("two"));
        assert_eq!(
            messages::cursor_for(&mdir, "login", "reviewer", "implementer@login").unwrap(),
            2
        );

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[1].contains("three"));
        assert_eq!(
            messages::cursor_for(&mdir, "login", "reviewer", "implementer@login").unwrap(),
            3
        );

        // After exhausting all messages, should say no new messages.
        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert_eq!(lines, vec!["No new messages"]);
    }

    #[test]
    fn read_with_index_does_not_advance_cursor() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "msg").unwrap();

        // Reading with --index is pure: cursor stays at 0.
        agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::Absolute(1)),
        )
        .unwrap();

        assert_eq!(
            messages::cursor_for(&mdir, "login", "reviewer", "implementer@login").unwrap(),
            0
        );
    }

    #[test]
    fn read_multiple_senders_reads_oldest_and_names_the_rest() {
        // Three senders queued out of name order. Each bare read takes one
        // sender's next message and names the remaining senders, oldest
        // first, so a sequence of bare reads drains the inbox by age.
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        for sender in ["zed", "amy", "mid"] {
            messages::send(
                &mdir,
                "login",
                "reviewer",
                sender,
                &format!("from {sender}"),
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from zed@login [001]"));
        assert_eq!(lines[1], "from zed");
        assert_eq!(
            lines.last().unwrap(),
            "2 more senders pending: amy@login, mid@login — pm msg read --from amy@login"
        );
        assert_eq!(
            messages::cursor_for(&mdir, "login", "reviewer", "amy@login").unwrap(),
            0,
            "pending senders' cursors must not move"
        );

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from amy@login [001]"));
        assert_eq!(
            lines.last().unwrap(),
            "1 more sender pending: mid@login — pm msg read --from mid@login"
        );

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from mid@login [001]"));
        assert!(!lines.iter().any(|l| l.contains("pending")));

        assert_eq!(
            agent_read(&root, "login", "reviewer", None, None).unwrap(),
            vec!["No new messages"]
        );
    }

    #[test]
    fn read_explicit_from_still_names_other_pending_senders() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "zed", "a").unwrap();
        messages::send(&mdir, "login", "reviewer", "amy", "b").unwrap();

        let lines = agent_read(&root, "login", "reviewer", Some("amy"), None).unwrap();
        assert!(lines[0].starts_with("--- from amy@login [001]"));
        assert_eq!(
            lines.last().unwrap(),
            "1 more sender pending: zed@login — pm msg read --from zed@login"
        );
    }

    #[test]
    fn read_multiple_senders_records_last_read_for_the_sender_read() {
        // `pm msg reply` must target the message just read, not a sender
        // that is merely pending.
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send_with_scope(&mdir, "login", "reviewer", "zed", "first", Some("main"))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        messages::send_with_scope(&mdir, "login", "reviewer", "amy", "second", Some("other"))
            .unwrap();

        agent_read(&root, "login", "reviewer", None, None).unwrap();

        let lr = messages::load_last_read(&mdir, "login", "reviewer")
            .unwrap()
            .unwrap();
        assert_eq!(lr.sender, "zed");
        assert_eq!(lr.sender_scope.as_deref(), Some("main"));
        assert_eq!(lr.index, 1);
    }

    #[test]
    fn read_explicit_from_picks_one_sender() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "a").unwrap();
        messages::send(&mdir, "login", "reviewer", "user", "b").unwrap();

        let lines = agent_read(&root, "login", "reviewer", Some("user"), None).unwrap();
        assert!(lines[0].contains("from user"));
        assert_eq!(lines[1], "b");
    }

    #[test]
    fn read_absolute_index_requires_from() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "msg").unwrap();

        let err = agent_read(
            &root,
            "login",
            "reviewer",
            None,
            Some(IndexSpec::Absolute(1)),
        )
        .unwrap_err();
        assert!(format!("{err}").contains("--index requires --from"));
    }

    #[test]
    fn read_absolute_index_with_from() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();

        let lines = agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::Absolute(2)),
        )
        .unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [002]"));
        assert_eq!(lines[1], "two");
    }

    #[test]
    fn read_relative_plus_peeks_ahead() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "three").unwrap();

        // Cursor at 0. +2 → index 2.
        let lines = agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::RelativePlus(2)),
        )
        .unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [002]"));
        assert_eq!(lines[1], "two");
    }

    #[test]
    fn read_relative_minus_one_is_last_processed() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();
        messages::next(&mdir, "login", "reviewer", "implementer@login").unwrap();
        messages::next(&mdir, "login", "reviewer", "implementer@login").unwrap();

        // Cursor at 2 (= last processed). -1 → the last processed message,
        // i.e. index 2 ("two"). This matches the symmetry: +1 is the next
        // unread, -1 is the last processed.
        let lines = agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::RelativeMinus(1)),
        )
        .unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [002]"));
        assert_eq!(lines[1], "two");
    }

    #[test]
    fn read_relative_minus_two_goes_one_further_back() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();
        messages::next(&mdir, "login", "reviewer", "implementer@login").unwrap();
        messages::next(&mdir, "login", "reviewer", "implementer@login").unwrap();

        // Cursor at 2. -2 → cursor + 1 - 2 = index 1 ("one").
        let lines = agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::RelativeMinus(2)),
        )
        .unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [001]"));
        assert_eq!(lines[1], "one");
    }

    #[test]
    fn read_relative_minus_one_errors_at_cursor_zero() {
        // Before anything is processed (cursor = 0), -1 has nothing to
        // look back at; the formula says cursor + 1 - 1 = 0 which is
        // rejected as "before the start".
        let err = IndexSpec::RelativeMinus(1).resolve(0).unwrap_err();
        assert!(format!("{err}").contains("before the start"));
    }

    #[test]
    fn read_nonexistent_index_reports_friendly() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();

        let lines = agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::Absolute(99)),
        )
        .unwrap();
        assert_eq!(lines, vec!["No message [099] from implementer@login"]);
    }

    #[test]
    fn read_no_unread_with_explicit_from_says_no_new_messages() {
        // When --from is explicit but that sender has no unread messages,
        // we emit the friendly "No new messages from X" form, not the
        // technical "No message [NNN]" form which is reserved for --index.
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "msg").unwrap();
        messages::next(&mdir, "login", "reviewer", "implementer@login").unwrap();

        let lines = agent_read(&root, "login", "reviewer", Some("implementer"), None).unwrap();
        assert_eq!(lines, vec!["No new messages from implementer@login"]);
    }

    #[test]
    fn read_displays_sender_scope_when_present() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        // Use send_with_scope to set the sender scope
        messages::send_with_scope(
            &mdir,
            "login",
            "reviewer",
            "implementer",
            "cross-scope msg",
            Some("other-feature"),
        )
        .unwrap();

        let lines = agent_read(&root, "login", "reviewer", None, None).unwrap();
        assert!(lines[0].starts_with("--- from implementer@other-feature [001]"));
        assert_eq!(lines[1], "cross-scope msg");
    }

    #[test]
    fn read_displays_sender_project_when_present() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send_full(
            &mdir,
            "main",
            "reviewer",
            "implementer",
            "cross-project msg",
            Some("login"),
            Some("other-app"),
        )
        .unwrap();

        let lines = agent_read(&root, "main", "reviewer", None, None).unwrap();
        assert!(lines[0].contains("implementer@login@other-app"));
        assert_eq!(lines[1], "cross-project msg");
    }

    #[test]
    fn a_bare_read_takes_the_oldest_sender_when_one_is_in_another_project() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        let mdir = paths::messages_dir(&root);
        messages::send_full(
            &mdir,
            "main",
            "reviewer",
            "lead",
            "from beta",
            Some("main"),
            Some("beta"),
        )
        .unwrap();
        messages::send(&mdir, "main", "reviewer", "implementer", "local").unwrap();

        let lines = agent_read(&root, "main", "reviewer", None, None).unwrap();

        assert!(lines[0].starts_with("--- from lead@main@beta [001]"));
        assert_eq!(
            lines.last().unwrap(),
            "1 more sender pending: implementer@main — pm msg read --from implementer@main"
        );
    }

    #[test]
    fn same_named_senders_from_two_scopes_are_told_apart() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        let mdir = paths::messages_dir(&root);
        messages::send_with_scope(&mdir, "main", "main", "implementer", "a", Some("login"))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        messages::send_with_scope(&mdir, "main", "main", "implementer", "b", Some("signup"))
            .unwrap();

        let lines = agent_read(&root, "main", "main", None, None).unwrap();
        assert!(lines[0].starts_with("--- from implementer@login [001]"));
        assert_eq!(
            lines.last().unwrap(),
            "1 more sender pending: implementer@signup — pm msg read --from implementer@signup"
        );
        let err = agent_read(&root, "main", "main", Some("implementer"), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("implementer@login, implementer@signup")
        );
        let lines = agent_read(&root, "main", "main", Some("implementer@signup"), None).unwrap();
        assert_eq!(lines[1], "b");
    }

    #[test]
    fn read_cross_scope_shows_reply_hint() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send_with_scope(
            &mdir,
            "login",
            "implementer",
            "reviewer",
            "please do this",
            Some("main"),
        )
        .unwrap();

        let lines = agent_read(&root, "login", "implementer", None, None).unwrap();
        // Should suggest reply via the heredoc-redirect form (not a
        // double-quoted arg, which corrupts backticks/$ and trips prompts).
        assert!(
            lines
                .iter()
                .any(|l| l.contains("pm msg reply") && l.contains("<<'EOF'"))
        );
    }

    #[test]
    fn a_cross_scope_message_no_one_answers_has_no_reply_hint() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());
        let mdir = paths::messages_dir(&root);
        let meta = |sender: &str, from_shell: bool, from_outside: bool| messages::MessageMeta {
            sender: sender.to_string(),
            timestamp: jiff::Timestamp::now(),
            sender_scope: Some("main".into()),
            sender_project: None,
            from_outside,
            from_shell,
        };
        for meta in [
            meta("no-reply-pr", false, false),
            meta("alice", true, false),
            meta("bob", false, true),
        ] {
            messages::send_meta(&mdir, "login", "implementer", &meta, "hi").unwrap();
            let lines = agent_read(&root, "login", "implementer", None, None).unwrap();
            assert!(
                !lines.iter().any(|l| l.contains("pm msg reply")),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn read_same_scope_no_reply_hint() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "implementer", "reviewer", "same scope").unwrap();

        let lines = agent_read(&root, "login", "implementer", None, None).unwrap();
        // Should NOT contain reply hint for same-scope messages
        assert!(!lines.iter().any(|l| l.contains("pm msg reply")));
    }

    #[test]
    fn read_writes_last_read_on_advance() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send_with_scope(
            &mdir,
            "login",
            "reviewer",
            "implementer",
            "msg body",
            Some("main"),
        )
        .unwrap();

        agent_read(&root, "login", "reviewer", None, None).unwrap();

        // .last_read should be written
        let lr = messages::load_last_read(&mdir, "login", "reviewer")
            .unwrap()
            .unwrap();
        assert_eq!(lr.sender, "implementer");
        assert_eq!(lr.sender_scope.as_deref(), Some("main"));
        assert_eq!(lr.index, 1);
    }

    #[test]
    fn read_with_index_does_not_write_last_read() {
        let dir = tempdir().unwrap();
        let root = bare_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "msg").unwrap();

        // Read with --index — should NOT write .last_read
        agent_read(
            &root,
            "login",
            "reviewer",
            Some("implementer"),
            Some(IndexSpec::Absolute(1)),
        )
        .unwrap();

        let lr = messages::load_last_read(&mdir, "login", "reviewer").unwrap();
        assert!(lr.is_none());
    }
}
