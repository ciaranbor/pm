# Changelog

pm and its Android app share one version. `scripts/release` rolls the
Unreleased section into the release's own, which becomes its GitHub release
notes.

## Unreleased

- Security: any device that could reach `pm serve`, paired or not, could
crash it with a request declaring a huge `Content-Length`; this affects 0.8.0
and earlier. launchd restarts it, but whatever it was doing, such as a merge
started from the app, was cut off. Update pm if you use the app. The HTTP
library update that fixes this (`tiny_http` 0.12.2) also fixes
RUSTSEC-2026-0729 and RUSTSEC-2026-0730. Neither gave access to pm: every
request still needed a paired device's token, no response header repeats
request data, and `tailscale serve` refuses the requests RUSTSEC-2026-0730
needs. A program on the same machine could use them to add false lines to
`serve.log` or to leave requests hanging.
- `pm feat new` no longer deletes existing work. Given the name of a branch
that already existed, it failed and then removed that branch, along with any
leftover worktree of that name and its uncommitted files. It now reuses such a
name only when nothing would be lost (no changed or untracked files, no
commits the base lacks); otherwise it refuses, changes nothing and says what
is in the way.
- `pm feat pr` and `pm feat adopt` work with forks: `pr create` and `pr ready`
push to the remote the branch tracks, else `origin`, and pm picks the PR
opened from that remote's owner. Before, they always pushed to `origin`, and
pm could pick up another fork's PR with the same branch name.
- A Claude Code permission prompt you approve in the terminal closes in the
app and the status views as soon as the command starts, not when it ends. A
subagent's prompt still closes only when its command ends.
- App: answering a permission prompt from a notification no longer reports a
failure when pm serve applied the answer but replied too slowly. The chat
keeps showing what you chose, or that a dialog was answered elsewhere, until
the conversation moves on.
- `pm doctor --fix` recreates a missing tmux session as `pm open` does: with
its agents, your restore hook and no spare shell window. A new project's
`main` agent starts when tmux's `base-index` isn't 0.
- Syncing a feature with its PR no longer overwrites a `pm feat status` set at
the same moment.
- `pm msg send` says correctly when an agent whose subagent is asking you
something will read the message.
- Run by an agent inside a harness sandbox, pm says when it can't reach tmux
instead of acting as if no agents were running, and no longer warns that the
login keychain is locked.
- Clearing out the bundled files an old pm release left in a project keeps
any the repo tracks. `pm init` and `pm register` do this clearing too.
- Fixes: `pm serve status`, `pair` and `uninstall` report a config that
doesn't load instead of assuming the default ports; `pm doctor` checks
`crossSessionInbound` in `$CLAUDE_CONFIG_DIR` when it is set; a `pm delete`
that fails partway no longer leaves a registered project that every command
fails on; `pm onboard` refuses a `home` registered on another machine before
asking you anything, and says how to free the name; `pm update` lists the doc
categories it adds; waiting for agents to start uses less CPU; and errors
drop the "Agent error:" prefix.

## 0.8.0 — 2026-12-19

