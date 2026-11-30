# MCP server

`herdr-declare mcp` is a Model Context Protocol server over stdio (JSON-RPC 2.0, one JSON message per line). It lets a
parent Claude Code session control the machines declared in the manifest. It has no async runtime and holds no
state. Every machine tool shells out to this same binary's `machine ...` subcommand, always with the managed `--root`.
The queue tools read and append the owner-queue log directly. Logs go to stderr only.

## Register it

```
claude mcp add herdr-declare -- herdr-declare mcp
```

The server needs a managed repo, like most subcommands: pass `--root <dir>` (global flag, before `mcp`), set
`HERDR_DECLARE_ROOT`, or register it from inside the repo. For example:

```
claude mcp add herdr-declare -e HERDR_DECLARE_ROOT=/path/to/repo -- herdr-declare mcp
```

## Tools

| Tool | Arguments | Result |
| --- | --- | --- |
| `machine_list` | none | the `machine ls` output |
| `machine_up` | `name` | status text |
| `machine_down` | `name` | status text |
| `machine_reset` | `name` | status text (VM re-cloned, shared folder kept) |
| `machine_exec` | `name`, `argv` (array), optional `cwd`, `stdin`, `timeout_s` (default 120, max 1800) | JSON text: `stdout`, `stderr` (each capped at 64 KB, with `stdout_truncated` / `stderr_truncated`), `rc`, `timed_out` |
| `machine_screenshot` | `name` | an MCP `image` block (PNG, base64) |
| `machine_copy_in` | `name`, `host_path`, `guest_path` | confirmation text |
| `machine_copy_out` | `name`, `guest_path`, `host_path` | confirmation text |
| `vm_agent_send` | `machine`, `agent`, `text` | output of `herdr agent prompt` inside the VM |
| `vm_agent_read` | `machine`, `agent`, `lines` (default 60) | output of `herdr agent read` inside the VM |
| `ask_owner` | `title`, optional `body`, `options` (up to 6), `kind` (`decision`, `review`, `approval`, `question`, `fyi`), `priority` (`high`, `normal`), `agent` | JSON text `{"id":"Q7","status":"open"}`, returned at once; the agent keeps working and the answer is typed into its session later (see the README, Queue) |
| `queue_status` | `id` | JSON text: the item with `status` (`open`, `answered`, `relayed`), `answer`, `relayed_at` |

Tool failures return `isError: true` with a text message. They never end the server. Unknown tools and bad
JSON-RPC return protocol errors.

## Safety properties

- `vm_agent_send` and `vm_agent_read` only ever run `machine exec <machine> -- herdr agent ...`, so they reach the
  herdr inside the VM and never the host's herdr. All child argv values are built in one function that always
  starts with `machine <subcommand> <name>`.
- Host paths for `machine_copy_in` and `machine_copy_out` must be absolute, contain no `..`, and, after resolving
  symlinks, sit under the machine's declared shared folder (`machines.<name>.dirs`) or the plugin's state dir
  (the `HERDR_DECLARE_CONFIG_DIR` directory, default `~/.config/herdr-declare`). Copies are limited to 64 MB.
- Machine and agent names must be letters, digits, `.`, `_`, `-`, `:` with no leading dash.
- The server never reads or logs secret values. `machine secrets` is intentionally not a tool.

## What the server assumes about the `machine` subcommands

- `machine exec <name> -- <argv...>` forwards stdin and returns the guest exit code.
- `machine screenshot <name>` writes a PNG to stdout (or prints the path of a PNG file).
- `machine ls|up|down|reset` print status text and exit 0 on success.

## Test hook

`HERDR_DECLARE_MCP_SELF` replaces the binary the server runs for `machine ...` calls (default: the server's own
executable). It exists only so a stub can stand in for the subcommand during testing.
