//! Claude Code: `claude --agent <def> …`, reading definitions and skills
//! from `.claude/{agents,skills}` (never from `.agents/`).
//!
//! UserPromptSubmit fires for every submitted prompt, the positional launch
//! prompt included, but not for a Stop hook's `block` continuation (verified
//! on 2.1.286). Its stdout on exit 0 is added to the model's context, and
//! exit 2 refuses the prompt.
//!
//! pm's Stop hook is `asyncRewake`: Claude Code runs it in the background
//! once the turn has ended, and its exit 2 wakes the session with its
//! stderr — a new turn when idle, after the next tool result mid-turn — as
//! a prompt UserPromptSubmit sees wrapped ([`rewake_reason`]). Esc does not
//! end it, nor does a new turn; `/exit` ends it with SIGTERM (verified on
//! 2.1.289).
//!
//! pm's SessionStart hook is `asyncRewake` too, and runs the same waiter
//! once the session has started or resumed: its exit 2 wakes a session that
//! has had no turn yet (verified on 2.1.294), with the rewake's prompt
//! naming the hook `SessionStart:startup` or `SessionStart:resume`. So a
//! spawn needs no launch prompt; a resume gets one only to carry on work in
//! flight (`agent_spawn`'s `RESUME_PROMPT`). Compaction fires SessionStart
//! too (`source: compact`), mid-turn and while idle, which is no start
//! ([`hooks_session_start`](crate::commands::hooks_session_start)).
//!
//! Every agent gets a `--settings` file allowing pm's own read-only
//! commands ([`ALLOWED_PM`]). An agent kept out of a directory
//! (`SpawnSpec::protected_dirs`) gets an `Edit` deny rule for it there,
//! which holds in every permission mode and at the symlink-resolved path.
//! It covers Claude Code's file tools and the shell file commands it
//! recognises (redirects, `sed`, `tee`), not an arbitrary subprocess such
//! as `cp` (2.1.296).
//!
//! pm's own state dirs an agent edits (`SpawnSpec::edit_dirs`) are listed
//! there as `permissions.additionalDirectories`, not passed as `--add-dir`:
//! inside a git repository Claude Code hasn't trusted, an `--add-dir` dir
//! stops the session on a trust prompt, while a dir listed by `--settings`
//! gets the same access with no prompt (verified on 2.1.334; undocumented
//! either way). `--add-dir` would also load skills and agents from the dir,
//! which pm's state dirs never hold. pm records no trust in `.claude.json`:
//! Claude Code's own saves of that file overwrite an unlocked writer's
//! concurrent change, so such an entry can vanish as sessions run.
//!
//! A running session picks up edits to the user-level hooks file through
//! its file watcher (verified on 2.1.272), so a new release's hook entries
//! need no restart. Its definition, `--append-system-prompt-file` and flags
//! are read only at launch.
//!
//! Its permission mode changes only by ⇧Tab and is read off the footer
//! ([`mode`]).

pub(super) mod chat;
pub(super) mod dialog;
pub(super) mod elicitation;
pub(super) mod inbound;
pub(super) mod input;
pub(super) mod mode;
pub(super) mod sessions;
pub(super) mod transcript;
pub(super) mod waiting;

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::error::Result;
use crate::fs_utils::write_atomic;
use crate::harness::probe::{self, Probe};
use crate::harness::spawn::{glob_literal, unguarded_note};
use crate::harness::{LaunchContext, PreLaunch, Projection, ProjectionScope, SpawnSpec, Wake};
use crate::state::runtime;
use crate::tmux;

pub(super) const CONFIG_DIR: &str = ".claude";

/// The program an agent's window runs.
pub(super) const BINARY: &str = "claude";

/// Claude Code asks the macOS keychain for its credentials as it starts,
/// even with `CLAUDE_CODE_OAUTH_TOKEN` set.
pub(super) const READS_KEYCHAIN: bool = true;

/// Claude Code reads the project settings (permissions etc.) per worktree,
/// so a feature needs main's copy. `settings.local.json` is not seeded:
/// Claude Code saves approvals granted in a linked worktree to the main
/// checkout's copy, so a worktree copy is a frozen snapshot it never writes.
pub(super) const SEEDED_FILES: &[&str] = &["settings.json"];

/// Applies to every session on the machine; pm's hooks live here.
pub(super) const USER_SETTINGS_FILE: &str = "settings.json";

