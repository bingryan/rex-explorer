# Rex Explorer — Orca sidebar plugin

A **Rex Fleet** panel for [Orca](https://github.com/stablyai/orca)'s right sidebar, backed by the
plugin's own worker: fleet status of Orca workspaces, agents with state badges, and agent session
history. Every row jumps to its target — workspace rows open the workspace, agent rows focus the
agent's terminal pane, and history rows resume the session and focus the new terminal.

## Install

From Orca:

```sh
orca plugin install bingryan/rex-explorer
```

Orca derives the publisher from the repository owner (`bingryan.rex-explorer`). The plugin needs
Orca `>=1.4.259`.

## What it shows

- **Workspaces** — every Orca workspace (worktrees and folders) with its branch, host label for
  non-local hosts, last-activity time, state badge (`working`, `needs you`, `done`, `active`,
  `inactive`) and an unread marker. Pressing a row opens the workspace.
- **Agents** — agents across workspaces grouped by workspace, sorted with needs-attention states
  (`working`, `blocked`, `waiting`) first, then `done`, newest state first. Each row shows its
  task title, age and state badge; rows without a terminal are disabled. Pressing a row focuses
  the agent's terminal.
- **History** — the 50 newest agent sessions with agent, branch, relative update time, message
  and token counts, and a `running` badge. Pressing a row resumes the session in a new terminal
  and focuses it; sessions with no workspace are disabled.

Only the three section fold states are persisted (`persist: 'plugin'`). The snapshot is rebuilt
on demand and debounced (~500 ms) after workspace and agent events.

## Capabilities

| Capability | Why |
| --- | --- |
| `workspace:read` | `workspace.list` (with status) and workspace events (`workspace.created`, `workspace.removed`, `workspace.changed`) |
| `agent:read` | `agents.list` per workspace and `agent.status.changed` |
| `history:read` | `agent.listSessions` for the History section |
| `workspace:write` | `workspace.open` and `terminal.focus` for row presses |
| `agent:launch` | `agent.resume` for resuming a history session |

## Development

Run from the repository root (the manifest lives at `orca-plugin.json`):

```sh
scripts/orca-types.sh           # regenerates .orca/types (committed) and repairs .orca/.gitignore
npx -y -p typescript@5 tsc -p plugins/orca  # type check panel, worker and tests
orca plugin test .              # panel + worker tests (orca/testing)
orca plugin check .             # renders the panel scenarios without runtime errors
orca plugin dev watch .         # load as a development plugin (needs approval in Orca), stream logs/reloads
```

`orca plugin validate .`, `orca plugin test .` and `orca plugin check .` do not need Orca's desktop
app. Reference details for authoring are in Orca's plugin reference docs.

## Versioning

The manifest `version` rides the rex-explorer release train: it matches `Cargo.toml` at release
time, and the release bump PR updates both.