- Claude Code 2.1.335 or later is required: pm refuses to spawn on an older
`claude`, which opens a warning about pm's new `Interrupt` hook in every
session. `pm harness probe` now reports an unusable version for every
harness. Update Claude Code, then run `pm update`.
- A Claude Code turn you interrupt (Esc, or a rejected dialog) is caught by
Claude Code's `Interrupt` hook, which replaces pm's prompt-submit turn
waiter and its "UserPromptSubmit operation blocked by hook" noise; a
message that arrived during the turn wakes the agent at once. `pm update`
removes the old hook entry. The previous turn's waiter no longer wakes an
agent mid-turn (Claude Code, codex, agy).
- `pm agent spawn` takes the definition first: `pm agent spawn <definition>
--name <name>` replaces `pm agent spawn <name> --agent <definition>`, since
`[agents.*]` settings key on the definition. `--agent` still works for this
release, with a warning. `pm config set` and `pm doctor` warn about an
`[agents.*]` row keyed on no installed definition, which applies to no agent,
and the spawn line names a row keyed on the agent's display name. A global
row is checked only in projects where its definition resolves. `pm agent
definitions` lists every definition a spawn can launch, custom ones
included.
- Commands that end a live agent (`pm agent stop`, `restart` and `delete`,
`pm close`, `pm feat delete` and `merge`, `pm delete`, and the app's same
actions) first wait, up to 60s in all (`--timeout <secs>`), for agents
mid-turn or in background work to settle, holding their message wakes
meanwhile. One still busy, or asking, is left running and named, and the
command exits non-zero; `--force` skips the wait and interrupts it (`pm
feat merge` has no `--force`, and `--keep` does not wait). An idle
agent restarts without taking a turn ("Stand by." on codex and agy).
- `pm feat adopt` takes a branch only a remote has (`origin/<branch>` or the
bare name): it fetches it and checks it out as a local branch tracking it.
In a `[github] ship` project it records the branch's open PR and takes the
PR's base when that is a local branch. An adopted feature's name now leaves out the project's
`[project] branch_prefix`, as `pm feat new`'s does: `ciaran/login` adopts
as `login`, not `ciaran-login`.
- `pm serve install --https-port <port>` (`[serve] https_port`) puts pm on a
tailnet HTTPS port other than 443, moving pm's own `tailscale serve` entry
and leaving others alone; pairing, status and doctor use it. `[serve]
port = 0` and `https_port = 0` are refused, by `pm config set`, `pm serve
install` and when the config is loaded.
- In a terminal, status, listing and doctor output is coloured by state, and
summaries, feature context and agent logs render as wrapped markdown.
Piped, redirected or agent-run output stays plain; `NO_COLOR` drops the
colour.
- `pm workflow show` (with `--scope`), `pm harness settings` and `pull`,
`pm notes` (its positional name still works) and `pm state` take
`--project <name>`. An agent's commands and hooks resolve its
project and scope from the worktree it was spawned in, not where its shell
has `cd`'d. Commands run inside a `pm register`ed repo find their project
again, where they failed with "Not inside a pm project".
- tmux: prefix `A` (`@pm-projects-key`) opens a tree of every project's
`main` session, each summarising its features and what needs you there.
`pm open` leaves a session holding only its agent windows, and a lifecycle
hook's window closes when the hook succeeds, staying open with its output
when it fails.
- `[github] ship`: `pm feat status ready` refuses a draft PR, and `pm feat
pr create --ready` takes an existing draft out of draft. `pm feat merge`
refuses a PR whose checks are still running, and cleanup counts a PR as
landed only when it merged into the feature's base. A ready feature is
announced to `main` again once its PR's checks recover.
- Ready notices: `main` is told of a changed summary once it has read the
last notice, rather than once it has replied, and replies only when the
summary leaves something out. A feature marked ready from a shell is
announced by its summary owner, so `main` can reply; the merge/delete
notice comes from `no-reply-end`.
- Dialogs: each asking agent alerts on its own, and its answer withdraws
only its own alert. A Claude Code MCP request (elicitation), or a background
subagent's dialog, keeps the agent asking until it closes; an MCP request
is answered only in the terminal, and Interrupt cancels it before
stopping the turn. The phone offers the choices Claude
Code's CLI does: one choice applying every suggestion, "use auto mode" only
where the CLI offers it, and "Manually approve edits" setting default mode.
pm no longer reads agent state from screen captures, so dialogs no hook
reports (such as the Teach auto mode offer) read idle.
- Antigravity: agents can read the bundled workflows (`pm workflow show`
failed with "Workflow not found") and use git in a feature worktree. `pm
doctor` no longer warns falsely that agy agents can't be woken. A busy agy
agent reads busy throughout its turn, and its latest line is its newest
reply, thought or tool call; its chat view shows thought summaries.
- Read-only codex agents get a writable temp dir, so here-documents (`pm msg
send <<'EOF'`) and `mktemp` work. An opencode spawn warns about providers
the agent can't reach, before a subagent fails with `Model unavailable`.
- From inside a harness sandbox whose tmux socket refuses connections, `pm
msg send` no longer tells you to `pm open` a live recipient, and doctor
and status warn once instead of reporting every session missing.
- `pm open` run without a terminal skips the attach quietly. `pm update`
prints only what changed in each project. `pm feat status <name>`
reads like the list, including an asking agent. `pm onboard` takes back a
home that `pm delete` left on disk. Errors tell a missing agent from a
missing definition and call a mistyped harness unknown; a multi-agent stop,
delete or restart names the agents that failed, and `pm agent delete` no
longer fails when its scope's tmux session is gone. An agent's latest line
drops all inline markdown. The status line no longer goes stale when Claude
Code exits mid-refresh.
- Stops and deletes no longer lose a hook's concurrent registry write, and a
held `pm msg send --in` whose claimer died is sent even once its pid is
reused.
- App: an answer slower than the app's timeout is checked against pm serve
before "Couldn't answer" and Retry show; a missing dialog card is re-read
until it arrives. A busy agent's stop, restart or delete, and a project's close, can be
forced from the phone. A
lone agent's unread count shows on its state pill, a new agent's first
message no longer stays a faded Sent copy, the chat's jump buttons keep
clear of the last row, a declined question shows its questions instead of
JSON, and the first request after resuming no longer stalls 10s. A dialog's
split button no longer loses its label mid-send, and the title's tooltip is gone.
- Removed: the unversioned APK that apps up to 0.4.0 update from, the
migration of `default` agents to `plain`, and the cleanup of bundled
workflow copies in `~/.config/pm/workflows/`. A machine that hasn't run
`pm update` since before 0.7.2 should update to 0.7.4 first.
- web-push-native 0.6 drops crypto-bigint 0.5 (RUSTSEC-2026-0387) and
patches rsa (RUSTSEC-2023-0071).

