# Rex Terminal Integration

Rex integration is the primary interface of rex-explorer. The CLI works
standalone, while the Lua adapter (`lua/rex-explorer/`) registers palette
actions and manages sidebar panes so the same features are available inside
Rex. The adapter is pure Lua 5.1 (runs under LuaJIT), has no dependencies, and
loads without a Rex server: outside Rex, `setup` is a no-op and actions return
`{ ok = false, error = ... }`.

## Setup

Add the adapter to `~/.config/rex/init.lua`:

```lua
package.path = "/path/to/rex-explorer/lua/?.lua;/path/to/rex-explorer/lua/?/init.lua;" .. package.path

require("rex-explorer").setup({
  command = "rex-explorer", -- CLI binary; use an absolute path if not on PATH
  panel = true,             -- create a sidebar for new sessions
  panel_side = "right",     -- "right" (default) or "left"
  panel_tabs = true,        -- ensure every tab in a session has a sidebar
  panel_ratio = 0.28,       -- sidebar share of the window width
  panel_refresh = 5,        -- redraw interval in seconds
  files_size = "all",       -- "all" (default), "files" or "off"
  files_dim_ignored = true, -- dim git-ignored entries (default true)
  -- panel_key = "cmd+shift+e",        -- default on macOS; ctrl+shift+e elsewhere
  -- panel_menu_key = "alt+m",  -- opt-in quick menu; no default (never claims Rex's palette key)
  -- layout = ...,                  -- optional custom Rex layout builder
})
```

`panel_key` binds `explorer_panel`; `panel_menu_key` binds
`explorer_panel_menu` (`Sidebar: Actions…`, with toggle / move left / move
right). `false` or `""` disables a default binding. After changing the config,
run `rex config reload`; use `rex-explorer doctor` to check actions, running
panels, binary presence, and the backfill lock.

Installing the adapter through Rex's plugin manager under
`~/.local/share/rex/plugins/<owner>/<repo>/` (for example
`~/.local/share/rex/plugins/bingryan/rex-explorer/`) is a supported layout:
point `package.path` at that checkout's `lua/` directory. The adapter has no
fixed install path — the CLI comes from `command` or `PATH` — so nothing else
assumes `~/.local/share/rex-explorer/<version>/lua`.

## Lua action adapter

