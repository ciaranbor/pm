# Remote API and attention snapshot

The contracts behind `pm serve` and `pm feat status --json`: what the phone
app and your own tools can rely on. The README's
[Remote access](../README.md#remote-access) covers setting it up.

## The server

`pm serve` listens on `127.0.0.1` only (port 7764 by default, `[serve] port`
otherwise); `tailscale serve` puts it on your tailnet. `pm serve install`
runs it as a LaunchAgent, which starts it at login, restarts it, and follows
upgrades: `pm update` rewrites an outdated plist, keeping what install
chose. Install runs `tailscale serve --bg --https=<https port> <port>` itself
(`--no-tailscale` not to) when the tailnet has MagicDNS and HTTPS
certificates on and nothing serves that HTTPS port here; otherwise it
changes nothing and says what to do, as `pm doctor` does while a device is
paired. The HTTPS port is 443 unless `--https-port` saved another as
`[serve] https_port` — saved unless that port is taken or `tailscale serve`
fails on it, so the setting names where pm is; the pairing URL carries it
(`https://<name>:8443`).
Once pm is served on it, install turns off pm's own entry — a lone proxy at
`/` to pm's port — on any other HTTPS port, and names the paired devices,
which still use the old address until paired again; an entry pm didn't
make is never touched. Running it again repairs an install;
`pm serve uninstall` removes it and leaves `tailscale serve` as it is.

Nothing on the phone is urgent, so the server reads pm's state once a
minute, and every few seconds only while the app is open. A change pm
makes itself reaches it within a few seconds. Once its binary is replaced
(an upgrade, or a post-merge hook that installs pm) it re-executes itself,
after the requests it is answering finish; event streams are cut, and the
app reconnects.

Every request needs a paired device's bearer token, local ones included —
through `tailscale serve` every request arrives on loopback. `pair` prints
the token once, beside the QR code. Revoking a device refuses its next
request and ends its event streams at once; a request already being
answered, such as a merge, runs to its end. pm does not rely on Tailscale's
identity headers: a tagged device sends none. `pm serve` logs each request
with its device to stderr — for input, the keys pressed or the SHA-256 of
the text (a spawn's context too), for a dialog's answer its choice, never the text — which the LaunchAgent sends to `serve.log`
(`pm serve logs`) in the `serve/` dir of pm's state dir, beside the devices
file and the server's VAPID key (`vapid.pem`); `pm state` syncs none of
them ([Where pm keeps its files](../README.md#where-pm-keeps-its-files)).

## Push

Notifications don't need the tailnet. A device subscribes through
[UnifiedPush](https://unifiedpush.org) — the ntfy app using ntfy.sh, or
Google's push service built into pm's app — and registers the subscription
with `pm serve`, which sends each `transition` event to it as an encrypted
Web Push (RFC 8030/8291, signed with the VAPID key). A push carries only
`{project, scope, kind, agent}`; the app fetches the rest over the tailnet
when opened. When that need is over — the feature is no longer blocked or
ready, the agent stops asking, the agent runs again, or the feature
is gone — an end push `{project, scope, ended, agent}` follows, `ended`
naming the kind (`agent` only for `asking` and `dead`), so the app withdraws
the alert while closed. Each agent's ask alerts, and ends, on its own. An end has no `kind`, so an app that predates it drops it.
A transition is pushed 10 s after it happens, and neither it nor its end
is pushed if the need is over by then. A transition goes at high urgency,
an end at normal, which a dozing phone may receive late. A push service
answering that a subscription is gone drops it. Revoking a device, or its
unpairing itself (`DELETE pairing`), drops its subscription with its token.
Deleting `vapid.pem` strands every subscription until the app is next
opened and subscribes again.

A subscription must be https on a known push service — Google's
(`fcm.googleapis.com`) or `ntfy.sh` — so a token can't aim `pm serve` at a
service on the tailnet or the server. A self-hosted distributor's host goes
in the global config, read as `pm serve` starts:

```toml
[serve]
push_hosts = ["ntfy.example.org"]
```

Pushes go only to public addresses, whatever a host resolves to, and
follow no redirect.

## API

The API is under `/v1`; every path needs a paired device's token:

| Path | Returns |
|---|---|
| `snapshot` | `pm feat status --all --json` ([Attention snapshot](#attention-snapshot)) |
| `events` | server-sent events: `snapshot` (the snapshot, at connect and on each change), `transition` (`{project, scope, kind, detail, agent}` as a feature or `main` becomes blocked, or one of its agents starts asking, or a feature ready — alerted as tmux alerts — or an agent dies); with `?watch={project}/{scope}/{agent}[&after={cursor}]`, also `transcript` (below); a comment line every 25 s of silence; `revoked` (`{}`) as the device is unpaired, after which the stream ends |
| `features/{project}/{feature}` | the fields of `pm feat info`, with `lifecycle` as last synced (no GitHub query), and the feature's brief; JSON |
| `features/{project}/{feature}/summary` | the feature's summary, Markdown |
| `projects/{project}/notes` | `GET`: the project's [notes](../README.md#project-notes), Markdown (empty when there are none), with their version as the `ETag`; `PUT` the new Markdown with `If-Match: <that ETag>` (up to 256 KB; longer notes, which only `pm notes` can write, get `413`): `{"version"}`, the new `ETag`, or `409` with `{"error", "refused": "changed", "text", "version"}` (the notes as they are now) when they changed since; `428` without `If-Match` |
| `projects/{project}/docs` | `GET`: `{"docs": [{"filename", "description", "size", "modified"}, …]}`, the categories of the project's [information store](../README.md#information-store-and-summaries) as its `categories.toml` lists them, in its order, less any that is a link out of `.pm/docs/`; `size` in bytes (0 and `modified` `null` for a file not written yet). Read-only |
| `projects/{project}/definitions` | `GET`: `{"definitions": [{"name", "description", "harness", "model"}, …]}`, every agent definition a spawn can name: `plain` (no definition) first, then the project's and the global store's, the project's shadowing a global one of the same name, sorted. `description` is the front matter's (`null` without one); `harness` and `model` are what config gives a spawn of it now (`model` `null` when unset), or, when config can't resolve them, both `null` with an `error`. Read-only: a spawn takes no override |
| `projects/{project}/docs/{filename}` | `GET`: a listed category's doc, Markdown (empty when not written yet); a filename `categories.toml` doesn't list is `404`, so nothing else under `.pm/` is served |
| `agents/{project}/{scope}/{agent}/screen` | what the agent's pane shows now, plain text, row for row; the app's terminal sheet reads it to answer a dialog with `keys` and `type` |
| `agents/{project}/{scope}/{agent}/transcript?before={cursor}&limit={n}` | the agent's conversation, a page back from `before` (the end when absent); `limit` 1–200, default 50 |
| `agents/{project}/{scope}/{agent}/transcript/result?ref={full}` | a tool result's whole output, plain text |
| `push` | `GET`: `{"vapid": <public key>}`, to subscribe against; `PUT` a Web Push subscription (`{"endpoint": <https URL>, "keys": {"p256dh", "auth"}}`) to push to this device; `DELETE` to stop |
| `pairing` | `DELETE`: unpairs the device, as `pm serve revoke` does: its token and push subscription are dropped, and its event streams end |
| `agents/{project}/{scope}/{agent}/input` | `POST {"text"}` (up to 128 KB): typed into the agent's input line and submitted; `{"delivery": "sent", "confirmed"}` once submitted (`confirmed`: seen in the conversation within 5 s), or `{"delivery": "queued"}` when the agent is mid-turn and takes it as a step ends |
| `agents/{project}/{scope}/{agent}/interrupt` | `POST`: presses the keys its harness reads as an interrupt, ending the agent's turn; `{"stopped"}`, whether the agent was seen to stop within 5 s (an agent already at its prompt, or at a dialog between turns, is sent nothing and reads stopped; an MCP server's request open over a running turn takes the keys without ending it, so it is cancelled first) |
| `agents/{project}/{scope}/{agent}/keys` | `POST {"keys": [...]}`: presses each of `Escape Enter Tab BTab Up Down Left Right Space BSpace 0`–`9`, or Control with a lowercase letter or an arrow (`C-c`, `C-Left`) |
| `agents/{project}/{scope}/{agent}/type` | `POST {"text"}` (up to 4 KB, no control characters): typed into the pane as keys with nothing pressed after, for a dialog that takes text (a login code) |
| `agents/{project}/{scope}/{agent}/dialog` | `GET`: the oldest of the agent's dialogs that can be answered remotely (below), the one its terminal shows first, else `404`; `POST {"id", "choice", "answers"?, "message"?}`: answers the open dialog `id` names, `{"answered": true}` once its harness has the answer |
| `agents/{project}/{scope}/{agent}/dialogs` | `GET`: `{"dialogs": [Dialog, …]}`, every dialog of the agent's that can be answered remotely, oldest first; empty when none |
| `agents/{project}/{scope}/{agent}/mode` | `GET`: `{"mode", "modes": [{"id", "label"}, …]}`, the agent's [permission mode](#permission-mode) (`null` when it can't be read) and those a device may pick; `404` for a harness pm doesn't switch (opencode). `POST {"mode"}`, one of `modes` (else `400`): `{"mode"}` once the agent is seen in it |
| `features/{project}/{feature}/merge` | `GET`: `{"mergeable", "reason"}`, whether a merge would land the branch as it stands, checked in git as asked; `reason` (`null` when mergeable) is a few words for a button: what `pm feat merge` would refuse (uncommitted changes, a merge or rebase paused in the feature's or its base's worktree, a base with no checkout), or `Behind <base>: rebase first` when a branch with no PR, not merged before, doesn't contain its base, which `pm feat merge` would join with a merge commit nobody reviewed. For a PR it never asks GitHub: `Unpushed commits` when the branch has commits its upstream lacks; then, in a `[github] ship` project, from pm's PR poll record if a poll succeeded in the last 10 minutes, `PR has commits not here: pull first` when the branch is behind the head the poll saw, else, if that head is the branch's, `Draft PR`, `Conflicts with <base>` or `Checks failing: <names>`. Pending checks don't stop a merge; any other case leaves it to `POST`, which asks GitHub. `POST`: `pm feat merge`, so merges and deletes the feature; `{"merged": true, "warnings"}` |
| `features/{project}/{feature}/delete` | `POST`: `pm feat delete`; `{"deleted": true, "warnings"}` |
| `agents/{project}/{scope}/{agent}/restart` | `POST {"force"?}`: `pm agent restart`; `{"restarted": <what it did>}` |
| `agents/{project}/{scope}/{agent}/spawn` | `POST {"definition"?, "context"?}` (context up to 128 KB): `pm agent spawn <definition> --name <agent> [--context <context>]`, the definition defaulting to `<agent>`; `{"spawned": <what it did>, "outcome": "spawned" \| "resumed" \| "already-active"}`. An agent already registered is healed or resumed, as the CLI does, so a stopped agent starts with an empty body; an active one only gets the context |
| `agents/{project}/{scope}/{agent}/stop` | `POST {"force"?}`: `pm agent stop`; `{"stopped": <what it did>}` |
| `agents/{project}/{scope}/{agent}/delete` | `POST {"force"?}`: `pm agent delete`; `{"deleted": <what it did>}` |
| `agents/{project}/{scope}/{agent}/fork` | `POST {"name"}`: `pm agent fork <agent> <name>`; `{"forked": <what it did>}` |
| `projects/{project}/open` | `POST`: `pm open`; `{"opened": true, "sessions", "agents", "warnings"}`, the sessions it made and the agents that came up |
| `projects/{project}/close` | `POST {"force"?}`: `pm close`; `{"closed": true, "sessions"}`, the sessions it ended |
| `projects/{project}/delete` | `POST`: `pm delete`; `{"deleted": true, "warnings"}` |

A client learns what the server serves from the request itself, never
from a version string: a request the server doesn't know is `404`
`{"error": "no such endpoint"}` or `405` `{"error": "no such endpoint for
this method"}`, so the server predates it; a path it served once and
dropped is `410`, so the client predates the server. A registered project
that isn't [on this machine](../README.md#around-a-reboot) is `404`
`{"error": "project not on this machine"}`, except to `delete`, which
unregisters it as `pm delete` does.

### Permission mode

Mode ids are the harness's own: Claude Code's `default` (its UI says
Manual), `acceptEdits`, `plan`, `auto`, `bypassPermissions`, and `dontAsk`,
which a session can show but never return to; codex's collaboration modes
`default` and `plan`, its permission presets left alone. A Claude Code
agent is switched as its user would, by shift+tab, one step at a time, so a
switch can't be made while a dialog is up — shift+tab would act on the
dialog — and passes through the modes between, mid-turn too: a tool call
made meanwhile runs under that mode's policy, as under the same presses at
the keyboard. A `POST` refused comes back as `409` with `{"error",
"refused"}`: `asking` (a dialog is up), `mode-unknown` (the mode isn't on
its screen, so nothing was pressed), `unavailable` (the mode isn't in this
session's cycle — `auto` on an account without it, `bypassPermissions`
without `--allow-dangerously-skip-permissions`; the full cycle leaves the
agent where it started), `unchanged` (the mode didn't change when asked
to), `not-running`, `no-window` or `inactive`. The snapshot doesn't carry
the mode: reading a Claude Code agent's takes a capture of its screen.

`pm agent mode <name> [<mode>]` shows or switches the mode the same way.

Each action runs pm's own handler to the end however long it takes (the
post-merge hook runs in the base session's `hook` window, not in the
request), never with `--force` except where a body's `"force"` asks for it
(an agent's restart, stop and delete, a project's close). A refusal changed nothing, but for
a close, which has closed the sessions whose agents settled, and comes
back as `409` with `{"error", "refused"}`, `error` worded as the CLI
prints it, but for a way out only a terminal offers (`--force`, a rebase),
which it names as such: `unsafe` (a close's agents still busy after the wait for them, named
with their scopes: `"force": true` interrupts them; uncommitted changes, unmerged or unpushed
commits, a missing base), `conflict` (git could not merge; the merge was
aborted), `mid-turn` (an agent of a stop, restart or delete still busy or in
background work after up to 60s of waiting, or asking; one at a startup
prompt is never refused: send `"force": true` to interrupt it, and a
restarted one is told to resume), `no-session` (the scope's
session isn't running: open the project; a merged or closed feature's
session no open restores), `definition` (the definition
doesn't resolve), `fork` (the source has no conversation to fork, its
harness changed, or the new name is taken). A name no agent may take is a
`400`. Any other failure is a `500` with `{"error"}` and may have come
partway: the snapshot shows how far; a spawn or fork whose harness didn't
come up has registered the agent.
A merge or delete that went through carries `warnings`, what the CLI warns
of on stderr: untracked files deleted with the worktree, or what of the
worktree could not be removed; an open's are the features it skipped and
the agents that didn't come up. A restart leaves which window each session
shows as it was. A project's delete removes it from pm and ends its
sessions, but leaves every worktree, branch and the main checkout on disk.

A notes save is never merged: a client resolves a `409` by saving again
against the version it carries, once its user has chosen what to keep.
The log records a save's new version, never its text.

Input is typed into the agent's pane as if at its keyboard, so it is the
user's prompt: it resets a blocked feature, and the conversation shows it as
`user`. An idle agent sits at its prompt, so text starts a turn at once.
An `input` the agent can't take now is refused with `409` and
`{"error", "refused"}`: `asking` (a dialog is up; answer it through
`dialog`, or with `keys`), `not-at-prompt` (a draft in its input line,
no input line on screen, or a dialog no hook reports drawn against it), `not-running`, `no-window` or `inactive`. Text is never merged into a draft typed at the terminal.
Text is taken while a codex async question (below) is pending, since it
waits beside the input line: it is `queued`, as the agent works on, and
codex drops the question.

A question, a permission prompt or a plan approval on a Claude Code
agent's screen, and a permission ask on an opencode agent's, can be
answered through `dialog`. The answer goes back as the harness's own
decision, the way one given at the terminal does — pm's dialog hook
([harnesses](harnesses.md)) holds the harness's decision point open and
hands it the answer — never as keys. The terminal's dialog stays up
meanwhile and the first answer wins: one already answered, at the terminal
or by another device, gets `409` with `refused: "answered"`, one whose hook
has ended `"gone"`; an `id` that never named one of the agent's dialogs
gets `404`. A dialog's `choices` are those its harness's CLI offers (`id`,
`label`, and `takes_message` for one that takes a `message` for the
agent); a question dialog's `questions` are answered by the `answer`
choice with `answers`, question text → an option's label or the user's
own words (a list for a multi-select). An option has a `label` and a
`description`, and a `preview` where its harness gives one (Claude Code):
text to show verbatim, unwrapped.

Several dialogs can be open at once — parallel subagents each asking, or
several opencode permission asks — and each can be answered, in any
order, including one the terminal queues behind another: `dialogs` lists
them, `dialog` serves only the oldest. The snapshot's `waiting.dialog` is
the id of the dialog the agent's state describes: the one that opened
last, or once that one closes, the oldest still open.

A codex agent's async question (`request_user_input_async`) is answered
through `dialog` too, though no hook holds it: codex leaves it pending
beside the input line while the agent works on, and pm submits the answer
as a prompt in the reply format codex's own question panel uses. The input
line must therefore be empty — a draft there gets `409` with `refused:
"not-at-prompt"`. Codex drops the question once any prompt is submitted or
the turn ends, and so does pm: the agent reads `asking` until then.

A Claude Code permission prompt's "No" (`deny`) stops the agent's turn, as
the CLI's does; with a `message` it instead tells the agent why and lets
it carry on, as the CLI's "No" with feedback does. Its "Yes, and …"
(`suggested`) applies every rule, directory and mode switch Claude Code
suggests for the prompt at once, as the CLI's row does; it is offered when
there are any. The CLI's "switch to auto mode" on a shell command is not
offered. A plan's "use auto mode" is offered only where auto mode is on
for the session's model and no settings file turns it off; otherwise
"auto-accept edits" takes its place, as in the CLI.

Any other dialog — codex's approvals and Plan-mode questions, an opencode
question, a startup dialog (trust, login), an MCP server's request, an
error — is answered at the terminal: codex runs its hooks before it shows
a dialog, so a hook waiting on the phone would hide the terminal's, and
opencode's question form has no reply a plugin can give. An opencode agent
approves its own permission asks unless `[harness.opencode] auto = false`.

## Transcript contract (version 1)

The conversation of the agent's current session, read from its harness's
own store (Claude Code's and codex's transcript files, opencode's
database) and normalized. A transcript page:

```json
{"version": 1, "harness": "claude-code", "items": [Item, …], "before": "…" | null, "after": "…"}
```

`items` run oldest first. `before` is the cursor of the next older page
(`null` at the conversation's start); `after` is where this read ended.
Cursors are opaque strings. A page holds about `limit` items: a few more
when one record gives several, fewer — possibly none — when a stretch of
the transcript is bookkeeping, so a client pages until `before` is `null`.
An `Item` is `{"id", "at": RFC 3339 | null, "kind", …}`:

| `kind` | Fields | Is |
|---|---|---|
| `user` | `text` | a prompt the human typed |
| `assistant` | `text` | the agent's reply, Markdown |
| `thinking` | `text` | the model's reasoning, where the harness records it |
| `tool` | `name`, `input`, `result`, `unfinished`? | a tool call: `input` is one line saying what it does; `result` is `null` until it returns, then `{"text", "error", "truncated", "full"?, "at"?}`, `text` cut at 4 KB, `full` (only when cut) the `ref` that reads the whole, `at` when the call returned (where the harness records it); `unfinished: true` (else absent) when it has no result and the conversation moved on past it (interrupted, or its agent died mid-call), so it is not running |
| `continuation` | `text` | a prompt pm's never-idle loop sent the agent (a wake-up), not the human |
| `compaction` | `summary` (or `null`) | the harness compacted the conversation's context |
| `event` | `text`, `failure`? | anything else worth a row: an interrupt, a failed turn, a background task's end; `failure: true` (else absent) when it reports a failed request, turn or compaction |

An `id` is stable. An item sent again with an id already shown replaces
it: a tool call is sent again once its result arrives or it is found
unfinished, and an opencode message again while it is written. A client
ignores a kind it does not know. A subagent's conversation is not
included.

A watching event stream polls the conversation about every second and sends

```json
{"project", "scope", "agent", "reset": false, "items": [Item, …], "after": "…"}
```

with what changed since `after` (the start of the watch when absent; pass
a page's `after` so nothing between the page and the watch is missed).
When the agent's session changes (restart, fork), it sends `"reset": true`
with the new conversation's latest page and its `before`: the client
replaces what it shows. Claude Code deletes transcripts after 30 days by
default; an agent whose transcript is gone has no conversation (404).

## Attention snapshot

The attention view has one row per feature, most urgent first: what it
needs, each agent's state (`name:state`, `+N` for unread messages; `no
session` when its session is closed) and a detail. README, [Follow what
needs you](../README.md#follow-what-needs-you), has each kind and when it
applies; here is each kind's detail:

| Attention | Detail |
|---|---|
| `asking` | `<agent>: <what it asks>` |
| `blocked` | `<agent>: <question>`, the agent that set it (in JSON, `agent` and `detail`) |
| `cleanup` | `PR merged`, `merged` (no PR), or `stale` |
| `ready` | the summary's first line, or `PR approved` |
| `dead` | `<agent>: window missing` or `<agent>: harness exited` |
| `unarmed` | `<agent>: <cause>` |
| `denied` | `<agent>: <tool>: <target> <reason>` |
| `conflicts` | `merge conflict with <base>` |
| `ci-failing` | the failing checks' names, comma-separated |
| `stalled` | `every agent idle, no unread messages` (`null` in JSON) |

Anything else shows its status. A `main` scope is `wip` or `blocked`,
never `ready`: it gets a row only when one of its agents is `asking`, it
is `blocked`, or an agent is `dead`, `unarmed` or `denied`, in that order. PR state is what `pm feat sync` or, in a
`[github] ship` project, pm's PR poll last recorded: the view never calls
GitHub, so it is cheap to poll.

### Agent states and activity

An agent is `idle` (waiting for a message), `busy` (mid-turn), `asking`,
`unarmed`, `background` (its turn ended for background work that will wake
it), `dead`, `stopped` (`pm agent stop`), or `closed` (its feature's
session is closed; `pm open` respawns it). A dialog you reject that pm's
dialog hook doesn't hold can read `asking` until you next type, since
Claude Code reports no rejection. A
scope is working while a busy agent showed activity in the last 20
minutes. Background work is not working: a scope with a `background` agent
shows how long its oldest has waited (`background 1d`), since only the
job's end wakes it, and pm can't tell a stuck job from a long one.
Otherwise rows show how long it has been quiet.

### JSON (version 1)

`pm feat status --json` (with `--all`, or a feature name) prints the
snapshot for tools to build on; `/v1/snapshot` serves the same. `version`
changes only when a field changes meaning or goes away; new fields,
attention kinds, agent states and waiting kinds can appear within one, so a
consumer must tolerate values it doesn't know:

```json
{
  "version": 1,
  "projects": [{
    "name": "app",
    "root": "/src/app",
    "skipped": null,
    "home": false,
    "main": {
      "session": "app/main",
      "session_exists": true,
      "agents": [],
      "attention": { "kind": "none", "detail": null, "agent": null },
      "progress": "wip",
      "blocked_reason": null,
      "blocked_by": null,
      "working": false,
      "background_since": null,
      "last_activity": null
    }
  }],
  "features": [{
    "project": "app",
    "name": "login",
    "attention": { "kind": "asking", "detail": "implementer: Postgres or SQLite?", "agent": "implementer" },
    "progress": "blocked",
    "blocked_reason": "which DB?",
    "blocked_by": "implementer",
    "summary": null,
    "lifecycle": "review",
    "pr": "12",
    "pr_checks": { "ci": "failing", "failing": ["test"], "conflicts": false, "draft": false },
    "session": "app/login",
    "session_exists": true,
    "agents": [{
      "name": "implementer",
      "state": "asking",
      "unread": 0,
      "window": "app/login:1",
      "waiting": {
        "kind": "question",
        "detail": "Postgres or SQLite?",
        "since": "2026-10-02T09:31:00Z"
      },
      "latest": {
        "text": "Postgres or SQLite? Both fit the schema; Postgres if you plan to scale.",
        "at": "2026-10-02T09:30:55Z"
      }
    }],
    "working": false,
    "background_since": null,
    "last_activity": "2026-10-02T09:30:00Z"
  }]
}
```

`projects` lists the registered projects
[on this machine](../README.md#around-a-reboot); any other is left out, as
nothing here can open it. `features` is sorted like the rows. `attention.kind` is one of the table's
kinds or `none`; `progress` stays `ready` while a busy agent holds
[`ready`](../README.md#follow-what-needs-you) back; `skipped` says why a
project's features are missing, and
`main` (its status, session and agents, shaped like a feature's) is then `null`,
and `root` empty if its registry entry is unreadable; `home` is true on
this machine's [home project](../README.md#supervisor), the one the global
config's `home` names;
`summary` is the summary's first line whatever the status;
`pr_checks` is the PR as pm's PR poll last saw it, `null` outside a
`[github] ship` project or before its first poll: `ci` is `failing`, else
`pending`, else `passing`, or `none` when the PR has no checks; `failing`
names the failing checks; `conflicts` and `draft` are GitHub's; `window` is the
agent's tmux target, `null` while it has none. `waiting` is what an
`asking`, `unarmed` or `background` agent is at (`kind` one of `question`,
`permission`, `plan`, `dialog`, `elicitation` (an MCP server's request,
which only the terminal answers), `startup`, `interrupted`, `hook-ended`,
`error`, `prompt`, `tripped`, `background`), else `null`; its `since` is
when that began, `null` for `tripped`. `dialog` is the id of a dialog that
can be answered remotely, present only then. `latest` is the agent's
[latest line](../README.md#follow-what-needs-you) (markdown dropped, up to
200 characters) with when it was written (`at`, `null` where its harness
records no time); `null` while it has no conversation, or nothing in what
pm reads back from its end makes one.
`background_since` is when the scope's longest-waiting `background` agent
began waiting, `null` with none.
`last_activity` is the last time any of the scope's agents showed
activity, `null` if none ever has.
