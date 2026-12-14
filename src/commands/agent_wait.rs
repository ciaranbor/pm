use std::path::Path;
use std::time::Duration;

use crate::error::Result;
use crate::messages;
use crate::state::paths;

/// Poll for new messages in an agent's inbox, blocking until at least one
/// arrives. Returns the total unread count when messages are found. If
/// `from` is specified, only messages from the senders it
/// [matches](messages::address::matches) count.
pub fn agent_wait(
    project_root: &Path,
    feature: &str,
    agent: &str,
    from: Option<&str>,
    poll_interval: Option<Duration>,
) -> Result<u32> {
    let count = agent_wait_while(project_root, feature, agent, from, poll_interval, |pause| {
        std::thread::sleep(pause);
        true
    })?;
    Ok(count.unwrap_or_default())
}

/// How often a wait checks the inbox by default.
pub const POLL: Duration = Duration::from_secs(2);

/// [`agent_wait`] that pauses between polls with `pause`, which waits up to
/// the interval it is given and says whether to go on, and gives up,
/// returning `None`, once it says not to.
pub fn agent_wait_while(
    project_root: &Path,
    feature: &str,
    agent: &str,
    from: Option<&str>,
    poll_interval: Option<Duration>,
    mut pause: impl FnMut(Duration) -> bool,
) -> Result<Option<u32>> {
    let messages_dir = paths::messages_dir(project_root);
    let interval = poll_interval.unwrap_or(POLL);

    loop {
        let summaries = messages::check(&messages_dir, feature, agent)?;
        let total: u32 = summaries
            .iter()
            .filter(|s| from.is_none_or(|f| messages::address::matches(&s.sender, f)))
            .map(|s| s.count)
            .sum();

        if total > 0 {
            return Ok(Some(total));
        }
        if !pause(interval) {
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::tempdir;

    fn setup_project(dir: &Path) -> std::path::PathBuf {
        let root = crate::testing::bare_project(dir);
        std::fs::write(root.join(".pm/features/login.toml"), "").unwrap();
        root
    }

    #[test]
    fn wait_returns_immediately_when_messages_exist() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "hi").unwrap();

        let count = agent_wait(
            &root,
            "login",
            "reviewer",
            None,
            Some(Duration::from_millis(50)),
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn wait_returns_total_across_senders() {
        let dir = tempdir().unwrap();
        let root = setup_project(dir.path());

        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "one").unwrap();
        messages::send(&mdir, "login", "reviewer", "implementer", "two").unwrap();
        messages::send(&mdir, "login", "reviewer", "user", "three").unwrap();

        let count = agent_wait(
            &root,
            "login",
            "reviewer",
            None,
            Some(Duration::from_millis(50)),
        )
        .unwrap();
        assert_eq!(count, 3);
    }

    #[test]
    fn wait_blocks_until_message_arrives() {
        let dir = tempdir().unwrap();
        let root = Arc::new(setup_project(dir.path()));

        let root_clone = Arc::clone(&root);
        let handle = std::thread::spawn(move || {
            agent_wait(
                &root_clone,
                "login",
                "reviewer",
                None,
                Some(Duration::from_millis(50)),
            )
            .unwrap()
        });

        // Small delay then send a message
        std::thread::sleep(Duration::from_millis(150));
        let mdir = paths::messages_dir(&root);
        messages::send(&mdir, "login", "reviewer", "implementer", "hello").unwrap();

        let count = handle.join().unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn wait_with_from_ignores_other_senders() {
        let dir = tempdir().unwrap();
        let root = Arc::new(setup_project(dir.path()));

        let mdir = paths::messages_dir(&root);
        // Noise from someone we don't care about.
        messages::send(&mdir, "login", "reviewer", "user", "noise").unwrap();

        let root_clone = Arc::clone(&root);
        let handle = std::thread::spawn(move || {
            agent_wait(
                &root_clone,
                "login",
                "reviewer",
                Some("implementer"),
                Some(Duration::from_millis(50)),
            )
            .unwrap()
        });

        // The "noise" from user should not unblock the wait.
        std::thread::sleep(Duration::from_millis(150));
        messages::send(&mdir, "login", "reviewer", "implementer", "real").unwrap();

        let count = handle.join().unwrap();
        assert_eq!(count, 1);
    }
}
