# Git Workspace — Design

**Status:** Implemented (v0.3.0–v0.8.0); living design notes
**Input:** `Git Workspace Implementation Specification.md` (hereafter "spec")
**Rex version verified:** 1.0.1, `api_revision` 31
**Scope of this document:** began as the Phase 0 deliverables (spec §15) —
existing capability audit, Rex UI capability report, technical design, file
list, revised MVP scope, and the spec changes this design depends on.
Sections 1–17 are the original design record; sections 18–20 and the code on
`main` supersede the "later phase" notes above them. User-facing behavior is
documented in [git-workspace.md](git-workspace.md).

## Shipped

| Version | Feature | PR |
|---|---|---|
| v0.3.0 | Git workspace: floating layer, Changes, File Diff, Commit Graph, Commit Detail, Tab3 Git view | #72 |
| v0.3.1 | Files view clipped to the pane height and scrolls inside the pane | #74 |
| v0.4.0 | Worktrees: Tab3 section, Worktrees view, read-only `git worktrees` JSON | #76 |
| v0.4.1 | Retry backoff and review fixes for worktree/Git flows | #78 |
| v0.5.0 | Commit actions: compare, revert, cherry-pick, checkout, in-progress banner | #80 |
| v0.5.1 | Upgrade errors for GitHub rate limits and optional token | #82 |
| v0.6.0 | Remote sync: fetch, pull, push | #84 |
| v0.7.0 | Amend | #86 |
| v0.8.0 | Native sidebar menus (`explorer_pick`, worktree row menu) | #88 |
| v0.21.0 | Read-only submodule status: Tab3 `SUBMODULES` section, native menu, Changes gitlink marker | — |

This closes the Git roadmap (remaining items 1–7, v0.15.0–v0.21.0).

The spike scripts that backed the original UI findings lived in
`/tmp/rexspike/` (`native.py` is the approved look and interaction;
`graph.py` holds the lane allocator prototype).

---

## 1. Decisions already taken

| # | Decision | Source |
|---|---|---|
| D1 | Main Content is a **floating Rex Layer** holding one interactive pane, not the Tab2 detach + split model. | user, spike |
| D2 | Git execution is **rewritten** as one bounded executor in `core`; the three existing runners are migrated onto it. | user |
| D3 | The diff model may change to support revision pairs. | user |
| D4 | The reduced MVP scope in §14 is accepted. | user |
| D5 | Visual style: terminal default fg/bg, GitLens-like truecolor palette when the terminal supports it (`COLORTERM=truecolor|24bit` or Rex) with the approved ANSI-16 mapping as fallback (table in §10.4), thin rounded graph lines (`│ ─ ╭ ╮ ╯ ╰ ├ ┤ ┬ ┴ ┼`), bold only for title / selected / HEAD / change letters, metadata in the palette's meta color, text-link actions, title-row window controls. WORKTREES rows use the same roles: current marker/name bold, branch green, detached short SHA blue, dirty count amber, upstream/tags/meta dim (follow-up §18). | user, option B |
| D6 | Native confirm and input go through UI-only Lua actions registered with `rex.action`. | spike |

---

## 2. Existing capability audit

### 2.1 Git code today

| Location | What it does | Gaps against spec §7 |
|---|---|---|
| `crates/core/src/git.rs` | `current_branch` (reads `.git/HEAD`, no process); `repo_status` (porcelain count, ahead/behind) through private `git_stdout`. | 2 s fixed timeout; stderr discarded; kills the child only, not its process group; no output cap; every failure collapses to `None`, so "not a repo", "git missing", "timeout" and "lock held" are indistinguishable. |
| `crates/cli/src/diff.rs` | Working tree vs `HEAD` for one file: reads the HEAD blob with `git show`, diffs in-process with `similar` (Patience, indent heuristic), emits `DiffLine { kind, old_no, new_no, text }`. | Copy of the core runner with an 800 ms timeout. One revision pair only. Whole file, never folded into hunks. No rename / binary metadata. |
| `crates/official-plugins/src/git.rs` + `lib.rs::run_bounded` | Plugin facts `git.status_line`, `git.repo_status`; section `git.repositories`; actions `git.action.status`, `git.action.fetch`. | Best runner of the three: process group (`process_group(0)` + `kill(-pid, 9)`), stderr captured, output capped. It lives in a crate that `core` must not depend on. |

**Plugin decision:** keep the official Git plugin unchanged in this work. It
feeds the status pane and the `repositories` JSON contract, and owns the
only network action (`fetch`). Nothing in the Git Workspace reads plugin
facts. Moving the plugin onto the core executor is a later, separate change
(the plugin crate would need a `core` dependency, which the layer rules
allow).

### 2.2 UI infrastructure today

| Piece | Location | Reuse for Git Workspace |
|---|---|---|
| Panel model / render / hit regions | `panel/model.rs`, `panel/render.rs`, `panel/input.rs` | Tab3 sidebar section follows the same pattern. `PanelView` gains `Git`; `ToolbarAction` gains `ViewGit`. |
| SGR mouse + key reader | `mouse.rs` (`SgrReader`, `MouseMode`) | Reused by the workspace pane. Enables `?1003h` last so both hover and button-motion (title drag) arrive. |
| Viewer pane process + Unix socket | `viewer.rs` (`socket_path`, `ViewRequest`) | Pattern reused for the workspace pane's control socket. The viewer itself is read-only and is **not** the workspace pane. |
| `RexClient` / `ActionWorker` / `ActionGate` | `panel/rex_client.rs` | Serializes Rex UI jobs inside one panel process with a 400 ms navigation debounce. Not suitable for Git writes (see §6.3). The sidebar keeps using it for its own Rex calls. |
| Event watcher | `events.rs` | Leader panel streams `rex events --all --json`. The workspace pane runs its own session-scoped stream (§5.6). |
| Pid lock | `lock.rs` | Reused for the per-repository write lock (§6.3). |
| Sanitizers | `render.rs::sanitize_terminal_text/line` | Mandatory at every Git output boundary: subjects, author names, branch names, paths, diff text. |
| Syntax highlight | `viewer.rs` (syntect) | Reused for diff rows. |

---

## 3. Rex UI capability report

All results are from live tests in a Rex 1.0.1 session.

| Capability | Result | How |
|---|---|---|
| Create a floating layer with a running pane | ✅ | `rex run --split … --json` then `session.float_block`; or `session.new_layer` with a layout node. |
| Mouse click, wheel, keys inside the layer pane | ✅ | SGR 1006 reporting from the pane's own tty. |
| Focus in / out events | ✅ | `?1004h`; Rex delivers `ESC[I` / `ESC[O`. |
| 24-bit color, bold, dim, Nerd Font glyphs, box drawing | ✅ | Rendered by Rex; `rex capture` drops Private Use Area glyphs but they display. |
| Minimize / restore, process survives | ✅ | `session.set_layer_state`; minimized layer keeps bounds and stack position. |
| Resize by dragging a corner | ✅ native | Pane receives SIGWINCH and repaints. |
| Close | ✅ native | Cmd+W. Also `session.close_layer` from the pane. |
| Move by dragging | ❌ native, ✅ pane-implemented | Rex has no layer drag. The pane reads button-motion on its title row and calls `session.resize_layer`. |
| Read back bounds after user resize / move | ✅ | `session.view` → `windows[].layers[].bounds/state`; changes emit `session_view_changed`. |
| Switch window | ✅ | Layer collapses to a chip at the bottom right of the Rex window; clicking it restores the layer with unchanged state and bounds. |
| Agent terminal under the layer | ✅ untouched | Tiled layout unchanged. While the layer has focus the terminal gets no keys (normal floating-window behavior). |
| `rex.ui.pick` / `rex.ui.input` from `rex do -e '<script>'` | ❌ | Returns `{"why":"unsupported"}` immediately, with or without `-C <app client>`. |
| `rex.ui.pick` / `rex.ui.input` inside an action registered with `rex.action` in `init.lua`, invoked by `rex do --json -s <session> <action> --args …` | ✅ | Dialog shows on Rex.app; the CLI blocks until the user answers and returns the action's table as JSON. Pick, input, and input → pick chained all worked; focus returned to the layer afterwards. |

### 3.1 Constraints that follow

1. **Dialogs need registered actions.** The Lua adapter must register the
   Git dialog actions at `setup()`. A pane cannot create a dialog ad hoc.
2. **Every `rex` CLI call is a client connect + disconnect.** The spike
   produced ~2,400 connect/disconnect events in a few minutes. The pane must
   not poll `session.view`; it listens to one event stream and only calls
   the API for actions it actually takes.
3. **Drag must be throttled to one in-flight move.** Pane mouse coordinates
   are relative to the pane, which moves with the layer. Applying motion
   deltas while a `resize_layer` is still in flight overshoots (observed x
   jumping 0.14 → 0.383). Rule: on motion, if a move is in flight, drop the
   event; otherwise move by `(x − grab_x, y − grab_y)` cells. When the move
   lands, drain motion events already read or buffered on the tty so the
   next event resolves against the landed origin only.
4. **Every rendered row ends with `ESC[K`.** Without it, switching views
   leaves stale cells from the previous frame.
5. **The layer has no modal mask.** Rex dialogs draw above it, but the pane
   must itself refuse a second dialog while one is open.

---

## 4. Architecture

```text
Rex window
├── tiled layout
│   ├── agent terminal(s)                (never touched)
│   └── rex-explorer panel  (Tab3 = Git) sidebar: navigation + summary
│
└── floating layer "Git"                  one per Rex window, on demand
    └── rex-explorer git-workspace        interactive pane process
            │  owns: workspace UI state, Git queries, Git writes
            │  control socket  /tmp/rex-explorer-git-<block>.sock
            │
            ├── core::git           executor, models, graph, diff sources
            ├── rex events -s <session> --json   (one stream)
            └── rex do <explorer_git_confirm|explorer_git_input>  (dialogs)

Lua adapter: registers explorer_git_open / _confirm / _input (UI only)
```

### 4.1 Process responsibilities

| Process | Owns | Does not do |
|---|---|---|
| Sidebar panel (`rex-explorer panel`, Tab3) | Section fold state, sidebar selection, sidebar scroll; a cheap repository summary (header, change counts, last N commits). | Any Git write. Any dialog. Holding the full graph. |
| Workspace pane (`rex-explorer git-workspace`) | `GitWorkspaceState`: repository context, active view, navigation stack, selection, scroll, operation state. All Git writes. All dialogs. Layer self-management (drag, maximize, minimize, close). | Rendering the sidebar. |
| Lua adapter | `explorer_git_open`, `explorer_git_confirm`, `explorer_git_input`. | Git commands, Git parsing, Git state. |

This gives the spec's "Sidebar and Detail must not start conflicting Git
operations" (§10.5) a structural answer: only one process type writes.

### 4.2 Sidebar ↔ workspace communication

The sidebar opens or reuses the workspace and sends it navigation requests
over the workspace pane's control socket. Messages are line-delimited JSON,
one object per line, the same style as `viewer.rs::ViewRequest`.

```json
{"v":1,"op":"navigate","repo_root":"/abs/path","target":{"kind":"commit","sha":"<40 hex>"}}
{"v":1,"op":"navigate","repo_root":"/abs/path","target":{"kind":"changes","file":"crates/core/src/git.rs","side":"unstaged"}}
{"v":1,"op":"navigate","repo_root":"/abs/path","target":{"kind":"graph"}}
{"v":1,"op":"refresh"}
```

The workspace pane answers each line with one line:
`{"ok":true}` or `{"ok":false,"error":"..."}`.

The workspace pane tells the sidebar what it shows by writing a small state
file `$XDG_RUNTIME_DIR|/tmp/rex-explorer-git-<session>.json`
(`{repo_root, view, selected_sha, selected_file, generation}`). The sidebar
reads it on its existing refresh tick to highlight the matching row. This is
the same mechanism the panel already uses for session snapshots, so there
is no new push channel.

Sockets and state files are created with mode `0600` in a per-user
directory, and requests are validated: `repo_root` must be an absolute path
that is a Git work tree the sidebar already lists; `sha` must be 40 hex
characters; `file` must be a relative path without `..` that resolves under
`repo_root`.

---

## 5. Floating layer lifecycle

### 5.1 Identity

- One workspace layer **per Rex window**. The block label is fixed:
  `rex-explorer git`.
- The pane finds its own layer by scanning `session.view` for the layer
  whose `blocks[]` contains `$REX_BLOCK`, once at start and again after any
  `session_view_changed` event that mentions it.

### 5.2 Open (`explorer_git_open` action, or sidebar click)

1. Look in `session.view` for a floating layer in the target window whose
   block label is `rex-explorer git`.
2. Found and `minimized` → `session.set_layer_state {state:"normal", focus:true}`.
   Found and normal → `set_layer_state {focus:true}`. Then send the
   `navigate` request over the socket.
3. Not found → `session.new_layer` with a block node running
   `rex-explorer git-workspace --session <id> --repo <root> [--target …]`,
   bounds from §5.4, `focus: true`.

`session.new_layer` is preferred over `rex run` + `float_block`: it creates
the block directly in the layer, so the tiled layout never briefly changes.

Confirmed against Rex 1.0.1 (`api_revision` 31, 2026-12-20): `session.new_layer`
starts a command block directly. The working request (spiked with
`/bin/sleep 30` in a throwaway session, then closed) was:

