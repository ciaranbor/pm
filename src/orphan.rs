//! Starting a process that must outlive the one that starts it, and that
//! one's ancestors.
//!
//! A new session or process group is not enough: Claude Code, on exit,
//! kills every process descended from a hook still running, found through
//! parent links. So the process is started as an orphan: its parent exits
//! before it execs, and it is reparented to init, which reaps it.

use std::os::unix::process::CommandExt;
use std::process::Command;

/// Spawn `command` in a session of its own, as an orphan. Its stdio is
/// whatever `command` sets; nothing waits for it.
pub fn spawn(command: &mut Command) -> std::io::Result<()> {
    // SAFETY: setsid, fork and _exit are async-signal-safe, and nothing
    // else runs between the fork and the exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    // The intermediate exits at once; std returns once the orphan has
    // exec'd, or with its exec error.
    command.spawn()?.wait()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const PIDFILE: &str = "PM_ORPHAN_TEST_PIDFILE";

    /// The parent in [`outlives_its_parent_killed_with_its_descendants`]:
    /// starts the orphan, then waits to be killed.
    #[test]
    #[ignore = "run by outlives_its_parent_killed_with_its_descendants"]
    fn orphan_parent() {
        let Ok(pidfile) = std::env::var(PIDFILE) else {
            return;
        };
        super::spawn(
            Command::new("sh")
                .args(["-c", "echo $$ > \"$0\"; exec sleep 60", &pidfile])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    /// Whether `pid` runs: exists, and is not a zombie left to be reaped.
    fn alive(pid: i32) -> bool {
        let ps = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&ps.stdout);
        !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
    }

    /// `pid` and every process descended from it, by parent links.
    fn tree(pid: i32) -> Vec<i32> {
        let ps = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid="])
            .output()
            .unwrap();
        let links: Vec<(i32, i32)> = String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace().map(|n| n.parse().ok());
                Some((f.next()??, f.next()??))
            })
            .collect();
        let mut found = vec![pid];
        let mut i = 0;
        while i < found.len() {
            let parent = found[i];
            found.extend(links.iter().filter(|l| l.1 == parent).map(|l| l.0));
            i += 1;
        }
        found
    }

    /// Kills the child it owns when dropped; a no-op once it was waited on.
    struct Parent(std::process::Child);
    impl Drop for Parent {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    /// Catches: the process pm starts from a hook dying when the harness
    /// exits and kills the hook with its descendants.
    #[test]
    fn outlives_its_parent_killed_with_its_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut parent = Parent(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "orphan::tests::orphan_parent",
                    "--ignored",
                    "--test-threads=1",
                ])
                .env(PIDFILE, &pidfile)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let orphan = loop {
            if let Some(pid) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the orphan never started");
            std::thread::sleep(Duration::from_millis(20));
        };

        for pid in tree(parent.0.id() as i32) {
            // SAFETY: plain signal send to a process of this test's tree.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        parent.0.wait().unwrap();
        std::thread::sleep(Duration::from_millis(200));

        assert!(alive(orphan), "the orphan died with its parent");
        // SAFETY: plain signal send to the orphan, just seen running.
        unsafe { libc::kill(orphan, libc::SIGKILL) };
    }
}
