# CLI JSON Contract

Every `rex-explorer` subcommand accepts the global flag `--format json|table`
(default `table`). The JSON output is the machine interface consumed by the
Rex Lua adapter via `rex.json.decode` (spec §6.2) — it is the V3 contract.

**Rules** (relied on by all consumers):

- **Success**: exit code `0`, stdout is exactly **one parseable JSON document**.
- **Failure**: nonzero exit code (currently `1`), human-readable error on
  **stderr**; stdout stays empty — no partial JSON is ever emitted.
- **Field names** are stable, lowercase `snake_case`. Programs must treat the
  key sets as fixed: optional values are `null`, never omitted.
- **Timestamps** are RFC 3339 strings (UTC), e.g. `"2026-12-15T10:30:00.123456Z"`.
- **IDs** are string UUIDs (`"40abfc47-a978-40a7-a98f-2d0b2c623c10"`).
- Table output is for humans only and carries **no** contract.

---

## Project record

Emitted by `add`, `rename`, `open`, `favorite`, `info`, and as an array by
`list` and `search`.

| Field           | Type             | Notes                                   |
|-----------------|------------------|-----------------------------------------|
| `id`            | string (UUID)    | stable identifier                       |
| `name`          | string           | unique within the registry              |
| `description`   | string \| null   |                                         |
| `root_path`     | string           | canonical project directory path        |
| `created_at`    | string (RFC3339) |                                         |
| `updated_at`    | string (RFC3339) | bumped on every mutation                |
| `last_opened_at`| string \| null   | set by `open`                           |
| `favorite`      | boolean          |                                         |
| `available`     | boolean          | root path exists on disk right now      |
| `metadata`      | object \| null   | plugin-contributed metadata             |

```json
{
  "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
  "name": "sandx",
  "description": null,
  "root_path": "/Users/x/Projects/sandx",
  "created_at": "2026-12-15T10:30:00.123456Z",
  "updated_at": "2026-12-15T10:31:00.654321Z",
  "last_opened_at": "2026-12-15T10:31:00.654321Z",
  "favorite": true,
  "available": true,
  "metadata": null
}
```

> `list --facts` adds two further fields to the listing row
> (`repositories`, `facts`). Additions are additive; existing fields stay.

## Listing row (`list`)

`rex-explorer list [--format json]` emits an array of **listing rows**: the
Project record flattened, plus one extra field:

| Field  | Type                            | Notes           |
| ----- | ------------------------------ | --------------- |
| `open` | `null` or `{"session_label": string}` | Stored session-label snapshot (written by `open --rex`). NO liveness claim: the Lua side must cross-check live Rex sessions at query time; an expired label means "treat as closed" (spec §6.1). |

```json
[
  {
    "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
    "name": "sandx",
    "description": null,
    "root_path": "/Users/x/Projects/sandx",
    "created_at": "2026-12-15T12:00:00.000000Z",
    "updated_at": "2026-12-15T12:00:00.000000Z",
    "last_opened_at": null,
    "favorite": false,
    "available": true,
    "metadata": null,
    "open": { "session_label": "sandx" }
  }
]
```

## Repository record

Emitted by `repo add` and as an array by `repo list`.

| Field            | Type             | Notes            |
|------------------|------------------|------------------|
| `id`             | string (UUID)    |                  |
| `root_path`      | string           | canonical path   |
| `remote_url`     | string \| null   |                  |
| `default_branch` | string \| null   |                  |
| `created_at`     | string (RFC3339) |                  |
| `updated_at`     | string (RFC3339) |                  |

```json
{
  "id": "9d1f2d3a-1111-4c22-8e6b-4a4b4b4b4b4b",
  "root_path": "/Users/x/Projects/sandx/control-api",
  "remote_url": null,
  "default_branch": null,
  "created_at": "2026-12-15T10:30:00.123456Z",
  "updated_at": "2026-12-15T10:30:00.123456Z"
}
```

## Mutation record

Emitted by mutations that have no natural record left to print:
`remove`, `repo remove`, `refresh`.

| Field    | Type             | Notes                                              |
|----------|------------------|----------------------------------------------------|
| `ok`     | boolean          | always `true` on success                           |
| `action` | string           | `"remove"` \| `"repo-remove"` \| `"refresh"`       |
| `id`     | string \| null   | target UUID, `null` when the action has no target  |

```json
{ "ok": true, "action": "remove", "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10" }
```

---

## list

`rex-explorer list [--format json]` — array of Project records (availability
is refreshed before printing). Empty registry → `[]`.

```json
[]
```

### `list --facts`

`rex-explorer list --format json --facts` adds:

