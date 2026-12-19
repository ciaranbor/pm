//! Removing a feature's or an agent's messages outright.

use std::path::Path;

use super::layout::{inbox_dir, meta_dir, remove_dir, sender_dir};
use crate::error::Result;

/// Delete all messages for a feature. No-op if the directory doesn't exist.
pub fn delete_feature(messages_dir: &Path, feature: &str) -> Result<()> {
    remove_dir(&messages_dir.join(feature))
}

/// Delete a single agent's inbox within a feature (queues, `.meta/`,
/// `.cursor`, `.last_read`). No-op if the directory doesn't exist.
/// Used by `pm agent delete` to ensure no stale state is left behind
/// for a registry entry that has been permanently removed.
pub fn delete_inbox(messages_dir: &Path, feature: &str, agent: &str) -> Result<()> {
    remove_dir(&inbox_dir(messages_dir, feature, agent))
}

/// Take back message `index` that `sender` queued for `agent` before anyone
/// read it. Meant for the sender's last message: a later send from it
/// reuses the index.
pub fn withdraw(
    messages_dir: &Path,
    feature: &str,
    agent: &str,
    sender: &str,
    index: u32,
) -> Result<()> {
    let file = |dir: std::path::PathBuf, ext: &str| dir.join(format!("{index:03}.{ext}"));
    for path in [
        file(sender_dir(messages_dir, feature, agent, sender), "md"),
        file(meta_dir(messages_dir, feature, agent, sender), "json"),
    ] {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::send;
    use crate::messages::test_support::messages_dir;
    use crate::messages::{LastRead, save_last_read};
    use tempfile::tempdir;

    #[test]
    fn delete_feature_removes_all_messages() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());

        send(&mdir, "login", "reviewer", "implementer", "msg 1").unwrap();
        send(&mdir, "login", "reviewer", "user", "msg 2").unwrap();
        send(&mdir, "login", "implementer", "reviewer", "msg 3").unwrap();

        assert!(mdir.join("login").exists());
        delete_feature(&mdir, "login").unwrap();
        assert!(!mdir.join("login").exists());
    }

    #[test]
    fn delete_feature_missing_is_ok() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());

        // Should not error when directory doesn't exist
        delete_feature(&mdir, "nonexistent").unwrap();
    }

    #[test]
    fn delete_feature_does_not_affect_other_features() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());

        send(&mdir, "login", "reviewer", "implementer", "login msg").unwrap();
        send(&mdir, "signup", "reviewer", "implementer", "signup msg").unwrap();

        delete_feature(&mdir, "login").unwrap();

        assert!(!mdir.join("login").exists());
        assert!(mdir.join("signup").exists());
    }

    #[test]
    fn delete_inbox_removes_agent_dir_only() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());

        send(&mdir, "login", "reviewer", "implementer", "msg 1").unwrap();
        send(&mdir, "login", "implementer", "reviewer", "msg 2").unwrap();

        let lr = LastRead {
            sender: "implementer".to_string(),
            sender_scope: None,
            sender_project: None,
            from_outside: false,
            from_shell: false,
            index: 1,
        };
        save_last_read(&mdir, "login", "reviewer", &lr).unwrap();

        let reviewer_inbox = inbox_dir(&mdir, "login", "reviewer");
        let implementer_inbox = inbox_dir(&mdir, "login", "implementer");
        assert!(reviewer_inbox.exists());
        assert!(implementer_inbox.exists());

        delete_inbox(&mdir, "login", "reviewer").unwrap();

        // reviewer's inbox is gone (queues, .meta, .last_read all wiped)
        assert!(!reviewer_inbox.exists());
        // other agents in the same feature are untouched
        assert!(implementer_inbox.exists());
        // the feature directory itself is preserved
        assert!(mdir.join("login").exists());
    }

    #[test]
    fn withdraw_takes_back_only_the_given_message_and_its_index_is_reused() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());
        send(&mdir, "login", "reviewer", "no-reply-x", "first").unwrap();
        let second = send(&mdir, "login", "reviewer", "no-reply-x", "second").unwrap();

        withdraw(&mdir, "login", "reviewer", "no-reply-x", second).unwrap();

        let left = crate::messages::list(&mdir, "login", "reviewer", Some("no-reply-x")).unwrap();
        assert_eq!(left.len(), 1, "{left:?}");
        let meta = meta_dir(&mdir, "login", "reviewer", "no-reply-x");
        assert!(!meta.join(format!("{second:03}.json")).exists());
        assert_eq!(
            send(&mdir, "login", "reviewer", "no-reply-x", "again").unwrap(),
            second
        );
    }

    #[test]
    fn delete_inbox_missing_is_ok() {
        let dir = tempdir().unwrap();
        let mdir = messages_dir(dir.path());

        // Should not error when the inbox doesn't exist
        delete_inbox(&mdir, "login", "ghost").unwrap();
    }
}