/// See the module docs.
pub(super) const STOP_HOOK_OPTIONS: &[(&str, bool)] = &[("asyncRewake", true)];

/// See the module docs.
pub(super) const SESSION_START_HOOK_OPTIONS: &[(&str, bool)] = STOP_HOOK_OPTIONS;

/// The common hook field naming the prompt a turn runs on: UserPromptSubmit
/// and that turn's Stop carry the same id, a rewake's turn and a posted
/// one a fresh one (verified on 2.1.353). Older versions send none.
pub(super) const TURN_ID_FIELD: &str = "prompt_id";

/// The event pm's session-end hook runs on. It also fires, with the
/// process running on, on `/clear` and an interactive `/resume`, so only
/// [`EXIT_REASONS`] mark an exit. The harness gives it 1.5 s
/// (code.claude.com/docs/en/hooks, 2.1.296).
pub(super) const SESSION_END_EVENT: &str = "SessionEnd";

const EXIT_REASONS: &[&str] = &[
    "prompt_input_exit",
    "logout",
    "bypass_permissions_disabled",
    "other",
];

/// Whether a SessionEnd `payload` ends the process.
pub(super) fn session_exited(payload: &serde_json::Value) -> bool {
    payload
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reason| EXIT_REASONS.contains(&reason))
}

const REWAKE_SUMMARY: &str = "<summary>Stop hook feedback</summary>";
const REWAKE_ERROR: &str = "Stop hook blocking error from command";

/// The reason a Stop hook's rewake carries, from the prompt it wakes the
/// session with: `<task-notification>…<summary>Stop hook feedback</summary>
/// …Stop hook blocking error from command[:] "…": <reason>`, the quoted
/// part naming the event or the hook's command (2.1.289) — SessionStart's
/// rewake has the same shape. `None` for any other prompt.
pub(super) fn rewake_reason(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim_start();
    if !prompt.starts_with("<task-notification>") || !prompt.contains(REWAKE_SUMMARY) {
        return None;
    }
    let after = &prompt[prompt.find(REWAKE_ERROR)? + REWAKE_ERROR.len()..];
    let reason = &after[after.find("\": ")? + 3..];
    let end = reason.find(['\n', '<']).unwrap_or(reason.len());
    Some(reason[..end].trim())
}

pub(super) const PROJECTED_DIRS: &[&str] = &["agents", "skills"];

/// Claude Code resolves `~/.claude/skills/<name>` over a project's
/// `.claude/skills/<name>` (personal beats project), the inverse of its
/// agent-definition precedence.
pub(super) fn personal_skill_exists(home: &Path, name: &str) -> bool {
    home.join(CONFIG_DIR).join("skills").join(name).is_dir()
}

/// Claude Code needs no content transformation: the canonical files are
/// copied as-is into `.claude/{agents,skills}`.
pub(super) fn project_assets(
    canonical_root: &Path,
    target_root: &Path,
    scope: &ProjectionScope<'_>,
    dry_run: bool,
) -> Result<Projection> {
    super::project_by_copy(canonical_root, target_root, PROJECTED_DIRS, scope, dry_run)
}

pub(super) fn build_cmd(spec: &SpawnSpec<'_>, pre: &PreLaunch) -> String {
    let SpawnSpec {
        definition,
        session_name,
        append_prompt_file,
        prompt,
        resume_session,
        fork_session,
        permission_mode,
        model,
        writable_dirs: _,
        read_dirs: _,
        edit_dirs: _,
        protected_dirs: _,
    } = *spec;

    let mut parts = vec![BINARY.to_string()];

    if let Some(name) = definition {
        parts.push("--agent".to_string());
        parts.push(name.to_string());
    }

    if let Some(name) = session_name {
        parts.push("-n".to_string());
        parts.push(tmux::shell_quote(name));
    }

    // Config-sourced values are shell-quoted: the command is sent through the
    // user's interactive shell, and a model id may carry a bracketed context
    // suffix (e.g. `claude-opus-4-8[1m]`) that zsh would try to glob.
    if let Some(id) = model {
        parts.push("--model".to_string());
        parts.push(tmux::shell_quote(id));
    }

    if let Some(file) = append_prompt_file {
        parts.push("--append-system-prompt-file".to_string());
        parts.push(tmux::shell_quote(file));
    }

    if let Some(mode) = permission_mode {
        parts.push("--permission-mode".to_string());
        parts.push(tmux::shell_quote(mode));
    }

    // A file, not inline JSON: the command is typed into the window's shell,
    // and macOS cuts a terminal input line at 1024 bytes.
    if let Some(file) = &pre.settings_file {
        parts.push("--settings".to_string());
        parts.push(tmux::shell_quote(&file.to_string_lossy()));
    }

    if let Some(session_id) = resume_session {
        parts.push("--resume".to_string());
        parts.push(session_id.to_string());
        // `--fork-session` only makes sense alongside `--resume`. It tells
        // Claude to load the source's transcript but assign a fresh
        // session id, so the fork's appends don't pollute the source.
        if fork_session {
            parts.push("--fork-session".to_string());
        }
    }

    if let Some(p) = prompt {
        parts.push(tmux::shell_quote(p));
    }

    parts.join(" ")
}

