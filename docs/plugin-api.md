# rex-explorer Plugin API — Contract v1 (Frozen)

**Status:** Frozen before Phase 3 implementation. Changes after Phase 3 ships require bumping `api_version`.

**API version:** `"1"` (default when omitted) or `"2"` (views, row actions, effects, background refresh — see §13). Any other `api_version` is rejected during manifest validation, before any process spawn.

> **V3 active model:** `rex-explorer` uses manifest-declared `facts`, `sections`,
> and `actions` (see §12). The renderable UI contract in §6, §9 (`ui.render`),
> §10, and §11 is retained for API compatibility and legacy plugins, but its
> page/widget/panel outputs are not rendered by the current Rex-hosted UI.
> Action declarations still use `ui.get_contributions` with `type = "action"`.

---

## 1. Plugin Manifest — `plugin.toml`

Located at `<app-data>/plugins/<plugin-id>/plugin.toml`.

```toml
# API v2 (see §13): copied host env vars. Root key, so it precedes [plugin].
env_passthrough = ["GH_TOKEN"]     # optional; see §13.7

[plugin]
id = "docker"                      # required, ^[a-z0-9][a-z0-9._-]{0,63}$
name = "Docker Integration"        # required, non-empty
version = "0.1.0"                  # required, major.minor.patch (numeric, no pre-release)
api_version = "1"                  # optional, "1" (default) or "2"
description = "Docker project integration"   # optional
author = "Community"               # optional

[entrypoint]
command = "rex-explorer-plugin-docker"   # required, non-empty, no path separators
args = ["--stdio"]                       # optional, default []

[capabilities]
project_actions = false     # default false
project_metadata = false
ui_contributions = false
lifecycle_hooks = false
pane_launch = false         # API v2: allows run_in_pane effects

[permissions]
filesystem = ["project_root"]   # subset of: "project_root", "plugin_data"; default []
process_execution = false
network = false
```

### Validation rules (all checks run before spawn)

| Field | Rule | On failure |
|---|---|---|
| `plugin.id` | matches `^[a-z0-9][a-z0-9._-]{0,63}$` | `InvalidId` |
| `plugin.name` | non-empty | `InvalidManifest` |
| `plugin.version` | three numeric dot components | `InvalidVersion` |
| `plugin.api_version` | `"1"` or `"2"` (default `"1"` when omitted) | `IncompatibleApiVersion` |
| `plugin.views[].id` | `[A-Za-z0-9._:-]{1,128}`, unique within the manifest | `InvalidView` |
| `plugin.views[].title` | non-empty | `InvalidView` |
| `plugin.views[].refresh_secs` | `>= 30` (default `120`) | `InvalidView` |
| `env_passthrough[]` | `^[A-Z][A-Z0-9_]{0,63}$`, not host/shell/loader/runner hooks (`PATH`, `HOME`, `SHELL`, `TERM`, `LD_*`, `DYLD_*`, `GIT_CONFIG_*`, `NODE_OPTIONS`, `PYTHON*`, `PERL5*`, `RUBY*`, `GIT_SSH*`, etc. — see §13.7) | `InvalidEnvPassthrough` |
| `entrypoint.command` | non-empty, contains no `/` or `\` or `..` | `InvalidEntrypoint` |
| `capabilities.*` | booleans (default false) | parse error |
| `permissions.filesystem` | each value in `{project_root, plugin_data}` | `InvalidPermission` |
| plain unknown top-level keys | ignored (forward compatibility) | — |

The manifest's parsed form is the authority for capability checks (§5).

---

## 2. Transport

- JSON-RPC 2.0 over the plugin process's **stdin** (host → plugin) and **stdout** (plugin → host). One JSON object per line, `\n`-terminated (tolerant of `\r\n`).
- **stderr** is free-form diagnostics only; host captures it to `tracing` (target `plugin`, field `plugin_id = <id>`), never parses it. Lines are bounded to 64 KiB — a longer line is truncated and logged with `truncated = true`.
- stdout MUST carry JSON-RPC only. Anything on stdout that is not a valid JSON-RPC message is a **protocol violation**:
  - The line is logged and dropped. The host never hangs or crashes on it.
  - Each violation increments the plugin's strike counter. After **3 strikes** the plugin is marked `Failed` and its process is killed.
- **Max message size:** 1 MiB (`1_048_576` bytes) per line. A line exceeding it is dropped as a violation (same strike mechanism).
- **Request timeout:** 10 seconds per host → plugin request, default. `initialize` uses 30 seconds. A timed-out request returns a host-side `Timeout` error (`-32002`); the pending id is forgotten.
- Requests are correlated by `id` (integer, host-generated, monotonically increasing per process). Plugin → host requests (if any) use plugin-generated ids.
- Host → plugin **notifications** carry no `id`.

---

## 3. Lifecycle

```text
Discovered → Validated → Started → Initialized → Active → Stopped
                 │            │           │
                 └── rejected (manifest invalid / incompatible api_version — no process spawned)
                              └── Failed (spawn error, handshake failure, timeout, crash, protocol strikes exhausted)