## 0.7.4 — 2026-12-02

- Antigravity CLI (`agy`) is a fourth harness: `[agents.harness] <name> =
"antigravity"`. `pm update` installs its hooks in `~/.gemini/config/hooks.json`.
Live tests need `scripts/sandbox up --real --keychain`, since agy keeps its
sign-in in the login keychain.
- A restart that `pm update` defers until a busy agent goes idle now
completes. Before, Claude Code killed the restart as it exited, leaving the
agent dead or launching it twice. An agent waiting at a startup prompt is
restarted at once, by the sweep and by `pm agent restart` without `--force`.
- Claude Code agents get pm's state dirs through their settings file instead
of `--add-dir`, so no "Adding a new directory" prompt appears, and pm no
longer writes `~/.claude.json`.
- The tmux status line no longer goes blank on a busy server: option writes
are split to fit tmux's command limit, and every published value is capped.
- In `[github] ship` projects, waiters poll each feature's PR and tell its
team about failing checks or conflicts. The app shows a PR's checks and
keeps Merge off when GitHub would refuse it.
- `[github]` takes commit conventions (style, sign-off) and `[project]
branch_prefix` names feature branches.
- `pm feat merge` merges new commits made after a `--keep` merge instead of
refusing, and cleanup refuses a branch holding commits its merged PR lacks.
- Test runs tear down their tmux servers however they end.
- chrono is replaced by jiff (RUSTSEC-2026-0543).

## 0.7.3 — 2026-11-24