| Field          | Type   | Notes |
|----------------|--------|-------|
| `facts`        | object | `{ "subtitle_parts": string[], "detail_parts": string[] }` — every declared plugin fact merged in `(priority, id)` order. Lua only joins; it never computes. |
| `repositories` | array  | One entry per repository (see below). |

```json
{
  "name": "sandx",
  "facts": {
    "subtitle_parts": ["main", "2 modified", "1 ahead"],
    "detail_parts": ["2 repos", "last commit 3f2c1a9 Fix login"]
  },
  "repositories": [
    { "name": "control-api", "branch": "main", "dirty": 2, "ahead": 1, "behind": 0 }
  ]
}
```

`repositories` and the git facts (task 2.2 design decision):

- The array starts from the **registry** (`repo add` associations). Those
  entries carry `branch` / `dirty` / `ahead` / `behind` as `null` when the git
  plugin is not installed, not active, or when the directory is not a Git work
  tree.
- The git plugin publishes a structured fact whose id — `git.repo_status`
  (`rex_explorer_official_plugins::git::REPOSITORIES_FACT_ID`) — is honoured by
  the CLI: each of its `detail_parts` is a JSON object
  `{"name","branch","dirty","ahead","behind"}` (`ahead`/`behind` are `null`
  without an upstream). The CLI fills the matching registry entry (matched by
  `name`) and appends probed repositories the registry does not know about
  (e.g. a project root that is itself a Git work tree, or its immediate child
  repositories). Malformed parts are ignored.
- That structured fact is **excluded** from `facts.subtitle_parts` /
  `facts.detail_parts`: rows never contain raw JSON.
- The human-readable git pieces (`main`, `2 modified`, `1 ahead`,
  `last commit <sha> <subject>`) ride the `git.status_line` fact.

Ordering of `repositories`: registry order first, then probed-only repositories
in probe order (project root, or child directories sorted by name, capped at
8).

## search

`rex-explorer search <term> [--format json]` — array of Project records whose
name or description contains `term` (case-insensitive). No hits → `[]`.

```json
[]
```

## add

`rex-explorer add <path> [--name NAME] [--format json]` — registers the
directory and prints the Project record. Duplicate path returns the existing
record (idempotent, exit 0). Missing path → exit 1, stderr
`Error: path does not exist: <path>`.

```json
{
  "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
  "name": "sandx",
  "description": null,
  "root_path": "/Users/x/Projects/sandx",
  "created_at": "2026-12-15T10:30:00.123456Z",
  "updated_at": "2026-12-15T10:30:00.123456Z",
  "last_opened_at": null,
  "favorite": false,
  "available": true,
  "metadata": null
}
```

## rename

`rex-explorer rename <name-or-id> <new-name> [--format json]` — renames and
prints the updated Project record. `id` and `root_path` stay stable. Unknown
project → exit 1, stderr `Error: project not found: <name-or-id>`. Empty new
name → exit 1, stderr `Error: configuration error: project name must not be empty`.

```json
{ "id": "…", "name": "sandx-v3", "…": "… (Project record)" }
```

## remove

`rex-explorer remove <id> [--format json]` — deletes the registration (files
on disk are never touched) and prints a mutation record. Unknown id → exit 1,
stderr `Error: project not found: <id>`. Malformed id → exit 1, stderr
`Error: invalid project id: <id>`.

```json
{ "ok": true, "action": "remove", "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10" }
```

## open

`rex-explorer open <name-or-id> [--format json]` — marks the project opened
(`last_opened_at` set) and prints the Project record. `root_path` is the
machine-usable project path; in `table` mode it is the only stdout line.

Plain `open` **never touches Rex** (spec §10): opening the Rex session is the
Lua adapter's job. The legacy `--rex` flag still works; in JSON mode its
`opened Rex window: <window-id>` notice goes to **stderr** so stdout remains a
single JSON document.

```json
{
  "id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
  "name": "sandx",
  "description": null,
  "root_path": "/Users/x/Projects/sandx",
  "created_at": "2026-12-15T10:30:00.123456Z",
  "updated_at": "2026-12-15T10:31:00.654321Z",
  "last_opened_at": "2026-12-15T10:31:00.654321Z",
  "favorite": false,
  "available": true,
  "metadata": null
}
```

## open-file

`rex-explorer open-file --project <name-or-id> --path <rel> --session <session>
[--anchor <block>] [--side left|right] [--format json]` — opens a regular file
relative to the project root in the content-area viewer for the action's
session. The viewer pane is reused when it is already open in the target
window; otherwise it is created beside the panel (or beside `--anchor` when
there is no panel). `--side` is the panel side used when no per-session stored
side exists. Paths with `.` or `..` components, or an absolute path, are
refused before Rex is contacted. Exit 1 with a stderr message on any failure;
stdout stays empty.

