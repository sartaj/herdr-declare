# Codex intercom hooks

## Research

Installed Codex CLI 0.174.0 reports hooks as stable and enabled. Its help
lists `--dangerously-bypass-hook-trust`; binary strings include `hooks.json`,
`turn_id` and `stop_hook_active`. The upstream docs path tried returned 404.
The [official hook documentation](https://developers.openai.com/codex/hooks)
describes user and project JSON hooks, inline TOML hooks, trust review and
the lifecycle events. Relevant events are SessionStart, UserPromptSubmit
and Stop. Tool, compaction and subagent events also exist.

Codex accepts additional context on startup and prompt submission. A Stop
hook can return a blocking decision with a reason that continues the turn.
Background hooks cannot start a new idle turn. Claude's asyncRewake can.

## Implementation

One mail event table drives the Claude and Codex JSON adapters.
The installer targets available CLIs by default:

- Claude: `~/.claude/settings.json`
- Codex: `$CODEX_HOME/hooks.json` (default `~/.codex/hooks.json`)

Claude retains its asyncRewake waiter and prompt pickup. Codex uses quick
synchronous hooks. Its Stop hook claims mail and continues the turn once,
skipping subsequent Stop calls with stop_hook_active=true. The runtime
is identified by an explicit hook environment marker, with payload and
environment detection as a fallback. The existing atomic claim and typed
fallback are unchanged.

Front validation already accepts any declared agent kind; a manifest with
a Codex front agent validated successfully without a validator change.
Approval-policy hooks are still Claude-specific. Their tool shapes and
permission semantics need a separate compatibility review before porting;
this change does not grant Codex new approval authority.

## Install on a machine

1. Build and install the release binary at a stable path.
2. Run `herdr-declare --root <repo> inbox install-hooks`.
3. Enable `[features] hooks = true` in Codex config if needed. Review and
   trust the installed commands using `/hooks`. Restart existing sessions.
4. Use `inbox install-hooks --remove` to remove the mail hooks.

The explicit `--settings` and `--codex-settings` paths select individual
runtime files. No unrelated hooks are intentionally removed or replaced.

## Limits

Codex cannot wake an idle session. Non-front agents retain the typed
fallback while idle and unfocused. Front agents are never typed into:
mail arriving after the last Stop pickup waits until the next prompt or
session start. Notifications can tell the owner that mail is pending.
Mail arriving during a Stop continuation also waits for later pickup.
Other Stop hooks can prevent continuation. Hook pickup uses the existing
claim-on-delivery semantics, not a model acknowledgement.

## Verification

- `cargo build --release` and `cargo test` succeeded.
- Temporary HOME install produced both JSON settings files. Both contained
  SessionStart, Stop and UserPromptSubmit entries. Claude start/stop had
  `asyncRewake: true`, timeout 86400; all Codex hooks had timeout 15.
- Reinstall reported both files unchanged. Removal preserved an unrelated
  Stop command in both files.
- Validated the minimal example with a Codex front agent.
- Direct hook calls claimed startup, prompt and Stop mail and returned
  the expected context or block/reason JSON.
- Real isolated `codex exec` with copied auth and one-invocation hook trust
  bypass exited 0, returned MAILHOOK-OK from the intercom message, and
  the inbox log showed delivered/hook. Temporary HOME was deleted.
- No new tests, no real HOME configuration edits, no VM changes and no push.

## Commits

The worktree is on codex-hooks, based on 6726b35. Git staging was blocked
by sandbox restrictions on the external worktree index; the escalation
request failed. The changes remain in the worktree.
