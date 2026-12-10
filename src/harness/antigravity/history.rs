//! agy's prompt history, `history.jsonl` in its CLI dir: one line per
//! prompt the moment it is submitted, queued behind a running turn or a
//! blocking Stop hook or not, as `{"display", "timestamp" (ms),
//! "workspace", "conversationId"}` (verified on 1.5.24). A slash command
//! may write one too.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use jiff::Timestamp;
use serde_json::Value;

const FILE: &str = "history.jsonl";
/// How much of the file's end is read: entries since a hook started are
/// the last few.
const TAIL: u64 = 64 * 1024;

/// Whether the history under `home` holds a prompt submitted to
/// conversation `session` at or after `since`.
pub(in crate::harness) fn typed_since(home: &Path, session: &str, since: Timestamp) -> bool {
    let Some(tail) = tail(&super::cli_dir(home).join(FILE)) else {
        return false;
    };
    let since = since.as_millisecond();
    tail.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .take_while(|entry| entry.get("timestamp").and_then(Value::as_i64) >= Some(since))
        .any(|entry| entry.get("conversationId").and_then(Value::as_str) == Some(session))
}

/// The last [`TAIL`] bytes of the file at `path`, its first line dropped
/// when that may be cut.
fn tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(match text.split_once('\n') {
        Some((_, rest)) if start > 0 => rest.to_string(),
        _ => text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_prompt_to_the_session_since_the_start_counts() {
        let home = tempfile::tempdir().unwrap();
        let dir = super::super::cli_dir(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let since = Timestamp::from_millisecond(1_796_323_600_000).unwrap();
        let entry = |at: i64, conversation: &str| {
            format!(
                "{{\"display\":\"hi\",\"timestamp\":{at},\"workspace\":\"/w\",\"conversationId\":\"{conversation}\"}}\n"
            )
        };
        let write = |lines: &[String]| std::fs::write(dir.join(FILE), lines.concat()).unwrap();
        let typed = || typed_since(home.path(), "c1", since);

        assert!(!typed(), "no history yet");
        write(&[
            entry(1_796_323_599_999, "c1"),
            entry(1_796_323_600_500, "other"),
        ]);
        assert!(!typed(), "older, or another conversation's");
        write(&[
            entry(1_796_323_599_999, "c1"),
            entry(1_796_323_600_000, "c1"),
            entry(1_796_323_600_500, "other"),
        ]);
        assert!(typed());
    }

    #[test]
    fn a_history_longer_than_the_tail_is_read_from_its_end() {
        let home = tempfile::tempdir().unwrap();
        let dir = super::super::cli_dir(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let since = Timestamp::from_millisecond(1_796_323_600_000).unwrap();
        let old = format!(
            "{{\"display\":\"{}\",\"timestamp\":1,\"conversationId\":\"c1\"}}\n",
            "x".repeat(1000)
        );
        let recent = "{\"display\":\"hi\",\"timestamp\":1796323600001,\"conversationId\":\"c1\"}\n";
        std::fs::write(dir.join(FILE), old.repeat(100) + recent).unwrap();

        assert!(typed_since(home.path(), "c1", since));
        assert!(!typed_since(home.path(), "c2", since));
    }
}
