# herdr-declare

Declarative control of a swarm of Claude Code agents running in herdr.

You describe your agents in one manifest (`.herdr-declared/.herdr-declare.yml`): who reports to whom, which worktree each one works in, their loops, skills and approval policy. herdr-declare makes herdr match it:

- `plan` shows what would change (`+` create, `~` update, `-` delete), read-only.
- `apply` creates what is new, updates what drifted and removes only what it created. A dirty worktree is never deleted; it is handed to the agent's lead.
- A supervisor keeps declared agents alive, re-arms idle ones and installs their loops.
- An event-driven runner subscribes to herdr events, so a blocked agent is handled at once instead of on a poll.
- Approval policies with tiers: routine calls are answered by policy, risky ones (push, merge, deploy, deletes, outbound network, edits to its own config) always wait for a human. Claude Code hooks first, reading the screen only as a fallback.

## Status

Alpha. It runs one real multi-agent setup today, and the manifest format still carries settings from that setup. A small generic example manifest and config for the remaining setup-specific defaults are next.

## Install

Requires herdr 0.9.5 or newer, Rust (stable) and macOS.

```sh
git clone https://github.com/sartaj/herdr-declare.git
cd herdr-declare
cargo build --release
herdr plugin link .
```

Or run `target/release/herdr-declare up`, which builds, links the plugin and records your repo.

## Use

From inside a repo that has `.herdr-declared/.herdr-declare.yml` (or pass `--root <dir>`):

```sh
herdr-declare validate
herdr-declare plan
herdr-declare apply
herdr-declare doctor
```

## Machines

`machines:` declares Tart macOS VMs (at most two per Mac). `herdr-declare machine up <name>` creates, boots, provisions and configures one; `plan` and `apply` do the same from the manifest. Everything below is optional.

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
| `claude_preseed: true` | Merges `hasCompletedOnboarding`, a theme (kept if set) and `hasTrustDialogAccepted` for each shared dir and each git repo one level below it into the guest's `~/.claude.json`. `machine up` reruns it each time so repos cloned later are trusted too. |
| `herdr_at_boot: true` | A LaunchAgent that runs `tmux new-session -d -s herdr herdr` at login unless herdr or that session already runs. |
| `tcc` | Grants written into the system and user `TCC.db` with sqlite3 (services: ScreenCapture, Accessibility, AppleEvents with optional `target`, default `com.apple.systemevents`, ListenEvent, PostEvent, SystemPolicyAllFiles, Camera, Microphone). Needs SIP off in the guest; with SIP on the stage prints a warning, is skipped and retried next time. |
| `browser` | Chrome as a LaunchAgent (`--user-data-dir`, `--remote-debugging-port`, restarted after a crash) and Playwright MCP registered with `claude mcp add -s user playwright -- npx -y @playwright/mcp@latest --cdp-endpoint http://127.0.0.1:<port>`. A Chrome already answering on the port is left alone. |
| `browser.logins` | Signs a Google account into that Chrome over the debugging port. The secrets are read inside the guest from its own gopass (never argv, never printed; only URL paths are shown). Skipped when `myaccount.google.com` already loads signed in. On a `/challenge/` page it prints "approve the sign-in on your phone" and waits up to 3 minutes; if that passes, the stage stays pending for the next run. |
| `admin_password: rotate` | Needs `secrets`. A random 24 character password is made on the Mac and stored (stdin, never argv) at `<prefix>/admin-password`; the guest takes it through `sysadminctl` on a pty (the plain form fails without a secure token while still exiting 0), the result is verified by authenticating with it, then `/etc/kcpassword` is rewritten (XOR with the standard key) and `autoLoginUser` set so auto-login survives a reboot. The current password is the one already in gopass, else the image default. Done once, then recorded. The login keychain is not updated by a reset. |

### Moshi host access

With `moshi.host_access: true`, when `moshi-hook host setup` returns a one-time link it is sent to the Moshi inbox from the guest (`moshi-hook notify --strict`) and shown as a QR code opened on the Mac (`qrencode` if installed, else built in). The run then waits until the link expires for the claim. If it expires, a message says so, the stage stays pending and `machine up` still succeeds; the next run issues a fresh link. The link itself is never printed.

## License

MIT
