# rex-explorer Plugin API — Contract v1 (Frozen)

**Status:** Frozen before Phase 3 implementation. Changes after Phase 3 ships require bumping `api_version`.

**API version:** `"1"`. A plugin whose `api_version` is not exactly `"1"` is rejected during manifest validation, before any process spawn.

> **V3 active model:** `rex-explorer` uses manifest-declared `facts`, `sections`,
> and `actions` (see §12). The renderable UI contract in §6, §9 (`ui.render`),
> §10, and §11 is retained for API compatibility and legacy plugins, but its
> page/widget/panel outputs are not rendered by the current Rex-hosted UI.
> Action declarations still use `ui.get_contributions` with `type = "action"`.

---

## 1. Plugin Manifest — `plugin.toml`

Located at `<app-data>/plugins/<plugin-id>/plugin.toml`.

```toml
[plugin]
id = "docker"                      # required, ^[a-z0-9][a-z0-9._-]{0,63}$
name = "Docker Integration"        # required, non-empty
version = "0.1.0"                  # required, major.minor.patch (numeric, no pre-release)
api_version = "1"                  # required, must equal host API version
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
| `plugin.api_version` | equals `"1"` | `IncompatibleApiVersion` |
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
- Crash policy: no automatic restart. The lifecycle manager marks the plugin `Failed` and continues with other plugins.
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
| `ui.get_contributions`, `ui.render`, `ui.register_contributions`, `ui.unregister_contributions` | `ui_contributions = true` |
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
- Plugins do **not** get SQLite access. Plugin-private files live under `<app-data>/plugins/<id>/data/` (permission `plugin_data` disclosed).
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