/// pm commands that only read, or write the agent's own state, allowed
/// outright: an allow rule settles a call before auto mode's classifier
/// sees it, which can otherwise refuse a `pm msg read` because of what the
/// wake's message preview asks for. Every command in a chained line must
/// match a rule, so `pm msg read && rm …` still goes to the classifier.
/// `pm msg send` is left to it, which judges what a send passes on.
const ALLOWED_PM: &[&str] = &[
    "Bash(pm msg read)",
    "Bash(pm msg read *)",
    "Bash(pm msg list)",
    "Bash(pm msg list *)",
    "Bash(pm workflow show)",
    "Bash(pm workflow show *)",
    "Bash(pm feat summary path)",
    "Bash(pm feat status)",
    "Bash(pm feat status *)",
];

/// The `--settings` layer: [`ALLOWED_PM`], `edit_dirs` as additional
/// working directories, and a rule denying edits under each of
/// `protected_dirs`, which holds in every permission mode,
/// bypassPermissions included. A rule path is `//` for the filesystem
/// root, so the absolute path follows a single `/`; a dir no rule can name
/// is left out.
fn settings(protected_dirs: &[PathBuf], edit_dirs: &[PathBuf]) -> String {
    let deny: Vec<String> = protected_dirs
        .iter()
        .filter_map(|dir| glob_literal(dir))
        .map(|dir| format!("Edit(/{dir}/**)"))
        .collect();
    let mut permissions = json!({ "allow": ALLOWED_PM });
    if !deny.is_empty() {
        permissions["deny"] = json!(deny);
    }
    if !edit_dirs.is_empty() {
        permissions["additionalDirectories"] = json!(edit_dirs);
    }
    json!({ "permissions": permissions }).to_string()
}

/// Write the agent's [`settings`] layer to its runtime dir, and remark on
/// protected dirs no rule can name.
pub(super) fn pre_launch(ctx: &LaunchContext<'_>, spec: &SpawnSpec<'_>) -> Result<PreLaunch> {
    let file = runtime::agent_dir(ctx.project_root, ctx.feature, ctx.agent)?.join(SETTINGS_FILE);
    write_atomic(
        &file,
        settings(spec.protected_dirs, spec.edit_dirs).as_bytes(),
    )?;
    Ok(PreLaunch {
        notes: unguarded_note(spec.protected_dirs).into_iter().collect(),
        settings_file: Some(file),
        ..Default::default()
    })
}

/// The `--settings` file in the agent's runtime dir.
const SETTINGS_FILE: &str = "claude-settings.json";

/// The installed version's raw string, or `None` when `claude` can't be run.
pub(super) fn installed_version(probe: Probe) -> Option<String> {
    let exit = probe::run(BINARY, BINARY, "--version", probe).ok()?;
    exit.success.then(|| exit.stdout.trim().to_string())
}

/// Exits 0 only when Claude Code holds credentials.
pub(super) const LOGIN_STATUS: &[&str] = &["auth", "status"];

/// The manual step that gives a new machine's Claude Code its credentials,
/// which live outside anything pm syncs (the login keychain or
/// `~/.claude.json`).
pub(super) const CREDENTIALS_STEP: &str =
    "log in to Claude Code (run `claude`, then /login, or `claude setup-token`)";

pub(super) const PROMPT_MECHANISM: &str = "appending a prompt file (--append-system-prompt-file)";
pub(super) const EXPORT_TAG: &str = "claude";
pub(super) const WAKE: Wake = Wake::Rewake;