| Field | Type | Notes |
|---|---|---|
| `ok` | boolean | always `true` on success |
| `project_id` | string | resolved project UUID |
| `root_path` | string | resolved project root |
| `path` | string | the relative path opened |
| `viewer_block_id` | string | the Rex block running the viewer |
| `reused` | boolean | `true` when an existing viewer accepted the request |

```json
{
  "ok": true,
  "project_id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
  "root_path": "/Users/x/Projects/sandx",
  "path": "src/lib.rs",
  "viewer_block_id": "block:01a2…",
  "reused": false
}
```

## info

`rex-explorer info <name-or-id> [--format json]` — prints one Project record
without mutating anything.

```json
{ "id": "…", "name": "sandx", "…": "… (Project record)" }
```

## favorite

`rex-explorer favorite <name-or-id> [--format json]` — toggles the flag and
prints the updated Project record (`favorite` reflects the new state).

```json
{ "id": "…", "favorite": true, "…": "… (Project record)" }
```

## files

`rex-explorer files (--project <name-or-id> | --session <session>)
[--query <text>] [--format json]` — lists a project's regular files as sorted
relative paths for quick-open. `--project` wins; without it, `--session`
resolves the stored panel selection, and a missing or stale selection is a
successful answer with null project fields and no files. Hidden entries are
skipped, directory symlinks are cycle-checked, descent stops at depth 12, and
the list is capped at 2,000 paths (`total` remains the full match count).
`--query` is a case-insensitive substring filter applied before capping.
Table output prints one path per line, or `no selected project`.

| Field | Type | Notes |
|---|---|---|
| `project_id` | string \| null | `null` when no project was selected/resolved |
| `project_name` | string \| null | `null` with `project_id` |
| `root_path` | string \| null | project root, `null` with `project_id` |
| `query` | string \| null | echoed filter or `null` |
| `files` | array of strings | sorted relative paths, capped at 2,000 |
| `total` | number | all matching paths before the cap |
| `truncated` | boolean | `true` when `total > files.length` |

```json
{
  "project_id": "40abfc47-a978-40a7-a98f-2d0b2c623c10",
  "project_name": "sandx",
  "root_path": "/Users/x/Projects/sandx",
  "query": null,
  "files": ["README.md", "src/lib.rs"],
  "total": 2,
  "truncated": false
}
```

An unavailable project path, unknown explicit project, or invocation with
neither `--project` nor `--session` exits 1 with a stderr message and no JSON.

## discover

`rex-explorer discover [--format json]` — scans configured discovery roots and
prints an array of candidates. **Never auto-registers.**

| Field               | Type    | Notes                              |
|---------------------|---------|------------------------------------|
| `path`              | string  | canonical directory path           |
| `name`              | string  | directory basename                 |
| `is_git`            | boolean | contains a `.git` entry            |
| `already_registered`| boolean | path already in the registry       |

```json
[
  {
    "path": "/Users/x/Projects/sandx",
    "name": "sandx",
    "is_git": true,
    "already_registered": false
  }
]
```

## refresh

