# herdr-declare

A herdr plugin that lets you declare a swarm of Claude Code agents in one YAML manifest, then makes herdr match it: who reports to whom, which worktree each agent works in, their loops and skills, an approval policy that answers routine prompts and holds risky ones for you, and optional Tart macOS VMs for agents to run in.

## Install

Requires macOS, herdr 0.9.5 or newer, and a Rust toolchain (the plugin builds itself on install).

```sh
herdr plugin install sartaj/herdr-declare
```

herdr runs the plugin's `[[build]]` step (`cargo build --release`) and links the directory. To work from a clone instead:

```sh
git clone https://github.com/sartaj/herdr-declare.git
cd herdr-declare
cargo build --release
target/release/herdr-declare up      # builds, links the plugin and records the repo it manages
```

herdr 0.9 does not bind keys from a plugin manifest. The `keys` block of your manifest renders `[[keys.command]]` entries into herdr's `config.toml` on `apply`.

## Quickstart

The managed repo is any repo with a manifest at `.herdr-declared/.herdr-declare.yml`. Two small manifests are in [`examples/`](examples):

```sh
herdr-declare --root examples/minimal validate   # check the manifest
herdr-declare --root examples/minimal plan       # read-only: + create, ~ update, - delete
herdr-declare --root examples/minimal apply      # make herdr match it
```

Inside your own repo, drop `--root`. The root is found from `--root`, then `HERDR_DECLARE_ROOT`, then the nearest directory above the cwd that holds a manifest, and for plugin actions the root `herdr-declare up` recorded (in `~/.config/herdr-declare/root`, or `$HERDR_DECLARE_CONFIG_DIR`). It is never taken from where the binary lives. `herdr-declare doctor` is a read-only health check; `herdr-declare schema` prints the manifest JSON Schema.

## Key concepts

- **Agents.** A roster with `reports_to` for the hierarchy. An agent with no `reports_to` is the lead, driven by hand. Everyone else is a supervised employee with its own worktree and a state file.
- **Plan and apply.** `plan` shows what would change. `apply` creates what is new, updates what drifted and removes only what it created. A dirty worktree is never deleted; it is handed to the agent's lead.
- **Supervisor and keep-alive.** A supervisor keeps declared agents alive, re-arms idle ones and installs their loops. Rules under `keepalive.rules` decide what to do per herdr status.
- **Loops and skills.** `skills` maps a name to a directory holding `SKILL.md`. A loop runs a skill on an interval inside an agent's own Claude session.
- **Approval policies.** Tiers under `approval_policies`: routine calls are answered by policy; risky ones (push, merge, deploy, deletes, outbound network, edits to its own config) always wait for a human. Claude Code hooks are used first, reading the screen only as a fallback. Opt an agent in with `approvals: all`.
- **Event-driven runner.** `herdr-declare runner` subscribes to herdr events, so a blocked agent is handled at once instead of on a poll.
- **Machines.** Declared Tart macOS VMs; see below.
- **MCP server.** `herdr-declare mcp` lets a parent Claude Code session control declared machines; see [docs/mcp.md](docs/mcp.md).

## Configuration

These optional keys under `runtime.globals` default to off or generic. Relative paths resolve against the managed repo.

| Key | Default | What it does |
| --- | --- | --- |
| `owner` | `owner` | Name an escalated approval item is addressed to. |
| `ledger_script` | unset | A ledger CLI (run with `python3`, or `HERDR_DECLARE_PYTHON`) that takes `add`, `close` and `relay` subcommands. Unset means escalations send only the text, and a removed agent's worktree relay is skipped with a log line. |
| `employees_script` | unset | A script called as `<script> start <agent>` to restart a session (also `ORCH_EMPLOYEES_SH`). Unset means the supervisor never restarts a session itself. |
| `label_prefix` | `com.herdr-declare` | Prefix of launchd labels for `jobs` that set no `label`. |
| `budget_state_file` | `~/.herdr-vm/budget-state.json` | JSON file read by the `budget_tier` rule condition: `{"<agent>": {"tier": "<tier>"}, "_meta": ...}`. Keys starting with `_` are not agents. |
| `merged_into` | `[]` | Extra branches besides `main` that count as merged when deciding whether a worktree has unmerged work. |

