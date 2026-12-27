# Plugin Development Guide

This guide shows how to build an external plugin for `rex-explorer`. The binding contract
is `docs/plugin-api.md`; this document summarizes the practical workflow.

## 1. Layout

```text
my-plugin/
  plugin.toml            # manifest (validated before spawn)
  rex-explorer-plugin-my # executable on PATH (e.g. ~/.local/bin or app-data bin dir on PATH)
```

Install explicitly with `plugin install` (it validates `plugin.toml` and copies the
directory to `<data-dir>/plugins/<id>/`; macOS data dir is
`~/Library/Application Support/rex-explorer/`, Linux is `~/.local/share/rex-explorer/`):

```sh
rex-explorer plugin validate <path-to-plugin.toml>
rex-explorer plugin install <path-to-plugin-dir-or-bundled-id>
rex-explorer plugin list
rex-explorer plugin enable <id>
rex-explorer plugin info <id>
rex-explorer plugin disable <id>
rex-explorer plugin remove <id>      # removes only user-installed plugins
```

`plugin install` refuses to overwrite an existing installation unless `--force` is passed.
Make sure the `entrypoint.command` executable is reachable on `PATH`; `plugin remove`
deletes the user plugin directory and its persisted plugin/settings/contribution rows.

The host scans `<data-dir>/plugins/*/plugin.toml` plus bundled plugin directories at
startup (`REX_EXPLORER_BUNDLED_PLUGINS_DIR`, or `plugins/` next to the executable; user
installations shadow bundled plugins with the same id), validates each manifest, and starts
only valid, enabled plugins whose `entrypoint.command` resolves on `PATH`. When a bundled
plugin's manifest version is newer than an installed user copy of the same id, plugin list,
plugin info, the panel scan, and app upgrade post-install replace the user copy automatically
and keep the previous copy as `<id>.upgraded-<timestamp>`; `--no-sync` on `plugin list` or
`REX_EXPLORER_PLUGIN_NO_SYNC=1` opts out.

## 2. Manifest example

```toml
[plugin]
id = "my-plugin"                 # ^[a-z0-9][a-z0-9._-]{0,63}$
name = "My Plugin"
version = "0.1.0"                # numeric major.minor.patch
api_version = "1"                # must equal host API version
description = "Example plugin"
author = "You"

[entrypoint]
command = "rex-explorer-plugin-my"

[capabilities]
project_actions = true
project_metadata = false
ui_contributions = true
lifecycle_hooks = false

[permissions]
filesystem = ["project_root"]    # subset of project_root, plugin_data
process_execution = true
network = false
```

Declared permissions are disclosed to users; capability flags are enforced by the host for
host-mediated calls (see contract §5). Unknown top-level keys are ignored for forward
compatibility.

## 3. Process protocol

The plugin is a line-oriented JSON-RPC 2.0 server on stdin/stdout:

- One JSON object per line, `\n`-terminated; stdout carries JSON-RPC only.
- stderr is for diagnostics (host logs it, bounded to 64 KiB lines).
- Non-JSON lines or oversized (>1 MiB) lines count as strikes; three strikes mark the
  plugin failed. The host never crashes on bad plugin output.
- Requests have integer ids; notifications omit ids. Handlers must respond to every
  request id.
- `initialize` receives `{api_version, host:{name,version}}` and returns
  `{api_version, plugin:{id,name,version}}`. Respond to `shutdown` with `null` and exit.

Required methods (see contract §4 for payloads): `initialize`, `shutdown`,
`plugin.get_info`, `plugin.get_capabilities`, and capability-gated methods:
`ui.get_contributions`, `ui.render`, `ui.unregister_contributions`,
`ui.register_contributions`, `command.execute`, `command.register`, `project.get`,
`project.list`, `event.subscribe`, `event.unsubscribe`. Unknown methods return JSON-RPC
`-32601`.

## 4. Contributions (V3 active model)

The host calls only the methods a plugin declares in `[plugin.contributions]`:

```toml
[plugin.contributions]
facts    = ["my.status_line"]
sections = ["my.summary"]
actions  = ["my.open"]
```

- **Facts** (`get_facts`, capability `ui_contributions`): picker-row fragments.
  Params are `{ project_id?, context: { name?, root_path? } }`. Return
  `{ "facts": [{ "id", "subtitle_parts": [...], "detail_parts": [...], "priority": 100 }] }`.
- **Sections** (`get_sections`, capability `ui_contributions`): status-pane
  blocks rendered under `EXTENSIONS`. Return
  `{ "sections": [{ "id", "title", "priority", "lines": [{ "label", "value", "status"?: "ok"|"warning"|"error" }] }] }`.
- **Actions** (`ui.get_contributions` with `type = "action"`, then
  `command.execute` with `command_id`): palette actions exposed as
  `explorer_plugin_<id>` in Rex. Return
  `{ "contributions": [{ "type": "action", "id": "my.open", "title": "My: Open", "priority": 100 }] }`,
  and handle the id in `command.execute`.

### API v2: views, row actions, and effects

Opt in with `api_version = "2"`, declare one or more `[[plugin.views]]`, and
serve them through `ui.get_view`. Each view renders in the sidebar's **Plugins**
tab (Tab4) with its toolbar, grouped rows, badges, and row/toolbar actions.