/// The oldest release pm runs agents on: the first with the `Interrupt`
/// hook event ([`waiting`]). An older one opens a blocking warning about
/// it in every session it starts, pm's own and the user's.
pub(super) const MIN_VERSION: (u32, u32, u32) = (2, 1, 335);

pub(super) fn min_version_string() -> String {
    let (a, b, c) = MIN_VERSION;
    format!("{a}.{b}.{c}")
}

pub(super) fn unusable_reason(probe: Probe) -> Option<String> {
    version_problem(installed_version(probe).as_deref())
}

/// What is wrong with `found`, the installed version's raw string (`None`
/// when claude can't be run).
fn version_problem(found: Option<&str>) -> Option<String> {
    let Some(found) = found else {
        return Some("`claude` could not be run; install Claude Code".to_string());
    };
    match probe::parse_version(found) {
        Some(version) if version >= MIN_VERSION => None,
        _ => Some(format!(
            "installed Claude Code is `{found}`; pm's hooks need {} or later (`claude update`)",
            min_version_string()
        )),
    }
}

/// Whether `claude --help` text advertises `--append-system-prompt-file`,
/// the flag pm relies on to apply the shared agent baseline. Split out as a
/// pure function so it can be unit-tested without invoking `claude`.
///
/// `claude --help` collapses the pair into `--append-system-prompt[-file]`
/// rather than spelling out the `-file` variant, so match either that
/// bracketed form or a fully expanded `--append-system-prompt-file`. Both
/// disappear if the file variant is ever removed — which is what we want to
/// catch.
fn help_lists_append_file(help: &str) -> bool {
    help.contains("--append-system-prompt-file") || help.contains("--append-system-prompt[-file]")
}

