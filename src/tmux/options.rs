//! User options (`@name`) read and written in bulk: [`read`] takes every
//! session's and window's values, the global ones and the attached clients
//! in one `tmux` call, and [`run`] sends any number of commands in as few as
//! tmux's limit on one call's arguments allows.
//!
//! Values go through tmux formats, so they are text, not markup, only once
//! [`format_text`] has escaped them: a `#` in a value would otherwise be read
//! as a style, or a shell command, wherever the value is displayed.

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::process::{Child, Stdio};

use super::{no_server, run_tmux, run_tmux_untrimmed, tmux_command};
use crate::error::{PmError, Result};

/// One tmux command and its arguments.
pub type Command = Vec<String>;

/// A session's or window's values of the requested options; an unset option
/// reads as empty.
#[derive(Debug, Default)]
pub struct Holder {
    /// The session's name, or the window's target, `session:index`.
    pub target: String,
    /// The window's session; the session itself for a session.
    pub session: String,
    values: BTreeMap<String, String>,
}

impl Holder {
    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }

    /// A session holding `values`.
    #[cfg(test)]
    pub fn session(name: &str, values: &[(&str, &str)]) -> Self {
        Self {
            target: name.to_string(),
            session: name.to_string(),
            values: values
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }
}

/// An attached client.
#[derive(Debug, Default)]
pub struct Client {
    pub name: String,
}