Other defaults: agent worktrees start from `main` unless `defaults.agent.base` says otherwise; logs and markers live next to `runtime.globals.supervise_log`; `relay.employees_dir` defaults to `~/.config/herdr-declare/employees`. The keys `keepalive.coceo_names` and `keepalive.coceo_regex` name the lead agent that proposals and scheduled prompts go to. `schedules.<id>.target` is `co-ceo` or `lead` (both mean that lead, else the agent with no `reports_to`) or the name of any declared agent; a schedule aimed at an agent that is not running is skipped with a log line.

### Rule conditions

Each rule under `keepalive.rules` may combine these conditions; a rule matches when all that are present hold, and rules are tried top to bottom.

- `herdr`: list of herdr statuses (`running` matches anything but `not running`).
- `state`: regex on the agent's state-file status line.
- `output`: regex on the tail of the agent's screen.
- `budget_tier`: list of tier strings. Holds when `runtime.globals.budget_state_file` is a JSON object whose entry for the agent is an object with a string `tier` in the list. A missing or invalid file, a missing agent or a malformed entry makes the condition false. It lets an external budget allocator pause an agent without the supervisor restarting it:

```yaml
keepalive:
  rules:
    budget-paused:
      budget_tier: [paused]
      action: leave
      note: paused by the budget allocator, left alone
```

Put such a rule above the `not running` and `rearm` rules.

### Starting agents: `start`

An agent can declare how apply starts its session when none is running, which is how a front (root) agent comes up without a hand-made tab:

```yaml
agents:
  chief:
    bucket: Ops                         # workspace label; a tab named after the agent is created in it
    start:
      kind: claude                      # a kind `herdr agent start` supports (default claude)
      args: [--model, sonnet]           # extra arguments for the agent executable
      permission_mode: acceptEdits      # claude only, passed as --permission-mode
      prompt_file: .herdr-declared/prompts/chief.md   # sent as the first prompt once the agent is ready
```

Apply runs `herdr agent start` in the agent's worktree (or the repo root), only when herdr reports no live session by that name and a transport error is not mistaken for "not running". A tab already named for the agent that runs some other agent is left alone with a warning. If the agent comes up but is not ready (for example a trust dialog), it is left running and the first prompt is not sent.

### Subagents

`subagents` maps a name to a source file, either `name: path/to/name.md` or `name: {source: path/to/name.md}`. Apply links each one into the repo's `.claude/agents/`. An agent that lists `subagents: [name, ...]` also gets those links inside its own worktree; apply records the links it made and removes only those when a name is dropped or the agent is deleted. Unknown names are a validation error.

## Queue

The queue is where agents ask the owner for decisions, and where the owner answers them, inside herdr. It is an append-only JSONL log, so history is never rewritten.

```yaml
queue:
  enabled: true                         # default true when the block exists
  path: .herdr-declared/queue.jsonl     # default; HERDR_DECLARE_QUEUE overrides it
  tab: {workspace: Ops, name: queue}    # apply creates this tab if missing and runs `queue tui` in it
  notify: true                          # herdr notification for a new high priority item
  on_push: [./hand-off.sh]              # optional: run detached per pushed item, its JSON on stdin
```

Add the log to `.gitignore`. Agents run in worktrees, so give them the same file: set `queue.path` to an absolute path or export `HERDR_DECLARE_QUEUE`.

```
herdr-declare queue push --kind decision --title "Which list first?" --option "List A" --option "List B" --priority high
herdr-declare queue list [--json] [--all]
herdr-declare queue answer Q7 choose:2        # accept | ignore | choose:N | respond:TEXT
herdr-declare queue status Q7
herdr-declare queue tui
```