- `pm feat merge` on a feature with a GitHub PR merges the PR on GitHub
(after checking it is open, not a draft, conflict-free, passing checks and
holding the local branch's latest commit), then pulls the base and deletes
the remote branch. `[github] merge_method` picks squash, merge or rebase.
- pm keeps the files it projects into a repo (skills, agent definitions,
settings) out of git through the clone's `.git/info/exclude`, so a team
repo needs no `.gitignore` lines for them; `pm doctor` reports and fixes
missing entries.
- Agents start unattended on Claude Code 2.1.326+: pm pre-trusts the
directories it passes with `--add-dir`, which otherwise stop every spawn on
an "Adding a new directory" prompt.
- The bundled SQLite is upgraded past RUSTSEC-2026-0459.
- `[github] ship = true` in a project's config has its feature teams commit,
open a ready PR and wait for CI; `pm feat status ready` refuses until the
PR's checks pass.
- Feature agents put every decision about their feature to you in the
feature's own session, marking it blocked while they wait, instead of
leaving it in the summary for `main`; `main` no longer raises a feature's
decisions with you. Agents mark a feature ready again after any substantive
summary change, and message `main` only to answer its questions.

## 0.7.2 — 2026-11-04

- The bundled workflows move from `~/.config/pm/workflows/` to
`~/.local/share/pm/workflows/` (`$XDG_DATA_HOME/pm`), out of the global
registry repo. `pm update` deletes the old copies pm wrote; one you edited
is kept, no longer updated (pm reads the bundled one first), and named by
`pm update` and `pm doctor` until you move the edits to a project's
`.pm/workflows/` and delete it. Your own global workflows stay in
`~/.config/pm/workflows/`.
- App: add an agent to a project or feature (from the definitions `pm
serve` lists, with an optional first message), and start, stop, fork or
delete agents. `pm agent fork` now refuses a scope whose tmux session isn't
running, as spawn does, instead of failing with a raw tmux error.
- App: a dialog's card shows the agent's whole question or request.
- App: the chat's jump button steps back through your earlier messages, one
per press, and loads older history when it runs out.
- App: the add, delete, fork, merge, share and close icons use current
Material Symbols; the close icon's stray spur is gone.

## 0.7.1 — 2026-10-17

- `pm update` replaces `pm self-update` and `pm upgrade`: it installs the
latest release if it is newer than the running pm, then upgrades every
project with it. A build from source is replaced too once a newer release
is out, so `--force` is gone. If GitHub can't be reached it warns and
upgrades with the running pm; `--local` skips the release check. `pm
upgrade` still works, as an alias. Removed: `pm self-update`. A post-merge
hook that runs `pm upgrade` should run `pm update --local`, so merges skip
the check.
- The bundled `pm` skill is gone; the orchestrator's definition now covers
adopting branches and checking status. `pm update` deletes skills, agents
and workflows pm no longer ships from `~/.agents/` and each harness's copy,
and `[bundled.disable]` warns about naming one, as for any unknown name.
- Agents are woken without typing for every harness: codex through its own
app server, opencode through a per-agent server, Claude Code through its
messaging socket. pm never types into an agent's pane; an agent whose session
reports no wake channel is named by `pm msg send` and `pm doctor`. Restart
running agents to switch them over.
- `pm msg send --in <duration>` holds a message for later; `pm msg scheduled`
and `pm msg cancel` list and drop held sends. A wake-up now names the sender
and quotes the message's first line, `pm msg send` says what the recipient is
doing, and messages sent from a plain shell are no longer repliable.
- Switch an agent's permission mode with `pm agent mode <name> [<mode>]` or the
app's mode pill (Claude Code and codex).
- Claude Code agents may always run pm's read-only commands (`pm msg read`,
`pm workflow show`, `pm feat status`, …), so auto mode no longer blocks them;
an agent whose `pm msg read` is still refused stops being woken at once and
says why. Auto-mode denials, the auto-mode proposal and dialogs no hook
reports show in the status view and app.
- A feature's agents can't edit main's checkout with file-edit tools.
- New worktrees copy files listed in `.worktreeinclude`, are locked, and start
from a freshly fetched base.
- Status views and the app show each agent's latest reply as one line. A
stopped agent keeps showing why it stopped, and every restart hint names its
project and scope.
- `[harness.codex] trust_pm_hooks = true` (global) lets pm trust its own codex
hooks at install.
- qa's Blocked verdict stops a feature from finishing.
- `pm doctor` reports workflow configs that fail to load; a leftover
`auto_spawn` key is now an error.
- Removed: migrations from layouts older than 0.2.0 (docs as a nested repo,
absolute registry roots, worktree `summary.md`); upgrade from those with an
older pm first.
- Fixes: saving pm's state files is safe against concurrent writers; harness
version checks can't hang; `pm feat adopt --from` keeps a worktree's full
name in its backup; spawning into a closed session names the `pm open`
command.

