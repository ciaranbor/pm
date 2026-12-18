//! The agent's `codex app-server` process: started in a process group of
//! its own, once any server the agent had before is gone, and ended with
//! its group.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::CodexHost;
use crate::error::{PmError, Result};
use crate::harness::codex::BINARY;
use crate::harness::host::{Group, TICK};

/// The server's pid, in its runtime dir.
const SERVER_PID: &str = "app-server.pid";
/// How long a server may take to listen.
const LISTEN_WITHIN: Duration = Duration::from_secs(30);

/// The agent's app-server, in a process group of its own.
pub(super) struct Server(Group);

impl Server {
    /// Start the server once the agent's previous one is gone: a second
    /// server refuses a socket path one still holds, and one that ends
    /// removes its socket.
    pub(super) fn start(host: &CodexHost, socket: &Path, log_file: &Path) -> Result<Self> {
        let pid_file = socket.with_file_name(SERVER_PID);
        end_previous(&pid_file, socket);
        let deadline = Instant::now() + LISTEN_WITHIN;
        let mut log = std::fs::File::create(log_file)?;
        loop {
            if std::fs::symlink_metadata(socket).is_ok() {
                std::fs::remove_file(socket)?;
            }
            let mut command = command(host, socket)?;
            command
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log.try_clone()?);
            let group = Group::spawn(&mut command)?;
            std::fs::write(&pid_file, group.0.id().to_string())?;
            let mut server = Self(group);
            while !server.exited() {
                if std::fs::symlink_metadata(socket).is_ok() {
                    return Ok(server);
                }
                if Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(TICK);
            }
            if Instant::now() > deadline {
                return Err(PmError::Agent(format!(
                    "codex app-server did not listen at {} (its output: {})",
                    socket.display(),
                    log_file.display()
                )));
            }
            std::io::Write::write_all(&mut log, b"pm: starting it again\n")?;
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    pub(super) fn exited(&mut self) -> bool {
        self.0.exited()
    }
}

/// The server's command for `host`, listening at `socket`, with the temp
/// dir its agent's commands get, if not the system's, created.
fn command(host: &CodexHost, socket: &Path) -> Result<Command> {
    let mut command = Command::new(BINARY);
    command.args(host.server_args(socket));
    if let Some(dir) = socket.parent().and_then(|dir| host.temp_dir(dir)) {
        std::fs::create_dir_all(&dir)?;
        command.env("TMPPREFIX", dir.join("zsh")).env("TMPDIR", dir);
    }
    Ok(command)
}

/// End the server `pid_file` names, if it is still the one listening at
/// `socket`: one whose host is ending as this one starts, or one a killed
/// host left behind.
fn end_previous(pid_file: &Path, socket: &Path) {
    let Some(pid) = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
        .filter(|pid| *pid > 0)
    else {
        return;
    };
    let listen = format!("--listen unix://{}", socket.display());
    let is_server = || {
        Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&listen))
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut signal = libc::SIGTERM;
    while is_server() {
        if Instant::now() > deadline {
            signal = libc::SIGKILL;
        }
        // SAFETY: signalling the group of a process checked to be this
        // agent's app-server.
        unsafe { libc::kill(-pid, signal) };
        std::thread::sleep(Duration::from_millis(200));
        if signal == libc::SIGKILL && Instant::now() > deadline + Duration::from_secs(2) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_read_only_agents_commands_get_a_temp_dir_in_its_runtime_dir() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("app-server.sock");
        let env = |sandbox: &str| {
            let host = CodexHost {
                sandbox: sandbox.into(),
                ..Default::default()
            };
            command(&host, &socket)
                .unwrap()
                .get_envs()
                .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned())))
                .collect::<Vec<_>>()
        };
        let temp = dir.path().join("tmp");
        let mut read_only = env("read-only");
        read_only.sort();
        assert_eq!(
            read_only,
            [
                ("TMPDIR".into(), Some(temp.clone().into_os_string())),
                ("TMPPREFIX".into(), Some(temp.join("zsh").into_os_string())),
            ]
        );
        assert!(temp.is_dir());
        for sandbox in ["workspace-write", "danger-full-access"] {
            assert_eq!(env(sandbox), [], "{sandbox}");
        }
    }
}
