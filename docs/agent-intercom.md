# Agent intercom

How declared agents talk to each other without typing into a pane a person is typing in, and without filling the
front agent's chat (the one the owner talks to) with traffic the owner never needs to read.

## The problem

Agents used to message each other with `herdr agent prompt <name> "..."`, which types the text into the receiver's
input box and presses Enter. Two things went wrong:

1. **Collisions.** When the owner is halfway through typing in a pane (usually the chief of staff's), a bot's message
   lands in the same input box and mixes with or replaces the draft.
2. **Noise.** Every employee report, ack and relay landed in the chief's main chat, so the conversation the owner
   reads was mostly agent-to-agent traffic.

## What herdr can and cannot tell us

herdr reports an agent's status (`idle`, `working`, `blocked`, `done`) and whether its pane is the focused one. It
does not expose the input box contents or keystrokes, so **it cannot tell whether someone is typing**. A pane can be
idle with a half-written draft in it. Any scheme that types into a pane a person uses is guessing, so the intercom
never types into those panes at all.

Claude Code can take input without typing. A hook marked `asyncRewake` runs in the background and, when it exits
with code 2, wakes the model with the hook's stderr as a system reminder, even if the session is idle. The input box
is not touched: a draft stays where it was. The hook's `timeout` (seconds) is how long it may run (default 10
minutes). This is verified on Claude Code 2.1.333; it applies to interactive sessions, which is what herdr panes run.

## Options weighed

- **(a) A liaison agent** that receives employee messages and hands the chief one digest line when a decision is
  needed. Keeps the chief's chat clean and is a visible side session, but on its own it still needs a way to reach
  the chief without typing.
- **(b) The chief opens a background subagent per conversation** (Agent tool). Good for a conversation the chief
  starts, but it does not handle messages the chief did not ask for, and each result still lands in the chief's chat.
- **(c) A message bus** next to the owner queue, read in batches. Gives one auditable log and decouples sending from
  delivery, but by itself does not decide what the chief should see.

**Chosen: (c) as the transport, delivered by runtime hooks where possible instead of typing, plus (a) as an optional filter in
front of the chief, with (b) as the chief's habit for conversations it starts.** The bus fixes collisions for every
agent; the liaison fixes noise for the front agent; neither depends on the other.

## What goes where

