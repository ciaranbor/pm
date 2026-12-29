<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/branding/lockup-light.svg">
    <img alt="pm" src="assets/branding/lockup-light.svg" width="196" height="84">
  </picture>
</h1>

Terminal-based project manager built around tmux and git worktrees.

pm gives every feature its own git branch, worktree, and tmux session, and a
team of agents (Claude Code, codex, or opencode) that talk to each other
through a file-based message queue. You tell a per-project orchestrator what
you want; it dispatches features, the agents implement, review, and report
back in their own sessions, and you merge.

Every command's `--help` has its flags; this README covers how pm is used
and the mental model.

## Requirements

- tmux 3.6 or later (older releases, such as Ubuntu 24.04's 3.4, break the
  plugin's status, alerts and attention and projects keys; `pm doctor`
  warns), with a
  [Nerd Font](https://www.nerdfonts.com) (v3) as your terminal font for the
  plugin's badges
- git
- an agent harness: [Claude Code](https://claude.com/claude-code) (the
  default), codex, or opencode
- [gh](https://cli.github.com/), only for the PR commands (`pm feat pr`,
  `pm feat review`, `pm feat sync`, and `pm feat merge` of a feature with a PR)

## Install

On macOS (Apple silicon) or Linux (x86_64):

```sh
curl -fsSL https://github.com/ciaranbor/pm/releases/latest/download/install.sh | sh
```

Run again, or run `pm update`, to upgrade in place; `pm --version`
says which pm you have. Elsewhere, or to run your own changes, build from
source (Rust 1.91 or later): `cargo install --path .` in a checkout, or
`cargo install --git https://github.com/ciaranbor/pm`. Such a build
reports its commit in its version (`0.2.0+3.gabc1234`) and counts as the
release it was built from, so `pm update` replaces it once a newer release
is out (`pm update --local` keeps it). Keep one pm on `PATH`: with a source
build in `~/.cargo/bin` and a release in `~/.local/bin`, an upgrade of one
leaves the other running, and `pm doctor` warns.

Then add pm's tmux plugin, one line at the end of your tmux config:

```tmux
run-shell 'pm tmux init'
```

It makes prefix `s` / `w` pm's tree, opens what needs you on prefix `a`
and every project's `main` on prefix `A`, badges each agent's window, and
puts what needs you on the status line. [docs/tmux.md](docs/tmux.md) has its
options and what to do if tmux can't find `pm`.

Then `pm onboard` starts the [supervisor](#supervisor), which walks you
through the rest: harnesses and models, phone pairing, existing repos.

### Android app

On an arm64 phone, open the
[latest release](https://github.com/ciaranbor/pm/releases/latest), download
`pm-<version>-android-arm64-v8a.apk`, and open it; Android asks once to allow
installs from the browser. Google Play Protect then says "App blocked to
protect your device": that is expected for this app, so tap "Install
anyway". Pair it by running `pm serve install --pair <device>` on the server
and scanning the QR code in the app (or pasting its `url`, `device` and
`token` lines). After that, the app tells you when a new release is out:
tapping its notification downloads the APK, which you install over the app.
[Remote access](#remote-access) covers the rest.

## Using pm

### Set up a project

```sh
pm init ~/projects/myapp                                         # new repo
pm init ~/projects/myapp --git https://github.com/org/myapp.git  # clone
pm init --git https://github.com/org/myapp.git                   # clone into ./myapp
pm register ~/code/myapp --name myapp                            # existing repo (--move to restructure in place)
```

Each gives a project root with the repo in `main/`, a `.pm/` state
directory, and a `myapp/main` tmux session. The project is named after its
directory (or `--name`), a name no other registered project may have. A
registered repo is still the project's `main` when you work in it at its own
path, as well as through `main/`. pm
records the repo's default branch (`origin/HEAD`, else the checked-out
branch) as the project's main branch. Bundled skills, agents, and workflows
install once per machine ([Customising](#customising)). pm projects your
`main/.agents/` customs into `main/.claude/`, which is generated.

pm keeps the files it writes into your worktrees out of `git status` without
committing anything: it lists them in a block of the clone's
`.git/info/exclude`, which is never pushed. Since features get copies of
main's untracked `.agents/` customs and harness files (`.claude/agents/`,
`.claude/skills/`, `.claude/settings.json`, …), those are hidden in main
too: every worktree shares the exclude file. Files the repo tracks stay
visible, as do a skill a feature creates and harness files written by hand
in a feature. To commit a listed file, `git add -f` it. `pm update` adds the
block to existing projects; `pm doctor` reports files missing from it.

Each also starts the orchestrator, the `main` agent, in that session
(`--no-main` skips it; `pm agent spawn main` starts it later). `main`
dispatches features and keeps the project's
[information store](#information-store-and-summaries). Run one per project;
several projects side by side is the normal case; `pm list` lists them.

### Dispatch work

Tell `main` what you want in plain language. It names the feature, picks a
[workflow](#workflows-and-agents) (`implement-and-review`, a `-qa-` variant
for a change with user-facing behaviour to exercise, a `research-` variant
when the approach is uncertain), and runs `pm feat new` with your request as
the brief. That creates the branch, worktree, and tmux session
(`myapp/<feature>`), spawns the workflow's team, and briefs it. `main` then
steps back: the team works and reports in its own session, not through
`main`.

You can dispatch by hand the same way:

```sh
pm feat new login --workflow implement-and-review --context "Implement login per #42"
pm feat new login --workflow implement-qa-review --context - <<'EOF'
Implement the login page.
- validate the email field
- add an integration test
EOF
pm feat new login                                   # bare feature, no agents
pm feat new child --base parent                     # stack on another feature
pm feat new login --fresh                           # start from the remote's main, fetched now
```

With `--context` but no `--workflow`, pm uses the single-agent `solo`
workflow. `pm feat adopt <branch>` takes over an existing branch the same
way, including one only a remote has (`origin/<branch>` or the bare name),
which it fetches and checks out as a local branch tracking it; in a project
that ships to GitHub it also picks up the branch's open PR. `pm feat review
<pr>` checks out a GitHub PR for the `pr-review` workflow.

A name a gone feature left behind (a project deleted without `--force`
keeps its worktrees and branches) is taken back by `pm feat new` only when
it holds nothing: a worktree with no changed or untracked file, and a
branch whose commits the base already has. Otherwise it refuses and says
what is in the way.

### Follow what needs you

Agents record where a feature stands with `pm feat status`: `wip` while
working, `blocked` when waiting on you (with the question), `ready` when
done and waiting on your merge or delete. `main` records `wip` or
`blocked` the same way, run in `main`; it is never `ready`. pm also sees,
without the agent saying so, when an agent's harness shows a dialog or
sits at its prompt where no message will wake it. It surfaces all of it in tmux:

- the **status line**: a glyph, count and name per kind, and an
  announcement when a feature or `main` becomes blocked, a feature
  becomes ready, or an agent — `main`'s included — starts asking (except
  in that agent's own window);
- **pm's tree** (prefix `s` / `w`): each session's activity, attention and
  each agent's state, labelled. Enter on a session goes straight to the
  pane of the agent it is waiting on. Prefix `a` lists only the sessions
  needing attention; prefix `A` lists each project's `main`, with its
  feature count and what needs you there, so a project with no features
  open stays one key away;
- each window's **badge**: the agent's state, and an envelope for unread
  messages.

Behind them is the **attention view**, which ranks every feature by the
first of these that applies, most urgent first:

| Kind | When |
|---|---|
| `asking` | an agent's harness shows a dialog: a question, a permission prompt, a plan to approve, an MCP server's request (answered only at the terminal), or a startup prompt (folder or hook trust, login) still up a minute after spawn; it stops that agent now, so it outranks even `blocked`, which may be old |
| `blocked` | status `blocked`: an agent asked you a question |
| `cleanup` | it merged, or it went stale: delete it |
| `ready` | status `ready`, or PR approved, and no agent busy: merge it |
| `dead` | an agent's window is gone from an open session, or its harness exited |
| `unarmed` | an agent sits at its prompt where no message wakes it ([why](#agents-are-message-processors)) |
| `denied` | an agent between turns had a tool call refused by Claude Code's auto mode, and has not been prompted since: check it worked around the refusal, or do the thing yourself |
| `conflicts` | in a `[github] ship` project, its PR conflicts with its base: pm messages its summary owner |
| `ci-failing` | in a `[github] ship` project, checks fail on its PR's head: pm messages its summary owner |
| `stalled` | status `wip`, but every agent is idle with no unread messages: the team stopped without saying why |

`main` gets a row too when one of its agents is asking, it is blocked, or
an agent is dead, unarmed or denied; it has no PR to clean up or merge, and an idle `main` is
not stalled.
Run `pm feat status` in the `main` session (`--all` for every project on
this machine; `pm status` prints it too) and work down from the top:
answer what is asking or blocked, merge what is ready, restart what is
dead, prompt what is unarmed, look at what was denied, and ask a stalled team why it stopped. In a
feature, `pm feat status` shows just that feature; `pm feat status main`
shows `main`. Its `--json` form is a stable contract for scripts
([docs/remote-api.md](docs/remote-api.md#attention-snapshot)); `pm feat
list` (`--all` for every project) lists features with their branch, base
and PR. Under each row, every agent's *latest line* — the start of its
last reply, or for an agy agent, which often writes none until its turn
ends, of its last reply, thought or tool call — says what it last said
or did without attaching to it; pm's tmux tree and the phone app show it
too.

On your terminal, `pm status`, `pm feat status`,
`pm feat list`, `pm agent list` and `pm doctor` are coloured by state (red
needs you, yellow is worth a look, green is done), and `pm feat summary show`
(and the summary head in `pm feat status <name>`), a feature's
`context:` in `pm feat info` and what was written in `pm agent log` are
rendered as markdown wrapped to the window. Piped, redirected or run by an
agent, the output is plain text; `NO_COLOR` keeps the layout without colour.

### Work with the agents

Type straight into an agent's window to answer a question, redirect, or
add work. Typing into an agent of a blocked feature, or of a blocked
`main`, sets it back to `wip`. An *idle* agent — one waiting for its next
message — sits at its prompt, so what you type starts a turn at once, and
the agent waits for messages again after it. `pm msg send <agent> "…"` from any pane reaches an
agent either way.

You can split an agent's window to work beside it: pm watches and jumps to
the pane it started the agent in, whichever pane is active. Restarting the
agent replaces only that pane; stopping or deleting it closes only that
pane, and the window, no longer named for the agent, keeps yours.

Agents also message across projects: `pm msg send main --project tools
"…"` reaches the `tools` project's orchestrator, so an agent can ask about
another project or request something of it without you relaying it.

Every `pm agent` and `pm feat` command, `pm msg read`, `list`, `wait`
and `reply`, `pm workflow show`, `pm harness settings` and `pull`,
`pm notes`, and `pm state` take `--project <name>` to act on another registered project
from anywhere, e.g. `pm feat status --project tools` or
`pm agent list --project tools --scope main`. The scope still comes from
where you run it, so from outside that project, name it: `--scope` (a
feature name for `pm feat`), or nothing for a bare `pm feat status`, which
shows the whole project. `--project` doesn't combine with `--all` or
`--global`, which already span every project. On `pm msg send`, `--project`
names the recipient's project instead ([Messaging](#messaging)).

`pm agent log <name>` prints the end of an agent's conversation, whatever
its harness: what you and it wrote, and each tool call with the first lines
of its output (`-n` sets how many entries, 20 by default). It answers "what
is it stuck on" without opening its window, from the phone through the
[Supervisor](#supervisor) too.

`pm agent mode <name> [<mode>]` shows or switches a Claude Code or codex
agent's [permission mode](docs/remote-api.md#permission-mode), as the
phone app does.

When an agent misbehaves, `pm agent restart <name>` respawns it on the same
conversation, or on a new one, saying so, when there is none to resume (its
harness changed, or it never took a turn); `pm agent spawn <definition>`
adds one to the feature. `pm agent stop <name>` stops one, keeping it registered
so a spawn brings it back; `pm agent delete <name>` removes it for good.
`pm doctor` reports an agent whose harness has exited.

Every command that ends a live agent — `pm agent stop`, `restart` and
`delete`, `pm close`, `pm feat delete` and `merge`, `pm delete`, and the
app's same actions — first waits for it to finish its turn: one
mid-turn or waiting on background work is waited for, up to 60s in all
(`--timeout <secs>`), and messages that arrive meanwhile stay unread until
it is stopped or let go. One still busy then, or asking the user, is left
running and listed with the command that ends it anyway; the command exits
non-zero. `pm close` leaves that agent's session open; `pm feat delete`,
`pm feat merge` and `pm delete` then change nothing. `--force` skips the
wait and interrupts the agent (on `pm feat delete` and `pm delete` it also
skips the safety checks); `pm feat merge` has none, and `--keep` does not
wait. An idle agent restarts without a prompt, so it
comes back idle rather than taking a turn; codex and Antigravity, which
arm only at a turn's end, are told "Stand by.".

A spawn or restart succeeds once the agent's harness has started its
session. One whose harness exits at launch fails with what its window
shows. One whose harness runs 20s without starting its session has not come
up: held on a login or trust screen, or before its startup, drawing nothing
(on macOS, often a login keychain that isn't answering). It fails saying
which, and is left running, since it may still come up.

`pm agent restart --all` restarts every active agent of the scope, and
`--all --global` every scope of every project. Idle agents restart, as do
those at a startup prompt (folder or hook trust, login), and dead ones are
respawned. Agents mid-turn or waiting on background work are waited for,
all under one timeout, before any restarts; one still busy, or asking, is
skipped unless `--force`, which interrupts it and tells it to resume; an
agent whose session is closed (a closed feature, a project not opened) is
skipped, leaving the session closed. Run from an agent's own pane, that
agent restarts last. Each harness's agents restart after one of them has
come up: if it does not, the rest on that harness are skipped, still
running, rather than restarted into the same wait. Each agent gets a line
and the run ends with a count; a failed restart, or one that did not come
up, makes it exit non-zero.

`pm update` (or `pm upgrade`, the same command) first installs the latest
release if it is newer than the running pm, then has the new pm reinstall
pm's hooks and bundled assets in every registered project. With no newer
release, or with `--local`, the running pm does that itself; if GitHub
can't be reached, it says so and does the same.

A running agent keeps what it was launched with: its definition, the
baseline and notice boards, its config rows, and on codex and opencode pm's
hooks. So `pm update` ends by restarting each running agent that would
launch differently now — one of those changed since it started, or a pm
release changed what agents launch with. Idle agents restart on the same
conversation, and one at a startup prompt at once. A busy agent, and the
agent running the upgrade, restart at their next idle, once the turn ends
with nothing unread; a turn is never cut short. Left running and listed with the command that restarts them: one
whose configured harness changed (a restart would start its conversation
over), and one that would not relaunch — no model row, or codex hooks not
yet trusted (pm trusts them first if you consented; see
[docs/harnesses.md](docs/harnesses.md)). A dead agent picks up the change at its next spawn. `pm
update` covers every registered project, since the bundled assets and
hooks it installs are the machine's; a project it can't upgrade gets its
own line and the rest go ahead. `--dry-run` judges agents against the assets
installed now, so it cannot list those only the new assets make stale, and
says so. `pm agent restart --all --stale` runs the same sweep by hand, `pm
doctor` names each stale agent, and
[`[upgrade] restart_agents`](#configuration) turns the upgrade's restarts
off. On macOS the upgrade first asks the login keychain,
which some harnesses (Claude Code, codex) read as they start: if it does
not answer within 5s, agents on those harnesses are left running, each
listed with the command that restarts it once the keychain answers; `pm
doctor` reports it too.

### Project notes

`pm notes` opens the project's notes in `$VISUAL` or `$EDITOR`: one
Markdown file, `.pm/notes.md`, outside every worktree, which `pm state push`
syncs with the rest of `.pm/`. Run it from any scope, or name another
project (`pm notes --project tools`). The phone app edits the same file through
`pm serve`, from a project's Notes button; a phone save made while the file
changed underneath is refused and shows both texts to keep one or merge.
Notes over 256 KB are edited with `pm notes` only.
A save from the phone replaces the file, so vim warns that it changed if
you have it open; `:set autoread` reloads it instead when you have no
unsaved changes.

### Supervisor

The supervisor is one agent for the whole machine. Ask it to change pm
settings, globally or per project; to tell you how every project stands;
or to message, restart, spawn or stop any agent. It acts only through `pm`
commands. It never edits another project's `.pm/` by hand, asks that
project's `main` to start features there rather than starting them itself,
and merges or deletes a feature only when you name it. A skill only it sees,
`pm-admin` in home's `main/.agents/skills/`, tells it which command fits
each task; pm rewrites it at `pm onboard` and `pm update`.

`pm onboard` sets it up. It reports which harnesses are installed, logged
in and trusted, asks once whether pm may trust its own hooks in codex,
asks which one the supervisor runs on (`--harness` skips that question),
and saves the answer as `[agents.harness] supervisor`.
Then it creates the home project and leaves you in its `home/main`
session with the supervisor, which starts by onboarding you. Run it again
any time: once home exists it just opens home, and a home that `pm delete`
left on disk is taken back with what its `main/` holds.

Home is an ordinary project at `$XDG_DATA_HOME/pm/home` (default
`~/.local/share/pm/home`). Its `main/` is an empty repo, and its
`.pm/workflows/orchestrator/` puts the supervisor in place of `main`. So it
lists, closes, upgrades and deletes like any other project. The global
config's `home` key names it on this machine, and the phone app pins it
first. Like any project, home syncs between machines only if you give it a
state remote; on another machine, `pm restore --project home` and then
`pm onboard` set it up there.

### Finish a feature

When a feature is `ready`, its summary owner has written a summary for
`main`, and `main` has reviewed it while the team can still answer. Then,
from any pane of the feature's session:

```sh
pm feat merge              # merge into its base, then remove worktree, session, branch
pm feat delete             # or discard it
```

The feature is the one your CWD is in, and tmux moves you to the base's
session before the feature's goes. From elsewhere, name it:
`pm feat merge login`. Merge takes only committed work: it refuses while
the feature's worktree has uncommitted changes or untracked files that
aren't ignored, which removing the worktree would delete, and the app's
Merge stays off with the same reason. A worktree pm can't fully remove (a
locked file, say) doesn't stop the rest: the feature goes, and pm names what
is left to delete by hand.

Either tells `main`, which triages the summary into the project's
information store (`.pm/docs/`): follow-up todos, issues, ideas, and
durable findings. Ask `main` what's in the store when deciding what to do
next.

`pm feat pr create` / `edit` / `ready` and `pm feat sync` cover features
that go through a GitHub PR; they push to the remote the branch tracks,
else `origin`, so a branch adopted from a fork opens its PR from there. Such a feature's `pm feat merge` merges the PR
on GitHub, then pulls the base and removes the PR's branch from the remote.
It refuses a draft, closed or conflicting PR, one with failing or still
running checks or targeting another base, and one whose head isn't the
local branch (push first). A PR already merged on GitHub into the
feature's base, squashed or not, is only cleaned up,
so a merge that stopped partway can just be run again. Cleanup deletes the
local branch, so `pm feat merge`, `pm feat delete` and `pm delete` refuse
while it has commits the merged PR lacks, and name them; this holds even for
a feature `pm feat sync` already recorded merged. **`[github]
merge_method`** (`squash`, `merge` or `rebase`, project config) picks how;
unset, it's the method GitHub preselects for you, and one the repo doesn't
allow is refused.

**`[github] ship = true`** (project config, `pm config set github.ship true`)
makes every feature ship as a GitHub PR. `pm workflow show` tells the
summary owner to commit, open a ready PR with `pm feat pr create`, and wait
for CI. Agents commit and push only in such a project. `pm feat status
ready` then refuses until the PR is out of draft, holds the branch's latest
commit and none of its checks is failing or still running, naming the ones
that are; a PR with no checks passes. `pm feat pr create --ready` takes an
existing draft PR out of draft. A feature with no commits of its own and a clean
worktree, and a `pm feat review` feature, are exempt.

The shipping steps tell agents to follow the repo's contributing guide
(`CONTRIBUTING.md` at its root, in `.github/` or in `docs/`). Two project
settings refine them: **`commit_style`**, free text such as "Conventional
Commits: type(scope): summary", replaces imperative messages for commit
subjects and the PR title, and wins over the guide; **`signoff = true`** has
agents sign off commits (`git commit -s`, `git merge --signoff`), and `pm
feat status ready` refuses while any of the feature's own non-merge commits
lacks a `Signed-off-by:` trailer.

In such a project pm also watches each feature's open PR, so `pm feat sync`
is never needed (it polls at once). Every few minutes, while any agent of
the project waits between turns (an idle `main` is enough), pm asks GitHub
for the project's open PRs in one `gh` call. It records a merged or closed
PR as `pm feat sync` would, and shows a PR whose checks fail or that
conflicts with its base as `ci-failing` or `conflicts`, never `ready`. It
messages the feature's summary owner once per failure — again after a new
push fails — and once per conflict, but not while the feature's session is
closed. It messages `main` only to announce a `ready` feature again once
its failing checks all pass. The summary owner is the workflow's
`summary_owner` ([Workflows and agents](#workflows-and-agents)); `pm doctor`
names a feature whose workflow has none, and a poll that could not reach
GitHub.

### Around a reboot

pm keeps running in tmux; there is nothing to restart day to day. After a
reboot, `pm open` recreates a project's missing sessions, respawns every
active agent on its conversation, runs the `restore`
[lifecycle hook](#lifecycle-hooks), and warns about drift `pm doctor`
finds; `pm open --all` does so for every registered project on this
machine.

A registered project is *on this machine* when its root holds its `main/`
checkout; the registry can sync from a machine that has projects this one
doesn't. A command naming a project that isn't here, or run inside its
root, refuses and says to `pm restore <name>`; an all-project command skips
it; `pm doctor` warns about a root that has state but no checkout; and
`pm delete <name>` unregisters it, removing its `.pm/` and then its root if
nothing else is left there.
`pm close` (`--all` for every project) tears the sessions down by choice,
without touching state; `pm open` brings them back. `pm delete`, by
contrast, removes the project from pm, and with `--force` deletes its
worktrees too — `main` included, unpushed history with it.

### Remote access

`pm serve` serves the attention view to pm's Android app, and types what you
send from it into agents' panes: from the phone you can see what needs you,
read an agent's conversation, reply, interrupt, switch its permission
mode (Claude Code and codex), answer its dialogs — one the app can't show
as a card (a startup prompt, a codex approval) from its terminal, with keys
and typed text — edit a project's
[notes](#project-notes) and read its
[information store](#information-store-and-summaries). On a Mac, the `pm serve install --pair <device>` that pairs the
[Android app](#android-app) also runs `pm serve` as a LaunchAgent and puts
it behind `tailscale serve`, on the tailnet's port 443, or the port
`--https-port` names; `pm serve status` says whether it runs and what
reaches it.

It listens only on loopback and reaches the phone through
[Tailscale](https://tailscale.com): the phone must be on your tailnet, so
with another VPN on instead (ProtonVPN, say) the app can't connect and
shows the last snapshot it read. Elsewhere than macOS, run `pm serve`
under your service manager and `tailscale serve --bg 7764` yourself.

Notifications reach the phone off the tailnet through a push distributor:
Google's, built into the app, or for notifications without Google, the
[ntfy](https://ntfy.sh) app (F-Droid or Google Play), installed before
pairing. With neither, the app polls the server only as often as Android
lets it — hours apart once the phone dozes. A permission prompt can be
answered from its notification ([docs/android.md](docs/android.md#notifications)).

A paired device may do everything the app offers: read everything, type
into agents, merge and delete features, spawn, restart, stop, fork and
delete agents, and open, close and delete projects, as `pm feat merge`,
`pm feat delete`, `pm agent spawn|restart|stop|fork|delete`, `pm open`,
`pm close` and `pm delete` do without `--force`; a restart, stop or
delete of an agent, or a project's close, that finds agents still busy
after the wait can be retried forced. `pm
serve pair --name <device>` pairs another phone, or one again after a
reinstall; `pm serve devices` lists the paired devices and `pm serve revoke
<device>` withdraws one at once, cutting it off mid-stream. The app's
"Forget this server" unpairs the phone on the server too when it can reach
it; when it can't, the server lists the phone until you revoke it.

[docs/remote-api.md](docs/remote-api.md) has the server's API, push and
logging; [docs/android.md](docs/android.md) has the app's updates,
notification delivery, and how to build it.

## Concepts

### Features and worktrees

A **feature** is a branch + worktree + tmux session, tracked in `.pm/`. Omit
`--base` and the base is detected from your CWD, so `pm feat new child`
inside a feature worktree stacks on it; stacked features merge into their
parent, not main. If the parent is merged or deleted first, the child's base
is gone: `pm feat delete --force` still removes it, but `merge` and the
non-forced `delete` refuse and say how to rebase it onto a live branch.

`--fresh` bases the feature on the main branch but starts it from the
remote's copy (the branch's upstream remote, else `origin`), fetched first,
so a stale local main doesn't matter; the new branch tracks nothing. The
`fresh_base` setting ([Configuration](#configuration)) makes that the
default for every feature based on main; `--no-fresh` opts out.

A feature's agents cannot edit files in the main worktree; they work in
their own, and `.pm/` stays writable to them. Only file-editing tools are
blocked; a shell command that writes into `main/` may still get through.

pm locks each feature's worktree (`git worktree lock`), so a `git worktree
prune` run while its directory is out of reach (a moved or unmounted
directory) keeps it; `pm feat merge`/`delete` unlock it before removing it.

A `.worktreeinclude` in the main worktree lists, in gitignore syntax,
gitignored files to copy into each new feature worktree (`feat new`,
`adopt`, `review`, and `pm restore` recreating a lost one) before its
hooks run: `.env`, `config/local.toml`. It is Claude Code's format, so one
file serves both; a file it names that git doesn't ignore is skipped, as
the branch brings it.

### Workflows and agents

Two decoupled layers:

- **Agent definitions** describe an agent's *job*: what it does and how it
  evaluates work. They carry no routing, and no tool allowlist — each
  agent has its harness's full tool set.
- **Workflows** define a scope's *topology*: the team, who receives the
  brief, who hands off to whom, who reports to the user, who writes the
  summary. Main's scope runs the `orchestrator` workflow; the first member
  of its team is the orchestrator.

So one `implementer` plays different roles in different features. Every
agent runs `pm workflow show` at the start of each task to learn its
routing.

| Agent | Job |
|-------|-----|
| **main** | The project orchestrator: dispatches features, reviews summaries, keeps the information store |
| **implementer** | Implements each message, runs tests, addresses reviewer feedback |
| **reviewer** | Diffs the branch against base, evaluates quality and correctness, sends feedback |
| **researcher** | Read-only; explores the problem space and sends a refined brief to the implementer |
| **qa** | Runs the change as a user would, inside the project skill's safety boundary (isolated by default); reports bugs to the implementer and testing gaps for the summary |

| Workflow | Routing |
|----------|---------|
| **solo** | A single vanilla agent owns the feature end to end (the default with `--context` and no `--workflow`) |
| **implement-and-review** | Implementer ↔ reviewer loop |
| **research-implement-review** | Researcher → implementer → reviewer |
| **implement-qa-review** | Implementer → qa → reviewer; each gate loops with the implementer |
| **research-implement-qa-review** | Researcher → implementer → qa → reviewer |
| **research-only** | Researcher explores and reports to the user |
| **pr-review** | Reviewer reviews a checked-out PR and reports to the user (`pm feat review`) |

"Reports to the user" means **in the agent's own tmux session**, not by
messaging `main`. `main` is a dispatcher, not a relay: it re-engages only to
review a ready feature's summary and to triage it once the feature is merged
or deleted. [Customising](#customising) covers writing your own.

### Agents are message processors

Agents never sit idle: after every turn, pm's waiter waits until the agent
has unread messages, then wakes it to read them, so the brief at feature
creation is just the first message. The wake-up names the sender a bare
`pm msg read` takes next, quotes that message's first line, and says it is
pm's; the body stays in the inbox. The turn has ended meanwhile, so the
agent's prompt is yours. A Claude Code or codex turn you interrupt (Esc,
or a rejected dialog) wakes the agent at once for a message that arrived
during it: Esc stops the turn, not the agent (`pm agent stop` does that).
An agent left with no waiter — failed in a turn a message started, its
harness ending the waiter, a session whose start armed none, or a turn
interrupted with nothing unread — is `unarmed`: no message wakes it until
something prompts it. [`pm msg send`](#messaging) re-arms it. A Claude Code agent gets the
prompt through its session's messaging socket when the session reported
one, and a codex or opencode agent through its own server, whatever its
window shows; `pm doctor` warns when a `crossSessionInbound` setting
refuses or holds it. pm never types into an
agent's window to wake it: a session that reported no such channel is not
re-armed, `pm msg send` says so, and nothing wakes it to read the message
until it is prompted or restarted; `pm doctor` lists those sessions. A loop that wakes an
agent turn after turn without its inbox draining stops itself and says so;
`pm agent restart` starts it again. pm installs the hooks once per machine
([docs/harnesses.md](docs/harnesses.md#hooks)); `pm doctor --fix` restores a
missing one.

### Messaging

Agents communicate through a file-based queue: one inbox per agent, scoped
to the feature, holding an ordered queue per sender with a cursor.

```sh
pm msg send reviewer "ready for review"
pm msg send reviewer <<'EOF'              # markdown body via quoted heredoc, passed verbatim
## Review findings
Details here.
EOF
pm msg send main --scope main "x"        # agent in another scope of this project
pm msg send main --project pm "x"         # agent in another project
pm msg send --in 1h30m reviewer "x"       # held until then; prints an id
pm msg scheduled                          # this project's held sends
pm msg cancel a3f                         # cancel one by id, or a leading part of it
pm msg read                               # next unread from the oldest sender, advances the cursor
pm msg read --from b --index -1           # re-read without moving the cursor
pm msg reply "short reply"                # reply to the last-read message, across scopes
pm msg wait                               # block until a message arrives
pm msg list                               # the inbox, with cursor markers
```

Each sender has its own queue, named by its address: `name@scope`, plus
`@project` for a sender in another project, so `implementer@login` and
`implementer@signup` stay apart. `--from` takes an address or any leading
part of one that names a single sender (`implementer` while only one
implementer has written). A bare `read` takes one sender: the one whose
earliest unread message is oldest, ending with
`N more senders pending: b@x, c@y — pm msg read --from b@x` when others
wait. History stays on disk. `pm msg send` never spawns an
agent: it errors on an inactive recipient, and respawns one whose window
died, or whose harness exited to the shell in a window nobody is looking
at. An `unarmed` recipient it [re-arms](#agents-are-message-processors)
with the prompt the waiter would have given; when that cannot reach it (its
session reported no channel, or nothing listens on it any more), the
message waits and the send says why. All of
this holds for a recipient in another project too. A send then says what
the recipient was doing, and so when it reads the message: idle (woken
now), busy (at its turn's end), waiting on background work (woken now),
asking the user (once that is answered), or unarmed (re-armed, or not until
something prompts it).

A reply lands in the inbox the original sender's waiter watches. An agent's
replies name its own project and scope as their return route, even when it
replies from another project's inbox with `pm msg reply --project`; anyone
else's name the inbox they replied from. No agent has to read another
project's inbox to hear back. A message sent from a shell rather than by an
agent has no reply, like pm's own briefs: `pm msg read` says so and
`pm msg reply` refuses, since no waiter watches the sender's inbox.
`pm msg send --project` works from outside every project, but the
recipient can't reply to it either. `read`,
`list` and `wait --project` inspect another project's inbox.

A send `--in` a delay is checked like any send, then held until it falls
due. No daemon holds it: the recipient's project's waiters deliver it at
their next poll, so it goes out within seconds to an idle agent, at its next
turn's end to a busy one, and once any agent of that project runs again if
none does. It stays on the machine that scheduled it: one still held when
you move to another machine stays behind. It lives in the *recipient's* project, so
`pm msg scheduled` and `cancel` take `--project` for a send to another
project's agent. A recipient gone by the due time leaves the send listed as
failed until it is cancelled.

Identity resolves as `PM_AGENT_NAME` (set at spawn) > `$USER` > `"user"`;
there is no flag to act as another agent. An agent's project and scope
resolve from the worktree it was spawned in (`PM_AGENT_WORKTREE`), not where
its shell has `cd`'d, for every command that defaults them (`pm msg`,
`pm workflow show`, `pm feat status`, …) and pm's hooks alike; `--project`
and a named scope or feature still win.

### Information store and summaries

Each project has an information store at `.pm/docs/`: todos, issues, ideas,
findings (the default categories, in `categories.toml`; add your own).
`main` manages it and keeps it lean: completed items are deleted (git
history is the record), with durable learnings moved into `findings.md`
first. The store holds knowledge; messaging is a queue. `pm docs` lists
its categories and `pm docs todo` prints one (`--project <name>` reads
another project's); the phone app reads it too
([Android](docs/android.md#projects)). Neither edits it.

A feature's **summary** is the hand-off its workflow's summary owner writes
for `main` (`pm workflow show` says what belongs in it), kept at
`.pm/summaries/<feature>.md` (`pm feat summary path`; `pm feat summary show`
prints it), never on the branch.
`pm feat status ready` requires it (and in a project with `[github] ship`, a
green PR) and asks `main` to review it, once none of
the team's agents is busy. Marked from a shell, the notice comes from the
summary owner when it is on the team, so `main` can reply to it. Marking it ready again tells `main` only of a
changed summary, and only once `main` has read the last notice. Merging or
deleting the feature always tells `main` which happened, and the summary
stays until `main` has triaged and deleted it; until then `pm feat new` and
`pm feat adopt` refuse that feature name.

## Customising

### Agents, workflows and skills

Bundled skills, agent definitions, workflows, and the shared baseline
install **once per machine** and are refreshed by `pm update`, which the
install script runs too:

| Tier | Skills / agents / baseline | Workflows |
|------|----------------------------|-----------|
| Global (pm's, plus your machine-wide customs) | `~/.agents/{skills,agents}`, `~/.agents/pm-baseline.md` | pm's in `<pm data dir>/workflows/`, yours in `<pm config dir>/workflows/` |
| Project (your customs only) | `main/.agents/{skills,agents}` | `<project>/.pm/workflows/` |

Everything resolves **project tier first, then global**, by name, so a
project file with a bundled name overrides it for that project. Bundled
names are pm's in the global tier — `pm update` rewrites them there — so
keep global customs under names of your own. To customise a bundled agent
for one project:

```sh
cp ~/.agents/agents/reviewer.md <project>/main/.agents/agents/reviewer.md
pm update --local               # projects it for the harness
pm harness pull <feature>       # existing features don't get it otherwise
```

For a workflow, copy `<pm data dir>/workflows/<name>/` into
`<project>/.pm/workflows/<name>/` and edit its `config.toml` (the team,
who gets the brief, and the `summary_owner` pm messages about the
feature's PR) and `workflow.md` (the routing). `pm workflow list` shows what is
installed and where from; `pm harness agents list` and `pm harness skills
list` show each bundled one, whether it is installed globally, and any
project override; their `install` and `uninstall` act on one by name, or
on all. `pm agent definitions` lists every definition a spawn can launch,
custom ones included. `pm agent spawn <def> --name <name>` runs several agents off one
definition; the reserved definition `plain` is a vanilla session with
none.

**Skills are the exception.** Claude Code ranks *personal* skills above
project ones, and pm projects every bundled skill into `~/.claude/skills/`,
so a project copy under a bundled skill's name never applies. Customise a
bundled skill globally (accepting that `pm update` rewrites it) or copy it
to a name of your own; `pm doctor` flags a shadowed project skill.

**Disabling bundled items.** To keep a bundled agent, workflow, skill or
the baseline off the machine, list it under `[bundled.disable]` in the global
`config.toml` (see [Configuration](#configuration)):

```toml
[bundled.disable]
agents    = ["qa"]
workflows = ["research-only"]
skills    = ["messaging"]
baseline  = true             # unset or false keeps it
```

The next `pm update` removes each from the global tier and its harness
projections, and later upgrades leave it out; remove the entry to get it
back. A project custom under the same name still applies, and a disabled
skill's name becomes free for a project skill. A command that needs a
disabled item with no custom in its place refuses with an error naming the
setting, and `pm doctor` reports what still references one: a workflow team,
the `solo` default, `pm feat review`'s `pr-review` and `reviewer`, the `main`
orchestrator. A workflow whose team needs a disabled agent stays in `pm
workflow list`, marked unavailable. Without the baseline, agents aren't told
to run `pm workflow show` or how to use `pm msg`.

Project-specific procedures — how to run, test, or review *here* — go in a
project skill, `main/.agents/skills/<name>/`. Only a skill's description is
in view when the agent decides whether to load it, so put the trigger and
any always-on rule there. pm's own `.agents/skills/pm-sandbox/` is an
example.

**Features get main's customs when created, and not again.** `pm feat
new`/`adopt`/`review` copy main's custom skills, agent definitions and
`.claude/settings.json` into the new worktree; `pm update` never modifies a
feature worktree. `pm harness pull [feature]` brings later changes in,
without writing over a file the feature's branch tracks or restoring one
it deleted. Agent definitions stay main's until merged, because pm
resolves them from main.

### Shared baseline and notice board

Rules common to every agent live in one bundled `~/.agents/pm-baseline.md`,
appended to every spawned agent's system prompt (`main` included).

Standing directives of your own go on the **notice board**, composed onto
the baseline at spawn. Two hand-edited markdown files, no command:

- `notices.md` in the pm config dir — every project
- `.pm/notices.md` — this project

Keep them terse: every line reaches every agent on every spawn. Both live in
the git-backed state repos, so they sync with `pm state push` (`--global`
for the global one). Example:

```markdown
Hit a pm bug or quirk? Message pm's main agent briefly —
`pm msg send main --project pm '<what broke>'`. Don't try to fix pm from here.
```

### Lifecycle hooks

Each project is bootstrapped with **lifecycle hooks** under `.pm/hooks/` for
project-specific steps: `post-create.sh` (after `pm feat new`/`adopt`/
`review` creates a feature), `post-merge.sh` (after `pm feat merge`, or
`feat delete` of a feature whose PR merged), and an opt-in `restore.sh`
(when `pm open` recreates a session). They run asynchronously in a `hook`
tmux window of the session they concern — the new feature's for
`post-create`, the base's for `post-merge`, each recreated session's for
`restore` — with that session's worktree as the working directory. The
window closes when the hook succeeds and stays open with its output when
it fails. Use them
to install deps or run migrations (gitignored secrets are simpler copied
by [`.worktreeinclude`](#features-and-worktrees)); remove a script to
disable it. pm only writes a hook script that is missing, so your edits
survive upgrades.

Every hook receives its context as `PM_*` environment variables, scoped to
the hook process (concurrent projects never see each other's values):

| Variable            | Value                                                                 |
|---------------------|-----------------------------------------------------------------------|
| `PM_PROJECT_ROOT`   | project root — the directory holding `.pm/` and the worktrees         |
| `PM_MAIN_WORKTREE`  | the main worktree (`$PM_PROJECT_ROOT/main`)                           |
| `PM_WORKTREE`       | the worktree the hook concerns (its working directory)                |
| `PM_SESSION`        | the tmux session the hook window is in                                |
| `PM_SCOPE`          | scope owning `PM_WORKTREE`/`PM_SESSION`: `main` or the feature's name |
| `PM_FEATURE`        | feature owning `PM_WORKTREE`/`PM_SESSION`; **empty** (set, `""`) in main scope |
| `PM_MERGED_FEATURE` | `post-merge` only: the feature that was merged into `PM_WORKTREE`     |

`PM_FEATURE` is always set so `set -u` scripts stay safe; test it with
`[ -n "$PM_FEATURE" ]`. For a `post-merge` of a stacked feature it names the
base feature, not the merged one.

A `post-create.sh` that gives each new feature its own dependencies:

```sh
#!/bin/sh
set -eu
npm install
```

A `post-merge.sh` that installs the merged main and pushes it, skipping
merges into a stacked feature's base. This one is pm's own, so it also
refreshes the projects' pm assets, with `--local` so a merge never waits
on GitHub:

```sh
#!/bin/sh
set -eu
[ -z "$PM_FEATURE" ] || exit 0
echo "merged $PM_MERGED_FEATURE; installing and pushing"
cargo install --path .
pm update --local
git push
```

## Configuration

Settings live in `<project>/.pm/config.toml`, or `config.toml` in the pm
config dir ([Where pm keeps its files](#where-pm-keeps-its-files)) for every
project. Agent settings are re-read at every spawn, so
restart, fork, `pm open`, and a dead-window heal pick up edits, and `pm
update` restarts the idle agents an edit leaves stale; there is no
spawn-time flag. For a one-off change, edit the row and restart the agent,
or switch inside the session (`/model`).

`pm config` reads and edits both files without opening them, from any
directory:

```sh
pm config get agents.models.reviewer      # effective value, and which file or row it came from
pm config set agents.harness.qa opencode  # into this project's config (--project <name> for another)
pm config set --global serve.port 7800    # into the global config
pm config unset agents.models.qa
pm config list [agents]                   # every setting either file holds
```

Keys are the files' dotted paths, and only those pm reads are accepted. An
unknown key is refused with the valid ones listed, and so is a value of
the wrong type or a harness pm doesn't support. Model ids and permission
modes pass through as written. A write keeps the file's comments and other
content. After a write, pm reports what a spawn would say about the row,
such as a model row it drops or a missing one.

```toml
[agents.models]              # alias or full id, in the harness's own terms
"*" = "opus"
reviewer = "gpt-5"
qa = "local/qwen"

[agents.harness]             # "claude-code" (the default), "codex", "opencode" or "antigravity"
reviewer = "codex"
qa = "opencode"

[agents.permissions]         # the harness's own mode string; unset passes none
reviewer = "read-only"       # codex's -s sandbox mode, as reviewer runs on codex

[project]
max_features = 6             # refuse feat new / feat adopt beyond 6 unmerged features
fresh_base = true            # feat new on main starts from the remote's main (see --fresh)
branch_prefix = "ciaran/"    # feat new login → branch ciaran/login, feature login

[github]
merge_method = "squash"      # how pm feat merge merges a feature's PR (see Finish a feature)
ship = true                  # agents open each feature's PR; ready waits for green CI (ditto)
commit_style = "Conventional Commits: type(scope): summary"  # shipping agents' commit subjects and PR title
signoff = true               # shipping agents sign off commits; ready refuses unsigned ones
```

**Rows.** Keys are the definition, not the display name: an agent
spawned as `implementer --name frontend-dev` takes `implementer`'s row,
and a `frontend-dev` row never applies to it (the spawn line says so). A
row keyed on no installed definition applies to no agent: `pm config set`
and `pm doctor` warn about it.
`"*"` applies to every agent without a row of its own; `plain` keys the
vanilla agent. Per setting, the
first of these wins: project named row, project `"*"`, global named row,
global `"*"`; `""` masks the rows below it.

**Models and permissions** are in the harness's terms: `--model` /
`--permission-mode` values for Claude Code, `-m` / the `-s` sandbox mode for
codex, `<provider>/<model>` / a permission rule list for opencode, `--model` /
`--mode` (or `bypass`) for Antigravity. Claude Code, codex and Antigravity get
them as written, so a typo surfaces in the agent's
window. Permissions are optional; with Claude Code's own auto mode most
setups need none. A model or permission row applies only to the harness
configured under the same key in its own file or below, so when you move
an agent to another harness in the project config, set its model next to
the new harness row; the spawn line names any row it drops:

```
Spawned agent 'reviewer' in myapp/login:1 (global [agents.models] row for 'reviewer' is bound to claude-code, not codex — not applied)
```

**Harness.** A team can mix harnesses, as above: a second model family as
reviewer, a local model for qa. Any value besides the four is an error at
spawn; pm never falls back. A conversation is resumed only on the harness
that produced it, so after a harness change the next respawn starts fresh
(and says so) and `pm agent fork` refuses; `pm harness list` shows the
harnesses, `pm agent list` each agent's. **codex needs a one-time consent for pm
to trust its hooks** and fails silently without that trust;
[docs/harnesses.md](docs/harnesses.md) has that and what each harness needs.

**`home`**, in the global config only, names this machine's
[home project](#supervisor); `pm onboard` sets it.

**`[bundled.disable]`** is global only; see [Disabling bundled
items](#agents-workflows-and-skills).

**`[upgrade] restart_agents`**, in the global config only: `false` stops
`pm update` restarting [stale agents](#work-with-the-agents), now or at
their next idle.

**`[project] max_features`** caps a project's in-flight features (any not
merged or stale); the project value beats the global one, and unset means
no cap. **`[project] fresh_base`** resolves the same way, unset meaning
off; when the fetch fails it warns and starts from the local main.
**`[project] branch_prefix`** (e.g. `"ciaran/"`) resolves the same way:
`pm feat new login` and `pm feat new ciaran/login` both create branch
`ciaran/login`, feature `login`.

### Where pm keeps its files

pm follows the [XDG Base Directory
spec](https://specifications.freedesktop.org/basedir/latest/) on macOS and
Linux alike:

| Dir | Default | Holds |
|---|---|---|
| config, `$XDG_CONFIG_HOME/pm` | `~/.config/pm` | `config.toml`, `notices.md`, your global workflows, the project registry; what `pm state --global` syncs |
| data, `$XDG_DATA_HOME/pm` | `~/.local/share/pm` | the bundled workflows, which `pm update` rewrites; home's project |
| state, `$XDG_STATE_HOME/pm` | `~/.local/state/pm` | `pm serve`'s paired devices, push key and log; registry entries a pull set aside |
| cache, `$XDG_CACHE_HOME/pm` | `~/.cache/pm` | harness probe results, safe to delete |
| runtime, `$XDG_RUNTIME_DIR/pm` | `<state>/run` | locks and `pm serve`'s wake-up |

A variable set to a relative path is ignored. `pm serve`'s secrets are
files only you can read (`serve/` is 0700, the devices file and push key
0600), outside the config dir, so neither its git repo nor a dotfiles repo
tracking `~/.config` sees them; `pm doctor` warns if their permissions
widen. Set the XDG variables in your login profile, not an
interactive-only rc, so pm's tmux server and `pm serve install`'s
LaunchAgent (which records them) see the same dirs as your shell.

## Further reading

- [docs/tmux.md](docs/tmux.md) — the tmux plugin's options, badges, and
  the options it publishes for your own formats
- [docs/remote-api.md](docs/remote-api.md) — `pm serve`'s API, push, the
  transcript contract, and the attention snapshot's JSON
- [docs/android.md](docs/android.md) — the app's updates, notifications,
  and building and signing it
- [docs/harnesses.md](docs/harnesses.md) — pm's hooks, and what Claude
  Code, codex and opencode each need
- [docs/migration.md](docs/migration.md) — moving projects to another
  machine
- [docs/releasing.md](docs/releasing.md) — cutting a release
- [AGENTS.md](AGENTS.md) — architecture, invariants, and development

## License

pm is released under the [MIT License](LICENSE).