```json
{
  "session_id": "session:<uuid>",
  "window_id": "window:<uuid>",
  "bounds": [0.02, 0.06, 0.68, 0.84],
  "focus": true,
  "layout": {
    "block": {
      "flavor": "com.superlogical.terminal.shell",
      "label": "rex-explorer git",
      "options": {
        "shell": "none",
        "command": ["/path/to/rex-explorer", "git-workspace", "--session", "session:<uuid>", "--repo", "/abs/repo"],
        "cwd": "/abs/repo"
      }
    }
  }
}
```

Response: `{"layer_id":"layer:<uuid>","block_ids":["block:<uuid>"],"revision":N}`.
The new layer is floating with the given bounds and the block label as
requested; the tiled layout is untouched. `options.shell: "none"` runs the
command directly, so no login shell rewrites the argument array.

### 5.3 Window controls (pane-implemented)

Title row: `<icon>  Commit Graph   <repo>   <branch>          —   ⤢   ✕`

| Control | Call |
|---|---|
| Drag title row (row 1) | `session.resize_layer` with the throttle rule in §3.1 |
| `—` | `session.set_layer_state {state:"minimized"}` |
| `⤢` | toggle between saved bounds and `[0.02, 0.03, 0.96, 0.94]` |
| `✕`, Esc, `q` | `session.close_layer` |
| Corner resize, Cmd+W | Rex native; the pane only handles SIGWINCH |

Bounds are clamped so the layer stays inside the window.

Drag uses an absolute cell model: the layer origin is tracked as whole
window cells `(origin_col, origin_row)` and every `session.resize_layer`
request is `origin / window_cells` with the layer's width/height fractions
unchanged. `window_cells` comes from Rex, not the pty estimate: the pane
asks its own block for its rendered size with
`block.method size` (`rex block call -b $REX_BLOCK size`), which is the
layer's size in cells, and divides by the current bounds fraction
(`window_cells = layer_cells / bounds_fraction`). The pty size from
`terminal_size()` is only the fallback when Rex cannot be asked. While a
resize is in flight motion events are dropped (their pane coordinates may
be in either frame). When `ResizeFinished` arrives the pane drains and
discards motion events already read or buffered — both the input channel
and bytes currently readable on the tty (non-blocking until EAGAIN), keeping
a release if one is present and ending the drag. The next motion event
resolves against the landed origin only: `abs = landed_origin + p`,
`target = abs − grab`. `session_view_changed` bounds read during a drag are
deferred until release.