- `push` prints the item id (`Q7`) and returns at once. Kinds are `decision`, `review`, `approval`, `question` and `fyi`; up to six `--option`s; `--priority` is `high` or `normal`. The asking agent is `--agent`, else `HERDR_AGENT`, else the agent in the current pane (`HERDR_PANE_ID`).
- `queue tui` is a full-pane app: `j`/`k` move, `a` accept, `x` ignore, `1` to `6` choose an option, `r` respond (type, Enter sends), `e` edit, space and `A` for batches, `?` help, `q` quit. High priority items sort first, and it reloads when the log changes.
- An answer is relayed to the asking agent as `[queue Q7] answer: <action>`, typed into its session through herdr, only while that agent is idle or done. Otherwise the item stays pending and is retried. The runner does this when it is up; otherwise `queue tui` does. The delivery time is appended to the log as a `relay` event, and `queue status` shows it.
- **Relay agent instead of the TUI.** `queue.agent: <name>` names a declared agent (started with `start:` and the prompt in [docs/queue-agent.md](docs/queue-agent.md)) that brings items to the owner with Claude's question UI, so the owner answers wherever that Claude session reaches them (terminal, Remote Control, phone notifications). `push` and `ask_owner` wake it with `[queue] new Q7 ...` when it is idle. `queue answer` delivers the answer at once when the asking agent is idle; `queue relay` retries the rest (run it on a timer when no runner runs).
- `herdr-declare mcp` has `ask_owner` (same fields as `push`, returns the id at once so the agent keeps working) and `queue_status`; see [docs/mcp.md](docs/mcp.md).

- With the intercom on (below), answers go back as an inbox message from `queue` at once instead of being typed into the pane.

- `on_push` and the one-page `herdr-declare status` view (milestones, who is blocked on what, what needs the owner) are described in [docs/status.md](docs/status.md).

## Intercom (agent-to-agent inbox)

Agents message each other through an append-only inbox log instead of typing into each other's panes, so a message
never lands in an input box someone is typing in, and the front agent (the one the owner talks to) gets only what it
should read. Design and rationale: [docs/agent-intercom.md](docs/agent-intercom.md).

```yaml
intercom:
  path: .herdr-declared/inbox.jsonl   # absolute when agents run in worktrees; HERDR_DECLARE_INBOX overrides
  front: [chief-of-staff]            # never typed into
  liaison: liaison                   # optional: takes other agents' messages for a front agent, sends it digests
  direct: [queue, imessage]          # senders that skip the liaison
  notify: true
```

```
herdr-declare inbox send --to product "the plan is in plans/android.md"
herdr-declare inbox reply M12 "go"
herdr-declare inbox list | thread M9 | log [--follow] | relay
herdr-declare --root <repo> inbox install-hooks     # once per machine: Claude and Codex inbox hooks
```

The command was called `mail` before; `mail` still works as an alias (`mail inbox` is `inbox list`), an existing
`.herdr-declared/mail.jsonl` is still read when there is no `inbox.jsonl`, and `HERDR_DECLARE_MAIL` still works.

- Claude agents receive inbox messages through hooks: an `asyncRewake` waiter on `SessionStart` and `Stop` wakes the idle model
  with the message (the input box is not touched), and `UserPromptSubmit` picks up anything left.
- Codex agents pick up inbox messages at session start, prompt submission and before stopping a turn. Trust the hooks via `/hooks`.
  Idle Codex front agents wait for the next turn.
- Agents without a live waiter get it typed in only when idle, unfocused and not a front agent;
  otherwise it waits for `inbox relay` (the runner runs it every 15 s).
- Supervisor proposals, schedules and session loops aimed at a front agent go to the inbox too.
- The liaison runs with [docs/liaison-agent.md](docs/liaison-agent.md) as its system prompt.

## Machines

`machines:` declares Tart VMs (macOS by default, or Linux with `os: linux`; at most two macOS VMs per Mac). `herdr-declare machine up <name>` creates, boots, provisions and configures one; `plan` and `apply` do the same from the manifest. Everything below is optional.