## 0.7.0 — 2026-10-12

- A machine-wide supervisor: `pm onboard` creates a `home` project at
`~/.local/share/pm/home` whose main runs a `supervisor` agent. It changes pm
settings and acts on any project's agents when you ask, and walks a new user
through setup. The app lists home first.
- `pm config get/set/unset/list [--project P | --global]` edits settings by
command, keeping the file's comments.
- `pm docs [category]` prints a project's information store and `pm agent log`
the end of an agent's conversation, for any harness; both take `--project`.
- `--project <name>` works on `pm agent`, `pm feat` and `pm msg`'s
read/list/wait/reply. A cross-project `pm msg send` checks the recipient and
wakes or revives it, as a same-project send does.
- Claude Code agents that stopped listening (after Esc, an API error, …) are
woken through Claude Code's messaging socket instead of typed input, and a new
message wakes an agent you interrupted. Needs Claude Code 2.1.228 or later;
restart running Claude Code agents to switch them over. `pm doctor` warns if
`crossSessionInbound` refuses or holds posts.
- Each sender's messages queue separately per address; `pm upgrade` moves
existing queues. `main` gets one ready notice per summary instead of
duplicates. Removed: `pm msg send --as-agent`.
- An agent's question or permission prompt alerts even while its scope is
blocked.
- `pm restore` brings back a project with a state remote but no code remote.
- The app's Interrupt sends the keys each harness needs and says whether the
agent stopped. Errors say "pm serve unreachable" or "GitHub unreachable"
rather than a socket error. Alerts, the snackbar and the status line are
restyled, and pinch-zoom on the terminal keeps the cell under your fingers.
- Fixes: Claude Code's vim mode is read from user settings too; `pm agent log`
and the app's transcript show pm's wake-ups and codex script results properly.

## 0.6.1 — 2026-10-11

- `main` runs a bundled workflow, `orchestrator`, like a feature runs its own:
`pm workflow show` in main prints its plan, and the `main` agent definition
keeps only its job. A project can override it in `.pm/workflows/orchestrator/`;
the first agent of its team is the orchestrator, which receives pm's ready and
end notices. `pm self-update` runs `pm upgrade`; after a build from source,
run it yourself, or `pm workflow show` in main fails.
- `main`'s agents can now edit `.pm/docs` and `.pm/summaries` without asking.
- `pm feat merge` refuses, and the app's Merge is disabled, while the feature
has untracked files (they were deleted with the worktree), or while the base's
worktree has another branch checked out (the merge landed on that branch).
- Fixes: two agents starting at once could leave one never hearing messages,
showing busy indefinitely; such an agent now reads `unarmed`, and a message
wakes it. Restarting an agent that never took a turn starts it fresh instead
of failing, and forking one says why it can't. Deleting a feature leaves no
runtime files behind. The app no longer shows a dialog answered from the phone
as still open for a few seconds.
- `pm doctor` reports project-wide problems under `[project]`, always lists
`main`, and warns when several `pm` binaries are on `PATH` or tmux is older
than 3.6.
- `pm tmux init` no longer leaves a dead socket in tmux's socket directory
on every run (tmux 3.8 keeps the file after `kill-server`).
- Removed: `pm upgrade --all`. `pm upgrade` already covers every project, so
drop the flag from any script or hook that passes it. Updating from 0.5.0 or
earlier with `pm self-update` runs the removed `pm upgrade --all` and fails
with a warning, so run `pm upgrade` once afterwards.

