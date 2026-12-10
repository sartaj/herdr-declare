# Status view and queue.on_push

`herdr-declare status` gives the owner one view per managed repo: the bottom line, what needs the owner, who is blocked on what, milestones, and the latest daily summary.

## Manifest

```yaml
status:
  milestones: ceo/milestones.md   # relative to the repo root, or absolute
  daily_dir: ceo/daily            # optional: the newest *.md here is the latest daily summary
  out: /srv/status                # where --write and tick put index.html and status.md
  url: http://host:8080/status/   # optional, added to notifications
  notify: [say-it, --to, owner]   # optional: run once per blocked transition, message on stdin
  state_files:                    # optional: per-agent state file
    builder: employees/builder/state.md   # lines under "## Blocked" explain a block

queue:
  on_push: [./hand-to-phone.sh]   # optional: see below
```

`notify` and `on_push` are lists: the command and its arguments. Text is never put in argv.

## Milestones file

```
## M1 Name of milestone
status: on-track|at-risk|off-track|done
target: 2026-12-20
owner: agent-name
next: one line
blocked: one line or none
```

Parsing is lenient: unknown keys are ignored and missing keys are blank.

## Commands

```
herdr-declare status                 # markdown for a terminal
herdr-declare status --json          # the gathered data
herdr-declare status --watch         # clear and re-render every 30s
herdr-declare status --write [DIR]   # status.md + index.html (default DIR: status.out), only when changed
herdr-declare status tick            # the periodic entry point
```

An agent is blocked when herdr says so, or when it has an open queue item of kind decision or question. Needs you is the open queue items, high priority first, then oldest. If herdr cannot be reached, the agents section says so and still lists agents that have open queue items.

`index.html` is one self-contained page that follows the light or dark setting, reloads every 60 seconds and shows when it was updated. Writes go through a temp file and a rename, and only happen when the content changed (the timestamp is ignored).

## tick

Run `status tick` from a timer every 15 to 60 seconds, next to `queue relay` and `inbox relay`. Each run:

1. writes the page when it changed (when `status.out` is set);
2. runs `status.notify` once for each agent that became blocked since the last run, with `<agent> blocked: <reason>. <url>` on stdin. The last-seen set lives in `.herdr-declared/status-state.json`, so an agent that stays blocked is not announced again. The first run announces whatever is blocked at that moment;
3. runs the `queue.on_push` sweep.

## queue.on_push

When an item is pushed (`queue push` or the MCP `ask_owner` tool), the command starts detached with the item as JSON on stdin, the same shape as one element of `queue list --json`. The pusher never waits for it. Output goes to `.herdr-declared/queue-on-push.log`.

Ids already handed off are recorded in `.herdr-declared/queue-on-push.json`. `status tick` and `queue relay` hand off any open item that is not recorded, so nothing is lost across a restart, and items already open when `on_push` is first set are handed off too. A command that fails to start is retried on the next sweep.

`queue answer` refuses an item that is already answered, with a non-zero exit, so a late answer from another surface records nothing.
