//! Antigravity CLI (`agy`): the window runs agy's own TUI. Verified on
//! 1.5.24 ([`MIN_VERSION`]).
//!
//! **Launch.** The window runs a script in the agent's runtime dir that
//! execs agy: its command line, with the launch prompt, outgrows what a
//! terminal takes typed. pm passes a per-spawn settings layer with
//! `--settings <file>` (written to the agent's runtime dir, never saved by
//! agy, merged over the user's `settings.json`), so pm never writes the
//! user's file:
//! - `trustedWorkspaces` is the worktree alone, which skips agy's
//!   directory-trust picker. It is agy's only workspace because agy runs a
//!   shell command given no cwd in the first workspace dir in sort order,
//!   and pm's state dirs sort before most worktrees.
//! - `permissions.allow` reaches the dirs outside it: `read_file` and
//!   `write_file` of each writable and edit dir, and `read_file` of each
//!   read dir and of the worktree's `.git`, which agy otherwise asks about
//!   even in a trusted workspace.
//! - `permissions.deny` holds a `write_file(<entry>)` rule per top-level
//!   entry of each protected dir, but its `.git`, read at spawn. agy's
//!   terminal sandbox enforces a deny as a block on all access to the
//!   subtree, reads too, an allow does not override it, and globs are
//!   ignored by both the sandbox and the file tool. So denying main whole
//!   would cut a worktree off its repository in `main/.git`, and an entry
//!   created in main after the spawn is not guarded.
//! - `vimInsertFirst` makes a bare Enter submit for a user whose
//!   `editorMode` is `vim` (else Enter in INSERT mode inserts a newline,
//!   and remote input never submits).
//!
//! Every rule spells its path canonically, as agy matches it. No `--agent`:
//! an agent agy launches from a definition gets frontmatter `tools`,
//! default `[]`, so pm's definitions would run toolless. The definition
//! body is injected instead.
//! `[agents.permissions]` is passed as `--mode <row>` (`auto`,
//! `accept-edits`, `plan`), or `bypass` as `--dangerously-skip-permissions`;
//! unset, agy's own default (`auto` where the account has it) applies.
//! `ANTIGRAVITY_*` variables are unset, so an agent spawned from inside an
//! agy session never points at its parent's server.
//!
//! **Hooks** live in `~/.gemini/config/hooks.json` under a named hook of
//! pm's own ([`hooks_file`]); agy runs them synchronously, re-reads the file
//! in a running session, and asks no hook trust once the directory is
//! trusted. A hook inherits agy's environment, but not the address of its
//! server. agy ignores events it does not know (pm's UserPromptSubmit).
//!
//! **Prompt.** SessionStart fires as the first turn starts and never on
//! `--conversation` resume, so pm's start hook runs on PreInvocation, which
//! fires before every model call, resumes included; the hook records the
//! start at the first one since the launch and prints the composed prompt as
//! an injected system message ([`session_start_output`]), and at every one
//! stamps the agent's activity. pm installs no tool hook: a PreToolUse hook
//! that prints anything, even `{}`, or exits non-zero overrides agy's
//! approval of the call (verified on 1.5.23). Nothing fires
//! before the first turn, so a spawn launches with a prompt (`-i`).
//!
//! **Turns.** There is no UserPromptSubmit. PreInvocation's payload tells a
//! typed turn ([`typed_prompt`]): at its first model call the transcript
//! already ends in its `USER_INPUT`, while a post's or a Stop hook's step is
//! written after the hook and `lastUserInput` still holds the last typed
//! prompt. PreInvocation can end a turn (`terminationBehavior`), but cannot
//! tell pm's wake from a subagent's result coming back, so a duplicate wake
//! is not dropped.
//!
//! **Subagents** fire PreInvocation and Stop with their own conversation
//! ids, `rootConversationId` naming the agent's, and the agent's
//! environment (verified), so pm's hooks act only for the conversation
//! recorded as the agent's session, but for the activity stamp: a subagent
//! at work is the agent at work. agy ends the agent's turn while a
//! subagent still runs, its Stop saying `fullyIdle: false` (verified):
//! background work, to pm's waiter, which waits until every subagent has
//! finished ([`subagent_event`]). A subagent runs from its first
//! PreInvocation until its own Stop says `fullyIdle: true`; a Stop of its
//! that says `false` is mid-life. The turn that takes a subagent's result
//! ends with `fullyIdle: false` still, and the subagent's own last Stop
//! can follow a few seconds later (verified on 1.5.24), so the agent reads
//! `background` that long before `idle`. What a killed or failed
//! subagent's Stop says is unverified.
//!
//! **Wake.** `agy agentapi send-message <conversation> <text>` starts a turn
//! in an idle session ([`agentapi`]). It needs the session's server address
//! and CSRF token, which only processes the agent's own tools run see. So
//! the inbound channel is recorded by whichever `pm` command the agent runs
//! ([`agentapi::from_tool_env`]), not by a hook. The Stop hook, synchronous,
//! starts pm's waiter detached and returns at once; until a channel is
//! recorded it blocks inside the turn instead and answers
//! `{"decision":"continue"}`, stepping aside when the user types: agy
//! queues that input behind the hook, and records it in its prompt history
//! ([`history`]).
//!
//! **Sessions.** The conversation id is the session id; the transcript is
//! JSONL in `brain/<id>/` ([`chat`]). A conversation resumed elsewhere
//! keeps its original working dir, so sessions cannot be moved, and agy has
//! no CLI fork.
//!
//! Skills: agy reads `.agents/skills` from the working dir up to the repo
//! root, and `~/.gemini/config/skills`, where pm projects the global tier.

