# Harnesses

What each agent harness needs to run under pm. The README's
[Configuration](../README.md#configuration) covers choosing one per agent.

## Hooks

`pm init` and `pm update` install pm's hooks into the user-level hooks
file of every supported harness (`~/.claude/settings.json` for Claude Code,
`$CODEX_HOME/hooks.json` for codex, `~/.gemini/config/hooks.json` for
[Antigravity](#antigravity); opencode gets a [plugin](#opencode) that does
the same), once per machine:

- the **Stop hook**, pm's waiter: the harness runs it in the background
  once the turn has ended (Claude Code `asyncRewake`, codex `async`), and
  it waits until the agent has unread messages, then wakes it to read
  them — on Claude Code by exiting 2, which the harness delivers as a
  prompt; on codex by starting a turn on the agent's own app-server. The agent
  reads `background` while a Claude Code background task or session cron
  runs; a message wakes it all the same. Each turn's end starts a new
  waiter, which supersedes the last.
- the **SessionStart hook**, which records the session so pm can resume
  it. On Claude Code it is `asyncRewake` too and starts the waiter, so a
  new agent waits for messages without a turn of its own. codex can only
  start one as a turn ends, so pm launches it with a short prompt it
  ignores. A resumed agent with no message waiting, on either, is told to
  carry on, so work a crash or reboot interrupted goes on.
- a **UserPromptSubmit** hook (on [Antigravity](#antigravity), which has
  none, pm's PreInvocation hook stands in), which sets a blocked feature
  back to `wip` when you type into one of its agents; pm's own prompts
  don't count. It
  also drops a wake that arrives once its messages are read — a duplicate
  — so no turn runs for it, and on every harness but opencode ends the
  waiter left from the turn before, which the harness keeps running, even
  one that starts only after your prompt was taken. The
  SessionStart hook also records the session's messaging socket, which
  `pm msg send` posts to when the agent has no waiter.
- the **status hook** (`pm harness hooks waiting`), on the events that open
  and close a harness's dialogs and end its turns without Stop, which keeps
  each agent's `asking`/`unarmed` state; opencode's plugin reports the
  same through it. Claude Code's and codex's `Interrupt` (Esc, or a
  rejected dialog) ends a turn without Stop; when messages arrived during
  the turn it wakes the agent through its messaging socket or app-server.
  No hook reports a codex turn an API error ended, nor the closing of a
  Claude Code dialog only a notification reported (the auto-mode setup
  proposal); pm reads those from the tail of the session's transcript
  instead. Claude Code's "Teach auto mode
  about your environment?" offer fires no hook at all, so pm does not see
  it: the agent reads `idle` while it shows, though remote input refuses to
  type while it covers the input line.
  On Claude Code it also records a tool call auto mode refused, which
  reads `denied` once the agent is between turns, until it is next
  prompted.
- the **session-end hook** (`pm harness hooks session-end`), on Claude
  Code's SessionEnd, which reads the agent `dead` as its harness exits
  rather than once the process is gone. `/clear` and `/resume` end a
  session too, but not the process, so they don't count. codex's SessionEnd
  never fires for pm's agents, and opencode has none.
- the **dialog hook** (`pm harness hooks dialog`), on Claude Code's
  PermissionRequest, and from opencode's plugin on a permission ask: it
  waits, with the Stop hook's timeout, for the dialog to be answered from
  the phone app ([remote API](remote-api.md)), and ends once it is answered
  at the terminal instead.

The hooks apply to every session of that harness on the machine, so each is
guarded on `PM_AGENT_NAME`: a session pm didn't spawn exits it at once,
without needing `pm` on its `PATH`. Reinstall with `pm harness hooks
install`; `pm doctor --fix` restores a missing or outdated one. Each Stop
hook run notes what it did, and the background work the harness reported,
in `.pm/runtime/<scope>/<agent>/stop-hook.log`: start there when an agent
didn't wake.

## Session names

An agent's session is named `<agent>.<scope>` (`reviewer.login`) wherever
its harness shows one: Claude Code's `-n` name (above its input box, in
`claude agents` and to cross-session messaging), codex's thread name (in its
status line and session list), set once the launch prompt's turn has
started, and the title opencode gives a session pm creates. Each launch
sets it again, a resume included, except opencode's, set only at creation.

## Mixed teams

`pm feat new` and `pm feat adopt --workflow` first check that each team
member's harness can spawn it, find its definition, and wake it for
messages, and refuse before creating anything, naming each failing member
and what is missing. Not checked, because only running the harness would
tell: that codex still trusts the hook's current command, that the harness
is logged in, and that a model id resolves. `pm agent spawn` skips the
check; `pm doctor` reports the same problems for existing agents.

## Claude Code

The default harness; it needs no setup beyond `claude` 2.1.335 or later on
your `PATH` (`pm harness probe` checks it). An older release opens a
warning about pm's `Interrupt` hook in every session it starts, so pm
refuses to spawn on it.

- pm launches `claude --agent <def>` (no `--agent` for `plain`), appends the
  [baseline](../README.md#shared-baseline-and-notice-board) with
  `--append-system-prompt-file`, and gives every agent the summaries
  directory, the orchestrator the information store too, as
  `permissions.additionalDirectories` in a `--settings` file, so no trust
  prompt stops it at startup; pm writes nothing to `.claude.json`.
  It passes no `--permission-mode` unless an `[agents.permissions]` row
  sets one, so your own Claude Code default (auto mode, say) applies.
- Every agent is launched with allow rules for pm's commands that only
  read or touch its own state (`pm msg read`/`list`, `pm workflow show`,
  `pm feat status`, `pm feat summary path`), so auto mode's classifier
  never refuses one run on its own; `pm msg send` is left to it. A
  `pm msg read` it refuses anyway (an agent launched before these rules,
  say) stops the agent's never-idle loop at once, with a notice naming the
  fix, rather than waking the agent for a read it can't make.
- A feature gets main's `.claude/settings.json` when created; `pm harness
  settings list|diff|pull|push|merge` compares and syncs the two later.
  `settings.local.json` is shared by every worktree at the main checkout,
  so pm leaves it alone.
- Personal skills outrank project ones, so a project copy of a bundled
  skill never applies ([Customising](../README.md#customising)).

## Codex

Set `[agents.harness] <def> = "codex"` and pm spawns that agent in the codex
TUI. The loop, messaging, and skills are the same; what codex needs to run
unattended:

- **Hook trust — one consent per machine.** pm installs its hooks into
  `$CODEX_HOME/hooks.json` (creating `$CODEX_HOME` if needed), but codex
  runs no hook it has not been told to trust, and fails **silently**
  without it (the agent idles after its first turn); a restarted agent
  stops at codex's "Hooks need review" screen instead. Codex asks again
  whenever an upgrade changes or adds one of pm's hooks. `pm onboard` asks
  once whether pm may record that trust itself, and saves the answer as
  `[harness.codex] trust_pm_hooks` in the global config (global only: the
  hooks file is the machine's). With it on, every hook install (`pm init`,
  `pm update`, `pm harness hooks install`, `pm doctor --fix`) has codex
  trust pm's hooks as they now stand, through codex's own config writer,
  before `pm update` restarts anything. That grants trust codex designed
  as an interactive step, so pm does it only with this consent and only
  for the hooks at pm's own positions in the file: your own hooks stay
  yours to review. To consent later, run `pm config set --global
  harness.codex.trust_pm_hooks true`, then `pm harness hooks install`.
  Without it, start `codex` once in a trusted directory and choose
  **"Trust all and continue"**, again after each upgrade that changes a
  hook; the prompt appears in whichever codex session comes first,
  including your own non-pm ones. Without trust for the status hooks alone
  an agent still runs, but a dialog waiting on you reads as busy. `pm
  doctor` asks codex which of pm's hooks it trusts, so it also reports a
  trust an upgrade has outdated.
- **Directory trust** pm writes itself: each worktree gets a
  `trust_level = "trusted"` entry in `$CODEX_HOME/config.toml` at spawn
  (`pm doctor --fix` adds any missing).
- **No sandbox by default.** pm runs codex agents with approval `never`
  and sandbox `danger-full-access`. pm's tmux socket cannot be reached from inside any
  codex sandbox, so a sandboxed agent cannot spawn, stop, restart, or heal
  other agents — a codex `main` needs full access. This is the blast radius
  pm's Claude Code agents already run with. To sandbox read-and-report
  agents anyway:

  ```toml
  [agents.permissions]          # for a codex agent, the sandbox mode
  reviewer = "workspace-write"

  [harness.codex]               # harness-wide, project beats global per key
  sandbox = "workspace-write"   # default for codex agents with no permissions row
  approval = "never"            # "on-request" would stall an unwatched window
  writable_roots = ["main/target"]   # extra writable roots; a project [] masks global
  trust_pm_hooks = true         # global only: see hook trust above
  ```

  pm always makes its state dir, the shared `main/.git`, and the pm config
  dir writable, so a sandboxed agent can read, run git, and message; every
  tmux-touching command fails. Under `workspace-write` those are writable
  roots; `read-only` has none, so pm swaps it for a permission profile of
  its own (`pm-read-only`: the disk readable, only those dirs writable) and
  the worktree stays read-only. A `read-only` agent's temp dir (`TMPDIR`,
  and zsh's `TMPPREFIX`) is `.pm/runtime/<scope>/<agent>/tmp`, so
  here-documents (`pm msg send … <<'EOF'`) and `mktemp` work. pm applies
  these over codex's API as each launch's first turn starts, and they hold
  through restarts and forks.
- **Role delivery.** Codex has no `--agent`; the definition, baseline, and
  notice boards reach it through the SessionStart hook, on start and on
  every resume.
- **An app-server per agent.** An agent's window runs `pm harness
  codex-host`, which starts a `codex app-server` of the agent's own, runs
  the TUI against it, and ends the server with the window. Hooks run in
  that server, with the agent's environment; codex's shared background
  server would run them in whichever client's started it. Its output is
  in `.pm/runtime/<scope>/<agent>/app-server.log`. `pm doctor` reports a
  running agent whose session never reported starting after a grace
  period; `pm agent restart` it.
- **Wakes start a turn through the agent's app-server** (`turn/start`,
  an experimental codex API), so an idle agent takes a message at once,
  and so does one whose turn you interrupted: a message that arrived
  during the turn wakes it as you press Esc, and one sent after re-arms
  it. A wake that reaches a turn still running joins it after its next
  tool call.
- **Removing a model row keeps the session's model.** `codex resume` with
  no `-m` reuses the model the session last ran, so deleting an
  `[agents.models]` row changes nothing on restart; set the row to the
  model you want instead.
- `pm harness probe --harness codex` checks the version (0.160.0 or newer).

## opencode

Set `[agents.harness] <def> = "opencode"` and pm spawns that agent in the
opencode TUI (2.0.23 or later; `pm harness probe --harness opencode`
checks). opencode's stable channel is still v1 — `opencode upgrade` stays
on 1.18.x — so install v2 with `curl -fsSL https://opencode.ai/v2/install |
bash`. What differs:

- **The loop is a plugin**, `pm-never-idle`, which pm installs under
  `~/.config/opencode/plugins/`. It waits again after every turn, so an
  opencode agent never needs `pm msg send` to re-arm it. It stops itself
  after five turns in a row that read no message (a failing model, an
  unreadable inbox) rather than run away; `pm doctor` reports it with the
  last error. Fix the cause, then `pm agent restart <name>`. A failed turn
  reads `unarmed` with its error for the 30 s the plugin waits before it
  asks again. A turn the plugin didn't prompt — one you typed, or one opencode
  started itself — ends its wait, and the turn's end starts the next one.
- **A model row is required.** opencode silently swaps a model it can't
  resolve for its default, so pm refuses to spawn an opencode agent without
  an `[agents.models]` row and limits the agent to that row's provider and
  the providers pm config defines. A bad row fails the first turn with
  `Model unavailable` instead.
- **Providers are pm config**, as entries of opencode's own `providers`
  object. API keys are named by environment variable, never stored; a
  literal key is an error at spawn.

  ```toml
  [agents.harness]
  qa = "opencode"

  [agents.models]
  qa = "local/mlx-community/Qwen3.8-27B-4bit"

  [harness.opencode.providers.local]
  package = "@opencode/ai/providers/openai-compatible"
  settings = { baseURL = "http://127.0.0.1:8000/v1" }
  env = ["LOCAL_API_KEY"]       # optional: the variable holding the key
  ```

- **Permissions.** pm runs opencode with `--auto`, which approves whatever no
  rule denies; an `[agents.permissions]` row is opencode's rule list as a
  JSON array. `[harness.opencode] auto = false` makes it ask instead, at the
  terminal or from the phone app.
- **A server per agent.** An agent's window runs `pm harness
  opencode-host`, which starts an `opencode serve` of the agent's own, runs
  the TUI attached to it, and ends the server with the window; `pm msg
  send` re-arms the agent through that server. Its output is in
  `.pm/runtime/<scope>/<agent>/opencode-server.log`. opencode commands
  without a server of their own share one whose plugins act as whichever
  agent started it, so if you run `opencode` yourself in an agent's window,
  pass `--standalone`.
- An `enabled_providers` in your own `~/.config/opencode/opencode.json`
  overrides pm's provider restriction; `pm doctor` reports it.
- **A provider only your own opencode config defines is out of reach** of
  pm's agents and their subagents, as is a definition whose `model` names
  one: pm limits an agent to the providers pm config defines and its own
  row's. `pm doctor` reports both, and a spawn warns of what is out of
  its agent's reach; define the provider in pm config.
- An `apiKey` replaces any `Authorization` header of the same provider.

## Antigravity

Set `[agents.harness] <def> = "antigravity"` and pm spawns that agent in
Google's Antigravity CLI (`agy`, 1.5.21 or later; `pm harness probe
--harness antigravity` checks). Sign in once by running `agy`. What differs
from the others:

- **Hooks** go into `~/.gemini/config/hooks.json` under a hook named `pm`;
  your own named hooks there are left alone. agy runs hooks inside the
  turn, and a running agent picks up a reinstall.
- **Waking.** pm posts each wake-up to the session through agy's
  `agentapi`, which only processes the agent's own tools can reach, so pm
  learns where to post the first time the agent runs a `pm` command. Until
  then — after a spawn, before its first `pm msg read` — the agent waits
  inside its turn: what you type queues (`▸ … alt+m to send immediately`),
  and pm steps aside so it runs. `agentapi` is undocumented and agy updates
  itself; `pm doctor` says when it no longer offers `send-message`.
- **Role and baseline** reach the agent as a system message pm's hook
  injects before the first model call of each fresh or resumed
  conversation. pm launches no `--agent`: agy gives a definition-launched
  agent no tools unless its frontmatter lists them.
- **Typing into an agent.** agy has no UserPromptSubmit, so pm's hook on
  the first model call of a turn you typed does its work: the agent reads
  busy again and a blocked feature goes back to `wip`. It cannot drop a
  duplicate wake, which then runs a turn that finds nothing unread.
- **Subagents** run pm's hooks with the agent's environment; pm ignores
  their turns, so only the agent's own conversation is recorded, woken
  and waited on. agy ends the agent's turn while a subagent still runs:
  the agent reads `background` until its subagents' hooks report them
  finished, `busy` through the turn that takes a result, and `idle` once
  none runs; a message wakes it all the same. A conversation you start afresh in the agent's window
  (agy's `/new`) is not recorded until the agent is restarted.
- **Permissions.** Unset, agy's own default applies (auto mode, where your
  account has it). An `[agents.permissions]` row is passed as `--mode`
  (`auto`, `accept-edits`, `plan`), or `bypass` for
  `--dangerously-skip-permissions`. An approval dialog is answered at the
  terminal. pm trusts the agent's worktree for that session only, and keeps
  an agent out of main's checkout with a `write_file` deny rule on each of
  main's entries but `.git` as they are at spawn (one created later is not
  guarded); neither is written to your `settings.json`.
- **Sessions.** A conversation keeps the directory it started in, so
  `pm harness migrate`/`export` leave agy sessions where they are, and
  `pm agent fork` refuses (agy forks only from inside its TUI).
- If your agy `editorMode` is `vim`, pm's sessions start in INSERT mode with
  `vimInsertFirst`, so remote input submits with Enter.