```

- A plugin that fails in any state moves to `Failed` with a recorded error string. **It never crashes the host.**
- Crash policy: the runtime manager marks the plugin `Failed` and continues with other plugins. The panel's view/action host retries a `Failed` plugin with 1 s, 5 s, then 30 s backoff (`PluginManager::restart`), reporting the failure in the stale line while waiting; the runtime itself does not auto-restart on direct `start` calls.
- `shutdown`: host sends the `shutdown` request, waits up to 10 s, then SIGKILLs the process if still alive. `Stopped` either way.
- Sequence: `Started` (process spawned) → host sends `initialize` → plugin answers → `Initialized` → `Active` (ready to serve other calls). The host may then call `plugin.get_info`, etc.

---

## 4. Method Table

All methods below are **host → plugin** requests unless marked. All are JSON-RPC 2.0.

| Method | Capability required | Params | Result |
|---|---|---|---|
| `initialize` | — (always allowed) | `{ "api_version": "1", "host": { "name": "rex-explorer", "version": "0.1.0" } }` | `{ "api_version": "1", "plugin": { "id", "name", "version" } }` |
| `shutdown` | — | `{}` | `null` |
| `plugin.get_info` | — | `{}` | `{ "id", "name", "version", "description"?, "author"? }` |
| `plugin.get_capabilities` | — | `{}` | `{ "capabilities": { ... }, "permissions": { ... } }` |
| `project.get` | `project_metadata` | `{ "project_id": "<uuid>" }` | Project JSON (see §4.1) |
| `project.list` | `project_metadata` | `{}` | `{ "projects": [ Project JSON, ... ] }` |
| `ui.register_contributions` | `ui_contributions` | `{ "contributions": [ Contribution, ... ] }` | `{ "registered": ["<contribution-id>", ...] }` |
| `ui.unregister_contributions` | `ui_contributions` | `{ "ids": ["<contribution-id>", ...] }` | `null` |
| `command.register` | `project_actions` | `{ "commands": [ { "id", "title", "description"? } ] }` | `{ "registered": ["<command-id>", ...] }` |
| `command.execute` | `project_actions` | `{ "command_id": "...", "project_id"?: "<uuid>", "args"?: {} }` | `{ "result": <any JSON> }` |
| `event.subscribe` | `lifecycle_hooks` | `{ "events": ["project.opened", ...] }` | `null` |
| `event.unsubscribe` | `lifecycle_hooks` | `{ "events": [...] }` | `null` |

`command.execute` `args` is optional and may carry host-provided project context: when `project_id` resolves to a known project, the host includes `project_id`, `name`, and `root_path` in `args`. For Button-triggered execution (a component tree Button whose `action` references an action contribution id), the host also includes `button_id` identifying the Button. Action-provided args are overlaid onto the host context; `args` is omitted when both are empty.

**Host → plugin notifications:**

| Method | Payload | When |
|---|---|---|
| `event` | `{ "event": "project.opened", "data": { "project_id": "<uuid>" } }` | An event the plugin subscribed to occurred |

Known event names (v1): `project.opened`, `project.registered`, `project.removed`.

**Provider direction (plugin → host requests) — v1 allows none.** A plugin request to the host answers `-32601 Method not found` unless a future API version defines it.

**Phase 4 extension (documented now, implemented in Phase 4):** `ui.render` `{ "contribution_id", "project_id"?, "context"? }` → `{ "components": [ Component, ... ] }`.

### 4.1 Project JSON

```json
{
  "id": "uuid-string",
  "name": "sandx",
  "description": null,
  "root_path": "/path/to/sandx",
  "available": true,
  "favorite": false
}
```
(Subset of core `Project`; timestamps and metadata omitted in v1.)

### 4.2 Error codes

Standard JSON-RPC errors are used for protocol failures: `-32700` parse error, `-32600` invalid request, `-32601` method not found, `-32602` invalid params, `-32603` internal error.

Host-defined application errors:

| Code | Meaning |
|---|---|
| `-32000` | Capability denied — the plugin lacks the manifest capability for this call |
| `-32001` | Manifest validation failed (returned by host-side validation API) |
| `-32002` | Request timeout (host-side, when a plugin does not answer in time) |
| `-32003` | Unknown plugin / plugin not active |

---

## 5. Capability Enforcement

The host validates every **host-mediated call** against the manifest's declared capabilities before dispatching (spec §10: a declaration is not a sandbox, but host-mediated operations ARE checked):

| Operation | Requires |
|---|---|
| `initialize`, `shutdown`, `plugin.get_info`, `plugin.get_capabilities` | — |
| `project.get`, `project.list` | `project_metadata = true` |
| `ui.get_contributions`, `ui.get_view`, `ui.render`, `ui.register_contributions`, `ui.unregister_contributions` | `ui_contributions = true` |
| `run_in_pane` effect from a view action | `pane_launch = true` (checked host-side) |
| `get_facts`, `get_sections` | `ui_contributions = true` |
| `command.register`, `command.execute` | `project_actions = true` |
| `event.subscribe`, `event.unsubscribe` | `lifecycle_hooks = true` |

Violation → host refuses the call with `-32000` (host-mediated calls) and logs a warning. Permissions in `plugin.toml` (`filesystem`, `process_execution`, `network`) are **disclosed to the user and recorded**; they are not OS-enforced in v1 (documented explicitly, spec §10).

---

## 6. UI Contribution Schema (frozen; rendering is Phase 4)

A contribution object:

```json
{
  "type": "widget",
  "id": "git.status",
  "title": "Git Status",
  "placement": { "page": "project.detail", "region": "overview" },
  "priority": 100,
  "refresh": { "strategy": "on_demand" },
  "visibility": { "hidden": false, "pages": [] },
  "lifecycle": "active"
}
```

Validation rules (used by `ui.register_contributions` and contribution validation tests in v1):

- `id`: required, `^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$`, unique per plugin. Duplicate registration of an already-registered id replaces the prior contribution.
- `type`: one of `page`, `widget`, `panel`, `sidebar_entry`, `project_card`, `status_indicator`, `action`, `settings_panel`.
- `title`: required non-empty string.
- `placement.page`: required for `widget`, `panel`, `action`; optional for `page` and `sidebar_entry`. Known page ids v1: `dashboard`, `project.detail`, `settings`, `plugin.<id>`.
- `placement.region`: optional string; for `project.detail` known regions: `overview`, `panels`.
- `priority`: optional integer, default `100`; lower sorts first.
- `refresh.strategy`: optional, one of `on_demand` (default), `on_focus`, `interval` (`refresh.seconds` required for `interval`).
- `visibility`: optional object, default `{ "hidden": false, "pages": [] }`. `hidden = true` keeps the contribution registered but unrendered/unactionable. Non-empty `pages` restricts the contribution to those page ids; empty means all pages. Blank page entries are rejected (`InvalidVisibility`).
- `lifecycle`: optional, one of `active` (default), `hidden`, `disabled`. Only `active` contributions are rendered or executable; host-side lifecycle state is persisted in `plugin_contributions.lifecycle` as `active`/`hidden`/`disabled`. Existing v1 plugins that omit these fields remain valid via serde defaults.

All registered contributions belong to their plugin's owner id and are removed when that plugin unregisters or stops.

---

## 7. Plugin Data Storage (host-provided boundary, spec §11)

- Plugin settings are stored separately from core settings: `plugin_settings(plugin_id, key, value)` table (migration v2), values TEXT.
- Plugins do **not** get SQLite access. Plugin-private files live under `<app-data>/plugin-data/<id>/` (permission `plugin_data` disclosed).
- Host API for settings is Phase 4 work; v1 freezes the namespace: `plugin_settings` keyed by `(plugin_id, key)`.

---

## 8. Plugin Discovery

Host scans `<app-data>/plugins/*/plugin.toml` plus bundled dirs at startup (`REX_EXPLORER_BUNDLED_PLUGINS_DIR` path-list override, or `plugins/` next to the executable; user plugins shadow bundled plugins with the same id). Each manifest failure is recorded per plugin; the rest load normally.

---

# Phase 4 Additions — UI Extension Contract (api_version "1", additive)

Frozen for Phase 4. All prior rules still apply. These additions are additive within `api_version = "1"`.

## 9. Additional Methods

| Method | Capability required | Params | Result |
|---|---|---|---|
| `ui.get_contributions` | `ui_contributions` | `{}` | `{ "contributions": [ Contribution, ... ] }` |
| `ui.render` | `ui_contributions` | `{ "contribution_id": "...", "project_id"?: "<uuid>", "context"?: { "name"?: "...", "root_path"?: "..." } }` | `RenderOutput` (§11) |

- `ui.get_contributions` is called by the host after `initialize` (when the plugin declares `ui_contributions = true`). The host validates each contribution with the §6 rules, stores it under the plugin's owner id, and rejects duplicates.
- `ui.render` is called by the host to obtain structured UI data for one contribution. `project_id` is present for contributions placed on `project.detail`. A non-ready state (loading/error/empty/disabled) is a valid result.
- Method constants: `UI_GET_CONTRIBUTIONS = "ui.get_contributions"`, `UI_RENDER = "ui.render"`.
- Actions: contributions with `type = "action"` are executable via `command.execute` with `command_id = <contribution id>`. The `result` value may include `{"message": "..."}` which the host shows as a status message.
- Buttons in component trees carry an optional `action` string referencing an action contribution id; the host executes it via `command.execute` like any action.

## 10. Contribution Schema Additions

- `Contribution.icon: Option<String>` — optional short icon token; unknown values are ignored by the host.
- Page contributions: `id` is the page key (host navigates to `PageId::PluginPage(id)`). `sidebar_entry` contributions have `placement.page` referencing the target page key and add an entry to the sidebar for that page.
- Known placements (host surfaces):

| Contribution type | `placement.page` | `placement.region` |
|---|---|---|
| `widget` | `dashboard` | `widgets` (optional) |
| `project_card` | `dashboard` | `cards` (optional) |
| `status_indicator` | `dashboard` | `status` (optional) |
| `panel` | `project.detail` | `overview` or `panels` (optional; default `panels`) |
| `action` | `dashboard` or `project.detail` | any |
| `settings_panel` | `settings` | any |
| `page` | — | — |
| `sidebar_entry` | `<page key>` | — |

## 11. RenderOutput and Component Tree Grammar

`RenderOutput`:

```json
{
  "state": "ready",          // optional, default "ready"; one of ready | loading | error | empty | disabled
  "message": "optional text", // optional, shown for non-ready states
  "components": [ Component, ... ]
}
```

Every `Component` is a JSON object with a lowercase `"type"` tag, one of these 11 primitives:

| type | fields |
|---|---|
| `text` | `text: string`, `style?: "normal" \| "dim" \| "accent" \| "error"` |
| `label` | `text: string` |
| `badge` | `text: string`, `tone?: "neutral" \| "info" \| "success" \| "warning" \| "error"` (default neutral) |
| `divider` | — |
| `list` | `items: [string, ...]`, `empty_text?: string` |
| `table` | `columns: [string, ...]`, `rows: [[string, ...], ...]` |
| `key_value` | `items: [{ "label": string, "value": string }, ...]` |
| `progress` | `value: number` (0.0..=1.0, clamped by host), `label?: string`, `text?: string` |
| `status` | `state: "ok" \| "warning" \| "error" \| "loading" \| "disabled"`, `text: string` |
| `button` | `id: string`, `label: string`, `disabled?: boolean` (default false), `action?: string` |
| `group` | `title?: string`, `children: [Component, ...]` |

Safety limits (enforced by host validation; violation → protocol error for that render):

- Maximum nesting depth (a `group` level): 8.
- Maximum total components in one RenderOutput: 200 (list items, table rows/columns, and key-value entries each count toward the budget so a tree cannot expand into unbounded lines).
- Maximum string length in any field: 4096 bytes.
- `progress.value` must be finite; host clamps to 0.0..=1.0.
- `button.id` and `button.label` must be non-empty.

Unknown or malformed component payloads are rejected by the host and surfaced as the contribution's error state. The plugin never controls terminal escape sequences or rendering — it returns structured data only.

---

## 12. V3 Active Contribution Model (facts / sections / actions)

V3 keeps the same JSON-RPC transport, lifecycle, capability checks, and error
codes above, but the active contributions are declarative and host-rendered.

### 12.1 Manifest declaration

Declare contribution id lists under `[plugin.contributions]`:

```toml
[plugin.contributions]
facts    = ["my.status_line"]
sections = ["my.summary"]
actions  = ["my.open"]
```

The host calls a plugin's `get_facts` / `get_sections` only when its manifest
declares at least one id in that list, and exposes an action only when the id
is both declared in `actions` and returned by `ui.get_contributions` with
`type = "action"`.

### 12.2 `get_facts`

Capability: `ui_contributions = true`.

Params: `{ "project_id"?: "<uuid>", "context": { "name"?: "...", "root_path"?: "..." } }`.

Result: `{ "facts": [ { "id", "subtitle_parts"?: [], "detail_parts"?: [], "priority"?: 100 } ] }`.

- `subtitle_parts` and `detail_parts` are string arrays; the host merges
  them into picker rows without interpreting their content.
- Strings are limited to 4096 bytes; a fact may carry at most 32 total parts.
- At most 32 facts per plugin per collection call; at most 2 seconds per
  plugin budget. Invalid or over-budget items are dropped with a warning, and
  one plugin's failure/timeout never affects other plugins.

### 12.3 `get_sections`

Capability: `ui_contributions = true`.

Params: same project context as `get_facts`.

Result:

```json
{
  "sections": [
    {
      "id": "my.summary",
      "title": "My Section",
      "priority": 50,
      "lines": [
        { "label": "status", "value": "ready", "status": "ok" }
      ]
    }
  ]
}
```

- `lines[].status` is optional: `"ok"`, `"warning"`, or `"error"`.
- A section has at most 64 lines; strings are limited to 4096 bytes; at most
  32 sections per plugin per collection call, with the same 2-second budget
  and failure isolation as `get_facts`.
- The status renderer appends sections under an `EXTENSIONS` heading ordered
  by ascending `priority`.

### 12.4 Actions

Action declarations are returned by `ui.get_contributions` with
`type = "action"`, `id`, and `title` (optional `priority`, default 100).
Running an action calls `command.execute` with `command_id = <id>`; the
result value is passed through (for example `{ "result": { "message": "..." } }`).
At most 32 actions per plugin; duplicate ids across plugins keep the first
plugin in id order. See `docs/cli-json.md` (`plugin actions`, `plugin run`).

---

## 13. Plugin API v2 — views, row actions, effects, background refresh

API v2 is additive: every v1 method, manifest, and behaviour above keeps
working byte-for-byte. A plugin opts in with `api_version = "2"`.

### 13.1 Manifest

```toml
env_passthrough = ["GH_TOKEN"]

[plugin]
id = "github"
name = "GitHub"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "github.prs"
title = "Pull Requests"
refresh_secs = 60          # optional, default 120, minimum 30

[entrypoint]
command = "rex-explorer-plugin-github"

[capabilities]
project_actions = true
ui_contributions = true
pane_launch = false
```

Views shown in the sidebar are declared in `[[plugin.views]]`; the host only
calls `ui.get_view` for an id declared there. An enabled plugin with at least
one declared view makes a Tab4 **Plugins** toolbar tab appear in the panel.

### 13.2 `ui.get_view`

Capability: `ui_contributions = true`.

Params: `{ "view_id": "github.prs", "context": ViewContext }`.

Result:

```json
{
  "id": "github.prs",
  "title": "Pull Requests",
  "toolbar": [
    { "id": "refresh", "label": "Refresh", "key": "R" }
  ],
  "groups": [
    {
      "id": "open",
      "title": "Open",
      "rows": [
        {
          "id": "pr-1",
          "title": "Fix the thing",
          "subtitle": "#1 · alice",
          "badges": [{ "text": "ready", "tone": "ok" }],
          "actions": [
            {
              "id": "merge",
              "label": "Merge",
              "key": "e",
              "confirm": {
                "title": "Merge PR?",
                "detail": "Squash and merge",
                "danger": true
              },
              "input": { "prompt": "Comment", "default": "lgtm" },
              "choices": [{ "id": "squash", "label": "Squash" }]
            }
          ]
        }
      ]
    }
  ],
  "empty_text": "No pull requests",
  "error_text": "Could not load pull requests"
}
```

- `row.badges[].tone` ∈ `ok | warn | error | muted | accent` (default `muted`).
- `action` fields: `id`, `label`, optional `key`, `confirm` (`title`, `detail`,
  `danger`), `input` (`prompt`, optional `default`), `choices`
  (`[{id, label, subtitle?, confirm?}]`). A choice's optional `subtitle` is shown
  beneath its label in the picker, and its optional `confirm` overrides the
  action-level confirm when that choice is picked. Any combination may be declared;
  the host runs `choices` picker, then `input`, then `confirm` in that order before
  execution, and a cancel sends nothing.
- Action `key` bindings that collide with host keys are rejected (the key is
  ignored with a warning; the action stays): `n`, `t`, `f`, `r`, `s`, `m`,
  `j`, `k`, digits `0`–`9`, Enter (`\r`/`\n`/"Enter"), Esc (`\x1b`/"Esc"/"Escape"),
  arrows, and PageUp/PageDown.
- `choices`: choice `id`s must match the view-id rule
  (`[A-Za-z0-9._:-]{1,128}`); invalid ids are filtered out, at most 50 choices
  are offered, and a picker reply outside the offered list is dropped.
- The returned `id` must equal the requested `view_id`.
- `error_text`, when present, is always rendered as its own sanitized line,
  even when rows are also returned.
- Unknown JSON fields are ignored (forward compatibility).

Host limits (truncated, never an error): 300 rows total across groups; 10
actions per row (and for the view toolbar); 12 badges per row; 300 characters
for titles; 200 characters for every other string; ids at most 128 characters
matching `[A-Za-z0-9._:-]`. Rows/groups/actions with invalid ids are dropped
with a warning. All strings are sanitized by the host before rendering. Hosts
older than this change cap at 8 actions per row and drop the extra row actions.

### 13.3 Invoking an action

Clicking a row (or pressing Enter on it, which runs the row's first action),
clicking a toolbar action, or pressing an action's bound `key` on the selected
row (then the toolbar) calls `command.execute` with `command_id = action_id`
and:

```json
{
  "args": {
    "view_id": "github.prs",
    "row_id": "pr-1",
    "action_id": "merge",
    "input_value": "lgtm",
    "choice_id": "squash",
    "context": { "...": "ViewContext" }
  }
}
```

Toolbar actions omit `row_id`. Capability (`project_actions`) and the
permission-policy confirmation hook still apply. v2 actions have a 60-second
timeout (network writes); the panel shows a `running…` footer notice while one
is in flight.

### 13.4 Effects

The action result may contain `message` (shown as a notice) and `effects`
(looked up at the top level, or inside a v1-style `{ "result": { ... } }`
envelope):

```json
{
  "message": "merged",
  "effects": [
    { "type": "notice", "text": "Merged PR #1", "tone": "ok" },
    { "type": "open_url", "url": "https://github.com/org/repo/pull/1" },
    {
      "type": "run_in_pane",
      "argv": ["gh", "pr", "view", "1"],
      "cwd": "/repo",
      "label": "PR #1",
      "placement": "split"
    },
    { "type": "refresh" }
  ]
}
```

Every effect is validated host-side; invalid ones are dropped with a warning
notice, never failing the action. Effects are validated against the
`ViewContext` captured when the action was dispatched (not the panel's
current context if the focused terminal changes while the action runs);
plugin action error notices and effect warnings are sanitized before display.

- `notice` — `text` (sanitized, max 200 chars), optional `tone`; shown with the
  panel's existing five-second footer notice.
- `open_url` — only `https://` URLs with a host, no whitespace/control chars
  and no `@` credentials. Opened via argv (`open` on macOS, `xdg-open` on
  Linux), never through a shell.
- `run_in_pane` — requires manifest capability `pane_launch = true`; `argv` is
  non-empty, at most 64 arguments, no NUL, each at most 4096 chars; `cwd` must
  canonicalize to a directory inside `context.repo_root` (absent repo root
  rejects the effect); `label` is sanitized; `placement` is `split` (new split
  beside the panel) or `tab` (new Rex tab). Arguments are passed after `--` as
  separate argv entries, never shell-interpolated.
- `refresh` — refetch the current view immediately.

### 13.5 Context

`context` is resolved from the focused terminal pane (same source as Tab3):
`{ cwd, repo_root?, common_git_dir?, branch?, remotes: [{name, url}] }`.
Outside a repository only `cwd` is present. Remote URLs are sanitized to strip
credentials before they reach a plugin. The panel only resolves this context
while Tab4 is showing and at least one v2 view is installed; it resolves once
when Tab4 opens, debounces change triggers for 1 s before resolving, and
ignores the view worker's own post-fetch wake so a refresh never re-triggers
context resolution.

### 13.6 Background refresh and cache

The host fetches `ui.get_view` on a background worker (never on the draw/tick
path): on opening Tab4, on a context change (debounced 1 s), on `refresh` /
the `r` key (refetch only), and every `refresh_secs` while that view is shown.
Each fetch has a 20-second timeout and there is at most one in-flight fetch per
view. Results are cached per `(plugin id, view id, repo_root)`; a failure or
timeout keeps the last good rows and shows a visible `stale · <reason>` line
(including a plugin failure while its restart backoff waits). A timed-out view
fetch does not kill the plugin. A `refresh` effect received while Tab4 is
closed marks the cache dirty so the next Tab4 visit fetches immediately.
Reloading the catalog (opening Tab4, view switches) fingerprints the enabled
plugin set, manifest paths with mtimes/content hashes, and approved env names,
and rebuilds the panel's plugin host only when that fingerprint changed;
running plugins are shut down through the graceful `shutdown` path (10 s cap)
first, and per-plugin restart backoff survives rebuilds. A host build failure
is retried on the next trigger instead of being cached.

### 13.7 Environment passthrough

The root manifest key `env_passthrough = ["GH_TOKEN", ...]` copies named host
environment variables into that plugin's process only. Names must match
`^[A-Z][A-Z0-9_]{0,63}$` and must not be in the host denylist (`PATH`, `HOME`,
`SHELL`, `TERM`, `USER`, `LOGNAME`, `TMPDIR`, `TMP`, `TEMP`, `PWD`, `OLDPWD`,
`ENV`, `IFS`, `BASH_ENV`, `ZDOTDIR`, `NODE_OPTIONS`, `PYTHONPATH`,
`PYTHONSTARTUP`, `PYTHONHOME`, `PERL5OPT`, `PERL5LIB`, `RUBYOPT`, `RUBYLIB`,
`GIT_SSH_COMMAND`, `GIT_SSH`, `GIT_EXEC_PATH`) or start with `LD_`, `DYLD_`,
or `GIT_CONFIG_`. Values are never logged. `plugin install` and `plugin info`
disclose the requested names alongside capabilities, permissions, and views.

The host stores the approved list at `plugin install` time and refreshes it on
`plugin enable` (both print the approved `env_passthrough` names as
disclosure); plugin processes receive only the intersection of the manifest's
current `env_passthrough` and that approved list. A plugin with no approved
entry receives no passthrough environment. Editing an installed manifest to
add names disables those new names until the user reinstalls
(`plugin install --force`) or disables and re-enables the plugin. When a newer
bundled manifest automatically replaces an older user copy, the host
re-approves the new manifest's `env_passthrough` set and prints a notice naming
the approved variables.

### 13.8 Security

Plugin output is untrusted. Before any frame or notice renders plugin text,
the host drops C0/C1 controls (including ESC and DEL), BiDi overrides/isolates
(U+202A–U+202E, U+2066–U+2069), line/paragraph separators (U+2028, U+2029),
zero-width joiners/format characters (U+200B–U+200F, U+2060, U+FEFF), and
format characters U+061C, U+180E, U+FFF9–U+FFFB. v1 action `message` strings,
plugin action error notices, and effect warnings pass through the same
sanitizer. Permissions remain disclosures, not an OS sandbox; `pane_launch`
and all effects are host-mediated and validated as above.