**Drag trace (debug only).** Set `REX_EXPLORER_DRAG_TRACE=<path>` in the
environment of the sidebar or `git-workspace-open`; the open path forwards it
in `session.new_layer` `options.env` so the pane inherits it (a pane started
by Rex does not inherit the caller's environment otherwise). When set, the
pane appends one tab-separated line per record to `<path>` (created mode
`0600`, flushed per line), each starting with monotonic milliseconds since
pane start and the record type:

- `ev` — every parsed mouse event during a drag: kind
  (`press`/`drag`/`release`/`hover`), pane col, pane row (`-` when the event
  has no coordinates, as for release).
- `start` — drag start: `grab` col/row, `window` cells (cols, rows) and
  `source` (`rex`/`fallback`), current `origin` cells, `bounds`.
- `decide` — per motion: `in_flight` yes/no, the `origin` used, `target`
  origin (or `-` when dropped in flight), `applied` origin, whether the
  deadband `suppressed` it (or `dropped` in flight), whether `edge_push`
  fired.
- `req` — each drag `resize_layer` request: target `origin` cells and
  `bounds`.
- `land` — each `ResizeFinished`: `elapsed_ms` since its request, landed
  `origin` cells, read-back `bounds` (or `-`).
- `drain` — each `ResizeFinished`: `count` of queued or tty motion events
  discarded.
- `end` — drag end reason: `release`, `cancel`, or `focus-out`.

Unset, the pane opens no file and formats no records. The trace changes no
drag behaviour.

### 5.4 Bounds persistence

- Default when no saved bounds exist (and for restore after maximize when
  nothing was saved): width 68 %, height 84 %, centered in the content area
  beside the sidebar, not the whole window.
  - Right sidebar: `[0.02, 0.06, 0.68, 0.84]`
  - Left sidebar: `[0.30, 0.06, 0.68, 0.84]`
  - No sidebar in the window: `[0.16, 0.06, 0.68, 0.84]`

  The open path detects the sidebar from the target window's tiled layout in
  `session.view` (a block whose label/command is `rex-explorer panel`) and
  its side from its rect (`x > 0.5` → right); the layer is centered in the
  remaining content area. If the sidebar is wider than 30 % of the window,
  keep `w = 0.68` and clamp `x` so the layer stays inside the window;
  overlap is acceptable then.
- Saved bounds (`git-workspace-bounds.json`) win when present and valid; an
  invalid saved file falls back to the rule above.
- After a drag or resize settles (no change for 500 ms), the pane saves the
  bounds as a UI preference, keyed by nothing but "git workspace". No
  per-repository bounds.
- Storage: the existing config/state directory as a small JSON file. No
  SQLite migration in the MVP (spec §6 allows SQLite for preferences; it is
  not needed yet).

### 5.5 Window and session switching

- Verified: switching windows collapses the layer to a chip; restoring
  keeps everything. No extra work.
- The pane is bound to one session id at start (`--session`). It never acts
  on another session: every `rex` call passes `-s <its session>`, and
  incoming socket requests carry no session field that could override it.
  This covers spec §10.7.

### 5.6 Event stream

The pane runs `rex events -s <session> --json` in a reader thread and reacts
to:

- `session_view_changed` → re-read its own layer (bounds, state) once;
- `block_closed` for its own block → exit cleanly.

All other events are ignored. If the stream fails, the pane keeps working;
it only loses bounds read-back until the next restart.

---

## 6. Git core

### 6.1 Module layout

`crates/core/src/git.rs` becomes a directory. `current_branch` and
`repo_status` keep their public signatures so callers do not change in the
first step.

```text
crates/core/src/git/
├── mod.rs          re-exports; current_branch, repo_status (unchanged API)
├── exec.rs         GitCommand executor
├── error.rs        GitError
├── repo.rs         RepositoryContext, discovery, head, upstream
├── status.rs       porcelain v2 parser → GitStatus
├── refs.rs         branches, tags, stashes
├── commit.rs       GitCommit, log parsing, show
├── graph.rs        lane allocation → GraphRow
├── diff.rs         revision pair, name-status, numstat, blob loading
└── write.rs        stage, unstage, discard, commit (MVP); argument builders
```

### 6.2 Executor (`exec.rs`)

```rust
pub struct GitCommand<'a> {
    repo: &'a Path,              // always `git -C <repo>`
    args: Vec<OsString>,         // argument array, never a shell string
    timeout: Duration,
    max_stdout: usize,
    stdin: Option<Vec<u8>>,      // commit message via `-F -`
    kind: GitAccess,             // Read | Write
}

pub struct GitOutput { pub stdout: Vec<u8>, pub truncated: bool }

impl GitCommand<'_> {
    pub fn run(self) -> Result<GitOutput, GitError>;
}
```

Behavior:

- Environment: `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0` for reads,
  `LC_ALL=C` so stderr matching is stable, `GIT_PAGER=cat`,
  `GIT_EDITOR=true` (no editor ever opens).
- Binary: `REX_EXPLORER_GIT_BIN` override, kept.
- `process_group(0)` on spawn; on timeout `libc::kill(-pgid, SIGKILL)` then
  reap. `core` gains a `libc` dependency (already in the workspace).
- stdout and stderr drained on threads; stdout capped at `max_stdout`
  (truncation reported, not an error); stderr kept up to 8 KiB for errors.
- Timeouts by class: probes 2 s, list/show/diff 5 s, log page 5 s, writes
  30 s (hooks may run).

`GitError` (thiserror):

```rust
pub enum GitError {
    GitNotFound,
    NotARepository { path: PathBuf },
    Timeout { args: String, after: Duration },
    LockHeld { lock: PathBuf },            // stderr contains "index.lock"
    Conflict { stderr: String },           // merge/revert/cherry-pick conflicts
    Failed { code: Option<i32>, stderr: String },
    Parse { what: &'static str, detail: String },
    Io(std::io::Error),
}
```

The existing `Option`-returning probes keep their behavior by mapping any
error to `None`.

### 6.3 Read / write boundary

- **Reads** run on a worker thread in the workspace pane. Each read is
  tagged with the **repository generation** it was issued under.
- **Writes** go through one `GitWriter` in the workspace pane: a single
  thread with a queue, so writes never overlap within the pane.
- **Cross-process guard:** a write also takes a per-repository pid lock
  (`lock.rs`) at `<runtime dir>/rex-explorer-git-<hash(repo_root)>.lock`.
  This covers two workspace panes in two windows pointing at the same
  repository. If the lock is held, the action fails visibly with
  "another rex-explorer window is writing to this repository".
- Git's own `index.lock` remains the final guard and maps to
  `GitError::LockHeld`.

### 6.4 Repository generation and stale state

```text
stamp = (mtime+size of .git/index, content of .git/HEAD, mtime of .git/refs, mtime of .git/packed-refs)
```

- The pane computes the stamp on a 1 s tick (cheap `stat`/small reads, no
  process) and after every write it performs.
- Stamp changed → `generation += 1` → re-run the queries the current view
  needs.
- A query result whose generation is older than the current one is dropped.
- A write finishing → `generation += 1` immediately, even if the stamp has
  not changed yet (covers mtime granularity).
- Refresh keeps the current view and selection (spec §6 rule 6). If the
  selected commit or file no longer exists, the view shows a recoverable
  empty state ("commit no longer reachable — back").

Worktrees: the stamp resolves `.git` files (`gitdir:`) the same way
`current_branch` does.

### 6.5 Commands used by the MVP

| Need | Command |
|---|---|
| Status | `status --porcelain=v2 --branch -z --untracked-files=all` |
| Line stats | `diff --numstat -z` (unstaged), `diff --cached --numstat -z` (staged) |
| Log page | `log --date-order --format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s%x1e -n 200 [--skip N] --all` |
| Commit body | `show -s --format=%B <sha>` |
| Commit files | `show --format= --name-status -M -z <sha>` and `--numstat -z` |
| Merge commit files | same with `--first-parent` diff against parent 1 (shown as "changes vs first parent") |
| Blob | `cat-file blob <rev>:<path>` (`:<path>` for the index) |
| Refs | `for-each-ref --format=... refs/heads refs/remotes refs/tags` |
| Stashes | `stash list -z --no-show-signature --format=%gd%x00%H%x00%at%x00%s` |
| Stage / unstage | `add -- <paths>` / `restore --staged -- <paths>` |
| Discard (tracked only) | `restore --worktree -- <paths>` |
| Commit | `commit -F -` (message on stdin) |

All path arguments come after `--`. Paths from porcelain v2 `-z` are used
as-is (no unquoting needed). Every path is validated to stay under the
repository root before it is passed to a write.

Ordering: the spike used `--topo-order`, which made relative times jump
around. The MVP uses `--date-order`, which keeps parents after children
(the allocator needs that) and reads closer to GitLens.

---

## 7. Data model

```rust
pub struct RepositoryContext { pub root: PathBuf, pub git_dir: PathBuf, pub head: Head, pub upstream: Option<Upstream> }
pub enum Head { Branch(String), Detached(Oid), Unborn(String) }
pub struct Upstream { pub name: String, pub ahead: u32, pub behind: u32 }

pub struct GitStatus { pub staged: Vec<FileChange>, pub unstaged: Vec<FileChange>, pub untracked: Vec<RepoPath>, pub conflicted: Vec<RepoPath> }
pub struct FileChange { pub path: RepoPath, pub old_path: Option<RepoPath>, pub kind: ChangeKind, pub additions: Option<u32>, pub deletions: Option<u32>, pub binary: bool }
pub enum ChangeKind { Added, Modified, Deleted, Renamed, Copied, TypeChanged }

pub struct Oid(String);                         // 40 hex, validated
pub struct RepoPath(PathBuf);                   // relative, normalized, no `..`

pub struct GitCommit { pub id: Oid, pub parents: Vec<Oid>, pub author_name: String, pub author_email: Option<String>, pub author_time: i64, pub subject: String, pub body: Option<String> }
pub enum RefKind { Head, LocalBranch, RemoteBranch, Tag }
pub struct GitRef { pub name: String, pub kind: RefKind, pub target: Oid }
pub struct CommitPage { pub commits: Vec<GitCommit>, pub refs: Vec<GitRef>, pub head: Option<Oid>, pub has_more: bool }
```

- Branches and tags are `GitRef` records pointing at commits, not strings
  on `GitCommit` (spec §8). Decorations are a lookup `Oid → [GitRef]`.
- Commit Graph and Commit Detail read the same `GitCommit` (spec §5.3).
- `RepoPath` is always relative to `RepositoryContext::root`.
- Agent-aware Git (spec §12) needs nothing now. Nothing here assumes the
  author is an agent.

---

## 8. Commit graph

### 8.1 Lane allocation (proven in the spike)

Input: commits in `--date-order` (children before parents).

State: `lanes: Vec<Option<Oid>>` — each lane holds the commit it is waiting
for — and a color per lane.

For each commit `c`:

1. `lane` = first lane waiting for `c`, else the first free lane, else a new
   lane.
2. Every other lane also waiting for `c` **converges** into `lane`
   (`╯` / `╰` on the commit row) and is freed.
3. Emit the commit row: `│` for every live lane; the node at `lane`
   (`◉` HEAD, `○` merge, `●` other).
4. `lanes[lane] = first parent` (or free if root).
5. For each extra parent: if a lane already waits for it, connect to it
   (`┤` / `├`); otherwise allocate a free lane, avoiding `lane` (`╮` / `╭`).
   If there were extra parents, emit one **connector row** before the next
   commit.
6. Horizontal runs crossing a live lane draw `┼` in the crossed lane's
   color. T-junctions with a horizontal run and only an up or only a down
   edge draw `┴` / `┬` instead of a crossing.
7. Trim trailing free lanes.

Colors follow the lane, never the author (spec §5.3 rule 5).

### 8.2 Output

```rust
pub struct GraphCell { pub glyph: char, pub lane: u16, pub right: Option<u16> }
pub struct GraphRow { pub cells: Vec<GraphCell>, pub commit: Option<usize> } // None = connector row
```

`right` is the color lane of a horizontal run continuing into the gap column
to the right of the cell (`None` leaves the gap blank). The renderer emits
each cell's `glyph`, then `─` colored by `right` (or a space) for the gap.
The graph module is pure (no I/O) and unit-tested against fixture DAGs.
The renderer maps `lane` and `right` to ANSI colors.

### 8.3 Pagination

- Load 200 commits per page. Rows are computed incrementally: the
  allocator state after page N is kept, so page N+1 continues the lanes.
- The next page loads when the viewport comes within 40 rows of the end.
- Width cap: 10 lanes (20 cells) in the workspace, 4 lanes in the sidebar
  compact graph. Lanes beyond the cap render as one dim `…` column.

### 8.4 Sidebar compact graph

The sidebar shows the first 20 commits of `HEAD` only (`log --first-parent`
is not used; merges still show their extra parent), capped at 4 lanes, one
line per commit: `graph  subject  rel-time`. It reuses the same allocator.

---

## 9. Diff model

`crates/cli/src/diff.rs` keeps the `similar`-based renderer and its row
types. What changes is where the two texts come from:

```rust
pub enum DiffSide { WorkTree, Index, Rev(Oid), Empty }
pub struct DiffPair { pub old: DiffSide, pub new: DiffSide }
// Working tree vs index (unstaged): (Index, WorkTree)
// Index vs HEAD (staged):           (Rev(HEAD), Index)
// Commit vs first parent:           (Rev(parent), Rev(commit))
// Working tree vs HEAD (Tab2 today): (Rev(HEAD), WorkTree)
```

- Blob loading moves to `core::git::diff` (through the executor). The
  working tree side keeps the existing `File::take(MAX_FILE_BYTES)` read.
- Hunk folding is added as an option: `context: Option<usize>`. Tab2 keeps
  `None` (whole file, current behavior). The Git workspace uses `Some(3)`.
- Binary files produce a `DiffSummary` row ("binary file") instead of text.
  A side over the 64 KiB read cap is diffed with `git diff` for that pair
  (`load_pair_patch`), so a large file still shows its hunks; only output
  over the 4 MiB patch cap is truncated, with a visible note.
- Renames: the pair carries `old_path` and `new_path`, and the header shows
  `old → new`.
- Workspace work-tree pairs (Unstaged/Staged) render from git's own patch
  (`git diff --no-color --no-ext-diff -U3 [--cached] -- <path>`) parsed into
  hunks with exact headers. Revision pairs render from `git diff` too
  (`load_pair_patch`) whenever a side exceeds the whole-file read cap, and
  fall back to `similar` otherwise; Tab2 and untracked/conflicted previews
  keep `similar` with the hunk-less summary fallbacks.
  Binary/mode-only/rename/submodule/conflicted/untracked files, and diffs
  over the 4 MiB patch cap, are whole-file only with a visible reason.
- Tab2's existing callers move to `DiffPair { Rev(HEAD), WorkTree }` with
  no behavior change. Regression tests pin this.

---

## 10. Workspace pane

### 10.1 Command

```text
rex-explorer git-workspace --session <session-id> --repo <path> [--view changes|graph|commit] [--sha <oid>] [--file <path>]
```

Internal command, not part of the public CLI JSON contract (it renders to a
tty). It refuses to start without a tty.

### 10.2 State

```rust
struct GitWorkspaceState {
    repo: RepositoryContext,
    generation: u64,
    view: ViewState,                 // active view + its selection/scroll
    back: Vec<ViewState>,            // navigation stack
    op: OperationState,              // running write, open dialog, last result
    layer: LayerState,               // layer id, bounds, saved bounds, drag
}
enum ViewState {
    Changes { filter: ChangesFilter, selected: Option<(Side, RepoPath)>, scroll: usize },
    Graph   { selected: Option<Oid>, top: usize },
    Commit  { id: Oid, selected_file: Option<RepoPath>, scroll: usize },
    FileDiff{ pair: DiffPair, path: RepoPath, scroll: usize },
}
```

- Every internal jump pushes the current `ViewState`; Back (`b`, `◂ back`
  link, `Backspace`) pops it. Back restores selection and scroll exactly.
- A sidebar `navigate` request replaces the stack's top rather than
  growing it without bound (stack capped at 50).
- Switching repository clears the stack (spec §6 rule 5).
- Forward navigation (spec §16 mentions it) is **not** in the MVP.

### 10.3 Views in the MVP

| View | Content | Actions |
|---|---|---|
| Changes (default) | Header: branch, `N files · +A −D`. Groups Staged / Unstaged / Untracked / Conflicted, each row `status  path  +a −d`. Selected file's diff preview below (hunks, 3 lines of context; conflicted files show the working file with marker lines in the warn colour). | Stage, Unstage, Discard…, Commit…, Open diff; conflicted rows: Keep ours/theirs (or Keep file / Delete file), Mark resolved, Open in editor |
| Commit Graph | Full graph (§8), refs inline (`branch` cyan, `tag` yellow, HEAD bold), dim relative time + short SHA on the right (hidden below 64 columns). Bottom detail strip for the selected commit. | Open details, Copy SHA |
| Commit Detail | Subject (bold, the visual lead), author · date · SHA (dim), refs, parents as links, body, changed files with stats, diff preview of the selected file. | Copy SHA, Open diff, Go to parent, Back |
| File Diff | One file, one `DiffPair`, full scroll. | Stage / Unstage / Discard… (work tree pairs only), conflict actions for conflicted pairs, Back |
| Worktrees | Full worktree list: current marker, name, branch or detached short SHA, full path, dirty count, upstream arrows, locked/prunable tags. | Switch, Open in new tab, New worktree…, Remove…, Prune |

Revert, cherry-pick, compare-with-HEAD, checkout, merge, rebase, stash, file
history, blame and branch comparison are later phases (§14).

### 10.4 Rendering rules

From the approved spike (D5), updated to the approved GitLens-like palette
(option B). All roles go through one palette module
(`crates/cli/src/git_palette.rs`); no inline SGR codes for these roles.

Color depth: truecolor (`38;2;r;g;b`) when the terminal supports it
(`COLORTERM` = `truecolor`/`24bit`, or Rex), otherwise the ANSI-16 mapping
below. `--color never` or no tty emits no SGR.

| Role | Truecolor RGB | ANSI-16 fallback |
|---|---|---|
| Graph lanes (cycle, 8) | `73,156,255` · `235,98,159` · `255,171,64` · `68,201,140` · `171,125,255` · `64,200,220` · `240,110,90` · `200,210,80` | `36` `35` `33` `32` `34` `31` `96` `95` `93` `92` (10-cycle) |
| Local branch chip | `68,201,140` | `36` |
| HEAD branch | `68,201,140` bold | `1;36` |
| Remote branch chip | `171,125,255` | dim |
| Tag chip | `255,196,64` | `33` |
| Author name | stable FNV-1a hash of the UTF-8 name → one of the 8 lane colors | dim |
| Short SHA | `120,170,255` | dim |
| Relative time / secondary meta | `128,136,150` (replaces SGR dim for meta) | dim |
| Selected row bar `▎` | `180,140,255` | `35` |
| Change kind A / M / D / R / C / U (letter bold) | `98,209,128` / `232,182,80` / `240,98,98` / `110,170,255` / `110,170,255` / `240,98,98` | `32` / `33` / `31` / `36` / `36` / `31` |
| `+n` / `−n` stats | `98,209,128` / `240,98,98` | `32` / `31` |
| Notices: success / error / waiting | `98,209,128` / `240,98,98` / `232,182,80` | `32` / `31` / `33` |
| Diff added / removed sign and tint | viewer's existing green/red tints | unchanged |

- Default foreground/background; no custom backgrounds. Subjects stay
  default foreground (bold when selected/HEAD, dim for merges). Section
  headings stay SGR dim. Primary action links stay cyan.
- Bold: view title, commit subject in Detail, selected row, HEAD row,
  change-kind letters.
- Two-column side padding, one blank row between regions, no full-width
  rules.
- Actions are text links separated by ` · `; the primary action is cyan.
  No bracket buttons.
- Footer: one hint line; a result notice replaces it for 2.5 s (green on
  success, red on failure, amber while waiting; failures also keep the full
  error in the operation state, reachable by clicking the notice).
- Every row ends with `ESC[K`; frames use synchronized output
  (`?2026h/l`), like the viewer. Color must never shift visible widths.
- Only visible rows are built; diffs and history are paged.
- Width tiers: < 64 columns hides the metadata column; < 40 hides refs.
- Color is never the only signal: change kinds carry a letter
  (`A M D R U`), selection carries bold (and the `▎` bar in Graph), HEAD
  carries `◉`.

### 10.5 Input

- Mouse: click (row select, link activate), wheel (scroll 3 rows), button
  motion on the title row (drag).
- Keys: `↑/↓` and `j/k` select, `Enter` open, `b`/`Backspace` back, `s`
  stage, `u` unstage, `c` commit, `y` copy SHA, `r` refresh, `Esc`/`q`
  close.
- `mouse.rs` gains button-motion parsing (`b=32`) and focus events.

---

## 11. Native dialogs

### 11.1 Lua actions (UI only)

Registered in `M.setup` next to the existing actions:

```lua
rex.action({
  name = "explorer_git_confirm",
  title = "Git: Confirm",            -- not meant for the palette; hidden keyword
  args = { title = "string", detail = "string?", confirm = "string", danger = "boolean?" },
  run = function(ctx, args)
    local answer, why = rex.ui.pick({
      title = args.title,
      placeholder = args.detail or "",
      items = {
        { id = "confirm", title = args.confirm, icon = "terminal" },
        { id = "cancel",  title = "Cancel",     icon = "folder" },
      },
    })
    return { confirmed = (answer == "confirm"), why = why }
  end,
})

rex.action({
  name = "explorer_git_input",
  title = "Git: Input",
  args = { title = "string", placeholder = "string?", value = "string?" },
  run = function(ctx, args)
    local text, why = rex.ui.input({ title = args.title, placeholder = args.placeholder or "", value = args.value or "" })
    return { text = text, why = why }
  end,
})

rex.action({
  name = "explorer_git_open",
  title = "Git: Open Workspace",
  args = { view = "string?" },
  run = function(ctx, args) -- shells out to `rex-explorer git-workspace-open --session ... --json`
  end,
})
```

Each `run` is wrapped in `pcall` and returns a table on every path, per the
adapter's existing rules. The Lua code never sees Git data beyond the
display strings it is given.

### 11.2 Pane side

- Dialog calls run on a background thread:
  `rex do --json --autostart=false -s <session> explorer_git_confirm --args <json>`.
- While a dialog is open: footer shows `waiting for confirmation…`; any
  other action that needs a dialog or a write is refused with a notice.
- **Only `confirmed: true` proceeds.** Cancel, Esc, `why` set, non-zero
  exit, unparsable output → treated as "no".
- The confirm text names the scope, e.g. title `Discard changes in 3 files?`,
  detail `This cannot be undone. Untracked files are not affected.`,
  confirm `Discard 3 files`.

### 11.3 Flows

| Action | Risk (spec §11) | Flow |
|---|---|---|
| Stage / Unstage | medium | No dialog. Runs immediately; result notice. |
| Discard | high | Confirm → `restore --worktree` on tracked paths only. Untracked files are never in the path list. |
| Commit | medium | Input (message) → confirm (`Commit N staged files?`, confirm text shows the subject) → `commit -F -`. Empty message → no commit. Nothing staged → action disabled. |
| New worktree | medium | Input (branch) → input (path, prefilled with `<repo-parent>/<repo-name>-<branch-slug>`) → confirm (`Create worktree <path> on new branch <name>?`) → `worktree add -b <branch> -- <path>`. All cancel paths write nothing. On success the workspace switches to the new worktree and the notice offers `Open in new tab`. |
| Remove worktree | high | Confirm with `danger = true` (`Remove worktree <name>?`; detail names the directory and says only clean worktrees can be removed and the branch is kept) → `worktree remove -- <path>` without `--force`. Refuses main, current, locked, dirty, untracked, and missing worktrees before writing. |
| Prune worktrees | low | Confirm (not danger) listing the number of prunable entries → `worktree prune`. |

Commit runs hooks; a hook failure is a `GitError::Failed` with its stderr
shown, never a success.

---

## 12. Sidebar Tab3

- New toolbar icon after Files: `\u{e702}` (git), `ToolbarAction::ViewGit`,
  `PanelView::Git`. A matching white PNG is added to the Kitty toolbar set.
- The view reuses the Files rule for "which repository": the focused
  terminal's cwd, resolved to its work tree root; else the selected
  project's root.
- Sections:
  - Repository header (not foldable): name, branch, ↑ahead ↓behind (only
    when nonzero), dirty marker.
  - CHANGES `N` (open): Staged / Unstaged / Untracked counts, then up to 10
    files. Click → workspace File Diff.
  - COMMITS (open): compact graph, 5-row preview of the first 20 commits.
    Click → workspace Commit Detail. A single dim tail row
    `+N more in graph ›` (N = loaded − 5) opens the workspace Commit Graph;
    when 5 or fewer commits are loaded it reads `open graph ›`. Narrow
    widths shorten it to `+N in graph ›`, then `+N ›`. The tail row and the
    BRANCHES/TAGS `+N more` / `◂ show less` rows are dim, turning bold on
    hover rather than accent-colored.
  - BRANCHES, TAGS, STASHES (open by default with a 2-row preview; STASHES
    folded): branches show `↑a ↓b` dim only when an upstream exists and
    ahead or behind is nonzero. Clicking a branch or tag opens its commit
    in the workspace.
  - WORKTREES (open by default, 3-row preview): hidden when the repo has
    only the main worktree and no prunable entries. Rows show current `●` +
    bold name, branch (green) or detached short SHA (blue) or `bare` (dim),
    `● N` dirty count (amber) when >0, `↑a ↓b` dim when nonzero, and dim
    `locked` / `prunable` tags; colliding names show the parent dir dim.
    Current first, then by most recent HEAD commit date. `+N more` /
    `◂ show less` is persisted like BRANCHES/TAGS. Clicking a row switches
    the workspace to that worktree (Changes view, repo-switch logic);
    clicking the heading opens the workspace Worktrees view. Right-click (or
    `m` on the selected row) opens a native Rex picker centered in the Rex
    window: Open in new tab, Remove… (clean, non-main, non-current only;
    routed to the workspace pane's confirmation, the sidebar never writes Git
    state), Copy path. The WORKTREES rows are gated by
    the repository stamp (with `.git/worktrees` mtime included) and the 5 s
    status probe runs at most one `git` process per worktree only while the
    section is visible and expanded.
- Data comes from `core::git` on the panel's existing background refresh,
  gated by the same repository stamp (§6.4), so an unchanged repository
  costs no `git` processes per tick.
- Fold state, selection and scroll are panel UI state, stored like the
  existing session fold state.

---

## 13. File list

### New

| File | Purpose |
|---|---|
| `crates/core/src/git/{mod,exec,error,repo,status,refs,commit,graph,diff,write}.rs` | Git domain (§6–8). `git.rs` moves into `git/mod.rs`. |
| `crates/core/src/git/worktree.rs` | Worktree list/summary and add/remove/prune writes (§18). |
| `crates/core/tests/git_fixtures.rs` | Fixture repositories built with the `git` binary in a tempdir. |
| `crates/cli/src/git_workspace/mod.rs` | `git-workspace` entry, main loop. |
| `crates/cli/src/git_workspace/state.rs` | `GitWorkspaceState`, navigation stack, generation. |
| `crates/cli/src/git_workspace/render.rs` | Views, hit regions, width tiers. |
| `crates/cli/src/git_workspace/input.rs` | Key/mouse mapping to intents. |
| `crates/cli/src/git_workspace/layer.rs` | Find own layer, drag throttle, min/max/close, bounds persistence, event stream. |
| `crates/cli/src/git_workspace/ops.rs` | `GitWriter` thread, repo lock, dialog calls. |
| `crates/cli/src/git_workspace/socket.rs` | Control socket + state file. |
| `crates/cli/src/panel/git.rs` | Tab3 sidebar section. |
| `docs/git-workspace.md` | User-facing doc (replaces this design once shipped). |

### Modified

| File | Change |
|---|---|
| `crates/core/Cargo.toml` | add `libc`. |
| `crates/cli/src/diff.rs` | `DiffPair` sources, hunk folding option, binary/oversize summary; blob loading via core. |
| `crates/cli/src/viewer.rs` | Call the new diff API with `(Rev(HEAD), WorkTree)`; no behavior change. |
| `crates/cli/src/mouse.rs` | Button-motion and focus-event parsing. |
| `crates/cli/src/main.rs` | `git-workspace` and `git-workspace-open` subcommands; `git` read-only JSON subcommands (§13.1). |
| `crates/cli/src/panel/{model,render,input,run}.rs` | `PanelView::Git`, `ToolbarAction::ViewGit`, Tab3 wiring. |
| `crates/cli/src/kitty.rs` + assets | Git toolbar icon. |
| `lua/rex-explorer/init.lua` | `explorer_git_open`, `explorer_git_confirm`, `explorer_git_input`. |
| `lua/tests/test_rex_explorer.lua` | Tests for the three actions (fake `rex.ui`). |
| `docs/cli-json.md`, `docs/right-sidebar.md`, `docs/rex-integration.md`, `docs/architecture.md` | Document Tab3, the workspace pane, the new actions and JSON. |

### Unchanged

`crates/official-plugins/*`, `plugins/git/*`, `crates/plugin-api/*`
(Frozen v1), `crates/plugin-runtime/*`, `crates/storage/*` (no migration).

### 13.1 Read-only CLI JSON (spec §14)

Added for testing and for Lua, following `docs/cli-json.md` rules (one JSON
document on stdout, `null` for absent optionals, non-zero exit + stderr on
failure):

```text
rex-explorer git status  --repo <path> --format json
rex-explorer git log     --repo <path> [--limit N] [--skip N] --format json
rex-explorer git show    --repo <path> --sha <oid> --format json
rex-explorer git refs    --repo <path> --format json
rex-explorer git worktrees --repo <path> --format json
```

Writes are **not** exposed as CLI commands in the MVP. They exist only in
the workspace pane, behind its dialogs and lock. Each JSON shape gets a
contract test in `crates/cli/tests/json_contract.rs`.

---

## 14. Revised scope and phases

| Phase | Delivers | Exit criteria |
|---|---|---|
| **1 — Git core** | Executor, errors, status, refs, log page, show, lane allocator, diff sources, repository stamp. Migrate `repo_status` and `diff.rs` onto it. Read-only JSON commands. | Fixture tests (§15) green; Tab2 diff regression tests unchanged; `make check`. |
| **2 — Workspace shell** | `git-workspace` pane, layer lifecycle (§5), drag/min/max/close, event stream, socket, Lua `explorer_git_open`, Tab3 toolbar icon with Repository header only. | Opens, reuses, survives window switch; bounds persist; sidebar click navigates. |
| **3 — Changes MVP** | Tab3 CHANGES section; Changes view; File Diff; stage/unstage; discard with confirm; commit with input + confirm; writer thread + repo lock. | Spec §17 "Changes Workspace", "File Diff", "write operations go through ActionWorker" items. |
| **4 — Commit Graph + Detail** | Tab3 COMMITS compact graph; Graph view with pagination; Commit Detail; navigation stack; Copy SHA; BRANCHES/TAGS/STASHES lists. | Spec §17 "Commit Detail", "Commit Graph", "Commit Navigation", Branch/Tag/Stash query items. |
| 5 — Commit actions | Compare with HEAD, revert, cherry-pick, checkout (with conflict detection reported, no resolver UI). | — |
| 6 — Advanced views | File History (`log --follow`), Branch Comparison (three explicit modes), Blame. | — |
| 7 — Polish | Narrow layouts, large-repo tuning, forward navigation, SQLite preferences if needed. | — |
| Follow-up 1 — Worktrees | Worktree list/status, switch, open in new tab, create, remove clean, prune; Tab3 WORKTREES section and workspace Worktrees view. | §18. |

Phases 1–4 are the MVP agreed in D4.

---

## 15. Test plan

### Fixtures (`core`, real `git`)

Built in a tempdir by a helper that commits with fixed author/committer
dates so ordering is deterministic. Base topology (the spike's
`demo-repo`):

```text
main: A─B─E───M1─H─M2─M3─J─L      tags v0.1.0 (B), v0.2.0 (M1), v0.3.0 (J)
         ╲   ╱          ╱
feature/graph C─D─G     │
         ╲             ╱
feature/diff F─I─M(main)─K
hotfix/lock: H─N (merged as M2)
feature/stash: J─S
```

Cases: valid repo, non-repo directory, bare repository, worktree (`.git`
file), detached HEAD, unborn branch, missing upstream, shallow clone,
missing git binary (`REX_EXPLORER_GIT_BIN=/nonexistent`), timeout (fake git
script that sleeps; process group killed — assert no child survives),
`index.lock` present → `LockHeld`, staged / unstaged / untracked / renamed /
deleted / binary / >64 KiB files (diffed through `git diff`), paths with
spaces and non-ASCII, filenames starting with `-`.

### Graph

Pure unit tests on synthetic DAGs: linear, one branch, merge, octopus
(3 parents), criss-cross merge, lane reuse after close, crossing edges,
10-lane cap, pagination continuity (rows of page 1+2 equal rows of one
400-commit run).

### Workspace state

Navigation push/pop restores selection and scroll; repository switch clears
the stack; stale query (old generation) is dropped; refresh keeps view;
vanished commit → empty state; dialog refusal while busy; only
`confirmed: true` proceeds.

### Layer (fake `RexClient`-style trait)

Find own layer from a `session.view` fixture; open reuses minimized layer;
drag throttle drops motion while a move is in flight; bounds clamp; close
on `block_closed`.

### Lua

The three actions with a fake `rex.ui`: confirm / cancel / error paths all
return tables; no Git command is ever spawned from Lua.

### Regression

Tab1 does not enumerate files; Tab2 tree, viewer and HEAD diff unchanged;
plugin runtime tests unchanged; panel lifecycle tests unchanged;
`make check`.

### Manual (live Rex, documented in `scripts/`)

Open from sidebar, drag, corner resize, minimize/restore, window switch,
Cmd+W, commit flow with real dialogs, two windows on one repo (lock
message).

Title-bar drag and hover must be checked with a real pointer (trackpad or
mouse) in the live pane, not with synthetic SGR bytes sent via `rex send`:
synthetic reports bypass the terminal's mouse-tracking mode, so they still
"work" even when the terminal never emits motion events.

---

## 16. Spec changes this design needs

| Spec section | Change |
|---|---|
| §2.3 | Replace the open capability questions with §3 of this document. Floating Layer is the chosen surface. |
| §3.2 "Sidebar and Main Content must stay in two-way sync" | Sidebar → workspace via socket; workspace → sidebar via state file read on the sidebar's tick (§4.2). Not instant in the reverse direction (≤ one tick). |
| §4.2 / §7 "All write operations must run serially through ActionWorker" | Writes are serialized by the workspace pane's `GitWriter` plus a per-repository lock. `ActionWorker` stays for Rex UI jobs in the panel. |
| §5.1 Diff "Reuse the Tab2 Diff Viewer first" | Reuse the diff **model and renderer** (`diff.rs`), not the viewer pane process. |
| §5.1 Commit & Push, Amend | Out of MVP. |
| §6 Navigation | Back only in the MVP; Forward moved to Phase 7. |
| §10 "Detail actions may trigger Rex native Input / Confirmation" | Only through registered Lua actions (§11). |
| §11 "Discard must never delete untracked files" | Kept; MVP has no "delete untracked" action at all. |
| §14 write CLI commands | Not exposed in the MVP (§13.1). |
| §16 "Detail Navigation Back / Forward" | Back only. |

---

## 17. Open questions and risks

1. **`session.new_layer` with a command block — settled (Phase 2).**
   Implemented with the confirmed `flavor`/`options` request shape; the pane
   is launched directly with `shell: "none"`.
2. **Dialog placement with several Rex clients — still open.** Tested with
   one Rex.app client; with two clients on one session which app shows the
   dialog remains unknown.
3. **`explorer_git_confirm` in the palette — settled.** `rex.action` has no
   hidden flag (`rex actions --json`), so the dialog actions keep explicit
   `Git: Confirm` / `Git: Input` titles. `rex.action` also has no error hook;
   UI errors escape and the Rust caller treats the failed call as "no".
4. **Drag smoothness — settled for this machine.** The coalesced single
   in-flight move works in the live pane; title-bar min/max/close remain the
   fallback if a slower host needs them.
5. **Large repositories — addressed.** Every probe is bounded by the core
   executor timeouts with process-group kill; status/diff failures surface
   as visible error text, and the pane's 5 s status timer is bounded. Very
   large repositories may still need tuning in Phase 7.
6. **Kitty toolbar icon — settled.** The git icon is already in the toolbar
   set (`\u{e702}`); no separate PNG is required by the shipped panel.

---

## 18. Worktrees (follow-up 1)

Implemented on top of the MVP so one agent per Git worktree can be seen and
navigated from the sidebar and workspace pane.

- **Core** (`crates/core/src/git/worktree.rs`): `list_worktrees(ctx)` parses
  `git worktree list --porcelain -z` (NUL fields, unknown keys ignored;
  paths may contain spaces/newlines). `Worktree` records `path`, `head`,
  `branch`, `detached`, `bare`, `locked`, `prunable`, `is_main` (first
  record), and `is_current` (canonical path equals the context root).
  `worktree_summary(path)` runs one `status --porcelain=v2 --branch -z` in
  that worktree for dirty count and ahead/behind; a missing directory
  returns `missing: true` instead of stopping the list. Writes all use
  `GitAccess::Write` and argument arrays with `--` before paths:
  `add_worktree` (new branch / existing branch / detached; validates an
  absolute path that is absent or an empty directory and not inside an
  existing worktree, `check-ref-format --branch`, and refuses a branch
  already checked out elsewhere), `remove_worktree` (no `--force`; refuses
  main, current, locked, prunable, dirty, and untracked worktrees before
  calling git), and `prune_worktrees`. The repository stamp includes the
  mtime of the common dir's `worktrees` directory.
- **Sidebar Tab3** (§12) and **workspace Worktrees view** (§10.3/§11.3)
  render the list and route every write through the workspace `GitWriter`
  and the per-repository lock. The lock path hashes the **common git dir**
  (resolved from `.git` / `gitdir:` / `commondir`), so two worktrees of one
  repository serialize against each other.
- **Read-only CLI JSON**: `rex-explorer git worktrees --repo <path> --format
  json` exposes the same records (contract in `docs/cli-json.md`).
- **Nested tags on older Git**: `refs()` peels tags that `for-each-ref`
  leaves as `tag` on Git 2.39 with one batched `rev-parse <tag>^{}` for all
  such tags in the same query instead of one process per tag.

---

## 19. Remote sync (follow-up 2)

Implemented on top of the workspace pane.

- **Core** (`crates/core/src/git/sync.rs`): `remotes`, `branch_remote`,
  `fetch` / `fetch_all` (`fetch --prune <remote>` or `--prune --all`),
  `pull` (`--no-rebase --ff-only` default; `--rebase`; `--no-rebase --ff`),
  `push` (`push <remote> <branch>` or `-u`; never `--force`,
  `--force-with-lease`, or a `+refspec`), and `preferred_pull_strategy`
  (`pull.rebase`, used only to order the diverged picker). A diverged
  fast-forward reports `GitError::Diverged { ahead, behind }`
  (`Branch has diverged: N ahead, M behind`); rebase/merge conflicts leave
  the existing state files and map to `GitError::Conflict`; rejected
  non-fast-forward pushes map to `GitError::PushRejected`. Pull/push refuse
  detached HEAD and any in-progress operation.
- **Network safety**: all commands run through `GitCommand` with the 120 s
  `TIMEOUT_NETWORK` class and cooperative `CancelToken` killing the process
  group. Auth is non-interactive: `GIT_TERMINAL_PROMPT=0`,
  `GCM_INTERACTIVE=never`, a failing `GIT_ASKPASS`,
  `SSH_ASKPASS` removed, and `-o BatchMode=yes` appended to the user's
  `GIT_SSH_COMMAND` (or `ssh -o BatchMode=yes` when unset). Auth failures
  return a terminal-fetch hint; `sanitize_remote_urls` strips userinfo from
  every `scheme://...` URL in stderr, timeout arguments, notices, and JSON.
- **Workspace**: Changes and Commit Graph headers carry Fetch, Pull, Push
  and Fetch all. Fetch resolves the branch remote (picking among remotes or
  Fetch all when ambiguous); Push without an upstream offers Push and set
  upstream with a remote picker. Network jobs show
  `fetching…`/`pulling…`/`pushing…` plus a clickable Cancel in the footer.
  A diverged pull opens the rebase/merge picker; conflicts land in the
  existing Continue/Abort banner.
- **Sidebar Tab3**: the Repository header has a quiet `Fetch · Pull · Push`
  row routed to the workspace pane through the open path and a new
  `{"kind":"sync","action":...}` navigate target; the sidebar never writes.
- **Tests**: local bare remotes (`file://` and plain paths) cover fetch
  pruning/behind counts, fast-forward pull, diverged and clean/conflicting
  rebase/merge, push fast-forward/rejection/set-upstream/multi-remote,
  detached/in-progress refusal, mock auth-failure redaction, unreachable
  `http://127.0.0.1:9/x.git`, fake-ssh timeout/cancel process-group kill,
  dialog flows, footer Cancel, and Tab3 routing. No test touches the
  network.

---

## 20. Amend (follow-up 3)

Implemented on top of the workspace pane.

- **Core** (`crates/core/src/git/write.rs`): `amend_info` reads fresh HEAD
  facts (oid, full `%B` message, detached, merge via parent count, published
  via `branch -r --contains HEAD` plus an explicit upstream ancestry check,
  or any tag pointing at HEAD via `tag --points-at HEAD`, plus the sorted
  staged paths in the index). `amend(ctx, message, expected)` re-runs every
  check under the caller's repository lock — empty message,
  `refuse_in_progress`, unborn, HEAD moved since the dialog opened
  (`HEAD changed, confirm again`), merge, published (`HEAD is tagged (v4) —
  amending would leave the tag on the old commit` or `already pushed —
  amending would require a force push`), detached state changed, and staged
  set changed (`… changed, confirm again`) — then runs
  `commit --amend --no-reset-author --cleanup=whitespace -F -` with the
  message on stdin (no staged changes required; hooks run and failures
  surface as errors). `--cleanup=whitespace` is also passed to normal
  `commit` so `commit.cleanup=strip` cannot drop `#` lines the user typed.
- **Workspace**: a generation-tagged `AmendStatus` read job feeds
  `GitWorkspaceState::amend`; render checks its generation so stale facts
  never offer amend. Changes and HEAD's Commit Detail show `Amend…` when HEAD
  is born, not a merge, and no operation is in progress. Pushed or tagged
  HEAD shows `Amend…` disabled and replaces the footer hint with the matching
  reason ("already pushed — amending would require a force push" or "HEAD is
  tagged (v4) — amending would leave the tag on the old commit"). Detached
  HEAD is allowed and warns in the confirm: "HEAD is detached: the amended
  commit will be reachable only from HEAD and the reflog once you check out
  something else — create a branch first to keep it". When something is
  staged and amend is available, Changes' `Commit…` opens a picker
  (`New commit` first, then `Amend <short sha> <subject>`), prefilled input,
  and confirm; otherwise the existing commit chain is unchanged. The confirm
  detail lists up to 3 staged files ("N staged file(s) will be added to this
  commit (…)") and the button becomes `Amend with N staged file(s)`; with
  nothing staged it says "Only the message changes." Both flows return
  `DialogOutcome::Amend` and submit `WriteJob::Amend` with the dialog-time
  expectation (HEAD oid, detached state, staged set); the success notice
  names old → new short SHA and the reflog.
- **Limitations and race**:
  - Pushed detection reads local state only (`branch -r --contains HEAD` and
    `@{upstream}`). A commit pushed from another clone and not fetched here
    is not detected — Fetch first. Remote tags are not tracked locally, so
    any local tag pointing at HEAD is treated as published.
  - `git commit --amend` runs as a re-check under the repository lock followed
    by the porcelain commit (so commit-msg hooks and signing still run). A
    commit created in a terminal in the millisecond window between the check
    and the amend is amended instead; it stays in the reflog.
- **Tests**: core `git_write` covers message-only amend, staged amend, author
  kept, tagged-only-pushed refusal (local bare remote), unborn/merge/pushed/
  tagged/detached info, moved/pushed/tagged/staged-set/detached-changed
  between-dialog-and-write aborts, in-progress refusal, empty message, hook
  failure, and `commit.cleanup=strip` hash-line preservation; CLI tests cover
  the dialog chain, picker order and cancel paths, staged-file confirmation
  wording, exact failure notices, detached warning, and the hidden/disabled
  render states. No force push and no new Lua action.


## 21. Hunk and line staging (follow-up 4)

Stage, unstage, and discard part of a file, following the GitLens/VS Code
git workflow.

- **Core** (`crates/core/src/git/patch.rs`): `load_patch` runs the exact
  diff command, hashes the bytes (FNV-1a), and parses headers/hunks
  byte-preservingly (`LineRef { hunk, line }` addresses changed lines).
  `build_patch` keeps selected `+`/`-` lines, drops unselected `+` lines,
  turns unselected `-` lines into context (the `git add -p` edit rule),
  handles `\ No newline at end of file` (including the split when a kept
  line-gains-newline feeds later additions), recounts headers, and adjusts
  hunk starts for omitted earlier changes. `apply_selection` validates the
  path, refuses conflicted/untracked/renamed paths, re-runs the diff under
  the caller's repository lock and aborts with
  `file changed, refresh and try again` when the hash differs, then runs
  `git apply --check` before applying from stdin (`-`): `--cached --recount
  --no-unidiff-zero` for stage, `--cached --reverse --recount
  --no-unidiff-zero` for unstage, and `--reverse --recount
  --no-unidiff-zero` for discard in the work tree. (The plan's
  `--unidiff-zero=false` spelling is rejected by git; `--no-unidiff-zero`
  is the supported equivalent.) Patch bytes never touch a temporary file.
- **Whole-file only**: binary, mode-only, rename/copy ("stage the whole
  file"), submodules (`160000` index mode or `Subproject commit`), conflicted
  files, untracked files, and diffs over the 4 MiB patch cap; each renders
  a reason instead of hunk links. `apply_selection` re-checks status/patch
  under the lock as a second guard.
- **Workspace**: `FileDiffView`/`DiffPreview` carry an optional `PatchView`
  (parsed patch, row-to-line map, hash, selection/cursor/anchor, keep-hunk).
  File Diff and the Changes preview paint hunks with one gutter cell per row
  and hunk-header links (`Stage hunk · Discard hunk…` Unstaged, `Unstage
  hunk` Staged). Click `+`/`-` toggles, shift-click extends, `↑/↓` moves the
  cursor over changed lines, `space` toggles, `a` selects the current hunk,
  `s/u/d` act on the selection or the hunk under the cursor (falling back to
  the whole-file action only when no hunks are patchable), and `Esc` clears
  a non-empty selection before it closes the layer (`q` always closes).
  Selected lines show `▎` and the cursor `›` in the gutter. Discard builds a
  danger `ConfirmRequest` whose detail lists up to 12 lost lines plus a
  `… and N more` suffix. A successful write bumps the generation, reloads
  the diff, clears the selection, and keeps the cursor on the nearest
  remaining hunk; Tab3 counts follow the same bump.
- **Tests**: core `git_patch` uses real git fixtures for one-of-three hunk
  stage/unstage/discard with blob comparisons, 2-of-5 mixed line selection,
  no-newline-at-EOF whole and partial selections, CRLF under
  `core.autocrlf=false|true`, tab/space-only edits, stale-hash abort,
  `--check` failure surfacing, binary/mode/rename/submodule/large reasons,
  and untracked/conflicted refusal, all with an isolated global git config.
  CLI tests cover git-diff display rows/hashes, `PatchView` selection
  semantics, hunk links/markers/hit testing/whole-file notes, patch write
  jobs and stale rejection, discard confirmation/cancel/confirm paths, and
  File Diff/Changes preview dispatch.


## 22. Advanced views: file history, branch comparison, blame

Implemented on top of the workspace pane. All three are read-only and run on
the existing `GitReader` thread; every result is generation-tagged and stale
results are dropped, and each view's selection and scroll live in
`ViewState` so Back restores them.

- **Core — file history** (`crates/core/src/git/history.rs`):
  `file_history(ctx, path, page)` runs
  `log --follow --diff-merges=first-parent --name-status -M -z` with the
  shared NUL log format, pages 200 entries, and parses the path as it was at
  each commit (`FileHistoryEntry { commit, path, old_path, kind }`).
  Renames and copies are followed (`old → new`); merge commits are diffed
  against their first parent so they appear once; root/add entries use an
  empty old side in `FileHistoryEntry::diff_pair`. Tests cover rename chains,
  copies, delete/re-add, merge resolutions, paging, spaces/unicode, and the
  path used on each side of the diff.
- **Core — branch comparison** (`crates/core/src/git/compare.rs`):
  `compare(ctx, base, target)` / `compare_with(ctx, BranchCompareQuery)`
  validate both refs with `rev-parse --verify --end-of-options <ref>^{commit}`
  (option-like names are revisions, never flags) and return three separately
  labelled results: reachability (`rev-list --left-right --count` plus paged
  `base..target` / `target..base` commit lists), the merge-base diff
  (`diff --name-status -M -z base...target` + numstat), and the direct diff
  (`diff base target`). Unrelated histories have `merge_base = None` and
  `merge_base_changes = None`, leaving only the direct diff. Tests cover
  ahead/behind, commit lists, both diffs differing after main moves,
  fast-forward, no merge base, invalid/option-like refs, and paging.
- **Core — blame** (`crates/core/src/git/blame.rs`):
  `blame(ctx, path, rev)` (and `blame_with_timeout` with an optional
  `CancelToken`) runs `git blame --porcelain` with exact attribution — no
  `-M`/`-C`/`-w` by default — parses per-line commit/original line/final
  line/author/author-time/summary/`previous`/`filename`/content, marks the
  all-zero commit as uncommitted, refuses binary files and files over the
  64 KiB viewer cap (`GitError::Binary`, `GitError::TooLarge`), and bounds the
  command with a 10 s timeout and process-group kill. Tests cover run
  boundaries, uncommitted lines, moved lines, previous-parent navigation,
  binary/oversize refusal, timeout, and cancellation.
- **Workspace views** (`crates/cli/src/git_workspace/{state,render,input,mod,ops}.rs`):
  `ViewState::{History, Blob, BranchCompare, Blame}` with per-view
  selection/scroll; `HistoryState`, `BlobState`, `BranchCompareState`,
  `BlameState`; read jobs `FileHistory`, `Blob`, `BranchCompare`, `Blame`.
  History shows a list with kind/subject/rename/author/time/SHA and a diff
  preview loaded through `DiffOwner::HistoryPreview`; its `Open commit` pushes
  Commit Detail, `View file at this revision` pushes the capped Blob viewer,
  and `Blame at this revision` pushes Blame. Blob results are cached by
  `(repo, rev, path)`; blame results by `(repo, rev, path)` (immutable
  revisions survive generation bumps). Branch Compare has a `base ← target`
  header with `swap`, tabs for merge-base changes, direct changes and commits,
  matching revision pairs for File Diff, Commit Detail for commit rows,
  `DiffOwner::BranchComparePreview`, and paging on the Commits tab. Blame has
  a separate gutter column (short SHA + author + age only on the first line
  of a run; narrow widths drop author/age first), syntax-highlighted code via
  `viewer::highlight_lines`, `Not committed` for working-tree lines, gutter
  clicks to Commit Detail, `p` for parent blame, and `Enter` to that commit's
  File Diff (uncommitted lines open the working-tree diff).
- **Entry points**: Changes `h` key and File Diff header `History`/`Blame`;
  Commit Detail selected-file `History`/`Blame`; History `Blame at this
  revision`; Tab3 BRANCHES non-current local branch row menu
  `Compare with current…` (right-click or `m`) opening the workspace through
  a new `branch_compare` control-socket navigate target; Commit Graph header
  `Compare…` opening a native `explorer_git_pick` of local branches; and
  right-clicking a Commit Graph ref chip for `Compare with HEAD`.
- **Rendering rules**: palette roles via `git_palette.rs`, sanitized dynamic
  text, every row ends `ESC[K`, width tiers at 60/100/160 columns, and the
  navigation stack pushes every jump (History→Blob/Commit/Blame,
  BranchCompare→FileDiff/Commit, Blame→Commit/FileDiff/Blame parent) so Back
  restores selection and scroll. Tests cover renders at 60/100/160, hit
  testing, Back restoration across all three views, socket parsing, and the
  sidebar branch menu.

## 23. Branch management (follow-up 5)

Implemented on top of the workspace pane and Tab3 branch rows.

- **Core** (`crates/core/src/git/branch.rs`): `BranchSource`
  (`Head`, `Commit`, `LocalBranch`, `RemoteBranch`) and `create_branch`
  (validated with `check-ref-format --branch`, existing names refused,
  remote sources created with `--track`; `checkout` reuses
  `write::checkout_branch`). `rename_branch` uses `branch -m` (never `-M`)
  and refuses existing targets. `delete_branch_info` refuses the current
  branch and any branch checked out in a worktree (naming its path),
  computes whether the tip is merged into its upstream or HEAD, and for
  unmerged branches lists the unreachable-from-any-ref commit count and up
  to three subjects. `delete_branch` re-checks the merged state and tip
  under the caller's lock (`confirm again` on change), uses `-d` for merged
  branches (with a safe `-D` fallback when a stale upstream makes git's
  `-d` refuse a HEAD-merged branch) and `-D` only for the confirmed unmerged
  path. `set_upstream` / `unset_upstream` / `remote_branches` /
  `upstream_of` cover `branch --set-upstream-to` and
  `branch --unset-upstream` against existing remote-tracking branches.
  `merge_branch` runs `merge --no-edit` with `FastForwardIfPossible`,
  `NoFastForward` (`--no-ff`), or `FastForwardOnly` (`--ff-only`), refuses
  in-progress operations, and maps conflicts to `GitError::Conflict`.
  `rebase_plan` / `rebase_onto` run plain `git rebase <upstream>` with
  `GIT_SEQUENCE_EDITOR=true` (executor env, never `-i`), leave
  `rebase.rebaseMerges`, `rebase.updateRefs`, and `rebase.autoStash` to
  git, count commits reachable from remote-tracking refs in the rewrite
  range, refuse pushed rewrites unless confirmed, and report post-rebase
  autostash conflicts (`RebaseOutcome::AutostashConflicts`).
- **Workspace**: `BranchAction` navigate targets (`create`, `rename`,
  `delete`, `set_upstream`, `merge`, `rebase`) route sidebar menu choices
  to pane dialogs (`DialogJob::{CreateBranch, RenameBranch, DeleteBranch,
  SetUpstream, MergeBranch, RebaseBranch}`) and `WriteJob` variants through
  `GitWriter` and the common-git-dir lock. Delete confirmations are normal
  for merged branches and danger for unmerged ones (tip, unreachable
  commits, reflog recovery). Rebase shows a danger confirmation when
  pushed commits would be rewritten (force push needed; the tool will not
  push). Merge/rebase conflicts land in the existing Continue/Abort
  banner; rebase autostash conflicts use the red notice style of Pull.
  Entry points: Tab3 BRANCHES row menu, Commit Graph / Commit Detail
  `New branch here…`, and the Changes header `Set upstream…` for the
  current branch when it has no upstream.
- **Sidebar**: Tab3 branch rows carry an explicit context-menu target
  (`PanelTarget::BranchMenu`) for current/remote rows whose left click
  remains Commit Detail; right-click and `m` open the extended item set
  (non-current local: Compare with current…, New branch from here…,
  Rename…, Delete…, Set upstream…, Merge into current…, Rebase current
  onto…; current local: New branch from here…, Rename…, Set upstream…;
  remote: New branch from here…). Choices only route through
  `open_branch_action` to the workspace pane; the sidebar never writes.
- **Tests**: core `git_branch` uses isolated global git config and real
  fixtures/bare remotes for create sources, validation, `--track`, rename
  config movement, delete refusals/merged/unmerged/moved tip, upstream
  set/unset, merge ff/no-ff/ff-only/conflicts/dirty/hooks/in-progress,
  rebase clean/conflict-abort/pushed warning, autostash conflicts,
  `rebase.rebaseMerges`, detached/in-progress. CLI tests cover dialog
  chains, cancel paths write nothing, writer notices, header/action hit
  targets, socket parsing, Tab3 menu items/effects, panel routing, and the
  open path navigation target.

## 24. Stash detail and actions (follow-up 6)

Implemented on top of the workspace pane and Tab3 stash rows.

- **Core** (`crates/core/src/git/stash.rs`): `StashDetail` carries the
  stash `(index, sha)`, message and branch parsed from the stash subject
  (`WIP on <branch>: …` / `On <branch>: …`, `(no branch)` detached), time,
  base (`stash^1`), index commit (`stash^2`), optional untracked commit
  (`stash^3`), and file lists split Staged (`base..index`), Unstaged
  (`index..stash`), and Untracked (empty tree to `stash^3`), each with
  rename detection and line stats; `diff_pair(part)` yields the revision
  pairs used by the read-only diff viewer and `file_count()` counts
  distinct paths. `create_stash` refuses in-progress operations and
  nothing-to-stash, runs `stash push -q [-u|--staged] [-m msg]` (never
  `-a`), gates `--staged` on `stash_staged_supported` (git ≥ 2.35), and
  returns the new stash commit. Stash commands call
  `GitCommand::env_remove("GIT_LITERAL_PATHSPECS")`: the executor sets
  `GIT_LITERAL_PATHSPECS=1` for direct path arguments, but `git stash push
  -u` internally runs `git clean … :/`, which would otherwise treat `:/`
  literally and leave untracked files behind. `apply_stash` runs `stash
  apply [--index] <sha>` and detects conflicts from unmerged status
  paths (there is no in-progress state file), reporting paths and whether
  the stash was kept. `pop_stash` applies then drops only on a clean
  apply; conflicts keep the stash. After a successful apply, the drop finds
  the applied SHA at its current position in a fresh `stash list` snapshot
  (`stash@{k}` where `before[k] == sha`), so a concurrent push that shifted
  indices does not block the drop; a missing entry reports "changes
  applied; the stash entry was already removed", and drop failures report
  "changes applied; dropping the stash entry failed: …" instead of asking
  to confirm again. `drop_stash` re-verifies the confirmed `(index, sha)`
  under the caller's lock, drops the verified index, and compares the stash
  list against the expected list immediately after. Any wrong drop is
  restored with `git stash store` (single-quoted full reflog subject) and
  reported as put back at the top of the list (`stash@{0}`). `branch_from_stash`
  validates the branch name with `validate_new_branch_name`, runs the
  existing-conflicts and `refuse_dirty_touched_paths` pre-checks before
  `switch -c <name> <stash^1>`, then applies the stash by SHA and drops it
  by SHA; failures after the switch say the branch was created and checked
  out and the stash was kept. `StashDetail` carries the full reflog subject
  for recovery commands (`git stash store -m '<%gs>' <sha>`); `GitStash`
  now carries the stash commit SHA, and `stash list` reads `%H` alongside
  `%gd`, `%at`, and `%s`.
- **Workspace**: `ViewState::Stash`/`StashState` load `StashDetail` on the
  reader thread, verify the loaded SHA matches the view, and render the
  read-only Stash Detail view (header/message, branch/time/base/sha meta,
  Staged/Unstaged/Untracked file groups, selected-file diff preview via
  `DiffOwner::StashPreview` and revision pairs). Action links are Apply,
  Pop, Drop…, Branch…, Open diff, Back; `Open diff` opens the existing
  read-only File Diff view. Dialogs: `StashCreate` (picker hides `--staged`
  when unsupported, optional message input accepts empty), `StashApply`
  (picker offers Apply / Apply and restore staged state too (`--index`)),
  `StashPop` (normal confirm), `StashDrop` (danger confirm naming message,
  file count, SHA, and single-quoted `git stash store -m <subject> <sha>`
  plus `git stash apply <sha>` recovery), `StashBranch`
  (validated name input + confirm). Every dialog refuses in-progress
  operations before opening a Rex dialog; every write runs through
  `GitWriter` and the per-repo lock. Apply/pop conflicts return red notices
  naming unmerged paths and keep the stash; a successful pop/drop/branch
  leaves the Stash Detail view (`WriteFollowUp::StashRemoved`). The Changes
  header `Stash…` link opens the create picker when the work tree has
  staged, unstaged, or untracked changes. Socket target `{"kind":"stash",
  "index":n,"sha":"<oid>","action":"apply|pop|drop|branch"}` routes Tab3
  rows and menus to the pane (`StashAction` module + `open_stash` /
  `open_stash_action`).
- **Sidebar**: Tab3 STASHES rows carry `OpenGitStash` for left click and
  `StashMenu` for right-click/`m`; the native menu offers Apply, Pop,
  Drop…, Branch…, Cancel and only routes `StashMenuEffect` to the
  workspace pane. `GitStashRow` carries `index` and `sha`.
- **Tests**: core `git_stash` uses isolated global git config and real
  git fixtures for tracked / untracked / staged-only (version-gated) /
  nothing-to-stash creation, ignored-file exclusion, detail parts and
  revision-pair blobs, clean apply with and without `--index`, apply and
  pop conflicts with unmerged paths and kept stash, drop index-shift CAS
  refusal and post-drop mismatch, branch from stash validation/creation,
  in-progress refusal for every write, and the git < 2.35 staged gate.
  CLI tests cover create/apply/pop/drop/branch dialog chains and cancel
  paths writing nothing, red conflict notices with paths and kept stash,
  writer labels, Stash Detail render/hit testing, Changes header `Stash…`
  link enablement, socket stash target parsing, Tab3 stash row targets and
  menu items/effects, panel action routing, and the open path stash
  navigation target.
- **Limitations and races**: git has no compare-and-swap for `stash drop`;
  the verified `(index, sha)` is dropped immediately after the check and
  the stash list is compared right after, so a terminal stash race in that
  window is reported as a mismatch (the shifted entry may have been
  dropped). Stash apply/pop conflicts leave no state file, so they do not
  show the Continue/Abort banner; they show a red notice and the Changes
  Conflicted group instead. Ignored files are never stashed (`-a` is not
  offered), and `--staged` is hidden below git 2.35.


## 25. Agent-aware Git (follow-up 7)

Spec §12. Attribution is transcript-only: no git hook is installed, nothing
is written into a user repository, and no commit author or email is used.

**Core (`crates/core/src/agent/`)** — `parse_commit_lines` extracts git's
own `[<branch> <sha>]` result lines (including `(root-commit)` and
`[detached HEAD <sha>]`, rejecting bare hex first tokens and prose), and
`attribution_for` links a `CommitWitness` to the single matching pane
(agent + session id + worktree): zero or two live panes yield `None`, closed
panes keep attribution, and witnesses from another worktree never match.
`CommitWitness` carries `line_ordinal` (transcript line byte offset).
`core::git::repo::locate_worktree` resolves a cwd to its worktree and
common git dir without spawning git.

**Storage (migration v5)** — `agent_commits` (including `line_ordinal`),
`agent_panes`, `agent_meta` over `storage::AgentRepo`: `record_commit` is
first-witness-wins (keeps the existing agent/session/cwd/branch/recorded_at
and only fills a NULL `block_id`), `resolve_pane` fills `block_id` once,
`upsert_pane` clears `block_id` for that block's old-session commits in the
same transaction when a reused block changes session,
`commits_for_session` orders by `line_ordinal` (chronological, not SHA or
mtime), and `prune` keeps 90 days of commits, 7 days of closed panes, and
caps commits at 5,000. `agent_sync` sorts pending witnesses by
`(recorded_at, line_ordinal, agent, session_id)` before recording so "first"
means earliest in the transcript, not HashSet iteration order.

**Scan and writer** — `history::scan_transcript_commits` reuses the existing
transcript file discovery (Claude Code, omp, Codex, droid), newest-modified
first, 90-day age filter, 256 MiB global read budget per call
(`SCAN_BUDGET_BYTES`), 4 MiB per file per pass, byte prefilter (no JSON
parse for lines without `] `/encoded `[` or longer than 1 MiB), and
persisted per-file offsets in `agent_meta`. Only tool-result output is
parsed, through an explicit per-agent extractor over each agent's
tool-output JSON shapes; prose, reasoning, and tool inputs (including files
written or edited) are never witnesses. `agent_sync` verifies resolved
oids start with the witnessed text, stores `locate_worktree.common_dir` as
`repo_root` and the worktree root as `worktree_path`, keeps at most 5,000
in-memory witnesses, and skips writes when the witness+pane fingerprint is
unchanged; the panel leader submits snapshots to its background
`AgentWriter` thread, which also prunes hourly. `agent panes`, `agent
commits`, `agent attribution`, and `agent sync` expose the same data.

**UI** — `PanelBlock.session_id` carries the matched transcript session for
each live pane; `(agent, cwd)` candidate lists are kind-aware, cached in
`SessionRefresh` with a 120 s TTL and 256 entries. Resolution prefers a
transcript whose session id tail matches the block's own id (omp embeds the
block UUID prefix after the last `_`); if several panes still map to one
session, the matching pane keeps it and the others get none. The workspace worker
caches the agent snapshot per `(common git dir, generation)` with a 2 s TTL
and filters rows by the workspace repository's common git dir (clones stay
isolated, worktrees share rows); worktree maps and lookups are canonical,
and DB failures log once at warn while the UI stays silent. Commit
Graph/Detail show the agent's brand glyph and name in its brand colour when
the agent has a verified mark (name only otherwise; solid live, dim
`(closed)` otherwise), followed by an 8-character shape-based session label
(omp `ts_id` keeps the part after the last `_`, so two sessions from the same
day stay distinct); under width pressure the glyph drops first, then the
session label, then `(closed)`, with the name last. An `Agent` line shows the
same mark, session label, and live/closed state.
Worktrees rows show `agent · status` when exactly one live pane matches and
offer `Open agent session…`. `ViewState::SessionChanges { session_id,
agent, live, base_oid, worktree_path, selected, scroll }` compares the
parent of the earliest chronologically attributed commit against the
worktree's working tree with the Compare components, read-only; a root
commit uses the empty tree with `from the first commit` in the header, and
no attributed commits says `no tracked commits for this session`. The palette/CLI block id is cleared when the view is left. Entry points: Commit
Detail badge/line, Worktrees action, and the
`explorer_git_session_changes` palette action.


## 26. Conflict helper (follow-up 8)

Core (`crates/core/src/git/conflict.rs`) adds conflict inspection and
resolution helpers over the bounded `GitCommand` executor. `conflict_entries`
combines porcelain-v2 `u` XY codes (`UU`/`AA`/`DU`/`UD`/`AU`/`UA`/`DD`) with
stage presence from `git ls-files -u -z`; each entry carries its
`ConflictKind` and `[base, ours, theirs]` stage flags. `side_labels` names
the two stages per operation: merge uses the current branch and
`MERGE_HEAD`'s branch from `MERGE_MSG`/`git name-rev`, stripping a
`Merge branch '<name>' of <url>` remote tail and preferring the
remote-tracking ref pointing at `MERGE_HEAD` (else `<name> (<short sha>)`);
rebase uses `rebase-{merge,apply}/onto` for ours, preferring the local branch
that is the upstream of `head-name`'s branch, then the upstream ref itself,
then any local branch pointing at `onto`, then a remote-tracking ref
pointing at `onto`, then short SHA, and `head-name` for theirs, so the
labels swap for rebase as Git's `--ours`/`--theirs` do; cherry-pick uses
`CHERRY_PICK_HEAD` short SHA + subject, revert uses
`revert <short sha> <subject>`; with no operation in progress
(`merge --squash`, `cherry-pick -n`, `stash pop`/`apply`, `checkout -m`)
ours is `HEAD (<branch>)` and theirs is `squash: <branch>` when `SQUASH_MSG`
names a squashed commit (branch at that commit, else short SHA), otherwise
`incoming / local changes`. A final guard appends short
SHAs to both labels when they would otherwise be equal. `take_side` runs
`checkout --ours|--theirs -- <path>` then `add -- <path>`;
`keep_file`/`mark_resolved` stage with `add -- <path>` and `keep_file`
refuses a missing working-tree file (`file is missing — use Delete file`);
`delete_file` uses `rm -- <path>` (also for both-deleted). `expectation` +
`check_expectation` capture HEAD and an FNV fingerprint of `ls-files -u -z`
at dialog open and reject stale writes under the repository lock
(`HEAD changed, confirm again` / `conflicts changed, refresh and try again`).
`scan_conflict_markers` scans up to 8 MiB and detects lines starting
`<<<<<<< `, `=======`, `>>>>>>> `; binary (NUL), oversized, and unreadable
files report `unknown`, treated as "markers possible" so the confirm still
shows (`has_conflict_markers` returns true only for definite markers).

Workspace (`crates/cli/src/git_workspace/conflict_action.rs`, `ops.rs`,
`render.rs`, `mod.rs`, `input.rs`) offers kind-specific actions in Changes
and File Diff: Keep ours/theirs + Mark resolved for both-sided conflicts;
Keep file / Delete file for one-sided conflicts; Delete file for both
deleted; Open in editor when the file exists. Long side labels truncate in
the middle at 24 characters. Confirmations: Keep side is non-danger and
warns that manual edits are lost; Delete file is a danger confirmation;
Mark resolved confirms while markers remain, and for an unknown scan
(binary, larger than 8 MiB, or missing) says it couldn't check the file
(adding that a missing file stages its deletion when it is missing). Direct
keys are `o`, `O`, `a`,
`e`; `m` or right-click opens the native pick menu. `a` remains hunk-select
in non-conflicted File Diff views and marks resolved on conflicted rows.
Conflicted previews highlight marker lines with the palette warn colour.
`WriteJob::Conflict` runs under the per-repo lock and re-checks the dialog
expectation before writing; `WriteCompletion.conflicts_remaining` drives
the `all conflicts resolved — Continue is available` footer notice when the
last conflict resolves. Conflict actions rebuild kind and labels from a
fresh expectation/snapshot; when the kind changed since render they abort
with `conflict changed — review again` and refresh. Keeping the HEAD side
for a no-operation conflict says the other side's changes in the file are
discarded (uncommitted changes are lost; changes from a commit can be
recovered from it). `Open in editor` resolves `$VISUAL` then `$EDITOR`
(whitespace-split, no shell, first word resolved on PATH), builds the
absolute path with cwd = worktree root and label `edit <file>`, and uses a
shared `crate::rex_run::run_split_block` helper (also used by the panel
viewer) to `rex run --split` beside the workspace. Without a usable editor
(set but unresolvable included) it opens the working-tree file in the
read-only viewer split (`rex-explorer view --diff --root <root> <path>`)
and shows `no usable $VISUAL/$EDITOR`; a missing working-tree file shows
the missing-file notice only.

Tests cover merge/rebase/cherry-pick labels, modify/delete both directions,
both-added, marker detection, paths with spaces and a leading dash
(`crates/core/tests/git_conflict.rs`); workspace row actions per kind,
button hit-testing, key mapping, label-bearing confirmations, dialog
cancels, menu picks, stale HEAD/index aborts, editor argv/fallback, marker
highlighting, and the last-conflict notice.

## 27. Reset soft / mixed / hard (follow-up 9)

Core (`crates/core/src/git/reset.rs`) adds `ResetMode { Soft, Mixed, Hard }`,
`ResetFingerprint`, `reset_preview`, `reset_fingerprint`, and `reset`.
`reset_preview(ctx, target, mode)` resolves HEAD and the target commit
(refusing an unborn HEAD or a target that is not a commit) and reports
`head`, `target`, `staged_files`, `unstaged_files`, `lost_files` (unique
non-submodule paths; an `MM` file counts once), `untracked_files`,
`untracked_overwritten`, `conflicted_files`, `submodule_changes` (paths
whose status record marks a submodule, counted separately),
`commits_leaving` (`rev-list --count target..HEAD`), `commits_gained`
(`rev-list --count HEAD..target`), and `target_reachable_from_head`
(`merge-base --is-ancestor`). Soft/Mixed previews read only status,
reachability, and the two `rev-list` counts; Hard previews also run the
overwrite check. `untracked_overwritten` starts from
`git diff --cached --name-only -z --no-renames --diff-filter=DT <target>`
(paths the reset creates or changes type at, including ignored paths) and
stats each candidate and ancestor in the work tree: an existing file or
symlink at the candidate not tracked by the index, a non-directory parent
not tracked by the index, or any untracked entry beneath a candidate
directory is refused (directory/file swaps included). Index comparisons are
case-insensitive when `core.ignorecase` is true. A hard reset that would
overwrite them is refused with `these untracked files would be overwritten:
… — move them first` (up to 5 paths). `reset_fingerprint` captures HEAD
alone for Soft and HEAD plus raw
`status --porcelain=v2 -z --untracked-files=all`, `ls-files -s -z`, and
work-tree content hashes (`hash-object -- …`) of modified and conflicted
paths for Mixed/Hard, so an already-modified file edited again drifts.
`reset` refuses while an operation is in progress
(`refuse_in_progress`), on an unborn HEAD, when HEAD is no longer the
expected one (`HEAD changed, confirm again`), when the work tree or index
differs from the fingerprint (`Working tree changed — confirm again`), when
the target does not resolve to a commit, or when a hard reset would overwrite
untracked files; it then runs `git -c submodule.recurse=false reset
--soft|--mixed|--hard <resolved full sha> --` (options first, full SHA
positional, `--` before paths, submodule work trees never touched) through
the bounded write executor and returns the previous HEAD. It never passes
`--force`/`--merge`/`--keep` and never runs `git clean`.

Workspace (`crates/cli/src/git_workspace/reset_action.rs`, `ops.rs`,
`render.rs`, `mod.rs`, `input.rs`) offers `Reset current branch to here…`
on Commit Detail (a dedicated action row) and in the Commit Graph commit row
native menu (right-click or `m`), plus the `x` key in both views. The dialog
previews the target, offers Soft / Mixed / Hard with one-line explanations,
recomputes the preview after the mode pick, checks for untracked overwrite
paths on Hard, and captures the mode's fingerprint before confirming:
Soft/Mixed name the branch (or detached HEAD), target short SHA and subject,
and commits leaving the branch; Hard is a danger confirm listing unique
files lost (staged/unstaged breakdown), conflicted file count and any
resolution lost, `N submodule changes: recorded commits reset, submodule
work trees untouched.`, and noting untracked files are kept; detached HEAD
adds `detached HEAD moves; no branch changes`.
`WriteJob::Reset` carries the fingerprint and `reset` re-checks it under the
repository lock and runs through GitWriter, so a moved HEAD or drifted work
tree/index aborts with a notice. Success builds `Reset <branch> to <short>
(was <previous short> — find it in the reflog · open Reflog with g in Commit
Graph)` and the generation bump refreshes all workspace views. Refused while
an operation is in progress.
Tab3 COMMITS
rows have no native menu today, so no sidebar write route was added; the
sidebar never writes Git state.

Tests: `crates/core/tests/git_reset.rs` covers soft/mixed/hard index and
work-tree results, untracked survival across hard, untracked/ignored exact
and symlink overwrite refusal, directory/file swaps, `core.ignorecase`
matching, path-list cap, unique lost-file counts, conflicted files from a
conflicting stash pop, submodule pointer changes and untouched submodule work
trees, a file named like the target SHA, fingerprint drift (work tree/index
and edits to already-modified files, not Soft), preview counts and
reachability, moved HEAD, unborn HEAD, in-progress merge, bad target,
detached HEAD, and resetting forward to a descendant. Workspace tests cover the picker/confirm text per
mode (danger only for hard, conflicted/submodule wording), commit-menu
routing, hit-testing the Commit Detail entry, the `x` key mapping, the
success notice with the previous SHA, the hard-overwrite refusal dialog, and
the stale-HEAD and confirm-step-drift abort notices.


## 28. Reflog view (follow-up 10)

After a reset, rebase, or amend, earlier commits may be reachable only from
the reflog. The reset notice already points at the reflog; this follow-up
adds a read-only view for it.

**Core** (`crates/core/src/git/reflog.rs`, re-exported from `git/mod.rs`):
`reflog_page(ctx, ref_name, skip, limit)` returns `ReflogPage { entries,
has_more, reason }`; entries are `{ sha, selector, action, message, subject,
committed_at, exists }` newest-first. Allowed refs are `HEAD` and
`refs/heads/<branch>` (validated with `git check-ref-format --branch`);
`refs/stash` is refused because Stash Detail covers it. Actions parse the
verb prefix of the reflog message (`checkout`, `commit`, `amend`, `reset`,
`rebase`, `merge`, `pull`, `cherry-pick`, `other`). A missing reflog (new
repository, `core.logAllRefUpdates=false`, or a branch never logged) returns
an empty page with a reason instead of an error.

The plan prescribed `git log -g --skip --max-count`; in practice `git log
-g` silently skips reflog entries whose object has been pruned, which would
make the required `exists = false` rows and Copy-SHA-only behavior
impossible. The implementation therefore resolves the reflog file with
`git rev-parse --path-format=absolute --git-path logs/<ref>` (so linked
worktrees work), streams it to count entries and keep the `skip + limit`
window, checks object presence in one `git cat-file --batch-check` query,
and resolves `%s`/`%ct` for surviving commits with one `git log --no-walk
--stdin` query. Tabs/unicode survive line parsing; missing objects get
`subject=""`, `committed_at=0`, `exists=false`.

**Workspace** (`crates/cli/src/git_workspace/{state,ops,render,mod,input,
open,socket}.rs`): new `ViewState::Reflog { ref_name, selected, scroll }`
with `ReflogState` entries and paging (`ReadJob::ReflogPage`, 200 per page,
loading more near the end). Rendering: `REFLOG_HEADER_ROW` ref selector
(`HEAD ▾`), `REFLOG_ACTIONS_ROW` row buttons, `REFLOG_LIST_START` entries
(selector · coloured action chip through the light/dark-aware palette ·
short SHA · message · age; gone rows dim with `gone`). `reflog_action_at`,
`reflog_ref_link_at`, and `reflog_row_at` hit-test the view; row actions
are `Open commit`, `Create branch here…`, `Checkout`, `Reset current branch
to here…`, and `Copy SHA`, with gone entries offering only Copy SHA. The
native row menu (`m` / right-click, `DialogJob::ReflogMenu`) maps to the
same enum and is dispatched by the pane loop so Copy SHA uses the clipboard
worker. Actions reuse existing flows unchanged: `DialogJob::CreateBranch`
with `BranchSource::Commit(sha)`, `DialogJob::CheckoutDetached`,
`DialogJob::Reset` (and its lock/fingerprint checks), and Commit Detail
push. The header link opens `DialogJob::ReflogRefPicker` (HEAD + local
branches); the outcome switches the ref and resets entries. The view is
read-only: no reflog expire/delete or direct writes.

Entry points: Commit Graph toolbar `Reflog` link (`GraphAction::Reflog`),
Graph key `g` (`Intent::Reflog`, previously unbound), palette
`explorer_git_open` with `view = "reflog"` (generic view argument already
passes through), and `git-workspace-open --view reflog`
(`OpenView::Reflog`, socket target `{"kind":"reflog","ref"?: ...}`). The
footer notice system has no links, so the reset success notice extended its
text with `open Reflog with g in Commit Graph` rather than a clickable link.

Tests: `crates/core/tests/git_reflog.rs` covers commit/amend/reset/checkout/
rebase actions and selectors, branch reflog and ref validation, skip/limit
paging with `has_more`, tabs/newlines/unicode messages and subjects, a
missing object marked `exists=false`, and empty/missing reflogs. Workspace
tests cover view routing, row action/gone availability and reuse of the
existing dialog jobs, ref switch outcome, ref picker contents, menu mapping,
selection movement, rendering and hit-tests (header link, buttons, rows,
scroll), socket target parsing/state, and the `--view reflog` target.

## 29. Tags (follow-up 11)

**Core** (`crates/core/src/git/tag.rs`, re-exported from `git/mod.rs`):
`create_tag(ctx, name, target_sha, message: Option<&str>)`,
`delete_local_tag(ctx, name, expected_target)`,
`push_tag(ctx, remote, name, cancel)`, `tag_details(ctx, name)`, and
`validate_tag_name`. Names are validated with `git check-ref-format
refs/tags/<name>` and explicit refusals for empty names, surrounding
whitespace, leading `-`, `@{`, whitespace/control, and existing refs
(`create_tag` never passes `-f`). The target must resolve to a commit. An
annotated message is written to `git tag -a --cleanup=verbatim -F - -- <name>
<sha>` on stdin (multi-line and long messages never touch argv; only one
trailing newline is trimmed here, and `#` lines are stored verbatim); no
message runs `git tag -- <name> <sha>`, except that a lightweight create is refused first
when `tag.gpgSign` is true (`tag.gpgSign is on: enter a message to create a
signed annotated tag`) rather than silently passing `--no-sign`. `GPG_TTY`
is removed and the executor's non-interactive environment stays active, so a
configured but unavailable signer fails fast instead of prompting.
`delete_local_tag` re-reads the raw `refs/tags/<name>` object id and
refuses when it moved (`tag <name> now points to … — confirm again`,
including a re-annotated tag at the same commit), then deletes atomically
with `git update-ref -d refs/tags/<name> <old-oid>`. `tag_details` reads the
raw ref oid, ref object type, and annotated tag object (`cat-file -t` /
`cat-file tag`) without any network query, returning kind
(lightweight/annotated), raw ref oid, target commit, tagger header, and
message.

`push_tag` delegates to `sync::push_tag_ref`, which reuses `validate_remote`,
`refuse_mirror_push`, and `run_network` (120 s timeout, `SyncOptions`
cancel token, non-interactive SSH/credential handling, and the executor's
URL credential stripping) with the explicit refspec
`refs/tags/<name>:refs/tags/<name>`. It passes `--no-follow-tags` before the
remote so `push.followTags=true` cannot push extra tags; it never forces,
never adds `+` to the refspec, and never runs `--tags`/`--follow-tags`; a
rejected update returns Git's stderr plainly.

**Workspace** (`crates/cli/src/git_workspace/tag_action.rs`,
`{ops,mod,render,state,socket,open}.rs`): the Commit row native menu
(Graph or Commit Detail, `m` / right-click) gains `Create tag here…`, plus
a `Tag <name>…` entry for every tag on the commit, which opens that tag's
action menu. `DialogJob::CreateTag` asks for the name, validates it and
checks for an existing tag, then asks for an optional message (empty =
lightweight) and
returns `DialogOutcome::CreateTag`; `WriteJob::CreateTag` runs the core
call under `run_locked`. Tag chips in the Graph list and on the Commit
Detail refs row are hit-tested by `graph_tag_at` / `commit_tag_at`; click
or right-click opens `DialogJob::TagMenu`:
`tag_menu_request` offers `Push tag to <remote>…` (default remote =
branch upstream remote, else `origin`, else sole remote),
`Delete local tag`, `Copy name`, and `Cancel`. With several remotes,
`push_tag_remote_request` orders the default first; one remote pushes
directly. Delete uses `tag_delete_confirmation`, a danger confirm naming
the subject and short SHA and stating remote copies are not deleted.
`DialogOutcome::PushTag` submits `WriteJob::PushTag` with the shared network
progress (`pushing…`) and Cancel token; `DeleteTag` submits
`WriteJob::DeleteTag`; `CopyTagName` is consumed by the pane loop through
the clipboard worker (`submit_named`).

The sidebar Tab3 TAGS rows keep left-click open-commit and add a native
`m` / right-click menu (`panel/native_menu.rs`,
`panel/{render,run,actions,rex_client}.rs`): Open commit, Push tag…,
Delete local tag. The sidebar completes only a picker and emits
`TagMenuEffect`; `OpenCommit` routes through `ActionJob::OpenGitCommit` and
Push/Delete route through `ActionJob::OpenGitTagAction` to
`open_tag_action`, sending socket target `{"kind":"tag","name":…,"sha":…,
"action":"push"|"delete"}`. The workspace navigates to the tag's Commit
Detail and starts `DialogJob::TagAction`, which re-checks the tag target
against the sidebar row SHA (`tag <name> moved to … — try again`), then
runs the same remote picker or danger confirm as the workspace tag menu.
Delete reads the raw ref oid when the confirm opens and carries it through
`DialogOutcome::DeleteTag` / `WriteJob::DeleteTag` for the atomic
compare-and-delete.
The sidebar never writes Git state.

Tests: `crates/core/tests/git_tag.rs` covers lightweight/annotated and
multi-line create (including `#` lines), invalid/existing names,
`tag.gpgSign` lightweight refusal, moved-target and re-annotated delete
refusal, `push.followTags` isolation, push to a bare remote, rejected remote
overwrite without force, mirror refusal, credential stripping, fast signing
failure, and cancel tokens.
Workspace tests cover request/menu/confirm text, create and tag-menu
dialog args, commit menu tag entries routing into the tag menu, sidebar
target re-check and single-remote skip, writer
progress/cancel/apply/delete/rejection, tag chip hit-tests on Graph and
Commit Detail rows, socket target parsing, and navigation into Commit
Detail. Sidebar tests cover TAGS row menu targets, all tag menu effects
and routing through the action worker without any Git write.

## 30. Graph filters and signature status (follow-up 12)

**Core filters** (`crates/core/src/git/commit.rs`): `LogQuery` gains
`author: Option<String>`, `paths: Vec<RepoPath>`, `since: Option<String>`,
`until: Option<String>`, and `pickaxe: Option<String>` (no longer `Copy`).
`log_page` builds argv items directly: `--author=<v>` with
`--regexp-ignore-case` and `--fixed-strings` so author text is literal,
`--since=<v>` / `--until=<v>` validated by `validate_filter_date`
(`YYYY-MM-DD` or `N days|weeks|months ago`, at most four digits), `-S<v>`
literal (never `--pickaxe-regex`), and `-- <paths>` last with
`GIT_LITERAL_PATHSPECS=1` from the shared executor. ISO dates expand to
`YYYY-MM-DD 00:00:00` (since) and `YYYY-MM-DD 23:59:59` (until), and
author/`-S` values with newlines are rejected. Any filtered query keeps
`--date-order`, gets a 20 s query timeout (`FILTERED_LOG_TIMEOUT`), and
supports cooperative cancellation via `log_page_with_cancel`;
`CommitPage.simplified` marks path-filtered pages, which use Git's default
history simplification (`--full-history` off) and pass `--parents` so `%P`
carries rewritten parents. Author/date/pickaxe filters drop parents outside
the loaded commit set before lane allocation, even alongside a path filter;
the workspace re-prunes against all loaded commits when a page is appended
so a parent loaded later reconnects (intermediate pages keep raw parents).

**Workspace** (`crates/cli/src/git_workspace/{state,ops,render,mod,input}.rs`):
`GraphFilter` mirrors the query fields on `GraphState`; `ReadJob::GraphPage`
carries it plus a `CancelToken`, and changing it through
`set_graph_filter` cancels an in-flight search, resets paging/selection, and
bumps the generation. `f` (`Intent::Filter`) opens
`DialogJob::GraphFilterPicker` (`Author…`, `Path…`, `Since…`, `Until…`,
`Contains text (-S)…`, `Clear all`); each non-clear choice runs
`DialogJob`'s input step and returns `DialogOutcome::GraphFilter` after
validating dates/paths; the Path input prefills the file selected in the
previous view, falling back to the existing filter. Active filters render
in `GRAPH_FILTER_ROW` as chips with hit-testable `✕` remove links and a
`Clear` link (`graph_filter_action_at`, `GraphFilterAction`). Filtered
pages run on their own reader worker and their token is cancelled when the
view leaves Graph or on `switch_repo`. Filtered loading renders `Searching…`
in the footer with a clickable `Cancel` (reusing `footer_cancel_at` and
cancelling the graph token); cancelling latches `paused` until refresh, a
filter change, or a clickable `Search cancelled · Load more` footer row
(`graph_load_more_at`). Only an explicit Cancel click latches `paused` /
`cancelled`: leaving Graph cancels filtered pages silently (the result is
ignored without latching the generation, so return continues paging or
reloads the first page), and unfiltered pages are not cancelled on hide.
The title appends `· filtered view`, and lanes come
from the filtered parents returned by Git (or the pruned loaded set). The
client-side `/` search is unchanged. Because a dedicated File History view
already exists (and Changes/File Diff expose `History`), no duplicate
"History of this file" file-menu entry was added.

**Signature status**: `signature(ctx, oid)` runs
`git log --no-show-signature -1 --format=%G?%x00%GS%x00%GK%x00%GF%x00%GG
<sha>` with the 5 s query timeout. `%G?` must be exactly one known
character; `SignatureValidity` maps `G/B/U/X/Y/R/E/N`, and any non-zero
exit, timeout, non-empty verifier stderr, empty `%GG` on a `B` code, or `N`
on a commit whose raw object still carries a `gpgsig`/`gpgsig-sha256`
header degrades to `CannotCheck` (unavailable) rather than an error.
Workspace Commit Detail issues a separate `ReadJob::CommitSignature` when
the view opens, caches it by immutable commit oid across generation bumps,
drops queued detail/signature jobs for commits no longer shown, and renders
`signature_summary` on the author line: Good (ok colour, signer),
Bad/Revoked (error), Unknown/Expired/Expired key (warn), Can't check
(muted `signature: unavailable`), and nothing for unsigned commits.

Tests: `crates/core/tests/git_log_filters.rs` covers each filter alone and
combined, literal author/pickaxe/path handling (including regex/glob
characters, spaces, and a leading `-`), date validation, and filtered
paging; `crates/core/tests/git_signature.rs` covers unsigned (`None`),
SSH-signed with allowed signers (`Good`), without allowed signers
(`U`/`E` mapped), and a failing gpg program (`unavailable`, no error).
Workspace tests cover picker dialogs, chip hit-tests/remove/clear, paging
reset and generation bump on filter change, header `filtered view`,
`Searching…`/Cancel, and signature label mapping/rendering on the author
line.