pub(super) mod agentapi;
pub(super) mod chat;
pub(super) mod history;
pub(super) mod hooks_file;
pub(super) mod input;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::Result;
use crate::fs_utils::write_atomic;
use crate::harness::probe::{self, Probe, parse_version};
use crate::harness::spawn::{glob_literal, unguarded_note};
use crate::harness::{
    LaunchContext, PreLaunch, Projection, ProjectionScope, SpawnSpec, SubagentEvent, Wake,
};
use crate::state::runtime;
use crate::tmux;

/// Where agy reads a project's skills and agent definitions: the canonical
/// store itself.
pub(super) const CONFIG_DIR: &str = ".agents";
const GLOBAL_DIR: &str = ".gemini/config";
const CLI_DIR: &str = ".gemini/antigravity-cli";
pub(super) const HOOKS_FILE: &str = "hooks.json";

pub(super) const BINARY: &str = "agy";
/// agy keeps its Google sign-in in the macOS keychain.
pub(super) const READS_KEYCHAIN: bool = true;
pub(super) const MIN_VERSION: (u32, u32, u32) = (1, 5, 21);
pub(super) const WAKE: Wake = Wake::Post;
pub(super) const NEEDS_LAUNCH_PROMPT: bool = true;
/// The event pm's start hook runs on: see the module docs.
pub(super) const START_EVENT: &str = "PreInvocation";
pub(super) const GLOBAL_PROJECTED_DIRS: &[&str] = &["skills"];
pub(super) const EXPORT_TAG: &str = "antigravity";
pub(super) const CREDENTIALS_STEP: &str = "sign in to Antigravity (run `agy` once)";
pub(super) const MIGRATE_NOTE: &str = "antigravity sessions stay where they are: a conversation \
     resumed from another directory keeps its original working directory";

/// The `[agents.permissions]` row that skips every approval.
const BYPASS: &str = "bypass";
const SETTINGS_FILE: &str = "agy-settings.json";
const LAUNCH_SCRIPT: &str = "agy-launch.sh";

/// `~/.gemini/config`: user hooks, skills, agents.
pub(super) fn global_dir(home: &Path) -> PathBuf {
    home.join(GLOBAL_DIR)
}