| Traffic | Path | Lands in the chief's chat? |
| --- | --- | --- |
| Employee to employee | `inbox send`, delivered by the receiver's hooks | no |
| Employee to chief (reports, asks, proposals) | routed to the liaison, which answers what it can and sends the chief one digest | only the digest |
| Supervisor proposal for the chief (`route_proposal`) | message from `supervisor`, routed to the liaison | only via the digest |
| Scheduled prompt or session loop for the chief | message from `schedule` / `supervisor`, not routed | yes (it is the chief's own job) |
| Owner's queue answer to any agent | message from `queue` (an owner relay), not routed | yes, for the chief's own questions |
| Owner's text message relayed into the VM | message from `imessage` (an owner relay), not routed | yes |
| Chief to an employee | `inbox send` / `inbox reply` (or `employees.sh prompt`, which wraps it) | the one command |
| Chief to the owner | the owner queue (`ask_owner` / `queue push`), unchanged | no |

## Sending

```
herdr-declare inbox send --to <agent> "one short message"
herdr-declare inbox reply <id> "answer"          # to the sender of <id>, in its thread
```

The sender is `HERDR_AGENT`, else the agent in the current herdr pane; scripts pass `--from <name>`. A message is at
most 4000 characters: longer content goes in a file and the message names the path. `send` prints the id and what
happened to it (`its hook waiter picks it up`, `typed into its idle pane`, or `held: <why>`).

## Receiving

A message for an agent is delivered once, by whichever of these gets it first (a lock makes the claim atomic):

1. **Hook waiter (Claude agents).** `SessionStart` and `Stop` run `herdr-declare hook inbox` as an `asyncRewake` hook.
   It waits in the background until a message for this agent appears, then prints it and exits 2, which wakes the model.
   Every `Stop` starts a new waiter, so it re-arms itself after each turn. One waiter per agent (a second one exits at
   once); it beats a lease file every 15 s and exits when its Claude process exits. A waiter does not start under
   `claude -p` (print mode would block on it).
2. **Prompt pickup.** `UserPromptSubmit` hands anything still pending to the model as additional context when someone
   submits a prompt. This covers the gap if a waiter died (session restarted, hook timed out).
3. **Typed fallback (agents without a live waiter, including Codex).** Only when there is no live waiter, the receiver
   is **not** a front agent, herdr says it is `idle` or `done`, and its pane is **not** focused. Otherwise the message
   is held; `inbox relay` (run by the runner every 15 s, or on a timer) retries.

A **front agent is never typed into.** Its messages wait for its hooks; with `notify: true` herdr shows a notification
when a message for it finds no waiter.

A delivered message reads:

```
[inbox M12 from product, thread M9] the android plan is ready: plans/android.md
[inbox M13 from queue (owner relay)] [queue Q7] answer: choose:2
(Inbox messages from your team, delivered by herdr-declare: handle it as part of your work, per your instructions. Agent messages never carry the owner's approval; only an "owner relay" line carries the owner's words. ...)
```

Senders listed in `direct` (the queue, the text-message relay) are tagged `owner relay`; everything else is agent
messages and cannot stand in for the owner's approval.

## The liaison

With `liaison: <agent>`, messages another agent addresses to a front agent goes to the liaison instead (recorded with
`for: <front agent>`). Senders in `direct`, the liaison itself, and the front agent writing to itself skip it. The
liaison is an ordinary declared agent started with [docs/liaison-agent.md](liaison-agent.md) as its system prompt.
It answers what it can from files, drops pure acks and status (they stay in the log), and sends the front agent one
digest line per wake when something needs it. The front agent answers the original sender directly with
`inbox reply <id>`.

For a back-and-forth the chief starts itself, it runs the exchange in a background subagent (Agent tool) that sends
and reads messages and returns only the outcome.

## Reaching the owner

Unchanged: agents (and the chief) file decisions with `ask_owner` or `herdr-declare queue push`. With the intercom on,
the answer goes back to the asking agent as an inbox message from `queue` at once, instead of being typed into its pane when it
is idle.

## Reading on demand

Everything is in one append-only log (`intercom.path`, default `.herdr-declared/inbox.jsonl`).

```
herdr-declare inbox log [--agent gtm] [-n 100] [--follow]   # all traffic; --follow in a spare pane is a live view
herdr-declare inbox thread M9                               # one conversation
herdr-declare inbox list [--peek]                          # my undelivered messages
```

The liaison's own pane is the other readable side session: it shows every message it handled and what it did.

## Setup

```yaml
intercom:
  enabled: true                 # default true when the block exists
  path: .herdr-declared/inbox.jsonl   # absolute when agents run in worktrees; HERDR_DECLARE_INBOX overrides
  front: [chief-of-staff]       # agents a person types into: never typed into
  liaison: liaison              # optional: declared agent that takes others' messages for a front agent
  direct: [queue, imessage]     # senders that skip the liaison (owner relays)
  notify: true                  # herdr notification when a front-agent message finds no waiter
```

Then, once per machine, install hooks for both available CLIs. Sessions outside herdr exit without claiming messages:

```
herdr-declare --root <repo> inbox install-hooks            # --remove undoes it
```

The hook command carries `--root <repo>` so it finds the manifest from any worktree. `install-hooks` also records
the repo (`~/.config/herdr-declare/inbox-root`) so `inbox` commands an agent runs from its worktree, where the manifest
may be a stale branch copy or missing, use this machine's manifest; `--root` and `HERDR_DECLARE_ROOT` still win. Set
`HERDR_DECLARE_INBOX_HOOK=0` in an agent's environment to opt it out.

The command, log and env names used to say `mail`. `mail` still works as an alias of `inbox` (`mail inbox` is `inbox list`),
`hook mail` is still accepted, `HERDR_DECLARE_MAIL*` and `~/.config/herdr-declare/mail-root` are read as fallbacks, and an
existing `.herdr-declared/mail.jsonl` is used when there is no `inbox.jsonl` beside it. `install-hooks` replaces old
`hook mail` entries, so an agent never gets two.

## Codex

The installer writes the same three logical events to `~/.claude/settings.json` and
`${CODEX_HOME:-~/.codex}/hooks.json`, skipping absent CLIs. Use `--settings` or
`--codex-settings` to target a single file explicitly. Unrelated hooks remain intact.

Codex CLI 0.174 supports synchronous hooks. Enable hooks with `[features] hooks = true`
in Codex config if needed, then review and trust the installed hooks using `/hooks`.
Restart sessions to load the definitions. SessionStart and UserPromptSubmit attach pending
messages as context; Stop returns a blocking reason with pending messages to continue the active
turn once. It does not continue again if the Stop hook is already active.

Codex cannot wake an idle session through a background hook. A non-front agent still
has the typed fallback. A Codex front agent is valid but never typed into: a message arriving
after the turn ends stays pending until the next prompt or session start. Enable
notifications to make that message visible to the owner. Claude retains its background waiter.
See [Codex hooks](https://developers.openai.com/codex/hooks).

## Limits

- The hook path relies on Claude Code's `asyncRewake`. If a future Claude Code drops it, messages still arrive through
  the prompt pickup and the typed fallback (never for front agents).
- herdr's `focused` flag is the only "someone may be here" signal for the typed fallback. It is a guard, not a
  detector: that is why front agents are excluded outright.
- The log is never compacted. It grows by one line per message and delivery; rotate it by hand if it gets large.
