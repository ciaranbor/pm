Research only, nothing built: compared how pm runs and coordinates several coding agents with what Claude Code now offers built in (agent-to-agent messaging, background sessions, subagents, worktrees, task lists, scripted workflows, remote and phone access), saying what pm should copy, what it already does better, and where to plug into the built-in tools. Headline: pm's own layer stays, because only it works across all three agent programs and survives crashes and reboots. Claude Code's delivery channel should be used only to wake agents, and one bug was found where a Claude-native message is taken for the user's own input.

## Out-of-scope bugs and gaps (act on these independently)

- **A native message clears a scope's `blocked` status (verified live).** With `main` blocked, a socket post to one of its agents ran a turn. The `user-prompt` hook took it for the user's answer and set `main` back to `wip`. A `SendMessage` from any Claude session on the machine has the same effect, including one from another project. Fix: in `hooks_user_prompt`, a prompt whose transcript entry has `turnOrigin:"peer"` / `origin.kind:"peer"` does not reset blocked, unless it is pm's own continuation. That one is still "pm's own" and is dropped when its inbox is empty. cc-socket-rearm is teaching `prompt_said` the peer wrapper, so it must tell pm's post apart from other peers' posts. Ways to tell them apart: the body is pm's continuation text, and `origin.name`/`origin.from` name pm's posting process, not a session. I messaged cc-socket-rearm about this.

### Comparison

| Aspect | pm (`pm msg`) | Claude Code native (`SendMessage`/`ListAgents`, socket) |
|---|---|---|
| Harnesses | Claude Code, codex, opencode | Claude Code only |
| Wake | Waiter (Stop/SessionStart `asyncRewake`) after each turn; typed re-arm when unarmed (being replaced by a socket post) | Harness-native. Idle: a new turn. Mid-turn: delivered between tool calls. After Esc: a new turn. Dialog open: held until answered. No hook or process needed |
| Addressing | `name@scope[@project]`, stable, role-based, survives restart | Session name: defaults to the cwd basename plus a random hex suffix (`main-64`). `-n`/`/rename` set it, and it survives resume. `@` is refused ("to must be a bare teammate name"), because `name@team` is team syntax |
| Discovery | Registry; `pm status`; workflow routing (`pm workflow show`) | `ListAgents` lists every live session under the same config dir, plus subagents and teammates, plus RC/cloud sessions when connected |

## QA

- **QA verdict: passed, no bugs.**
  - Run in a `--real` sandbox (Claude Code 2.1.296, codex 0.162.1), with the app on the headless emulator. The phone was not used.
  - Covered: the `pm agent mode` CLI, the server endpoints, and the app's mode pill.
    - Switching, and a mode refused because it isn't available.
    - Refusal while a dialog is up, with the pane left unchanged.
    - A stopped agent, a network failure with Retry, and an older `pm serve`, which shows no pill.
    - Codex's footer showing "Plan mode".
    - opencode agents showing no pill.
- **Testing gaps (not exercised, not user-accepted):**
  - The pill's spinner while the agent is mid-turn.
  - The pill re-reading the mode on a state change other than asking → idle.

1. Run the sandbox:

   ```sh
   scripts/sandbox up --real   # two spaces after   
   cargo test --test smoke -- --ignored
   ```

2. See the [README](https://github.com/ciaranbor/pm#readme) and <https://no-color.org>.

> Quoted advice that runs long enough to need wrapping at a narrow width, ~~struck~~ and *emphasised*.

---

<details>raw html</details>