/// `~/.gemini/antigravity-cli`: settings and conversations.
pub(super) fn cli_dir(home: &Path) -> PathBuf {
    home.join(CLI_DIR)
}

/// Where agy writes conversation `id`'s transcript.
pub(super) fn transcript_path(home: &Path, id: &str) -> PathBuf {
    cli_dir(home)
        .join("brain")
        .join(id)
        .join(".system_generated/logs/transcript_full.jsonl")
}

/// The path agy matches a workspace against: canonical, as it resolves
/// symlinks (`/tmp` → `/private/tmp`).
fn canonical(dir: &Path) -> String {
    dir.canonicalize()
        .unwrap_or_else(|_| dir.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// The directories outside the worktree the agent reads and writes.
fn add_dirs<'a>(spec: &SpawnSpec<'a>) -> impl Iterator<Item = &'a PathBuf> {
    spec.writable_dirs.iter().chain(spec.edit_dirs)
}

/// Each top-level entry of each protected dir but its `.git`, spelled
/// under the dir's canonical path without resolving the entry itself, so a
/// symlink is denied where it sits. A missing or unreadable dir gives none;
/// a dir no rule can name gives itself, so [`unguarded_note`] names it once.
fn protected_entries(protected_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for dir in protected_dirs {
        let Ok(read) = std::fs::read_dir(dir) else {
            continue;
        };
        let base = PathBuf::from(canonical(dir));
        if glob_literal(&base).is_none() {
            entries.push(base);
            continue;
        }
        let mut names: Vec<_> = read
            .filter_map(|entry| Some(entry.ok()?.file_name()))
            .filter(|name| name != ".git")
            .collect();
        names.sort();
        entries.extend(names.into_iter().map(|name| base.join(name)));
    }
    entries
}

/// The per-spawn settings layer (see the module docs), denying writes to
/// `protected` ([`protected_entries`]).
fn settings(worktree: &Path, spec: &SpawnSpec<'_>, protected: &[PathBuf]) -> Value {
    let worktree = canonical(worktree);
    let mut allow: Vec<String> = Vec::new();
    let mut push = |rule: String| {
        if !allow.contains(&rule) {
            allow.push(rule);
        }
    };
    if let Some(dir) = glob_literal(Path::new(&worktree)) {
        push(format!("read_file({dir}/.git)"));
    }
    for dir in add_dirs(spec) {
        if let Some(dir) = glob_literal(Path::new(&canonical(dir))) {
            push(format!("read_file({dir})"));
            push(format!("write_file({dir})"));
        }
    }
    for dir in spec.read_dirs {
        if let Some(dir) = glob_literal(Path::new(&canonical(dir))) {
            push(format!("read_file({dir})"));
        }
    }
    let deny: Vec<String> = protected
        .iter()
        .filter_map(|entry| glob_literal(entry))
        .map(|entry| format!("write_file({entry})"))
        .collect();
    json!({
        "trustedWorkspaces": [worktree],
        "vimInsertFirst": true,
        "permissions": { "allow": allow, "deny": deny },
    })
}

/// Create the allowed dirs, and write the agent's settings layer and the
/// script that launches agy with it to its runtime dir.
pub(super) fn pre_launch(ctx: &LaunchContext<'_>, spec: &SpawnSpec<'_>) -> Result<PreLaunch> {
    // An allow rule matches only the canonical path, which a missing dir
    // does not have yet.
    for dir in add_dirs(spec) {
        std::fs::create_dir_all(dir)?;
    }
    let protected = protected_entries(spec.protected_dirs);
    let dir = runtime::agent_dir(ctx.project_root, ctx.feature, ctx.agent)?;
    let settings_file = dir.join(SETTINGS_FILE);
    write_atomic(
        &settings_file,
        settings(ctx.worktree, spec, &protected)
            .to_string()
            .as_bytes(),
    )?;
    let mut pre = PreLaunch {
        env_remove: agentapi::ENV.iter().map(|v| v.to_string()).collect(),
        notes: unguarded_note(&protected).into_iter().collect(),
        settings_file: Some(settings_file),
        ..Default::default()
    };
    let script = dir.join(LAUNCH_SCRIPT);
    write_atomic(
        &script,
        format!("#!/bin/sh\nexec {}\n", command_line(spec, &pre)).as_bytes(),
    )?;
    pre.launch_script = Some(script);
    Ok(pre)
}