/// Probe the installed `claude` for `--append-system-prompt-file` support.
///
/// - `Some(true)`  — claude ran and advertises the flag (expected).
/// - `Some(false)` — claude ran but does NOT advertise it. The baseline
///   mechanism has regressed: spawned agents would silently lose it.
/// - `None`        — `claude` not found or `--help` failed; nothing to spawn
///   against anyway, so callers treat this as "can't tell, don't warn".
pub(super) fn supports_append_file(probe: Probe) -> Option<bool> {
    let exit = probe::run(BINARY, BINARY, "--help", probe).ok()?;
    exit.success.then(|| help_lists_append_file(&exit.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(spec: SpawnSpec<'_>) -> String {
        build_cmd(&spec, &PreLaunch::default())
    }

    #[test]
    fn only_a_session_end_that_ends_the_process_is_an_exit() {
        let end = |reason: &str| {
            crate::harness::Harness::ClaudeCode.session_exited(
                &serde_json::json!({"hook_event_name": "SessionEnd", "reason": reason}),
            )
        };
        for reason in [
            "prompt_input_exit",
            "logout",
            "bypass_permissions_disabled",
            "other",
        ] {
            assert!(end(reason), "{reason}");
        }
        for reason in ["clear", "resume"] {
            assert!(!end(reason), "{reason}");
        }
    }

    #[test]
    fn a_release_without_the_interrupt_hook_is_unusable() {
        assert_eq!(version_problem(Some("2.1.335 (Claude Code)")), None);
        assert_eq!(version_problem(Some("2.2.0 (Claude Code)")), None);
        let old = version_problem(Some("2.1.334 (Claude Code)")).unwrap();
        assert!(
            old.contains("`2.1.334 (Claude Code)`") && old.contains("2.1.335"),
            "{old}"
        );
        assert!(version_problem(Some("claude")).is_some());
        assert!(version_problem(None).unwrap().contains("could not be run"));
    }

    #[test]
    fn build_cmd_with_agent() {
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            ..Default::default()
        });
        assert_eq!(cmd, "claude --agent reviewer");
    }

    #[test]
    fn the_settings_file_allows_pm_reads_and_denies_edits_under_protected_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let protected = [PathBuf::from("/proj/main"), PathBuf::from("/p[1]/main")];
        let edit = [PathBuf::from("/proj/.pm/summaries")];
        let spec = SpawnSpec {
            prompt: Some("go"),
            protected_dirs: &protected,
            edit_dirs: &edit,
            ..Default::default()
        };
        let ctx = LaunchContext {
            project_root: dir.path(),
            feature: "login",
            worktree: dir.path(),
            agent: "implementer",
        };
        let pre = pre_launch(&ctx, &spec).unwrap();
        assert_eq!(pre.notes.len(), 1, "the dir no rule can name");
        let file = pre.settings_file.clone().unwrap();
        assert_eq!(
            build_cmd(&spec, &pre),
            format!(
                "claude --settings {} 'go'",
                tmux::shell_quote(&file.to_string_lossy())
            )
        );

        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            settings["permissions"]["deny"],
            json!(["Edit(//proj/main/**)"])
        );
        assert_eq!(
            settings["permissions"]["additionalDirectories"],
            json!(["/proj/.pm/summaries"])
        );
        assert_eq!(settings["permissions"]["allow"], json!(ALLOWED_PM));
        let allow = settings["permissions"]["allow"].as_array().unwrap();
        assert!(
            !allow
                .iter()
                .any(|r| r.as_str().unwrap().contains("msg send")),
            "a send is left to the classifier"
        );
    }

    #[test]
    fn build_cmd_plain_session() {
        let cmd = cmd(SpawnSpec::default());
        assert_eq!(cmd, "claude");
    }

    #[test]
    fn build_cmd_plain_session_with_permission() {
        let cmd = cmd(SpawnSpec {
            permission_mode: Some("acceptEdits"),
            ..Default::default()
        });
        assert_eq!(cmd, "claude --permission-mode 'acceptEdits'");
    }

    #[test]
    fn build_cmd_with_context() {
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            prompt: Some("review the auth module"),
            ..Default::default()
        });
        assert_eq!(cmd, "claude --agent reviewer 'review the auth module'");
    }

    #[test]
    fn build_cmd_with_resume() {
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            resume_session: Some("abc123"),
            ..Default::default()
        });
        assert_eq!(cmd, "claude --agent reviewer --resume abc123");
    }

    #[test]
    fn build_cmd_with_context_and_resume() {
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            prompt: Some("continue review"),
            resume_session: Some("abc123"),
            ..Default::default()
        });
        assert_eq!(
            cmd,
            "claude --agent reviewer --resume abc123 'continue review'"
        );
    }

    #[test]
    fn build_cmd_with_permission_mode() {
        let cmd = cmd(SpawnSpec {
            definition: Some("implementer"),
            permission_mode: Some("acceptEdits"),
            ..Default::default()
        });
        assert_eq!(
            cmd,
            "claude --agent implementer --permission-mode 'acceptEdits'"
        );
    }

    #[test]
    fn build_cmd_with_append_prompt_file() {
        // The baseline path is appended right after `--agent` and is
        // shell-quoted so paths with spaces survive.
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            append_prompt_file: Some("/proj/main/.agents/pm-baseline.md"),
            ..Default::default()
        });
        assert_eq!(
            cmd,
            "claude --agent reviewer --append-system-prompt-file '/proj/main/.agents/pm-baseline.md'"
        );
    }

    #[test]
    fn build_cmd_with_fork_session() {
        // `--fork-session` only emits when paired with `--resume`.
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            resume_session: Some("abc123"),
            fork_session: true,
            ..Default::default()
        });
        assert_eq!(
            cmd,
            "claude --agent reviewer --resume abc123 --fork-session"
        );
    }

    #[test]
    fn build_cmd_fork_session_without_resume_is_noop() {
        // `--fork-session` requires `--resume` per claude's CLI; we drop it
        // silently rather than emit a broken command.
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            fork_session: true,
            ..Default::default()
        });
        assert_eq!(cmd, "claude --agent reviewer");
    }

    #[test]
    fn build_cmd_with_model() {
        // Quoted, so a bracketed context suffix survives the interactive shell.
        let cmd = cmd(SpawnSpec {
            definition: Some("reviewer"),
            model: Some("claude-opus-4-8[1m]"),
            ..Default::default()
        });
        assert_eq!(cmd, "claude --agent reviewer --model 'claude-opus-4-8[1m]'");
    }

    #[test]
    fn help_lists_append_file_detects_flag() {
        // Fully-expanded form.
        assert!(help_lists_append_file(
            "  --append-system-prompt-file <file>  Append a system prompt from a file\n"
        ));
        // The bracket-collapsed form `claude --help` actually emits today.
        assert!(help_lists_append_file(
            "                                        --append-system-prompt[-file], --add-dir\n"
        ));
        // Regressed: only the plain prompt variant remains, no `-file` — the
        // doctor capability check must flag this.
        assert!(!help_lists_append_file(
            "  --append-system-prompt <prompt>  Append a system prompt\n"
        ));
    }
}