```yaml
machines:
  dev:
    image: ghcr.io/cirruslabs/macos-tahoe-xcode:latest
    dirs: { work: ~/Git/vm-work/dev }
    provision:
      brew: [gh, node, tmux]
      casks: [google-chrome]      # brew install --cask, quarantine flag cleared so no Gatekeeper dialog
      herdr: true
    secrets:
      provider: gopass
      prefix: herdr-vm/dev
      names: [google-user, google-password]
    guest:
      hostname: dev
      ssh: key_only               # installs ~/.ssh/id_ed25519.pub (or ssh_pubkey: <path>), turns password logins off
      admin_password: rotate      # random, kept in gopass at <prefix>/admin-password, auto-login kept
      screensharing: off
      claude_preseed: true
      herdr_at_boot: true
      tcc:
      - { client: /opt/homebrew/bin/tart-guest-agent, services: [ScreenCapture, Accessibility] }
      - { client: /usr/bin/osascript, services: [Accessibility, AppleEvents] }
      browser:
        app: google-chrome
        profile: ~/.herdr-vm/chrome-profile
        cdp_port: 9222
        logins: [{ site: google, user: google-user, password: google-password }]
```

### The `guest:` block

Each key is an idempotent stage that runs after provision and secrets, in this fixed order, and is recorded in `state.json` under `guest.<stage>` with the declared value (a changed value runs again). A stage that fails stops the run, so the admin password is never rotated after a failed ssh stage. `tart exec` stays the control path whatever happens to ssh. Unknown keys are rejected by `validate`; `plan` lists every pending stage.

| Key | What it does |
| --- | --- |
| `hostname` | `scutil --set` LocalHostName, HostName and ComputerName. |
| `ssh: key_only` | Adds the Mac user's public key to `authorized_keys` (checked present), then writes `/etc/ssh/sshd_config.d/100-herdr-declare.conf` with `PasswordAuthentication no` and `KbdInteractiveAuthentication no`, vetted by `sshd -t`. sshd on macOS is socket activated, so new connections pick it up and open ones are untouched. |
| `screensharing: off` | Disables and boots out `com.apple.screensharing`. Quote it (`"off"`) or not, a bare `off` is accepted. |
| `claude_preseed: true` | Merges `hasCompletedOnboarding`, a theme (kept if set) and `hasTrustDialogAccepted` for each shared dir and each git repo one level below it into the guest's `~/.claude.json`. `machine up` reruns it each time so repos cloned later are trusted too. It also writes `~/.herdr-vm/machine` (the machine's name) and pre-accepts Claude's bypass-permissions confirmation (`skipDangerousModePermissionPrompt`): inside a marked guest, that guest's own manifest may give agents `permission_mode: bypassPermissions` without a `machine` key, since the whole VM is the sandbox. |
| `herdr_at_boot: true` | A LaunchAgent that runs `tmux new-session -d -s herdr herdr` at login unless herdr or that session already runs. It sets `MaterializeDatalessFiles`, so agents can open cloud-only files (Google Drive, iCloud); launchd turns that off for its jobs by default, and reads then fail with "Resource deadlock avoided". |
| `tcc` | Grants written into the system and user `TCC.db` with sqlite3 (services: ScreenCapture, Accessibility, AppleEvents with optional `target`, default `com.apple.systemevents`, ListenEvent, PostEvent, SystemPolicyAllFiles, Camera, Microphone). Needs SIP off in the guest; with SIP on the stage prints a warning, is skipped and retried next time. |
| `browser` | Chrome as a LaunchAgent (`--user-data-dir`, `--remote-debugging-port`, restarted after a crash) and Playwright MCP registered with `claude mcp add -s user playwright -- npx -y @playwright/mcp@latest --cdp-endpoint http://127.0.0.1:<port>`. A Chrome already answering on the port is left alone. |
| `browser.logins` | Signs a Google account into that Chrome over the debugging port. The secrets are read inside the guest from its own gopass (never argv, never printed; only URL paths are shown). Skipped when `myaccount.google.com` already loads signed in. On a `/challenge/` page it prints "approve the sign-in on your phone" and waits up to 3 minutes; if that passes, the stage stays pending for the next run. |
| `admin_password: rotate` | Needs `secrets`. A random 24 character password is made on the Mac and stored (stdin, never argv) at `<prefix>/admin-password`; the guest takes it through `sysadminctl` on a pty (the plain form fails without a secure token while still exiting 0), the result is verified by authenticating with it, then `/etc/kcpassword` is rewritten (XOR with the standard key) and `autoLoginUser` set so auto-login survives a reboot. The current password is the one already in gopass, else the image default. Done once, then recorded. The login keychain is not updated by a reset. |