## 0.6.0 — 2026-10-08

- pm's global files follow XDG on macOS as on Linux: settings and the
project list in `~/.config/pm`, machine-only state (phone pairing, the push
key) in `~/.local/state/pm`, the cache in `~/.cache/pm`. Nothing is moved
for you: on macOS, move `~/Library/Application Support/pm` to `~/.config/pm`
before upgrading. If you set `XDG_*` variables, set them in your login
profile so the shell, tmux and launchd agree.
- `main` can mark itself blocked on you (`pm feat status blocked -m …`), so
a project waiting on your decision shows in the attention list, tmux and the
app like a blocked feature. `main` is no longer a valid feature name.
- The Android app:
  - A feature's screen has tabs only for its agents; status, summary, brief,
  details and Merge moved to a feature page behind ⓘ.
  - Merge is disabled, with the reason, unless the work is committed and
  the branch contains its base.
  - A Docs page reads the project's information store (todo, issues,
  findings…).
  - Projects not on this machine are left out.
- Registered projects that aren't on this machine are handled throughout:
commands that name one point at `pm restore`, all-project commands skip it,
`pm restore` finishes a folder holding only pm state, and `pm delete`
unregisters one.
- `pm upgrade` always upgrades every registered project, as `--all` did:
the assets and hooks it installs are shared by all of them, so upgrading
one left the rest half-upgraded. `--all` is still accepted, and ignored.
- Claude Code agents start without a "Stand by." turn, and an agent that
Claude Code compacts while idle no longer reads as busy. A resumed agent
with nothing unread is still told to carry on.
- CI runs the full test suite on Linux too; several Linux-only issues are
fixed, including `pm self-update` on a busy binary.
- Removed: the hidden `pm claude` alias.

## 0.5.1 — 2026-10-08

- The Android app opens, closes and deletes projects; projects with nothing
running are listed under "Closed projects".
- Phone alerts go away once their need is over, even with the app closed,
and an alert waits 10 s so one handled at the terminal never reaches the
phone.
- App polish: one or two actions show as icon buttons instead of a near-empty
⋮ menu; `main` is listed like any other session; long paths keep their
filename (`…/dir/file.txt`), in `pm` status lines too; drafts survive Android
closing the app; error pages recover on reconnect; plus many smaller fixes.
- `pm upgrade` restarts busy agents once they go idle instead of skipping them,
and a single-project upgrade names the other projects it left with outdated
agents. `pm harness export --all` takes `--project`, and `pm migrate check`
judges work in flight from git, not from running agents.
- Fixes: opencode agents no longer stop hearing messages after an hour idle;
`pm delete` no longer leaves a `.pm` folder behind, nor prints "Deleted"
after you answer "n"; `nohup pm serve` survives its terminal closing; `pm
agent restart` no longer calls agents that didn't come up "failed".
- pm needs tmux 3.6 or later and builds with Rust 1.91 or later.

## 0.5.0 — 2026-10-07