impl Client {
    #[cfg(test)]
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Options {
    pub clients: Vec<Client>,
    pub sessions: Vec<Holder>,
    pub windows: Vec<Holder>,
    pub global: Holder,
}

/// Every attached client, and the values of `session_names` on every
/// session, `window_names` on every window and `global_names` globally.
/// `None` when no server is running. tmux resolves a name a window doesn't
/// set to its session's value and one a session doesn't set to the global
/// value, so each list must hold names the wider scopes don't set.
pub fn read(
    server: Option<&str>,
    session_names: &[&str],
    window_names: &[&str],
    global_names: &[&str],
) -> Result<Option<Options>> {
    let fields =
        |names: &[&str]| -> String { names.iter().map(|n| format!("\t#{{{n}}}")).collect() };
    let sessions = format!(
        "S\t#{{session_name}}\t#{{session_name}}{}",
        fields(session_names)
    );
    let windows = format!(
        "W\t#{{session_name}}:#{{window_index}}\t#{{session_name}}{}",
        fields(window_names)
    );
    let global = format!("G\t\t{}", fields(global_names));
    let output = match run_tmux(
        server,
        &[
            "list-clients",
            "-F",
            "C\t#{client_name}",
            ";",
            "list-sessions",
            "-F",
            &sessions,
            ";",
            "list-windows",
            "-a",
            "-F",
            &windows,
            ";",
            "display-message",
            "-p",
            &global,
        ],
    ) {
        Ok(output) => output,
        Err(PmError::Tmux(msg)) if no_server(&msg) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut options = Options::default();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let kind = fields.next();
        if kind == Some("C") {
            options.clients.push(Client {
                name: fields.next().unwrap_or_default().to_string(),
            });
            continue;
        }
        let names = match kind {
            Some("W") => window_names,
            Some("G") => global_names,
            _ => session_names,
        };
        let mut holder = Holder {
            target: fields.next().unwrap_or_default().to_string(),
            session: fields.next().unwrap_or_default().to_string(),
            values: BTreeMap::new(),
        };
        for (name, value) in names.iter().zip(fields) {
            holder.values.insert(name.to_string(), value.to_string());
        }
        match kind {
            Some("S") => options.sessions.push(holder),
            Some("W") => options.windows.push(holder),
            Some("G") => options.global = holder,
            _ => {}
        }
    }
    Ok(Some(options))
}

/// The global values of `names`; `None` when no server is running. A
/// server exiting as it takes the command can end it successfully without
/// printing even the line every answer has, which also reads as none.
pub fn read_global(server: Option<&str>, names: &[&str]) -> Result<Option<Holder>> {
    // A unit separator, which no option value holds.
    const SEPARATOR: char = '\x1f';
    let format: Vec<String> = names.iter().map(|n| format!("#{{{n}}}")).collect();
    let format = format.join(&SEPARATOR.to_string());
    let output = match run_tmux_untrimmed(server, &["display-message", "-p", &format]) {
        Ok(output) => output,
        Err(PmError::Tmux(msg)) if no_server(&msg) => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(line) = output.strip_suffix('\n') else {
        return Ok(None);
    };
    Ok(Some(Holder {
        values: names
            .iter()
            .zip(line.split(SEPARATOR))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        ..Holder::default()
    }))
}

/// The global value of the server or window option `name`, exactly; an
/// unset user option is empty.
pub fn show(server: Option<&str>, name: &str) -> Result<String> {
    let output = run_tmux_untrimmed(server, &["show-options", "-gqv", name])?;
    Ok(output.strip_suffix('\n').unwrap_or(&output).to_string())
}

/// Where an option is set.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    Global,
    /// A session, by name.
    Session(&'a str),
    /// A window, by target (`session:index`).
    Window(&'a str),
    /// The window of a pane, by pane id (`%N`).
    PaneWindow(&'a str),
}

/// Set `name` in `scope`, or unset it when `value` is `None`. A target that
/// has gone is skipped rather than failing the commands after it. A value
/// is cut to [`VALUE_LIMIT`] bytes: tmux refuses a longer command outright,
/// which would fail every command run with it.
pub fn set(scope: Scope, name: &str, value: Option<&str>) -> Command {
    let mut command = vec!["set-option".to_string(), "-q".to_string()];
    match scope {
        Scope::Global => command.push("-g".into()),
        // `=` takes the name exactly rather than as a prefix; the trailing
        // `:` makes the target a session rather than a window or pane.
        Scope::Session(session) => command.extend(["-t".into(), format!("={session}:")]),
        Scope::Window(window) => command.extend(["-w".into(), "-t".into(), format!("={window}")]),
        Scope::PaneWindow(pane) => command.extend(["-w".into(), "-t".into(), pane.into()]),
    }
    match value {
        Some(value) => command.extend([name.to_string(), cap(value).to_string()]),
        None => command.extend(["-u".to_string(), name.to_string()]),
    }
    command
}

/// `value` as [`set`] writes it: its longest start within [`VALUE_LIMIT`]
/// bytes that ends on a character.
pub fn cap(value: &str) -> &str {
    &value[..value.floor_char_boundary(VALUE_LIMIT)]
}

/// Open tree mode with sessions collapsed and sorted by name, each line in
/// `format`, showing only items `filter` matches, and run `template` (with
/// `%%` the chosen item's target) on the chosen one.
pub fn choose_tree(format: &str, filter: Option<&str>, template: &str) -> Command {
    let mut command: Command = ["choose-tree", "-Zs", "-O", "name", "-F", format]
        .map(String::from)
        .into();
    if let Some(filter) = filter {
        command.extend(["-f".into(), filter.into()]);
    }
    command.push(template.into());
    command
}

/// Run `shell_command` in the background as a server job.
pub fn run_shell_background(shell_command: &str) -> Command {
    ["run-shell", "-b", shell_command].map(String::from).into()
}

/// Run the tmux command `command` on the server `seconds` from now,
/// without waiting for it. Formats in `command` are expanded now; a `##{…}`
/// is left to expand when it runs.
pub fn run_shell_later(seconds: &str, command: &str) -> Command {
    ["run-shell", "-b", "-C", "-d", seconds, command]
        .map(String::from)
        .into()
}

/// Redraw `client`'s status line; a mode open in the client, such as tree
/// mode, rebuilds with it.
pub fn refresh_status(client: &str) -> Command {
    vec![
        "refresh-client".into(),
        "-S".into(),
        "-t".into(),
        client.into(),
    ]
}

/// Run `commands` in order, in as few `tmux` invocations as tmux's limit
/// on one call's arguments allows. A failing command skips the rest.
pub fn run(server: Option<&str>, commands: &[Command]) -> Result<()> {
    for args in calls(commands) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_tmux(server, &args)?;
    }
    Ok(())
}

/// How many bytes of arguments, each counted with its terminating NUL, one
/// `tmux` call is given. A client refuses more than 16364 ("command too
/// long"): its 16384-byte message less a 16-byte header and the argument
/// count. Half that leaves room for a tmux built with a smaller message.
const CALL_BUDGET: usize = 8192;

/// The most bytes of a value [`set`] writes: half of what [`run`] puts in
/// one call, so the command carrying it, with its scope and name, fits one.
pub const VALUE_LIMIT: usize = CALL_BUDGET / 2;

/// `commands` as the argument lists of successive `tmux` calls, each within
/// [`CALL_BUDGET`] unless one command alone exceeds it.
fn calls(commands: &[Command]) -> Vec<Vec<String>> {
    let mut calls: Vec<Vec<String>> = Vec::new();
    for command in commands {
        let args = args(command);
        match calls.last_mut() {
            Some(call) if size(call) + 2 + size(&args) <= CALL_BUDGET => {
                call.push(";".into());
                call.extend(args);
            }
            _ => calls.push(args),
        }
    }
    calls
}

/// Start `commands` as one `tmux` invocation without waiting for it, so
/// unlike [`run`] it takes only as many as fit one call. It reads and
/// writes nothing of the caller's and leaves the caller's process group, so
/// it neither holds a pipe the caller's reader waits on nor dies with the
/// group.
pub fn spawn(server: Option<&str>, commands: &[Command]) -> Result<Child> {
    Ok(tmux_command(server)
        .args(joined(commands))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?)
}

/// `commands` as one `tmux` argument list.
fn joined(commands: &[Command]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    for command in commands {
        if !args.is_empty() {
            args.push(";".into());
        }
        args.extend(self::args(command));
    }
    args
}

/// `command`'s arguments as they are passed to `tmux`.
fn args(command: &Command) -> Vec<String> {
    command.iter().map(|arg| separator_safe(arg)).collect()
}

/// How many bytes of a `tmux` call's message `args` take.
fn size(args: &[String]) -> usize {
    args.iter().map(|arg| arg.len() + 1).sum()
}

/// `arg` as it must be passed for tmux not to read a trailing `;` as the end
/// of the command.
fn separator_safe(arg: &str) -> String {
    match arg.strip_suffix(';') {
        Some(head) => format!("{head}\\;"),
        None => arg.to_string(),
    }
}

/// `text` as a format shows it literally, on one line: a `#` is doubled so
/// it cannot start a style, a format or a `#(command)`.
pub fn format_text(text: &str) -> String {
    text.replace('#', "##")
        .replace(['\t', '\n', '\r'], " ")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestServer;
    use tempfile::tempdir;

    #[test]
    fn commands_are_split_into_calls_within_the_budget_in_order() {
        let value = "v".repeat(1000);
        let commands: Vec<Command> = (0..40)
            .map(|i| set(Scope::Global, &format!("@pm_{i}"), Some(&value)))
            .chain([vec!["display-message".into(), "h".repeat(CALL_BUDGET)]])
            .chain([set(Scope::Global, "@pm_last", Some("x;"))])
            .collect();

        let calls = calls(&commands);

        let over: Vec<usize> = calls
            .iter()
            .map(|call| size(call))
            .filter(|s| *s > CALL_BUDGET)
            .collect();
        assert_eq!(over.len(), 1, "only the command too big alone: {over:?}");
        assert!(calls.len() > 2);
        let rejoined: Vec<String> = calls.join(&";".to_string());
        assert_eq!(rejoined, joined(&commands));
    }

    #[test]
    fn a_value_past_tmuxs_command_limit_is_cut_rather_than_blocking_the_rest() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let session = server.scope("opts/oversized");
        super::super::create_session(server.name(), &session, dir.path()).unwrap();
        let huge = format!("x{}", "é".repeat(10_000));

        run(
            server.name(),
            &[
                set(Scope::Session(&session), "@pm_huge", Some(&huge)),
                set(Scope::Session(&session), "@pm_after", Some("written")),
            ],
        )
        .unwrap();

        let options = read(server.name(), &["@pm_huge", "@pm_after"], &[], &[])
            .unwrap()
            .unwrap();
        let held = options
            .sessions
            .iter()
            .find(|s| s.target == session)
            .unwrap();
        assert_eq!(held.get("@pm_after"), "written");
        assert_eq!(held.get("@pm_huge"), cap(&huge));
        assert_eq!(
            cap(&huge).len(),
            VALUE_LIMIT - 1,
            "the limit falls inside a character"
        );
    }

    #[test]
    fn values_survive_the_round_trip_whatever_they_contain() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let session = server.scope("opts/round-trip");
        let prefixed = format!("{session}-longer");
        super::super::create_session(server.name(), &prefixed, dir.path()).unwrap();
        super::super::create_session(server.name(), &session, dir.path()).unwrap();
        let tricky = ["ends in;", "x\\;", "#[fg=red]styled", "-dash", ";"];

        let commands: Vec<Command> = tricky
            .iter()
            .enumerate()
            .map(|(i, value)| set(Scope::Session(&session), &format!("@pm_t{i}"), Some(value)))
            .chain([set(Scope::Session(&session), "@pm_gone", None)])
            .chain([set(Scope::Session("no-such"), "@pm_t0", Some("x"))])
            .chain([set(
                Scope::Window(&format!("{session}:0")),
                "@pm_w",
                Some("w"),
            )])
            .collect();
        run(server.name(), &commands).unwrap();

        let names: Vec<String> = (0..tricky.len()).map(|i| format!("@pm_t{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let options = read(server.name(), &names, &["@pm_w"], &[])
            .unwrap()
            .unwrap();
        let read_back = options
            .sessions
            .iter()
            .find(|s| s.target == session)
            .unwrap();
        let values: Vec<&str> = names.iter().map(|n| read_back.get(n)).collect();
        assert_eq!(values, tricky);
        let other = options
            .sessions
            .iter()
            .find(|s| s.target == prefixed)
            .unwrap();
        assert_eq!(other.get("@pm_t0"), "", "the exact session only");
        let window = options
            .windows
            .iter()
            .find(|w| w.target == format!("{session}:0"))
            .unwrap();
        assert_eq!(
            (window.session.as_str(), window.get("@pm_w")),
            (session.as_str(), "w")
        );
    }
}