### Linux guests

`os: linux` (default `macos`, so existing manifests are unchanged) brings a machine up from a Linux image such as `ghcr.io/cirruslabs/ubuntu:24.04` (ARM Ubuntu, login `admin`/`admin`, passwordless sudo). Linux machines are not counted in the two-macOS-VM cap.

```yaml
machines:
  govbot:
    driver: tart
    image: ghcr.io/cirruslabs/ubuntu:24.04
    os: linux
    cpu: 4
    memory: 8G
    disk: 40G
    display: none
    network: bridged:en0
    dirs: { work: ~/Git/vm-work/govbot }   # in the guest: /mnt/work
    provision:
      apt: [git, gh, jq, tmux]
      herdr: true
    secrets:
      provider: gopass
      prefix: herdr-vm/govbot
      names: [claude-token, github-token]
      env_vars: { CLAUDE_CODE_OAUTH_TOKEN: claude-token, GH_TOKEN: github-token }
    guest:
      hostname: govbot
      ssh: key_only
      herdr_at_boot: true
      claude_preseed: true
```

- **Control path.** The Cirrus Linux images install `tart-guest-agent`, so `tart exec` works as on macOS, and so do `machine exec`, `machine ssh` (a login bash) and the secrets sync. `ssh_user` still works as a fallback when the agent is missing, but it needs the Mac's public key already in the guest's `authorized_keys`.
- **provision.** `apt` runs `sudo -n apt-get update`, then `sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y <pkg>` for each package. `gh` is in Ubuntu 24.04's own archive; if a release has no candidate for it, GitHub's apt repository is added first. `herdr: true` installs Homebrew for Linux (under `/home/linuxbrew`, with its build prerequisites from apt), `brew install herdr`, Rust from brew, and then clones and builds herdr-declare inside the guest, as on macOS (no cross-compiled binary is shipped from the Mac). On both, it runs `herdr integration install claude`, so Claude panes report their status and session id to herdr (session loops need the id). It also installs Claude Code with the native installer (`curl -fsSL https://claude.ai/install.sh | bash`), as does `guest.claude_preseed`. `brew`, `npm`, `homebrew` and `run` work as on macOS (`run` commands go through a login bash). With `secrets`, `age` comes from apt and gopass from its latest release `.deb`.
- **Shared dirs.** Each `dirs` entry `<name>` is mounted at `/mnt/<name>`: a `guest` stage (`shares`, which runs even without a `guest:` block) adds the virtiofs automount (`com.apple.virtio-fs.automount`, at `/mnt/shared`) and a bind mount per dir to `/etc/fstab` (`nofail`), so it survives reboots. A dir cannot be called `shared`. `claude_preseed` trusts `/mnt/<name>` and the git repos one level below it.
- **guest.** `hostname` uses `hostnamectl set-hostname` (and tells cloud-init to keep it). `ssh: key_only` installs the key and the same `100-herdr-declare.conf` drop-in (it sorts before cloud-init's `50-cloud-init.conf`, and the first value wins), vetted by `sshd -t`, then reloads `ssh`. `herdr_at_boot` writes a systemd user unit (`~/.config/systemd/user/herdr.service`) that starts herdr in a detached tmux session, and turns on linger so it starts at boot without a login; list `tmux` under `provision.apt`.
- **Secrets.** The same flow as on macOS (a gopass sub-store per machine, the guest's own age key, an age-encrypted tar, `~/.herdr-vm/env` at mode 0600); on Linux the env file is sourced from `~/.profile`.
- **Refused on Linux** (with a message from `validate`): `provision.casks`, `ui`, `display: vnc` (Screen Sharing; `vnc-hypervisor` and `vnc_port` work, for a desktop installed with `provision.apt`), `guest.auto_login`, `guest.screensharing`, `guest.tcc`, `guest.browser` and `guest.admin_password`. `provision.apt` is refused on macOS. `machine screenshot` says so when there is no display.

### Moshi host access

With `moshi.host_access: true`, when `moshi-hook host setup` returns a one-time link it is sent to the Moshi inbox from the guest (`moshi-hook notify --strict`) and shown as a QR code opened on the Mac (`qrencode` if installed, else built in). The run then waits until the link expires for the claim. If it expires, a message says so, the stage stays pending and `machine up` still succeeds; the next run issues a fresh link. The link itself is never printed.

### UI automation (`display: vnc-hypervisor` and `ui:`)

Some screens inside a guest, such as Apple's sign-in panes, expose no accessibility tree, and scripting keystrokes from inside the guest runs into privacy prompts. `ui:` drives them from the Mac instead, the way Packer's tart builder types a `boot_command`: over VNC, as raw key and pointer events, reading the screen back with OCR.

- `display: vnc-hypervisor` starts the VM with `tart run --no-graphics --vnc-experimental`. That VNC server is Virtualization.framework's own: it needs no permission inside the guest and works before login. Tart prints `vnc://:<password>@127.0.0.1:<port>` (new password and port on every boot); herdr-declare keeps it in `.herdr-declared/machines/<name>/vnc.json` (mode 0600, directory 0700) and blanks the password in `run.log`. The password is never printed. `machine up` restarts a running VM whose `display`, `network` or `dirs` differ from what its `tart run` process was started with.
- `vnc_port: <port>` (1024-65535, unique across machines, only with `display: vnc-hypervisor`) gives the display a fixed address on the Mac. Tart's own port and password change on every boot, so `machine up` installs a per-machine user LaunchAgent (`io.github.herdr-declare.vnc.<name>`, `KeepAlive`) that runs `herdr-declare machine vnc-proxy <name>`: a small TCP proxy on `0.0.0.0:<vnc_port>` that, for each new connection, re-reads `vnc.json` and dials `127.0.0.1:<live port>`. `machine down` leaves the agent in place; connections simply fail while the VM is off. `machine vnc-proxy <name>` can also be run by hand.
- `machine vnc <name>` prints `vnc://<LocalHostName>.local:<vnc_port or live port>` and where the password lives. The password is only printed with `--show-password`. With `secrets.provider: gopass`, every boot also stores the new password at `<prefix>/vnc-password` (over stdin, never argv); otherwise it stays in `vnc.json`. Point a VNC app (for example Jump Desktop on a phone) at that address and enter the password from gopass.
- VNC from the hypervisor is not encrypted, and the proxy listens on all interfaces. Use it only on a trusted LAN or over a VPN, and do not forward the port to the internet.
- `machine screenshot <name>` uses that display when there is one (it works at the login window), else `screencapture` in the guest.
- The Mac needs Xcode's command line tools: the OCR helper (macOS Vision, `VNRecognizeTextRequest`) is compiled once with `swiftc` into `~/Library/Caches/herdr-declare/`.

`ui:` is a map of named sequences. Each has `run` (`once` on `machine up` until it completed once, `always` on every `machine up`, `manual` the default: only `machine ui`), an optional `check` (a guest shell command; exit 0 means already done, the sequence is skipped) and `steps`. A step is a map with one action:

| Step | What it does |
| --- | --- |
| `open: <url or bundle id or app path>` | `open` in the guest (`open -b` for a bundle id). |
| `wait_text: "<text>"` | Polls the screen every 2s until the text (case-insensitive substring) is seen. `timeout: 90s` (default 60s). |
| `click_text: "<text>"` | Waits for the text like `wait_text`, then clicks the center of the matched words. |
| `key: enter` | A key or chord: `enter`, `tab`, `esc`, `space`, `backspace`, `delete`, arrows, `home`, `end`, `pageup`, `pagedown`, `f1` to `f12`, a character, with `cmd+`, `ctrl+`, `alt+` (Option), `shift+`, for example `cmd+a`. |
| `type: "<text>"` | Literal, non-secret printable ASCII. |
| `type_secret: <name>` | A name from `secrets.names`, read from the Mac's gopass at `<prefix>/<name>` and typed. Never logged, never in argv, never echoed in an error. Must come right after a `click_text` step or a `wait_text` with `exact: true`; `validate` rejects it otherwise, so a loose substring match cannot gate a secret. |
| `wait: 2s` | Sleeps (`500ms`, `2s`, `1m`). |
| `notify: "<message>"` | Sent with `moshi-hook notify` in the guest when `moshi` is declared, else printed. |
| `expect_text_any: [a, b]` | Succeeds as soon as any text is on screen; fails after `timeout` (default 60s). |
| `ask: "<prompt>"` with `into: <var>` | Asks the human for a value, such as a 2FA code, and keeps it in memory only. See below. |
| `type_var: <var>` | Types the value an earlier `ask ... into: <var>` collected. Never logged. |

The three text steps (`wait_text`, `click_text`, `expect_text_any`) take matching options next to the action:

- `exact: true`: the whole OCR line must equal the text (case-insensitive, trimmed). `wait_text: "Password"` with `exact: true` does not match a "Forgot Password" button.
- `nth: 2` (1-based, reading order) or `pick: first|last|lowest|highest` (lowest and highest by position on screen) choose among several matches. Not together.
- `not_text: "<text>"`: the step fails at once, with a screenshot, if that text is on screen.

`ask` reads the answer from a terminal when stdin is one (hidden input). Otherwise it sends the prompt with `moshi-hook notify` in the guest when `moshi` is declared, prints the command to run, and polls `.herdr-declared/machines/<name>/answers/<var>` (mode 0600) until `timeout`. The command is `herdr-declare machine answer <machine> <var> <value>`, which writes that file. The answer file is deleted as soon as it is read, and the value is never logged or kept on disk.

When a wait fails, the sequence stops with a message naming the step and a screenshot is saved (mode 0600) under `.herdr-declared/machines/<name>/shots/`. Sequences are run with `herdr-declare machine ui <machine> <sequence>` (`--force` ignores `check`); `machine up` runs the `once` ones not yet recorded in `state.json` and the `always` ones, after the guest stages; `plan` lists the pending ones. `ui` needs `display: vnc-hypervisor`.

Example: sign in to an Apple Account in System Settings, with the Apple ID and password kept in gopass and an approval on the phone.

```yaml
machines:
  dev:
    image: ghcr.io/cirruslabs/macos-tahoe-xcode:latest
    display: vnc-hypervisor
    secrets:
      provider: gopass
      names: [icloud-id, icloud-password]
    ui:
      apple-account:
        run: manual
        check: "defaults read MobileMeAccounts Accounts 2>/dev/null | grep -q AccountID"
        steps:
        - open: x-apple.systempreferences:com.apple.systempreferences.AppleIDSettings
        - wait_text: "Email or Phone Number"
        - click_text: "required"           # the empty input's placeholder; the label does not focus it
        - type_secret: icloud-id
        - key: enter
        - wait_text: "Password"
          exact: true                      # whole line, so "Forgot Password" does not match
        - click_text: "required"
        - type_secret: icloud-password
        - key: enter
        - wait_text: "Two-Factor Authentication"
          timeout: 900s                    # Apple can take minutes to reach this screen
        - ask: "Apple sign-in code"
          into: code
        - type_var: code
        - wait_text: "Enter Mac Password"
        - click_text: "Password"
          exact: true
        - type_secret: admin-password
        - key: enter
        - expect_text_any: ["Apple Account"]
          timeout: 120s
```

This sequence signed a real Apple Account into a macOS 26 guest (Tart, `macos-tahoe-xcode`) on 2026-11-30, step by step. Pane wording changes between macOS releases, so check the texts against a screenshot first. iMessage sign-in in the same VM failed with "An unknown error occurred".

This sequence is documentation: it has not been run against a real Apple Account, and the pane's wording changes between macOS releases.

## Requirements

- macOS (Apple silicon for the VM features)
- herdr 0.9.5 or newer
- A Rust toolchain (stable) to build
- Optional: [Tart](https://tart.run) for `machines:`, [gopass](https://www.gopass.pw) for `secrets:`, Xcode command line tools for the OCR helper behind `ui:`

## License

MIT