/// `sh <launch script>`: agy's command line, with its launch prompt, can
/// outgrow what a terminal takes typed.
pub(super) fn build_cmd(spec: &SpawnSpec<'_>, pre: &PreLaunch) -> String {
    match &pre.launch_script {
        Some(script) => format!("sh {}", tmux::shell_quote(&script.to_string_lossy())),
        None => command_line(spec, pre),
    }
}

/// `env -u … agy --settings <file> …`, every word quoted.
fn command_line(spec: &SpawnSpec<'_>, pre: &PreLaunch) -> String {
    let mut words: Vec<String> = vec!["env".into()];
    for key in &pre.env_remove {
        words.extend(["-u".into(), key.clone()]);
    }
    words.push(BINARY.into());
    if let Some(file) = &pre.settings_file {
        words.extend(["--settings".into(), file.to_string_lossy().into_owned()]);
    }
    if let Some(model) = spec.model {
        words.extend(["--model".into(), model.into()]);
    }
    match spec.permission_mode {
        Some(BYPASS) => words.push("--dangerously-skip-permissions".into()),
        Some(mode) => words.extend(["--mode".into(), mode.into()]),
        None => {}
    }
    if let Some(id) = spec.resume_session {
        words.extend(["--conversation".into(), id.into()]);
    }
    if let Some(prompt) = spec.prompt {
        words.extend(["-i".into(), prompt.into()]);
    }
    words
        .iter()
        .map(|w| tmux::shell_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Project the global tier's skills into `~/.gemini/config`. The project
/// tier is read in place: there `target_root` is the canonical store.
pub(super) fn project_assets(
    canonical_root: &Path,
    target_root: &Path,
    scope: &ProjectionScope<'_>,
    dry_run: bool,
) -> Result<Projection> {
    if canonical_root == target_root {
        return Ok(Projection::default());
    }
    super::project_by_copy(
        canonical_root,
        target_root,
        GLOBAL_PROJECTED_DIRS,
        scope,
        dry_run,
    )
}

/// The start hook's stdout: `context` injected as a system message.
pub(super) fn session_start_output(context: &str) -> String {
    json!({"injectSteps": [{"systemMessage": {"systemMessage": context}}]}).to_string()
}

/// A Stop hook's answer that runs another turn with `reason`.
pub(super) fn continue_output(reason: &str) -> String {
    json!({"decision": "continue", "reason": reason}).to_string()
}

/// agy's hook payload with pm's keys: agy spells them in camelCase, and a
/// turn that ends with subagents still running says `fullyIdle: false`,
/// which pm reads as background work.
pub(super) fn hook_payload(mut payload: Value) -> Value {
    const KEYS: &[(&str, &str)] = &[
        ("conversationId", "session_id"),
        ("transcriptPath", "transcript_path"),
        ("hookEventName", "hook_event_name"),
    ];
    if let Some(fields) = payload.as_object_mut() {
        for (from, to) in KEYS {
            if let Some(value) = fields.get(*from).cloned() {
                fields.entry(*to).or_insert(value);
            }
        }
        if fields.get("fullyIdle") == Some(&Value::Bool(false)) {
            fields
                .entry("background_tasks")
                .or_insert(json!([{"id": "subagents", "status": "running"}]));
        }
    }
    payload
}

/// What `payload`, a PreInvocation or Stop payload with or without pm's
/// keys ([`hook_payload`] keeps agy's), says about a
/// subagent of the agent's conversation `session`: running from any
/// PreInvocation, finished at a Stop that says `fullyIdle: true`.
pub(super) fn subagent_event(payload: &Value, session: &str) -> Option<SubagentEvent> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let id = text("conversationId")?;
    if session.is_empty() || id == session || text("rootConversationId") != Some(session) {
        return None;
    }
    match text("hookEventName")? {
        "PreInvocation" => Some(SubagentEvent::Running(id.to_string())),
        "Stop" if payload.get("fullyIdle") == Some(&Value::Bool(true)) => {
            Some(SubagentEvent::Finished(id.to_string()))
        }
        _ => None,
    }
}

/// The prompt the user typed, when `payload`, a PreInvocation's with pm's
/// keys, opens a turn they typed: the first model call of a run whose
/// transcript already ends in its `USER_INPUT`. A turn pm's post or a Stop
/// hook's continuation opens has its step written only after this hook, and
/// carries the last typed prompt as `lastUserInput`, so it is not one.
pub(super) fn typed_prompt(payload: &Value) -> Option<String> {
    if payload.get("invocationNum").and_then(Value::as_u64) != Some(0) {
        return None;
    }
    let transcript = payload.get("transcript_path")?.as_str()?;
    let last = last_line(Path::new(transcript))?;
    let step: Value = serde_json::from_str(&last).ok()?;
    (step.get("type").and_then(Value::as_str) == Some("USER_INPUT"))
        .then(|| payload.get("lastUserInput")?.as_str().map(str::to_string))
        .flatten()
}

/// The last line of the file at `path`, read from its end.
fn last_line(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 256 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut tail = String::new();
    file.read_to_string(&mut tail).ok()?;
    tail.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::to_string)
}

