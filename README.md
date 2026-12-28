# rex-explorer

A workspace explorer and project manager for [Rex Terminal](https://www.superlogical.com/rex/), written in Rust.
It tracks projects in SQLite, exposes a scriptable JSON CLI, and renders a sidebar panel inside Rex
that shows live sessions, agents, recent Claude Code / Codex / omp / Goose / grok / droid / opencode / cline history, projects, files, and a built-in Git view.

Rex remains the primary UI: `rex-explorer` registers command-palette actions and uses Rex's picker,
input prompts, panes, and layouts. There is no standalone TUI. The sidebar is a normal terminal pane
managed by Rex, so Rex scrolling, zooming, and layout controls keep working.

https://github.com/user-attachments/assets/0cabddc5-9737-45fb-ba28-89fa15c9caa9

## Requirements

- macOS (arm64, x86_64) or Linux (x86_64). Windows is not supported: the panel and plugin runtime
  rely on Unix process groups, signals, and executable permission bits.
- Rex Terminal for the sidebar/actions UI. The CLI also runs standalone.
- `rex` CLI on `PATH` (or `REX_EXPLORER_REX_BIN`) for the Rex integration.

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

Then wire the Rex Terminal integration:

```sh
rex-explorer setup
```

It is idempotent — a config whose recorded `command` is this binary is left
alone, one whose `command` has died (a cleaned source build, an upgraded-away
version) is rewritten — and backs `init.lua` up before the first write.

Re-running the install one-liner upgrades to the newest release — or, once installed,
`rex-explorer upgrade` does it in place (a no-op when this already is the newest release);
the previous version directory stays for rollback. Set `GITHUB_TOKEN` (or `GH_TOKEN`) to
authenticate the GitHub API check and raise the anonymous rate limit; the token is sent only
to `api.github.com` and never appears on the command line.
Override the destination with `REX_EXPLORER_BIN_DIR` and `REX_EXPLORER_DATA_DIR` if `~/.local/bin`
is not your thing.

If `~/.local/bin` is not on your `PATH`, add it:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc   # or ~/.bashrc
```

After `rex-explorer setup`, toggle the sidebar with `cmd+shift+e` on macOS
(`ctrl+shift+e` on Linux) — VS Code's Focus on Explorer view chord, so it lands under
the same fingers. The sidebar quick menu has no shortcut by default because
`cmd+shift+p` / `ctrl+shift+p` is Rex's command palette; use `Sidebar: Actions…` from the palette
or opt in with `panel_menu_key`. Shortcuts are rebindable — see
[Sidebar shortcuts](#sidebar-shortcuts).

The lifecycle continues:

```sh
rex-explorer upgrade    # move to the newest release (GITHUB_TOKEN optional; old versions stay)
rex config reload       # Rex picks the adapter up
rex-explorer uninstall  # undo both: the adapter block, the symlinks, the version directories
```

### Build from source

Requires Rust stable and LuaJIT — see [CONTRIBUTING.md](CONTRIBUTING.md) for the development
environment. Then:

```sh
cargo build --release
install -m 0755 target/release/rex-explorer ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-example ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-git ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-github ~/.local/bin/
install -m 0755 target/release/rex-explorer-plugin-tasks ~/.local/bin/
```

### Verify the setup

Check the local setup with:

```sh
rex-explorer doctor
rex-explorer doctor --fix
```

Checks include running `rex-explorer panel` panes whose recorded command no longer resolves
(`stale-panels`). `--fix` closes only those stale panes; it does not recreate them — the next
`explorer_panel` creates fresh ones from the healthy config.

### Uninstall

One command undoes the install and the Rex wiring — strips the adapter block `setup` added
to Rex's init.lua (backed up first), removes the bin symlinks and the version directories:

```sh
rex-explorer uninstall
```

Or the one-liner, which does the same through the CLI when it is still reachable and falls
back to manual removal when it is not:

```sh
curl -fsSL https://raw.githubusercontent.com/bingryan/rex-explorer/main/scripts/uninstall.sh | sh
```

To only undo the Rex wiring (keep the binaries), run `rex-explorer setup --remove` instead.
A binary not placed by install.sh (source build, `cargo install`, a copy) is left alone —
remove it by hand. App data (`database.sqlite`, plugin manifests) is never touched; delete
the platform application-data directory for a full purge.

### For AI coding agents

An agent installing rex-explorer for a user: run the one-line install above (non-interactive,
only needs `curl` or `wget` and `tar`), then finish the Rex integration:

1. Ensure `~/.local/bin` is on the user's `PATH` (the installer warns if it is not).
2. Run `rex-explorer setup` — it wires the Lua adapter into `~/.config/rex/init.lua`
   automatically: idempotent, backs the file up before the first write, and never touches
   anything beyond the fenced adapter block.
3. Reload Rex with `rex config reload` and verify with `rex-explorer doctor`.
4. Print the runtime usage guide with `rex-explorer skill` — it covers the CLI, palette
   actions, and the sidebar AGENTS parent-child playbook.

Do not edit the user's Rex config by hand; `rex-explorer setup` owns the adapter block and
everything else is configured through the CLI and Rex pickers at runtime.

## Features

- **Workspace Explorer sidebar** (`Tab1`): fixed toolbar, scrollable workspace view, and shortcut
  footer.
  - **SPACES** — live Rex sessions and their windows/tabs, with active markers and custom title
    precedence.
  - **AGENTS** — agent blocks grouped by urgency (`needs you`, `failed`, `done`, `working`, `idle`)
    with logos, ages, and inferred or explicit parent-child trees. Live rows may show a dim sub-row
    with the served model and session cost resolved from the pane's working directory via the
    history feed; hidden when unknown.
  - **HISTORY** — recent local Claude Code, Codex, omp, Goose, grok, droid, opencode, and cline
    sessions with agent, approximate age, and served model chip; clicking resumes and switches to a
    new Rex window.
  - **PROJECTS** — registered projects and repositories with branch and modified-file counts; rows
    open or switch to the corresponding session/tab, and right-click (or `m` on the selected row)
    opens a native Rex menu for open, files view, favorites, rename, and remove registration.
  - **USAGE** — a dim, informational numeric table at the bottom of Tab1: today's summary and
    per-agent tokens plus recorded real cost (magpie-enhanced); no click targets.
- **Light backgrounds**: the panel, Git workspace, and viewer detect the terminal background with
  OSC 11 (re-querying on focus) and adapt their truecolor icons, Git palette, diff colours, and
  syntect theme for light terminals. Set `general.theme` to `"auto"` (default), `"dark"`, or
  `"light"` in the config file; `REX_EXPLORER_APPEARANCE=dark|light` overrides it. Piped and
  one-shot output never queries. See [docs/right-sidebar.md](docs/right-sidebar.md#configuration).
- **Files view** (`Tab2`): file tree that scrolls inside the pane (fixed toolbar and path header,
  wheel and PageUp/PageDown move the viewport), plus a line-numbered viewer with mouse-wheel
  scrolling, `q`/Esc close (with a dim `q or esc to close` footer hint in live Rex panes), and
  side-by-side terminal placement. Modified Git files open a read-only full-file working-tree diff
  against `HEAD` (changed lines marked green/red via `similar`); clicking the same file toggles
  diff/source. Right-clicking a row (or `m` on the selected row) opens a native menu: Open, Add to
  .gitignore…, Add to local exclude…, and Copy path; the ignore choices route to the Git workspace
  (the sidebar never writes Git state).
- **Git view** (`Tab3`): the focused terminal repository's `REPOSITORY` header (name, branch /
  detached SHA / unborn, upstream `↑ahead ↓behind`, dirty marker, in-progress operation marker,
  and `Fetch · Pull · Push` links), then collapsible `CHANGES` (group counts and up to 10 files with
  `+a −d` stats), `COMMITS` (first 20 commits as a compact 4-lane graph with a 5-row preview and a
  tail row into the graph), `BRANCHES` (local then remote with upstream arrows; local rows route a
  checkout confirmation), `SUBMODULES` (hidden when none; read-only rows with a state chip and
  recorded/checked-out short SHAs; clicking an initialized row opens it as its own workspace repo;
  right-click or `m` for Open in Git workspace, Open in new tab, Copy path — uninitialized rows
  offer only Copy path), `WORKTREES` (always shown; folded by default for a single main
  worktree, expanded with a `+ New worktree…` row otherwise; right-click or `m` for a native
  menu), `TAGS` (left-click opens Commit Detail; right-click or `m` opens a native menu:
  Open commit, Push tag…, Delete local tag, all routed to the workspace), and display-only
  `STASHES`. Click-through opens
  the floating Git workspace on the matching view; the sections scroll with the wheel.
- **Plugins view** (`Tab4`): enabled API v2 plugin views (the toolbar tab appears only when at least
  one is installed). Background worker fetches `ui.get_view` on open, after a 1 s context debounce,
  on `r`/refresh, and every `refresh_secs`; rows show title, dim subtitle, and colored badges, with
  toolbar/row action spans. Enter runs a row's first action, action keys run bound actions, `m`
  lists all row actions in a native picker; actions with `confirm`/`input`/`choices` run native
  dialogs first, then execute with a 60 s timeout and a `running…` notice. Action effects
  (`notice`, `open_url`, `run_in_pane`, `refresh`) are validated host-side; failures keep the last
  rows and show a visible `stale · <reason>` line. Plugin strings are sanitized for control/BiDi
  characters before rendering.
- **Git workspace** (floating layer, one per Rex window): opened from the palette, Tab3, the sidebar
  `Fetch · Pull · Push` links, or `git-workspace-open`.
  - **Changes** — grouped Staged / Unstaged / Untracked / Conflicted rows, selected-file diff
    preview, inline `Fetch · Pull · Push · Fetch all` links, and a `Worktrees` link. Gitlink
    (submodule) rows show a `submodule` marker and the recorded/checked-out short SHAs instead of
    a diff, and Enter opens that submodule as its own repository in the workspace (uninitialized
    rows show a `git submodule update --init` notice). Stage and
    unstage run immediately; discard, commit, amend and
    worktree operations use native Rex dialogs. Untracked rows also have an `m`/right-click menu
    to add the file or all files with its extension to `.gitignore` or the local exclude file,
    warning when tracked paths still match until they are untracked.
  - **Conflict resolution** — conflicted rows in Changes and File Diff offer kind-specific
    actions: Keep `<ours>` / Keep `<theirs>` / Mark resolved for both-sided conflicts, Keep file /
    Delete file for one-sided conflicts, and Open in editor (`$VISUAL` / `$EDITOR` in a split
    beside the workspace, or a read-only Blob fallback). Side labels come from the merge/rebase/
    cherry-pick/revert state (rebase labels are swapped to match `--ours`/`--theirs`) and truncate
    long names; previews highlight conflict markers in the palette warn colour. Keys `o`, `O`,
    `a`, `e`, and `m` (or right-click) cover the actions; stale dialogs abort under the repo lock
    and the last resolution announces that Continue is available.
  - **File Diff, Commit Graph, Commit Detail, Compare** — full scrollable File Diff (work-tree
    pairs offer the Changes actions; revision pairs are read-only); paged Commit Graph with real
    DAG lanes, inline ref chips, search (`/` find, `n` next), server-side filters (`f`: author,
    path, since, until, literal `-S`, clear all; chip row with remove/Clear, filtered-view
    header, cancellable `Searching…`, lanes from the filtered parents) and Open details;
    Commit Detail with body, parents, changed files, read-only diff preview, author-line
    signature status (Good/Bad/Unknown/Expired/Revoked/unavailable), compare with HEAD /
    working tree, revert, cherry-pick, checkout (detached), create tag here (Commit Graph /
    Commit Detail row menu), reset current branch to here (`x` or the Commit Graph row menu),
    and amend on HEAD; Compare view for `<commit>..HEAD` or `<commit>..working tree`.
  - **Commit actions and in-progress banner** — confirmations name the commit subject and short
    SHA; a merge commit asks for its mainline parent; an in-progress revert, cherry-pick, merge or
    rebase shows a banner with Continue (only with no conflicts), Skip (empty cherry-pick/revert)
    and danger-confirmed Abort.
  - **Sync** — Fetch / Fetch all (prunes), Pull (fast-forward by default; a diverged branch opens a
    rebase/merge picker), and Push (never forced; offers set-upstream when needed). Network jobs
    are non-interactive, time out after 120 s, show progress with a clickable Cancel, and strip
    credentials from URLs in any message.
  - **Amend** — offered only when HEAD is born, not a merge, and neither pushed nor tagged; detached
    HEAD warns in the confirm; HEAD movement since the dialog aborts and asks to confirm again.
  - **Reset** — `Reset current branch to here…` on Commit Detail and the Commit Graph row menu
    (right-click or `m`), or `x`: Soft / Mixed / Hard picker; Hard is a danger confirm listing
    unique files lost (staged/unstaged breakdown), conflicted files, and submodule pointer
    changes while keeping untracked files; a hard reset refuses to overwrite untracked/ignored
    paths tracked by the target; detached HEAD warns that no branch changes; stale HEAD or
    worktree/index drift aborts; the success notice names the previous SHA for the reflog and
    points at the Reflog view (`g` in Commit Graph).
  - **Tags** — `Create tag here…` on Commit Detail and the Commit Graph / Commit Detail row menu
    (`m` or right-click): tag name input validated with `check-ref-format`, then an optional
    message (empty = lightweight; non-empty = annotated via stdin, honoring signing config
    non-interactively). Tag chips in Commit Graph and Commit Detail open a tag menu: Push tag to
    the default remote (branch upstream remote, else `origin`; remote picker when several;
    progress and clickable Cancel; never forced), Delete local tag (danger confirm naming the
    commit subject and short SHA; local only, remote copies untouched), and Copy name. Tab3 TAGS
    rows have a native right-click/`m` menu (Open commit, Push tag…, Delete local tag) that routes
    to the workspace; the sidebar never writes Git state.
  - **Reflog** — read-only newest-first reflog for HEAD or a local branch (ref picker in the
    header; 200 entries per page; colored action chips, short SHA, message, age; pruned objects dim
    with `gone` and only Copy SHA). Row actions reuse the existing flows: Open commit, Create
    branch here (start point = entry SHA), Checkout (detached confirm), Reset current branch to
    here (existing reset flow), and Copy SHA; native `m`/right-click menu. Opened from the Commit
    Graph `Reflog` link or `g`, the palette (`view = "reflog"`), or
    `git-workspace-open --view reflog`.
  - **Worktrees view** — list, switch, open in a new Rex tab, new worktree (branch, path, confirm),
    remove (clean, non-main, non-current, unlocked; danger-confirmed, never `--force`), and prune.
  - **Layer controls** — drag the title row, minimize (`—`), maximize/restore (`⤢`), close (`✕`),
    and native corner resize; bounds are saved after 500 ms.
  - **Safety** — writes are serialized per repository (a per-common-git-dir lock); commands never
    pass `--force`, `--force-with-lease` or a `+refspec`, and `git clean` is never called;
    destructive actions use native Rex confirms; the sidebar routes writes to the workspace pane
    and never writes Git state itself.
- **Mouse + keyboard panel controls**: clicks, wheel scrolling, disclosure/fold toggles, and panel
  shortcuts; no alt-screen. Rex operations run on a background worker so the panel stays responsive;
  failed actions show a five-second notice in place of the shortcut footer (and on stderr).
- **Configurable sidebar**: right or left placement (`panel_side`), toggle and sidebar-menu
  shortcuts, and a live `Sidebar: Actions…` picker.
- **Project registry**: discovery, search, favorites, availability, repositories, rename, and
  open-session bookkeeping. Git is optional.
- **History**: read-only scanning of local Claude Code, Codex, omp, Goose, grok, droid, opencode, and
  cline sessions, run in the background with mtime/size-keyed per-file and per-database caches,
  incremental Claude usage accounting, and incremental magpie gateway usage when installed.
- **Plugin runtime**: process-isolated JSON-RPC 2.0 plugins with manifest validation, capability
  checks, crash isolation, declarative facts/sections/actions, and API v2 views, row actions,
  host-validated effects (`notice`, `open_url`, `run_in_pane` gated by `pane_launch`, `refresh`),
  per-plugin `env_passthrough`, and background refresh with a per-repository cache.
- **Bundled official plugins** (source in this repo, installed separately with `plugin install`):
  Git, project Tasks (`<project>/rex-explorer.toml`), and GitHub (open pull requests and
  issues in the Tab4 Plugins view, with open-in-browser and PR checkout actions; needs `gh`).
- **Rex Lua adapter**: palette actions for projects, sessions, Git, layouts, and the sidebar, plus
  one `explorer_plugin_<id>` action per plugin action.

### History usage data

Per-session usage comes from what each agent (or the magpie gateway) records locally; tokens are
never estimated and there are no price tables. The `USAGE` section's `today` line sums every
session from the local day across these sources (not just the five displayed HISTORY rows), and its
per-agent rows roll up today's tokens and real cost per agent:

- **omp** — tokens and recorded cost from `~/.omp/stats.db` (`session_rollup`).
- **goose** — tokens from `~/.local/share/goose/sessions/sessions.db` when recorded (sessions with
  no stored token count show no suffix).
- **codex** — cumulative tokens from the last `token_count` event in the rollout transcript.
- **claude** — summed per-assistant-message usage from `~/.claude/projects` transcripts, parsed
  incrementally as files grow.
- **opencode** — tokens and recorded cost from `~/.local/share/opencode/opencode.db` (`session_v2`)
  when present.
- **magpie** — when installed (`~/.config/magpie/usage.jsonl` exists), per-request gateway records
  joined by native session id: a served model chip (`· <model>`) on HISTORY rows, token fallback
  for sources with none, and today's gateway credits attributed per agent as the USAGE row cost
  when > 0 (else native cost). Today's gateway credit total replaces the native-only today cost
  when > 0. Missing file or unmatched ids leave rows unchanged. Magpie's `credits-daily.json` and
  `quotas.json` are not read; quota display is not implemented.
- **grok, droid, cline** — listed as rows only; their local stores have no token fields.
- **gemini, qwen, aider, gh-copilot** — store nothing usable locally, so they are not listed.

## Rex Terminal setup

The easy way:

```sh
rex-explorer setup
```

It finds the config Rex reads, appends the adapter block below (backing the file up first,
skipping if the module is already loaded), and tells you the reload step. Pass `--lua-dir` if
the Lua adapter lives somewhere it cannot auto-detect.

Or add the adapter to `~/.config/rex/init.lua` by hand:

```lua
package.path = "/path/to/rex-explorer/lua/?.lua;/path/to/rex-explorer/lua/?/init.lua;" .. package.path

require("rex-explorer").setup({
  command = "rex-explorer", -- or an absolute path to the release binary
  panel_tabs = true,        -- ensure every tab in a session has a sidebar
  panel_side = "right",     -- "right" (default) or "left"
  -- panel_key = "cmd+shift+e",           -- default on macOS; ctrl+shift+e elsewhere; false disables
  -- panel_menu_key = "alt+m",         -- opt-in quick menu; no default (never claims Rex's palette key)
})
```

With the one-line installer the adapter lives under the installed version directory, e.g.
`~/.local/share/rex-explorer/v0.1.0/lua/` (what `rex-explorer setup` writes for you).

Reload Rex's config with `rex config reload`.

### Sidebar shortcuts

| Action | macOS default | Linux default |
|---|---|---|
| `explorer_panel` — toggle sidebar | `cmd+shift+e` | `ctrl+shift+e` |
| `explorer_panel_menu` — toggle / move left / move right | none | none |

The sidebar quick menu has no default shortcut: `cmd+shift+p` / `ctrl+shift+p` is Rex's command
palette, and a plugin must not claim a system shortcut. Opt in with
`panel_menu_key = "<key>"` in `setup`.

In-panel keys (when the sidebar pane has focus):

| Key | Action |
|---|---|
| `m` | open the native Rex menu for the selected PROJECTS/repository row (Tab1), WORKTREES row (Tab3), or plugin row actions (Tab4) |
| Tab4 keys | Up/Down/`j`/`k` select, Enter runs the row's first action, action `key`s run bound actions, `r` refreshes the view |
| `s` | toggle the keyboard-help screen |
| Up/Down, `k`/`j`, Enter, `1`–`9` | select, open, or jump to a visible row |
| PageUp/PageDown | scroll the active scrolling view |
| `n` / `t` / `f` / `r` | new session / Terminal view / Files view / refresh |
| Esc | close help or clear the selection, else focus the terminal |

The floating Git workspace pane has its own keys (`s` stage, `u` unstage, `c` commit, `d` discard
or remove worktree, `x` reset to selected commit, `y` copy SHA, `f` filter commit graph, `/` find
commit, `g` open Reflog (Graph), `n` next match or new worktree, `t` open
worktree in a new tab, `p` prune, `b`/Backspace back, `r` refresh, `q`/Esc close, arrows/`j`/`k`
select, Enter open) and mouse controls; see [docs/git-workspace.md](docs/git-workspace.md).

Sidebar options:

- `panel_side = "right" | "left"` — default side for new sessions and toggles.
- `panel_tabs = true` — backfill tabs that have no sidebar.
- `panel_ratio` — sidebar share of the window, default `0.28`.
- `panel_refresh` — redraw interval in seconds, default `5`.
- `files_size = "all" | "files" | "off"` — Files view sizes: files and
  directories (default), files only (no directory walks), or no size column.
- `files_dim_ignored = true | false` — dim git-ignored Files view rows
  (default `true`; `false` skips matcher building).
- `panel_key` — override or disable (`false` / `""`) the toggle binding.
- `panel_menu_key` — opt in to a sidebar quick-menu binding (no default; `false` / `""` stay
  unbound).

Use the `Sidebar: Actions…` picker at runtime to toggle the sidebar or move it left/right. The move
is stored per Rex session and live panels update on their next tick.

### Official plugins

Install the bundled official plugins from the repository:

```sh
rex-explorer plugin install plugins/git
rex-explorer plugin install plugins/tasks
rex-explorer plugin install github
```

`plugin install` accepts a plugin directory or a bundled plugin id (`git`, `tasks`, `github`);
installing from a path also works for a source checkout. Use `--force` to replace an existing
installation. Plugin actions appear in Rex as `explorer_plugin_<id>`.

Bundled plugins upgrade themselves over stale user copies: when a newer app release ships a
newer manifest version for the same plugin id, `plugin list`, `plugin info`, the sidebar plugin
scan, and `rex-explorer upgrade` post-install replace the user copy with the bundled one. The
previous copy is kept beside it as `<id>.upgraded-<timestamp>` for rollback. Equal or newer user
copies and third-party plugins are never touched. If the new manifest changes `env_passthrough`,
the new names are re-approved and a notice names them.

To refuse the automatic upgrade, pass `--no-sync` to `plugin list` or set
`REX_EXPLORER_PLUGIN_NO_SYNC=1` (the panel and `rex-explorer upgrade` paths honour the env var).
To pin a specific copy, install it with `plugin install <path> --force`; a version newer than
the bundled one is left alone. `plugin install github --force` reinstalls the bundled copy
explicitly, and `plugin list` shows each entry's origin (`bundled`, `user`, or
`bundled-over-user`).

- **Orca sidebar plugin** — `orca-plugin.json` and `plugins/orca/` add the **Rex Fleet** panel to
  [Orca](https://github.com/stablyai/orca)'s right sidebar; install with
  `orca plugin install bingryan/rex-explorer` (see [plugins/orca/README.md](plugins/orca/README.md)).

The GitHub plugin shows the focused terminal repository's open pull requests and issues in the
Tab4 **Plugins** view. It needs the [GitHub CLI](https://cli.github.com) (`gh auth login`) and
approves the manifest's `GH_TOKEN` / `GITHUB_TOKEN` / `GH_HOST` / `GH_ENTERPRISE_TOKEN`
passthrough names at install, enable, or automatic upgrade time. See
[plugins/github/README.md](plugins/github/README.md).

## CLI

All read queries support `--format json` where listed. `panel --snapshot` always prints JSON.

```sh
rex-explorer list --format json
rex-explorer info <project> --format json
rex-explorer git status|log|show|refs|worktrees --repo <path> --format json
rex-explorer git-workspace-open --session <id> --repo <path> --format json
rex-explorer status --project <project> --color=never
rex-explorer history --limit 10 --format json
rex-explorer panel --snapshot
rex-explorer doctor
rex-explorer setup
rex-explorer upgrade
rex-explorer uninstall
rex-explorer skill
```

The `git …` commands are read-only (`log` takes `--limit`/`--skip`/`--all`, `show` takes `--sha`,
`worktrees` lists worktrees with dirty/upstream summaries); `git-workspace-open` opens or reuses
the floating workspace layer and prints JSON (`layer_id`, `block_id`, `created`). Git writes have
no CLI surface: they happen only in the workspace pane behind user dialogs.

Data lives under the platform application-data directory:

- macOS: `~/Library/Application Support/rex-explorer/`
- Linux: `~/.local/share/rex-explorer/`

The directory contains `database.sqlite`, plugin manifests, and per-session panel selection/side
state.

## Lua actions

Built-in palette actions:

- Projects: `explorer_open`, `explorer_open_repo`, `explorer_new`, `explorer_add_repo`,
  `explorer_remove`, `explorer_rename`, `explorer_favorite`, `explorer_discover`,
  `explorer_refresh`, `explorer_status`, `explorer_file_open`, `explorer_layout`.
- Sidebar: `explorer_panel`, `explorer_panel_select`, `explorer_panel_menu`.
- Sessions: `explorer_session_switch`, `explorer_session_new`.
- Git: `explorer_git_open`.
- UI-only (called by the sidebar/workspace, not for the palette): `explorer_git_confirm`,
  `explorer_git_input`, `explorer_git_pick`, `explorer_pick`.
- Plugins: `explorer_plugin_<id>` for every action declared by an installed plugin.

## Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md) — development environment, build/test commands, hooks, CI
- `docs/right-sidebar.md` — sidebar, workspace explorer, file viewer, and panel lifecycle
- `docs/git-workspace.md` — Git view and floating Git workspace user guide
- `docs/git-workspace-design.md` — Git workspace design notes and shipped history
- `docs/panel-mouse.md` — mouse/keyboard interactions and redraw model
- `docs/cli-json.md` — JSON output contract
- `docs/plugin-api.md` — plugin protocol and manifest contract
- `docs/plugin-development.md` — building an external plugin (API v2 GitHub example included)
- `docs/rex-integration.md` — Rex APIs and Lua adapter setup
- `docs/architecture.md` — architecture, crates, and data flow

Historical design specs, phase plans, and research notes live under
`docs/archive/` and are not maintained.

## Contributing

Pull requests welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the development environment,
build and test commands, commit conventions, and repository layout.

## License

MIT. See `LICENSE`.