```toml
env_passthrough = ["GH_TOKEN"]   # root key, before [plugin]

[plugin]
id = "my-view-plugin"
name = "My View Plugin"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "my.view"
title = "My View"
refresh_secs = 60                # default 120, minimum 30

[entrypoint]
command = "rex-explorer-plugin-my"

[capabilities]
project_actions = true
ui_contributions = true
pane_launch = false              # set true only if you emit run_in_pane effects
```

`ui.get_view` receives `{ "view_id": "my.view", "context": { ... } }` where
context is `{ cwd, repo_root?, common_git_dir?, branch?, remotes }` for the
focused terminal. Return `{ "id": "my.view", "title", "toolbar", "groups":
[{ "id", "title", "rows": [{ "id", "title", "subtitle"?, "badges", "actions" }] }],
"empty_text"?, "error_text"? }`.

Actions may declare `confirm`, `input`, and/or `choices`; the host runs those
native dialogs first (cancel sends nothing) and then calls `command.execute`
with `command_id = action.id` and
`args: { view_id, row_id?, action_id, input_value?, choice_id?, context }`.

Return `message` and/or `effects` from the action result:

```json
{
  "message": "Merged PR #1",
  "effects": [
    { "type": "notice", "text": "Merged PR #1", "tone": "ok" },
    { "type": "open_url", "url": "https://github.com/org/repo/pull/1" },
    { "type": "refresh" }
  ]
}
```

`run_in_pane` (`argv`, `cwd` inside `context.repo_root`, `label`,
`placement: "split" | "tab"`) additionally requires `pane_launch = true`.
Effects are validated host-side; invalid ones are dropped with a warning.
Action execution has a 60 s timeout; view refreshes run on a background worker
(on Tab4 open, after a 1 s context debounce, every `refresh_secs`, and on `r` /
a `refresh` effect) with a 20 s timeout. A failed refresh keeps the old rows and
shows `stale · <reason>`. See `docs/plugin-api.md` §13 for the full schema,
limits, security rules, and env passthrough denylist.

Example `get_sections` result:

```json
{
  "sections": [
    {
      "id": "my.summary",
      "title": "My Project",
      "priority": 50,
      "lines": [{ "label": "status", "value": "ready", "status": "ok" }]
    }
  ]
}
```

Limits: each plugin gets a 2-second budget per collection call; at most 32
facts or sections per plugin per call; each section has at most 64 lines;
strings are at most 4096 bytes; a fact has at most 32 parts. Invalid,
over-budget, timed-out, or crashed plugins contribute nothing without failing
other plugins. `command.execute` params include `project_id`, `args.root_path`,
and `command_id`; return `{ "result": { "message": "..." } }` for a status
message.

The legacy renderable contribution types (`page`, `widget`, `panel`,
`sidebar_entry`, `project_card`, `status_indicator`, `settings_panel`) and
`ui.render` are still accepted for API v1 compatibility (contract §6, §9–§11),
but the current Rex-hosted UI does not render them. New plugins should use
facts, sections, and actions.

## 5. Reference implementation

- **Example plugin** (`examples/plugins/example/plugin.toml`,
  `crates/cli/src/bin/rex-explorer-plugin-example.rs`): demonstrates
  initialization, facts/sections, action declarations, legacy contributions,
  project metadata, command execution, shutdown, and an API v2 view
  (`example.view`) with confirm/input actions and notice/open_url/refresh
  effects.
- **Official plugins** (`crates/official-plugins`): shared `Plugin` spec and
  `run_plugin` stdio server in `src/lib.rs`, plus `git.rs`, `tasks.rs`, and
  `github.rs`. They show bounded subprocess execution via `run_bounded` (process
  group, timeout, 64 KiB capture caps) and graceful degradation when external CLIs or
  project config are missing. Manifests live in `plugins/git/plugin.toml`,
  `plugins/tasks/plugin.toml`, and `plugins/github/plugin.toml`.
- **API v2 reference — GitHub plugin** (`crates/official-plugins/src/github.rs`,
  `plugins/github/`): a complete `api_version = "2"` view with declared
  `env_passthrough`, parallel `gh` list fetches (`run_bounded`, 15 s timeout),
  per-repo cache/settings under the host-provided plugin data directory, toolbar
  and row actions (`confirm`, `choices`), and `open_url` / `notice` / `refresh`
  effects. Read it for a real multi-action v2 view; `plugins/github/README.md`
  describes the runtime requirements.

## 6. Testing your plugin

1. `rex-explorer plugin validate my-plugin/plugin.toml` — manifest rules.
2. Test the binary directly with newline JSON-RPC requests (`initialize`,
   `get_facts`, `get_sections`, `ui.get_contributions`, `ui.get_view`,
   `command.execute`, `shutdown`).
3. `rex-explorer plugin install <path-to-plugin-dir>`, ensure the binary is on
   `PATH`, and check `rex-explorer plugin list`, `plugin info <id>`, and
   `plugin actions --format json`.
4. `rex-explorer plugin run <action-id> --project <name>` exercises one action.
   Disable/remove the plugin and confirm its sections/actions disappear; kill
   its process and confirm the host isolates the failure without crashing.

Environment note: the host launches plugin processes with a cleared environment
plus the host-provided `PATH` (when an extra path is configured). Rely on
executables resolved from `PATH`; for local development you can also run the
plugin binary directly to set test environment variables. Plugins that need
persistent cache or settings receive `REX_EXPLORER_PLUGIN_DATA_DIR`
(`<app-data>/plugin-data/<id>`); the host creates no files there for you.

For full schema details, error codes, limits, and lifecycle rules, read
`docs/plugin-api.md`.