Source: `lua/rex-explorer/` (`init.lua`, `cli.lua`, `items.lua`, `sessions.lua`,
`panel.lua`, `layout.lua`). `setup` reads installed plugin actions once at load
time via `rex-explorer plugin actions --format json` and registers an
`explorer_plugin_<id>` action for each. Load-time CLI calls run through plain
`rex.exec` (never `rex.exec.session`, which needs an action/session context on
newer Rex). Inside actions the session exec is preferred; only the no-context
failures ("there is no session to run the command in" and "cannot make API
calls") fall back to `rex.exec`, so other failures never run a remote
command locally. If no exec is usable at load (for example `rex config
check`), plugin discovery is skipped silently and the reason stays in
`M.plugin_actions_error`; the listing is retried once from the first
`explorer_*` action instead of warning on reload.

### Verified Rex APIs

The adapter uses APIs probed against the installed Rex server (historical probe
notes are in `docs/archive/research/`):

- `rex.action{ name, title, description, keywords, category, args, run }`
- `rex.bind(key, action[, args])`, `rex.mode(name, opts)`
- `rex.ui.pick{ title, placeholder, allow_other, items }`
- picker item fields: `id / title / subtitle / icon / detail`
- `rex.ui.input{ title, placeholder, value, confirm }`
- `rex.json.decode`
- `rex.layout.block{ flavor, options }`, `rex.layout.horizontal(ratio, a, b)`
- `rex.session.new_window{ layout, session_id?, window_label?, keep_open? }`
- `rex.block.call("com.superlogical.terminal", "process", { block_id? })`
- `rex.client.queue("session.select")` / `client.perform` for switching the app

If an API is missing or behaves differently on your Rex version, record the
evidence and adapt instead of guessing.

### Action catalog

| Action | Interaction | Behavior |
|---|---|---|
| `explorer_open` | picker | Pick project → find-or-create its session → foreground it |
| `explorer_open_repo` | picker | Pick repo in project → tab in project session |
| `explorer_file_open` | picker + input (over 2,000) | Use session selection or `args.project_id`, else pick project → filter relative paths → open in viewer |
| `explorer_new` | input chain | Name → path → register → offer open |
| `explorer_add_repo` | picker + input | Pick project → repo path → `repo add` |
| `explorer_remove` | picker + confirm | Pick project → confirm → unregister (files untouched) |
| `explorer_rename` | picker + input | Pick project → new name |
| `explorer_favorite` | picker | Toggle favorite; favorites sort first |
| `explorer_discover` | picker | Discovery candidates → register → offer open |
| `explorer_refresh` | none | `rex-explorer refresh`, confirm line on completion |
| `explorer_status` | none | Split a status pane: `rex-explorer status --project <id>` |
| `explorer_layout` | picker | Pick project → open or compose its configured layout |
| `explorer_panel` | none | Toggle the sidebar in the active window |
| `explorer_panel_select` | picker | Pick the selected project for a live panel |
| `explorer_panel_menu` | picker | Toggle sidebar or move it left/right |
| `explorer_session_switch` | picker / arg | Switch to a live session (optional `args.session_id`) |
| `explorer_session_new` | input | Create a new named session and foreground it |
| `explorer_git_open` | none | Open or reuse the floating Git workspace for the focused terminal's repository (optional `args.view`, `args.sha`, `args.file`, `args.side`) |
| `explorer_git_confirm` | confirm dialog | UI-only: `rex.ui.pick` confirm/cancel for the workspace pane; danger dialogs list Cancel first; argument errors return `{ confirmed, why }`; a `rex.ui.pick` error escapes as a Lua error (Rex has no action error hook, so the Rust caller treats the failed call as no) |
| `explorer_git_input` | input dialog | UI-only: `rex.ui.input` text input for the workspace pane; argument errors return `{ text, why }`; a `rex.ui.input` error escapes and is treated as no |
| `explorer_git_pick` | picker dialog | UI-only: `rex.ui.pick` single choice for the workspace pane (merge mainline parent selection); `options` is a JSON list of `{ id, title }`; returns `{ id, why }`; errors return `{ id = nil, why }`, UI errors escape and are treated as no |
| `explorer_pick` | picker dialog | UI-only: generic `rex.ui.pick` single choice for sidebar row menus; `title`, optional `placeholder`, and `items` as a JSON list (or Lua table) of `{ id, title, icon?, destructive? }`; returns `{ id, why }`; argument/availability errors return `{ id = nil, why }`, UI errors escape and are treated as no. Never runs the CLI or git |
| `explorer_plugin_<id>` | none | Run a plugin-declared action through `plugin run <id>` |

`explorer_panel` has a default binding (`panel_key`). `explorer_panel_menu` has
no default: `cmd+shift+p` / `ctrl+shift+p` is Rex's command palette, so it must
be opted into with `panel_menu_key`. Other actions use user-chosen bindings;
pick chords that do not overlap Rex's system shortcuts, for example:

```lua
rex.bind("alt+g", "explorer_open")
rex.bind("alt+o", "explorer_file_open")
rex.bind("alt+r", "explorer_open_repo")
```

On Linux use `ctrl+...` modifiers. The toggle default can be overridden or
disabled through `setup`.

### Data flow

1. Lua invokes the CLI through a login shell (the Rex server may not inherit
   the user's `PATH`).
2. Output is decoded with `rex.json.decode` (contract: `docs/cli-json.md`).
3. Picker rows are assembled from CLI JSON plus live Rex session/block state.
4. Selecting a project finds an existing live session or creates one using the
   configured layout. Existing sessions are not rearranged unless
   `explorer_layout` is invoked explicitly.
5. `list` rows carry `open: { session_label } | null` as a stored snapshot, not
   a liveness claim.

### Sidebar and status panes

The sidebar is a normal Rex terminal pane (`rex-explorer panel --refresh N`)
managed by Rex. It supports Tab1 Workspace Explorer (`SPACES`, `AGENTS`,
`HISTORY`, `PROJECTS`), Tab2 Files plus a separate viewer pane, and Tab3 Git
workspace summary. Right-clicking project, repository, or worktree rows (or
pressing `m` on the selected row) opens native Rex pickers through
`explorer_pick` / `explorer_git_input` / `explorer_git_confirm` on a dedicated
panel dialog thread; pickers open centered in the Rex window. If the adapter
is old and the action is missing, the footer suggests `rex config reload`. See
`docs/right-sidebar.md` and `docs/panel-mouse.md` for layout, input, and
lifecycle details.

### Git workspace pane

`explorer_git_open` forwards `args.view`, `args.sha`, `args.file`, and
`args.side` to
`rex-explorer git-workspace-open --session <id> --repo <cwd> --view <changes|file-diff|graph|reflog|commit|worktrees|checkout> [--sha <oid>] [--file <path>] [--side staged|unstaged] [--worktree <path>] [--worktree-action remove|new] [--branch <name>] --format json`,
which finds the active window's floating layer labelled `rex-explorer git`
whose block id is recorded in a workspace state file for that window (a
label-only match never reuses a user block): minimized layers are restored
and focused, normal layers are focused, and both receive a `navigate`
request over the pane's control socket. When no layer exists it creates one
with `session.new_layer` running `rex-explorer git-workspace --session <id>
--repo <root> --view …` directly (no tty shell wrapper). The pane
(`crates/cli/src/git_workspace/`) owns its workspace state, Changes, File
Diff, Commit Graph, Commit Detail, Compare and Worktrees views, rendering,
input, layer drag/minimize/maximize/close controls,
debounced bounds preference, and the control socket plus per-block state
file (`s-<hash(block)>.json`, recording `window_id` and `block_id`) in the
private per-user runtime directory. The sidebar's Tab3 Repository header,
CHANGES rows, COMMITS/BRANCHES/TAGS row clicks, WORKTREES rows and heading,
the Changes-header Worktrees link, and the Lua open action all call the open
path. Worktree creation, removal (clean, non-main, non-current, no
`--force`), pruning and switching run in the workspace pane behind the
existing `explorer_git_input` / `explorer_git_confirm` dialogs and the
per-repository lock keyed by the common git dir; Tab3's WORKTREES row menu
also offers Open in new tab (`rex window new` in the same session) and
Copy path. The Tab3 `Fetch · Pull · Push` row routes through the same open
path with a `{"kind":"sync","action":"fetch"|"pull"|"push"|"fetch_all"}`
navigate target; the workspace's Changes and Commit Graph headers expose
the same actions. Fetch prunes (`--prune <remote>` or `--all` via Fetch
all), Pull uses `--ff-only` first and offers a rebase/merge picker on
divergence (preselected from `pull.rebase`, never skipping the picker),
conflicts land in the Continue/Abort banner, and Push offers Push and set
upstream (`-u`, picking among multiple remotes) and never forces. Network
jobs use the `GitWriter` and per-repo lock with a 120 s timeout, report
progress plus clickable Cancel in the footer (Cancel kills the process
group), and run non-interactively: `GIT_TERMINAL_PROMPT=0`,
`GCM_INTERACTIVE=never`, failing `GIT_ASKPASS`, removed `SSH_ASKPASS`,
and `-o BatchMode=yes` appended to the user's `GIT_SSH_COMMAND`.
Credentials are stripped from remote URLs before stderr, notices,
timeout arguments, or JSON; authentication failures show a clear
terminal-fetch hint. No new Lua action is required.

The workspace pane has one `GitWriter` thread and one `GitReader` thread:
writes serialize behind a per-repository `flock` lock (a held lock reports
"another rex-explorer window is writing to this repository"), reads are
tagged with the repository generation and stale results are dropped, and a
1 s process-free `RepoStamp` tick triggers refreshes. While visible on a
work-tree view, status refreshes on a bounded 5 s timer and immediately on
focus-in; the render loop never runs git or rex. The renderer keeps only
visible rows, computes graph rows per loaded page (200 commits per page,
continued through one lane allocator; next page loads within 40 rows of the
end), and sanitizes every text field. The Commit Graph view pages
`--date-order --all` with refs inline, lane colors, a bottom detail strip,
`Enter` Open details, `y` Copy SHA, `/` Find commit (subject/author/SHA
prefix dialog, `n` next match, loading up to 2,000 commits) and a dim
end/shallow-history footer. Local-branch ref chips in Graph rows and Commit
Detail refs route a branch-checkout confirmation to the pane (remote/tag
chips are not checkout targets). Commit Detail renders the subject,
author/date/SHA, refs, body, changed files (merges diff against the first
parent with a `changes vs first parent` note), and a read-only revision diff
preview; its action rows offer Copy SHA, Open diff, Go to parent links, Back,
and Compare with HEAD / Compare with working tree, Revert…, Cherry-pick…,
Checkout… (detached), and Amend… when the detail is HEAD. Compare views list
the tracked file changes for
`<commit>..HEAD` (`Rev(commit)` vs `Rev(HEAD)`) or `<commit>..working tree`
(`Rev(commit)` vs `WorkTree`) with a diff preview, and open any file in the
read-only File Diff view. Revert/cherry-pick use `--no-edit`; merge commits
first ask `explorer_git_pick` to choose the `-m` mainline parent, then
confirm. Every action has a confirmation naming the commit subject and short
SHA (detached checkout and Abort are danger dialogs with Cancel first); every
cancel path writes nothing. Revert, cherry-pick and checkout refuse while
another operation is in progress, and checkout never forces/discards changes:
if git refuses because local changes would be overwritten, the notice shows
git's message and the overwritten file list. In-progress state files are read
from the worktree's own git dir; a workspace banner shows
`<Operation> in progress · N conflicts · Continue · Abort` (Continue enabled
only with no conflicted paths, Abort danger-confirmed), and Tab3's Repository
header shows the matching marker linking to the workspace. The Back stack
(capped at 50) restores selection and scroll; a missing or gc'd commit shows
a recoverable empty state with Back. File Diff for a revision pair is
read-only (no stage/discard actions). Stage/Unstage run
immediately; Discard asks `explorer_git_confirm` naming the file count and
"Untracked files are not affected" (untracked paths are refused by core
too); Commit asks `explorer_git_input` then `explorer_git_confirm` showing
the subject, and only writes when both dialogs return yes. Amend (message
only or with staged changes) is offered from Changes and on HEAD's Commit
Detail: the input is prefilled with HEAD's full message, the confirm names
the commit and warns when HEAD is detached, and the write runs
`commit --amend --no-reset-author -F -` through the writer and repository
lock (author kept, hooks run, no staged changes required). When something is
staged and amending is available, the Changes Commit chain first picks
`New commit` (first) or `Amend <short sha> <subject>`, then the message
input and confirm. Amend is hidden for unborn or merge HEADs and while an
operation is in progress; when HEAD is reachable from a remote-tracking ref
or the upstream, the link is shown disabled with "already pushed — amending
would require a force push" in the hint line and no force push is ever
offered. Under the lock, HEAD moved since the dialog opened aborts with
"HEAD changed, confirm again"; a failed hook leaves HEAD unchanged. The
success notice reports old → new short SHA and that the old commit is in the
reflog. Dialog calls are
bounded at 5 minutes with a process-group kill and a timed-out/failed call is
treated as no, with `dialog_open` always cleared. Discard is offered only on
unstaged rows and its notice re-reads status to report what git actually
changed. The dialog actions are UI-only (argument prep `pcall`-guarded,
never spawn git; the Rex UI call itself is not wrapped in `pcall` because
Rex's picker yields across it — live-verified, a `pcall` turns a working
dialog into `why = "failed"`). Danger confirmations list Cancel first.
`rex.action` exposes no hidden flag or error hook (`rex actions --json`), so
their palette titles are explicit: `Git: Confirm`, `Git: Input` and
`Git: Pick`; UI errors escape the action and the Rust caller treats the
failed call as no.

`rex-explorer status --project <id> [--refresh N] [--color auto|always|never]`
renders a primary-screen status pane: header (name, path, session),
`REPOSITORIES` (branch, dirty, ahead/behind), and plugin `EXTENSIONS` sections
(for example Git and Tasks). No alt-screen is used, so Rex native scroll, search,
and zoom keep working.

For the user-facing view, keys, action safety rules, sync/auth behavior and
known limitations, see [git-workspace.md](git-workspace.md).

## Plugins

Bundled official plugins are installed separately with
`rex-explorer plugin install plugins/git` and
`rex-explorer plugin install plugins/tasks` (use `--force` to replace). They
contribute picker facts, status sections, and palette actions through the
JSON-RPC plugin runtime. See `docs/plugin-api.md` and
`docs/plugin-development.md`.
