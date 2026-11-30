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

## License

MIT