/// The installed version's raw string, or `None` when `agy` can't be run.
pub(super) fn installed_version(probe: Probe) -> Option<String> {
    let exit = probe::run(BINARY, BINARY, "--version", probe).ok()?;
    exit.success.then(|| exit.stdout.trim().to_string())
}

pub(super) fn version_supported(probe: Probe) -> Option<bool> {
    Some(parse_version(&installed_version(probe)?)? >= MIN_VERSION)
}

pub(super) fn unusable_reason(probe: Probe) -> Option<String> {
    version_problem(installed_version(probe).as_deref())
}

fn version_problem(found: Option<&str>) -> Option<String> {
    let Some(found) = found else {
        return Some("`agy` could not be run; install the Antigravity CLI".to_string());
    };
    match parse_version(found) {
        Some(version) if version >= MIN_VERSION => None,
        _ => Some(format!(
            "installed agy is `{found}`; pm's hooks and wake need {} or later",
            min_version_string()
        )),
    }
}

/// Why pm cannot wake agents through agy's `agentapi`, which agy does not
/// document: it may change with a self-update.
pub(super) fn wake_problems(probe: Probe) -> Vec<String> {
    match probe::run(BINARY, BINARY, "agentapi", probe) {
        Ok(exit) if lists_send_message(&exit) => Vec::new(),
        Ok(_) => vec![
            "`agy agentapi` lists no `send-message`, which pm posts wake-ups through; \
             agents block inside their turn while they wait instead"
                .to_string(),
        ],
        Err(_) => Vec::new(),
    }
}

/// Whether bare `agy agentapi`'s usage, which it prints to stderr and
/// exits 1 with (verified on 1.6.0), lists `send-message`.
fn lists_send_message(exit: &probe::Exit) -> bool {
    [&exit.stdout, &exit.stderr]
        .iter()
        .any(|out| out.contains("send-message"))
}

pub(super) fn prompt_mechanism() -> String {
    format!(
        "a system message injected by the PreInvocation hook (needs agy >= {})",
        min_version_string()
    )
}

pub(super) fn min_version_string() -> String {
    let (a, b, c) = MIN_VERSION;
    format!("{a}.{b}.{c}")
}

#[cfg(test)]
mod tests;