- The Android app is redesigned:
- **Home and workspaces:** one home screen (Needs you, Working, Projects) and a workspace per feature
with a tab per agent plus Summary, Brief and Details.
- **Chat:** groups tool calls into collapsible runs and has a full-screen output reader.
- **Prompts:** permission prompts, plans and questions are compact cards; several open prompts page
through; a lone question answers in one tap.
- **Composer:** queued and failed messages show as bubbles with Retry, and drafts are kept per agent.
- **Terminal sheet:** draws the pane cell for cell, with zoom, a sticky Ctrl key and Copy link.
- **Notifications:** say what is asked, group per project, and allow or deny a permission prompt from
the shade on an unlocked phone.
- **Elsewhere:** a reworked notes editor, Settings and pairing, connection and freshness indicators, and
a new icon.
- From the phone: merge, delete and restart work for any paired device;
codex agents' questions show as asking and can be answered; "Forget this
server" unpairs the phone on the server, and `pm serve revoke` cuts a
phone off at once.
- `pm upgrade` restarts idle agents whose launch inputs changed (opt out
with `[upgrade] restart_agents = false`); a launch counts only once the
agent's session has started, and on macOS a hung login keychain holds
restarts back.
- `[bundled]` in the global config disables built-in agents, workflows,
skills or the baseline.
- Agents no longer stay "asking" after a question is answered at the
terminal; messages pm sends itself say there is no one to reply to.
- Fixes: a feature whose cleanup failed can be removed; `pm init` and
`pm register` refuse a taken name and clean up after a failed clone;
read-only codex agents start; phone input is never merged into an
opencode draft; `pm msg send` revives an agent whose tool exited.
- opencode 2.0.23 or later is required.
- pm is MIT-licensed.
- The release APK is named for its version, `pm-<version>-android-<abi>.apk`,
so a second download no longer saves as `pm-android-arm64-v8a(1).apk`. The
unversioned copy stays for a while so 0.4.0 apps still see the update.

## 0.4.0 — 2026-10-06

- Agents are woken through each harness's own input path instead of a
Stop hook that waits inside the turn: Claude Code's `asyncRewake`,
codex's `codex queue`, opencode's plugin as before. Typing, Esc and
keys act at once in an agent's window — no more Esc to type into a
waiting agent — and a Claude Code agent with a background task still
running takes a message straight away. A loop that wakes an agent five
times without it reading anything stops and says so. After upgrading,
restart codex agents; codex asks once to trust the changed hook.
- The definition-less vanilla agent is now `plain` (it was `default`,
which read like a catch-all in `[agents.*]`, where that is `"*"`).
`default` is an ordinary name. `pm upgrade` keeps an agent already
running as `default` under that name and relaunches it as `plain`.
Rename `default` to `plain` in your own workflows and `[agents.*]` rows;
`pm doctor` reports rows still keyed `default`.
- `pm agent restart --all [--global]` restarts every idle agent of a
scope, or of every project; busy, asking and background agents are
skipped and listed.
- `pm notes [project]` edits a per-project notes file in `$EDITOR`; the
Android app reads and edits the same notes, and refuses to overwrite a
newer version.
- From the Android app: merge and delete a feature, restart an agent,
and "Show the terminal" for a dialog no hook can answer, with a key
grid and a text line.
- A feature shows ready only while none of its agents is busy.
- Input from the phone works while the agent's pane shows the tmux tree
or copy mode, and `pm msg send` no longer types into a pane you are
using.
- The app tells "update the app" from "update pm on the server" by the
server's answer, never by comparing versions.

## 0.3.0 — 2026-10-05

- Answer an agent's dialogs from the Android app: questions, permission
prompts and plan approval show as cards, and the answer goes back
through the harness's own hook, so whichever of the phone or the
terminal answers first wins. Works for Claude Code, and for opencode
with `[harness.opencode] auto = false`. `pm upgrade` installs the new
Claude Code hook. The app's Screen tab is gone.
- The app's feature page opens full Summary, Brief and Details screens,
with selectable text and a Copy button. `pm feat info` always shows the
base branch.
- `pm tmux init` starts `status-right` with what needs you, and pm's
announcements appear in the middle of the status line instead of
covering all of it. `@pm-status-right off` / `@pm-status-format off`
opt out.
- The README is shorter; reference material moved to `docs/`.


## 0.2.0 — 2026-10-05

- pm is released on GitHub: install it with the install script, and `pm
  self-update` installs the latest release over itself.
- `pm --version`; `pm doctor` and `pm serve status` show the version, and
  warn when the running server's differs.
- The Android app is published with each release and checks for its own
  updates. ZXing replaces ML Kit for scanning the pairing code. With no
  UnifiedPush distributor installed and no Google push service, the app polls
  the server for notifications.
- `pm self-update` installs the latest release rather than rebuilding pm's
  registered source, and leaves a build from source alone unless `--force`.
