# rex-explorer

A workspace explorer and project manager for [Rex Terminal](https://www.superlogical.com/rex/), written in Rust.
It tracks projects in SQLite, exposes a scriptable JSON CLI, and renders a sidebar panel inside Rex
that shows live sessions, agents, recent Claude Code / Codex history, projects, and files.

Rex remains the primary UI: `rex-explorer` registers command-palette actions and uses Rex's picker,
input prompts, panes, and layouts. There is no standalone TUI. The sidebar is a normal terminal pane
managed by Rex, so Rex scrolling, zooming, and layout controls keep working.

https://github.com/user-attachments/assets/6d91e0e1-ec3a-41a6-822b-4a2151b57902

## Features

- **Workspace Explorer sidebar** (`Tab1`): fixed toolbar, scrollable workspace view, and shortcut
  footer.
  - **SPACES** — live Rex sessions and their windows/tabs, with active markers and custom title
    precedence.
  - **AGENTS** — agent blocks grouped by urgency (`needs you`, `failed`, `done`, `working`, `idle`)
    with logos, ages, and inferred or explicit parent-child trees.
  - **HISTORY** — recent local Claude Code and Codex transcripts; clicking resumes and switches to a
    new Rex window.
  - **PROJECTS** — registered projects and repositories with branch and modified-file counts; rows
    open or switch to the corresponding session/tab, and right-click opens a menu for open, files
    view, favorites, rename, and remove registration.
- **Files view** (`Tab2`): file tree plus a line-numbered viewer with mouse-wheel scrolling and
  side-by-side terminal placement. Modified Git files open a read-only full-file working-tree diff
  against `HEAD` (changed lines marked green/red via `similar`); clicking the same file toggles
  diff/source.
- **Mouse + keyboard panel controls**: clicks, wheel scrolling, disclosure/fold toggles, and panel
  shortcuts; no alt-screen. Rex operations run on a background worker so the panel stays responsive;
  failed actions show a five-second notice in place of the shortcut footer (and on stderr).
- **Configurable sidebar**: right or left placement (`panel_side`), toggle and sidebar-menu
  shortcuts, and a live `Sidebar: Actions…` picker.
- **Project registry**: discovery, search, favorites, availability, repositories, rename, and
  open-session bookkeeping. Git is optional.
- **History**: read-only scanning of local Claude Code and Codex transcript files, run in the
  background with an mtime-keyed per-file cache.
- **Plugin runtime**: process-isolated JSON-RPC 2.0 plugins with manifest validation, capability
  checks, crash isolation, and declarative facts/sections/actions.
- **Bundled official plugins** (source in this repo, installed separately with `plugin install`):
  Git and project Tasks (`<project>/rex-explorer.toml`).
- **Rex Lua adapter**: palette actions for projects, sessions, layouts, and the sidebar, plus one
  `explorer_plugin_<id>` action per plugin action.

## Requirements

- Rust stable, edition 2024 (see `rust-toolchain.toml`)
- macOS or Linux. Windows is not currently supported: the panel and plugin runtime rely on Unix
  process groups, signals, and executable permission bits.
- Rex Terminal for the sidebar/actions UI. The CLI also runs standalone.
- LuaJIT (or Lua 5.1 compatible runtime) for the Lua adapter and tests
- `rex` CLI on `PATH` (or `REX_EXPLORER_REX_BIN`) for the Rex integration

## Build and test

Use the Makefile shortcuts:

```sh
make pre     # fetch dependencies, install the prek hook, run all hooks
make fmt     # rustfmt check on touched Rust files
make lint    # Clippy with warnings denied
make test    # workspace tests + Lua adapter tests
make check   # fmt + lint + test
make build   # release build
```

Or run the individual commands directly:

```sh
cargo build --release --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=1
luajit lua/tests/test_rex_explorer.lua
```

Run shell checks with:

```sh
for f in scripts/*.sh; do sh -n "$f"; done
```

### Git hooks

The repository uses [prek](https://prek.j178.dev/) for pre-commit checks configured in
`prek.toml`: TOML/YAML/JSON syntax, merge-conflict markers, large-file checks, `rustfmt --check`
on touched Rust files, `cargo check`, Lua adapter tests, and `sh -n` on shell scripts.

Rust formatting is enforced incrementally: staged and changed files must be rustfmt-clean instead of
reformatting the legacy files in one pass. Format touched files with
`rustfmt --edition 2024 <files>`; `scripts/check-rustfmt.sh` (also `make fmt`) checks them.

```sh
brew install prek
make pre
```

`make pre` fetches Rust dependencies, installs the pre-commit hook, and runs all hooks once.
The hook runs automatically on `git commit`; CI remains the full gate with Clippy and the complete
test suite.

### GitHub Actions

- `.github/workflows/ci.yml` — builds, checks rustfmt on changed files, runs Clippy with warnings
  denied, and runs the workspace test suite on Ubuntu and macOS, plus the Lua adapter tests,
  shell-script syntax checks, `prek run --all-files`, and a RustSec `cargo audit` scan. Third-party
  actions are pinned to commit SHAs; Dependabot updates Cargo and GitHub Actions dependencies weekly.
- `.github/workflows/release.yml` — on `v*` tags (or manual dispatch), builds release tarballs for
  Linux x86_64, macOS arm64, and macOS x86_64, uploads artifacts, and publishes a GitHub Release
  with `SHA256SUMS`. Each tarball contains the CLI and plugin binaries, Lua adapter, skill, README,
  and license.

## Install

### One-line install (prebuilt release)

Downloads the tarball matching your OS and CPU from the latest GitHub Release, verifies it
against the published `SHA256SUMS`, unpacks it under `~/.local/share/rex-explorer/<version>/`,
and symlinks the binaries into `~/.local/bin` (created if missing):

```sh
curl -fsSL https://raw.githubusercontent.com/bingryan/rex-explorer/main/scripts/install.sh | sh
```

Or with wget:

```sh
wget -qO- https://raw.githubusercontent.com/bingryan/rex-explorer/main/scripts/install.sh | sh
```

Covers macOS (arm64, x86_64) and Linux (x86_64). Re-running upgrades to the newest release;
the previous version directory stays for rollback. Override the destination with
`REX_EXPLORER_BIN_DIR` and `REX_EXPLORER_DATA_DIR` if `~/.local/bin` is not your thing.

If `~/.local/bin` is not on your `PATH`, add it:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc   # or ~/.bashrc
```

### Build from source

```sh
cargo build --release
install -m 0755 target/release/rex-explorer ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-example ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-git ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-tasks ~/.local/bin/
```

### Verify the setup

Check the local setup with:

```sh
rex-explorer doctor
```

## Rex Terminal setup

Add the Lua adapter to `~/.config/rex/init.lua`:

```lua
package.path = "/path/to/rex-explorer/lua/?.lua;/path/to/rex-explorer/lua/?/init.lua;" .. package.path

require("rex-explorer").setup({
  command = "rex-explorer", -- or an absolute path to the release binary
  panel_tabs = true,        -- ensure every tab in a session has a sidebar
  panel_side = "right",     -- "right" (default) or "left"
  -- panel_key = "cmd+alt+p",           -- default on macOS; ctrl+alt+p elsewhere; false disables
  -- panel_menu_key = "cmd+shift+p",    -- default on macOS; ctrl+shift+p elsewhere; false disables
})
```

With the one-line installer the adapter lives under the installed version directory, e.g.
`~/.local/share/rex-explorer/v0.1.0/lua/` (the installer prints the exact path).

Reload Rex's config with `rex config reload`.

### Sidebar shortcuts

| Action | macOS default | Linux default |
|---|---|---|
| `explorer_panel` — toggle sidebar | `cmd+alt+p` | `ctrl+alt+p` |
| `explorer_panel_menu` — toggle / move left / move right | `cmd+shift+p` | `ctrl+shift+p` |

Sidebar options:

- `panel_side = "right" | "left"` — default side for new sessions and toggles.
- `panel_tabs = true` — backfill tabs that have no sidebar.
- `panel_ratio` — sidebar share of the window, default `0.28`.
- `panel_refresh` — redraw interval in seconds, default `5`.
- `panel_key`, `panel_menu_key` — override or disable (`false` / `""`) the default bindings.

Use the `Sidebar: Actions…` picker at runtime to toggle the sidebar or move it left/right. The move
is stored per Rex session and live panels update on their next tick.

### Official plugins

Install the bundled official plugins from the repository:

```sh
rex-explorer plugin install plugins/git
rex-explorer plugin install plugins/tasks
```

Use `--force` to replace an existing installation. Plugin actions appear in Rex as
`explorer_plugin_<id>`.

## CLI

All read queries support `--format json` where listed. `panel --snapshot` always prints JSON.

```sh
rex-explorer list --format json
rex-explorer info <project> --format json
rex-explorer status --project <project> --color=never
rex-explorer history --limit 10 --format json
rex-explorer panel --snapshot
rex-explorer doctor
rex-explorer skill
```

Data lives under the platform application-data directory:

- macOS: `~/Library/Application Support/rex-explorer/`
- Linux: `~/.local/share/rex-explorer/`

The directory contains `database.sqlite`, plugin manifests, and per-session panel selection/side
state.

## Lua actions

Built-in palette actions:

- Projects: `explorer_open`, `explorer_open_repo`, `explorer_new`, `explorer_add_repo`,
  `explorer_remove`, `explorer_rename`, `explorer_favorite`, `explorer_discover`,
  `explorer_refresh`, `explorer_status`, `explorer_layout`.
- Sidebar: `explorer_panel`, `explorer_panel_select`, `explorer_panel_menu`.
- Sessions: `explorer_session_switch`, `explorer_session_new`.
- Plugins: `explorer_plugin_<id>` for every action declared by an installed plugin.

## Workspace

| Path | Purpose |
|---|---|
| `crates/core` | Domain model, config, discovery, registry; no UI or SQLite dependency |
| `crates/storage` | SQLite persistence, append-only migrations, repositories |
| `crates/cli` | `rex-explorer` binary, CLI commands, sidebar/viewer/status renderers, Rex bridge, history |
| `crates/cli/src/panel` | Panel submodules: model, sessions, render, run loop, `RexClient` worker, input, menu, files, lifecycle, viewer bridge |
| `crates/plugin-api` | Plugin manifest and JSON-RPC protocol types |
| `crates/plugin-runtime` | Plugin discovery, validation, process lifecycle, RPC, contributions |
| `crates/official-plugins` | Git and Tasks plugins |
| `lua/rex-explorer` | Rex Lua action adapter and sidebar lifecycle |
| `lua/tests` | Deterministic Lua adapter tests |
| `plugins` | Official plugin manifests |
| `skill/SKILL.md` | Embedded agent guide (`rex-explorer skill`) |
| `AGENTS.md` | Guidance for coding agents: commands, layer rules, conventions, sidebar AGENTS parent-child playbook |
| `docs` | Current docs; historical specs and research under `docs/archive` |
| `scripts` | `install.sh` (one-line release installer), live Rex verification scripts, and `check-rustfmt.sh` |

## Documentation

- `docs/right-sidebar.md` — sidebar, workspace explorer, file viewer, and panel lifecycle
- `docs/panel-mouse.md` — mouse/keyboard interactions and redraw model
- `docs/cli-json.md` — JSON output contract
- `docs/plugin-api.md` — plugin protocol and manifest contract
- `docs/plugin-development.md` — building an external plugin
- `docs/rex-integration.md` — Rex APIs and Lua adapter setup
- `docs/architecture.md` — architecture, crates, and data flow

Historical design specs, phase plans, and research notes live under
`docs/archive/` and are not maintained.

## License

MIT. See `LICENSE`.