`rex-explorer refresh [--format json]` — recomputes availability of every
registered project and prints a mutation record with `id: null`, plus the
`unavailable` count (the Lua adapter's confirm line shows it).

```json
{ "ok": true, "action": "refresh", "id": null, "unavailable": 0 }
```

## repo add

`rex-explorer repo add <name-or-id> <path> [--remote-url URL] [--default-branch B] [--format json]`
— associates the repository directory with the project and prints the
Repository record.

```json
{
  "id": "9d1f2d3a-1111-4c22-8e6b-4a4b4b4b4b4b",
  "root_path": "/Users/x/Projects/sandx/control-api",
  "remote_url": null,
  "default_branch": null,
  "created_at": "2026-12-15T10:30:00.123456Z",
  "updated_at": "2026-12-15T10:30:00.123456Z"
}
```

## repo list

`rex-explorer repo list <name-or-id> [--format json]` — array of Repository
records. None → `[]`.

```json
[]
```

## repo remove

`rex-explorer repo remove <name-or-id> <repo-id> [--format json]` — removes
the association (files untouched) and prints a mutation record. Unknown
project → `Error: project not found: …`; unknown repo id →
`Error: project not found: repository <repo-id> on project <project-id>`;
malformed repo id → `Error: invalid repository id: <repo-id>`.

```json
{ "ok": true, "action": "repo-remove", "id": "9d1f2d3a-1111-4c22-8e6b-4a4b4b4b4b4b" }
```

## plugin list

`rex-explorer plugin list [--no-sync] [--format json]` — array of discovered plugins
(user directory, shadowing bundled copies). Missing plugins dir → `[]`, exit 0.
By default a newer bundled plugin replaces an older user copy of the same id; the previous copy
is kept as `<id>.upgraded-<timestamp>`, upgrade notices go to stderr, and `--no-sync` skips the
upgrade for that invocation. `REX_EXPLORER_PLUGIN_NO_SYNC=1` skips it everywhere.

| Field           | Type             | Notes                                 |
|-----------------|------------------|---------------------------------------|
| `id`            | string           | manifest plugin id                    |
| `manifest_path` | string           | absolute `plugin.toml` path           |
| `status`        | string           | `"valid"` \| `"invalid"`              |
| `enabled`       | boolean          | merged from the database              |
| `name`          | string \| null   | `null` when the manifest is invalid   |
| `version`       | string \| null   |                                       |
| `api_version`   | string \| null   |                                       |
| `error`         | string \| null   | validation error for invalid manifests|
| `origin`        | string           | `"bundled"` \| `"user"` \| `"bundled-over-user"` (user copy upgraded from bundled) |

```json
[
  {
    "id": "rex-explorer.git",
    "manifest_path": "/Users/x/.local/share/rex-explorer/plugins/git/plugin.toml",
    "status": "valid",
    "enabled": true,
    "name": "Git Integration",
    "version": "0.2.0",
    "api_version": "1",
    "error": null,
    "origin": "user"
  }
]
```

## plugin info

`rex-explorer plugin info <id> [--format json]` — one plugin's manifest merged
with its enabled state. Unknown or invalid plugin → exit 1, stderr
`Error: plugin not found: <id>`.

| Field           | Type             | Notes                                   |
|-----------------|------------------|-----------------------------------------|
| `id`            | string           |                                         |
| `name`          | string           |                                         |
| `version`       | string           |                                         |
| `api_version`   | string           |                                         |
| `description`   | string \| null   |                                         |
| `author`        | string \| null   |                                         |
| `entrypoint`    | object           | `{ "command": string, "args": string[] }` |
| `capabilities`  | object           | capability booleans (includes `pane_launch`) |
| `permissions`   | object           | `{ filesystem: string[], process_execution: bool, network: bool }` |
| `views`         | array            | API v2 view declarations (`id`, `title`, `refresh_secs`) |
| `env_passthrough` | string[]       | manifest-requested env names             |
| `env_passthrough_unapproved` | string[] | names not approved for this plugin (omitted when empty) |
| `manifest_path` | string           |                                         |
| `enabled`       | boolean          |                                         |

```json
{
  "id": "rex-explorer.git",
  "name": "Git Integration",
  "version": "0.2.0",
  "api_version": "1",
  "description": "Branch and dirty-count facts",
  "author": "rex-explorer",
  "entrypoint": { "command": "rex-explorer-plugin-git", "args": ["--stdio"] },
  "capabilities": {
    "project_actions": false,
    "project_metadata": true,
    "ui_contributions": true,
    "lifecycle_hooks": false
  },
  "permissions": {
    "filesystem": ["project-repositories"],
    "process_execution": false,
    "network": false
  },
  "manifest_path": "/Users/x/.local/share/rex-explorer/plugins/git/plugin.toml",
  "enabled": true
}
```

## plugin enable / plugin disable

`rex-explorer plugin (enable|disable) <id> [--format json]` — flips the
persisted enabled state and prints the plugin status record. Unknown plugin →
exit 1, stderr `Error: plugin not found: <id>`.

| Field             | Type     | Notes                                           |
|-------------------|----------|-------------------------------------------------|
| `id`              | string   | plugin id                                       |
| `enabled`         | boolean  | new state                                       |
| `env_passthrough` | string[] | approved env names recorded on enable (omitted when empty) |

```json
{ "id": "rex-explorer.git", "enabled": false }
```

## plugin install

`rex-explorer plugin install <path-or-bundled-id> [--force] [--format json]` — copies a
plugin directory (or a bundled plugin resolved by id, e.g. `github`) into the user
plugins directory, records the manifest's `env_passthrough` names as approved, and prints:

| Field     | Type   | Notes                        |
|-----------|--------|------------------------------|
| `id`      | string |                              |
| `name`    | string |                              |
| `version` | string |                              |
| `path`    | string | installed directory          |

```json
{ "id": "docker", "name": "Docker Integration", "version": "0.1.0", "path": "/Users/x/.local/share/rex-explorer/plugins/docker" }
```

## plugin remove

`rex-explorer plugin remove <id> [--format json]` — deletes a user-installed
plugin directory and its persisted state; bundled plugins are refused
(`Error: bundled plugin cannot be removed: <id>`).

| Field  | Type   | Notes               |
|--------|--------|---------------------|
| `id`   | string | plugin id           |
| `path` | string | removed directory   |

```json
{ "id": "docker", "path": "/Users/x/.local/share/rex-explorer/plugins/docker" }
```

## plugin validate

`rex-explorer plugin validate <path> [--format json]` — validates a manifest
file or directory. Invalid manifests still print JSON — with exit code `1`.

| Field      | Type             | Notes                          |
|------------|------------------|--------------------------------|
| `valid`    | boolean          |                                |
| `manifest` | object \| null   | full manifest when valid        |
| `error`    | string \| null   | validation error when invalid  |

```json
{ "valid": true, "manifest": { "plugin": { "id": "docker", "…": "…" } }, "error": null }
```

## plugin actions

`rex-explorer plugin actions [--format json]` — the palette actions active
plugins declare (V3 spec §8.1). One bounded collection pass over
`ui.get_contributions`; a plugin that stalls or misbehaves contributes
nothing and the command still exits 0. No plugins, or none declaring
actions, yields `[]`.

| Field       | Type   | Notes                                              |
|-------------|--------|----------------------------------------------------|
| `id`        | string | the action id, and the `command.execute` command_id |
| `title`     | string | what the palette row shows                         |
| `priority`  | number | ascending; ties break on `id`                      |
| `plugin_id` | string | the declaring plugin, which routes the run         |

```json
[
  { "id": "git.action.status", "title": "Git: Status", "priority": 30, "plugin_id": "git" }
]
```

Only ids the manifest declares under `[plugin.contributions] actions` are
listed — a title for an undeclared id would fail on execute, so it is
dropped at collection time. A page is never required: the palette has none.

## plugin run

`rex-explorer plugin run <command_id> [--project <ID_OR_NAME>] [--args <JSON>]`
— runs one action through its declaring plugin's `command.execute` and
prints the plugin's result verbatim.

| Input      | Effect                                                        |
|------------|---------------------------------------------------------------|
| `--project`| Resolved first (a typo exits 1 before any plugin runs); passed as `args.root_path` plus `project_id` |
| `--args`   | Extra `command.execute` params, a JSON object (default `{}`)  |

An id no plugin declares exits 1 with `Error: no plugin declares the action
<id>`. The permission policy's confirmation hook still applies, exactly as
for any other `command.execute`.

```json
{ "result": { "message": "branch main: 0 staged, 7 unstaged, 1 untracked" } }
```

---

## panel --snapshot

`rex-explorer panel --snapshot [--session <SESSION>] [--project <NAME_OR_ID>]`
prints one JSON object and exits (always JSON, no `--format` flag):

| Field | Type | Notes |
|-------|------|-------|
| `version` | number | currently `1` |
| `generated_at` | number | Unix seconds |
| `session_id` | string or null | the session whose panel data this is |
| `sessions` | array or null | live `rex ls` snapshot: `label`, `session_id`, `current`, `tabs` (`label`, `title`, `window_id`, `active`, raw `status`, `logo`, optional `first_seen`, optional `blocks` with `block_id`, `label`, `title`, `status`, `logo`, `first_seen`, `parent_block_id`); `null` means Rex could not be asked. `parent_block_id` is explicit Rex provenance when supplied, otherwise inferred from the tiled split layout or the previous active tab's focused block |
| `agents` | array | flattened agent rows from non-chrome blocks (or tab fallback): `session_id`, `window_id`, `block_id`, `label`, `title`, raw `status`, `logo`, `first_seen`, `parent_block_id` |
| `projects` | array | registered projects with nested repositories |
| `selected_project` | string or null | selected project name |
| `selected` | object or null | selected project detail: `name`, `path`, `session_label`, `repositories` |
| `history` | array | recent local agent sessions (same shape as `history` command, up to 20) |

Raw Program Status `status` strings (`idle`, `working`, `done`, `blocked`,
`error`, or unknown/verbatim) are preserved; the UI's marks/labels and
urgency grouping are presentation only.

## history

`rex-explorer history [--limit N] [--format json]` lists recent local agent
sessions read-only from their local transcript files and usage databases
(newest first, default limit 20): Claude Code (`~/.claude/projects`), Codex
(`~/.codex/{sessions,archived_sessions}`), omp (`~/.omp`), Goose, grok,
droid, opencode, and cline. Each JSON row has `id`, `agent` (`claude`,
`codex`, `omp`, `goose`, `grok`, `droid`, `opencode`, or `cline`), `cwd`
(string or null), `title` (custom title or cleaned first user prompt),
`last_active` (file mtime as Unix seconds), `tokens` (number), `cost`
(number or null: magpie gateway credits when > 0, else native recorded
cost), and `model` (string or null: the agent's recorded model, or the
magpie served model when it wins). Injected/system prompts, sidechains, and
Codex subagents are skipped; transcript copies are never created.

## skill

`rex-explorer skill` prints the embedded agent guide (`skill/SKILL.md`) as
Markdown text and exits 0.

## git status

`rex-explorer git status --repo <path> [--format json]` — repository context
and working-tree status. `--repo` accepts any path inside the work tree.

| Field        | Type              | Notes |
|--------------|-------------------|-------|
| `root`       | string            | work tree root |
| `git_dir`    | string            | absolute git dir (worktree-specific for linked worktrees) |
| `head`       | object            | `{kind, branch, oid}`; `kind` is `branch`, `detached`, or `unborn`; `branch` and `oid` are `null` when absent |
| `upstream`   | object \| null    | `{name, ahead, behind}` or `null` when no upstream |
| `staged`     | array             | `FileChange` records (index vs HEAD) |
| `unstaged`   | array             | `FileChange` records (work tree vs index) |
| `untracked`  | array of strings  | repository-relative paths |
| `conflicted` | array of strings  | repository-relative paths |

`FileChange` record:

| Field       | Type           | Notes |
|-------------|----------------|-------|
| `path`      | string         | repository-relative path (new path for renames) |
| `old_path`  | string \| null | previous path for renames/copies |
| `kind`      | string         | `added`, `modified`, `deleted`, `renamed`, `copied`, or `type_changed` |
| `additions` | number \| null | `null` for binary files or when no line stats apply |
| `deletions` | number \| null | `null` for binary files or when no line stats apply |
| `binary`    | boolean        | |

```json
{
  "root": "/abs/repo",
  "git_dir": "/abs/repo/.git",
  "head": { "kind": "branch", "branch": "main", "oid": null },
  "upstream": { "name": "origin/main", "ahead": 1, "behind": 0 },
  "staged": [],
  "unstaged": [
    {
      "path": "src/lib.rs",
      "old_path": null,
      "kind": "modified",
      "additions": 2,
      "deletions": 1,
      "binary": false
    }
  ],
  "untracked": ["notes.txt"],
  "conflicted": []
}
```

## git log

`rex-explorer git log --repo <path> [--limit N] [--skip N] [--all] [--format json]`
— one page of commits in `--date-order` (defaults: limit `200`, skip `0`;
without `--all` only commits reachable from HEAD are included).

| Field      | Type           | Notes |
|------------|----------------|-------|
| `commits`  | array          | `GitCommit` records |
| `refs`     | array          | `GitRef` records (HEAD, local/remote branches, tags) |
| `head`     | string \| null | 40-hex HEAD commit, `null` on an unborn branch |
| `has_more` | boolean        | more commits exist after this page |

`GitCommit` record:

| Field          | Type           | Notes |
|----------------|----------------|-------|
| `id`           | string         | 40-hex commit id |
| `parents`      | array of strings | 40-hex ids, ordered |
| `author_name`  | string         | |
| `author_email` | string \| null | |
| `author_time`  | string         | RFC 3339 UTC |
| `subject`      | string         | |
| `body`         | string \| null | `null` in log pages; populated by `git show` |

`GitRef` record: `{ "name": string, "kind": "head"|"local_branch"|"remote_branch"|"tag", "target": "<40 hex>" }`.

```json
{
  "commits": [
    {
      "id": "017dfeb70ff052f36579c4ae32a68d0b94cdf351",
      "parents": ["ef0eb35f3c4b032a91fec7b595fc4987a8945bff"],
      "author_name": "Test Author",
      "author_email": "test@example.com",
      "author_time": "2024-01-01T00:16:00Z",
      "subject": "commit L",
      "body": null
    }
  ],
  "refs": [
    { "name": "HEAD", "kind": "head", "target": "017dfeb70ff052f36579c4ae32a68d0b94cdf351" },
    { "name": "main", "kind": "local_branch", "target": "017dfeb70ff052f36579c4ae32a68d0b94cdf351" }
  ],
  "head": "017dfeb70ff052f36579c4ae32a68d0b94cdf351",
  "has_more": false
}
```

## git show

`rex-explorer git show --repo <path> --sha <oid> [--format json]` — one
commit with its full body and changed files (merge commits are diffed
against their first parent).

| Field    | Type  | Notes |
|----------|-------|-------|
| `commit` | object | `GitCommit` record (with `body` populated) |
| `files`  | array | `FileChange` records |

```json
{
  "commit": {
    "id": "aeb587cc71652006c543d204487facd3f5f0d690",
    "parents": ["3c6d7a874f4ab5eeded283243fda4547ca4af11f"],
    "author_name": "Test Author",
    "author_email": "test@example.com",
    "author_time": "2024-01-01T00:14:00Z",
    "subject": "commit K",
    "body": null
  },
  "files": [
    {
      "path": "k.txt",
      "old_path": null,
      "kind": "added",
      "additions": 1,
      "deletions": 0,
      "binary": false
    }
  ]
}
```

## git refs

`rex-explorer git refs --repo <path> [--format json]` — refs and stashes.

| Field     | Type  | Notes |
|-----------|-------|-------|
| `refs`    | array | `GitRef` records (annotated tags peeled to the commit) |
| `stashes` | array | `{name, author_time, subject}`; `name` is the reflog selector (`stash@{0}`), `author_time` RFC 3339 UTC |

```json
{
  "refs": [
    { "name": "v0.3.0", "kind": "tag", "target": "ef0eb35f3c4b032a91fec7b595fc4987a8945bff" }
  ],
  "stashes": [
    { "name": "stash@{0}", "author_time": "2024-01-01T00:20:00Z", "subject": "On main: wip" }
  ]
}
```

## git worktrees

`rex-explorer git worktrees --repo <path> [--format json]` — worktrees of the
repository with per-worktree dirty/upstream summaries. Read-only.

| Field       | Type   | Notes |
|-------------|--------|-------|
| `root`      | string | resolved work tree root of `--repo` |
| `worktrees` | array  | worktree records, main first |

Worktree record:

| Field         | Type           | Notes |
|---------------|----------------|-------|
| `path`        | string         | absolute worktree path |
| `head`        | string \| null | 40-hex HEAD commit, `null` when unborn/bare |
| `branch`      | string \| null | short branch name, `null` when detached/bare |
| `detached`    | boolean        | |
| `bare`        | boolean        | |
| `locked`      | string \| null | lock reason (empty string when locked without one) |
| `prunable`    | string \| null | prune reason when the admin entry is stale |
| `is_main`     | boolean        | first record (the main worktree) |
| `is_current`  | boolean        | path matches the repository context root |
| `dirty_count` | number \| null | staged + unstaged + untracked + conflicted entries; `null` when `summary_error` is `true` |
| `ahead`       | number \| null | commits ahead of upstream, `null` without upstream or when `summary_error` is `true` |
| `behind`      | number \| null | commits behind upstream, `null` without upstream or when `summary_error` is `true` |
| `missing`     | boolean        | worktree directory no longer exists on disk |
| `summary_error` | boolean      | `true` when the per-worktree status summary failed; the row is still listed with `null` counts |

```json
{
  "root": "/abs/repo",
  "worktrees": [
    {
      "path": "/abs/repo",
      "head": "017dfeb70ff052f36579c4ae32a68d0b94cdf351",
      "branch": "main",
      "detached": false,
      "bare": false,
      "locked": null,
      "prunable": null,
      "is_main": true,
      "is_current": true,
      "dirty_count": 0,
      "ahead": null,
      "behind": null,
      "missing": false,
      "summary_error": false
    }
  ]
}
```

On failure the five commands exit non-zero with empty stdout and stderr
`Error: git <subcommand> failed: <GitError kind>: <message>` (kinds:
`GitNotFound`, `NotARepository`, `Timeout`, `LockHeld`, `Conflict`, `Failed`,
`Parse`, `Io`).

## git-workspace-open

`rex-explorer git-workspace-open --session <id> --repo <path> [--view changes|file-diff|graph|reflog|commit|worktrees|checkout|session-changes] [--sha <oid>] [--file <path>] [--side staged|unstaged] [--worktree <path>] [--worktree-action remove] [--branch <name>] [--block <block-id>] [--format json]`
— find the active window's floating layer labelled `rex-explorer git`,
restore and focus it, and send a `navigate` request over its control socket;
when no such layer exists, create it with `session.new_layer` running
`rex-explorer git-workspace` at the requested target. The command always
prints JSON (`--format` is accepted as a global flag). `--view file-diff`
requires `--file`; `--view commit` requires `--sha`; `--view checkout`
requires `--branch` and routes a branch-checkout confirmation to the pane;
`--worktree-action remove` requires `--view worktrees` and starts the
worktree-remove confirmation for `--worktree` (an absolute path);
`--view session-changes` requires `--block`. The pane's
own view also supports commit actions (compare with HEAD/working tree,
revert, cherry-pick, checkout), amend, sync (fetch/pull/push), worktree
add/remove/prune, and the in-progress operation banner; these are
interactive and have no CLI JSON command or write surface.

| Field      | Type    | Notes |
|------------|---------|-------|
| `layer_id` | string  | floating layer id |
| `block_id` | string  | workspace pane block id |
| `created`  | boolean | `true` when a new layer was created, `false` when reused |

```json
{ "layer_id": "layer:01a2919a-3fef-7432-a1b7-0464eaa393c9", "block_id": "block:01a2919a-3fd9-79fa-9bcd-2a33bc4973ab", "created": false }
```

Failure exits non-zero with empty stdout and a readable stderr; a window
never gets a second workspace layer.

## agent

`rex-explorer agent <panes|commits|attribution|sync>` — transcript-derived
agent Git attribution. All commands are read/own-data only: nothing is
written into a user repository, and attribution is never inferred from a
commit's author or email.

- `agent panes` — observed panes, live and closed:
  `{ "panes": [{ block_id, session_id, agent, cwd, worktree_path,
  repo_root, status, first_seen, last_seen, closed_at }] }`.
- `agent commits --repo <path>` — transcript-witnessed commits for the
  repository (common git dir) containing `<path>`:
  `{ "repo": "<root>", "commits": [{ repo_root, sha, agent, session_id,
  block_id, cwd, branch, recorded_at, line_ordinal }] }`. `block_id` is
  `null` until the witness is linked to a pane; `repo_root` is the common
  git dir so linked worktrees share rows while separate clones stay
  isolated; `line_ordinal` is the chronological transcript-line byte offset.
  Attribution is first-witness-wins: a later witness for the same
  `(repo_root, sha)` keeps the stored `agent`, `session_id`, `cwd`,
  `branch`, `recorded_at`, and `line_ordinal`, and only fills `block_id`
  when it is `null`. Reusing a pane block for a new transcript session
  clears `block_id` on commits attributed to that block under the old
  session, so they re-resolve against current panes or stay unattributed.
- `agent attribution --repo <path> <sha>` — one commit's attribution and
  its pane:
  `{ "repo": "<root>", "sha": "<oid>", "attribution": { … } | null,
  "pane": { … } | null }`.
- `agent sync` — scans agent transcripts newest-modified first (Claude
  Code, omp, Codex, droid; only files modified in the last 90 days), with a
  256 MiB global read budget **per call** shared across passes (so
  `scanned_bytes` never exceeds 268435456), 4 MiB per file per pass, and a
  cheap byte prefilter before JSON parsing. Only tool-result output is
  parsed, through an explicit per-agent tool-output extractor over each
  agent's JSON shapes; prose, reasoning, and tool inputs (including files
  written or edited) are never witnesses. Offsets persist in `agent_meta`,
  so repeated calls make progress until caught up. Each call loops bounded
  passes until the scan reports no remaining work, stopping at a 10 s
  wall-clock deadline (checked inside the scan loop, before each file and
  chunk read) or 64 passes and reporting `remaining: true` if work is left.
  `witnesses` counts commits discovered in this call (not accumulated rows);
  `scanned_bytes` counts transcript bytes read by the call. Pending
  witnesses are recorded deterministically in `(recorded_at,
  line_ordinal, agent, session_id)` order so the earliest transcript
  witness wins. It records witnesses in SQLite, resolves them against
  known panes on every call, and prunes hourly. It also runs a bounded
  patch-id reconciliation per repository (once per HEAD): witness patch
  ids are matched against reachable commits from `git rev-list HEAD`
  through `git log --no-merges -p --no-walk` + `git patch-id --stable`
  batches (at most 5,000 reachable commits, 4 MiB per log batch with
  truncation bisect), and a patch-id shared by exactly one reachable
  commit and exactly one witnessed commit inserts an alias row keyed by
  the reachable sha (`alias_of` stores the witnessed sha). A patch-id
  with zero or several matches inserts nothing, so multi-commit squashes
  are never guessed. A real witness for the reachable sha replaces an
  alias row. Repositories are visited in ascending unmatched-row count
  with their own slice of the pass budget (remaining time divided by
  remaining repositories, 1 s floor). Progress is persisted under
  `agent_meta` as `reconcile_progress:<repo_root>` (head oid, next
  rev-list index, matched target map, and processed witness patch ids) and
  resumed on later calls; `reconcile_head:<repo_root>` is written and the
  progress key removed only when the scan completes. Output:
  `{ "witnesses": N, "attributed": M, "aliased": A, "written":
  true|false, "pruned": true|false, "remaining": true|false,
  "scanned_bytes": B }`. `aliased` counts alias rows inserted in this
  call; `written` is true when the fingerprint persisted in `agent_meta`
  changed (new witnesses, panes, or pane state), when resolution filled at
  least one previously NULL `block_id`, or when an alias row was inserted;
  a repeated call with nothing new reports `written: false`.
- `agent sync --until-done` — repeats whole `agent sync` calls (not just
  passes) until caught up or a 5 minute outer wall-clock budget is spent,
  and prints the same JSON fields with the final `remaining`.

## Non-JSON commands

These stay text-only by design:

- `rex-explorer config show` — effective configuration as TOML.
- `rex-explorer version` — one line, `rex-explorer <semver>`.

## Contract tests

The shape above is locked by `crates/cli/tests/json_contract.rs`: every
JSON-emitting subcommand is run against the real binary with an empty
registry and with a fixture project; output is parsed with serde_json and the
field-name/type shape is asserted. Changing a field name breaks CI on purpose.
