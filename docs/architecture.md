# Architecture

`rex-explorer` is a workspace explorer and project manager for Rex Terminal.
Rust owns the domain model, SQLite persistence, Git facts, plugin hosting, and
the line-oriented sidebar/viewer renderers. A thin Lua adapter registers Rex
palette actions and manages sidebar panes. Rex owns the surrounding UI
(picker, input prompts, palette, tabs, layouts, and terminal panes).

```text
                         Rex Terminal
                              |
                 Picker · Palette · Panes · Layouts
                              |
                    Lua adapter (lua/rex-explorer)
          rex.action / rex.ui.pick / rex.ui.input
          rex.session / rex.layout / rex.block.call
                              |
                     CLI JSON boundary
                              |
                    Rust CLI (crates/cli)
     subcommands · JSON contract · panel/viewer/status renderers
     Rex CLI bridge (live sessions, pane sizing, actions)
                              |
          +-------------------+-------------------+
          |                                       |
   Core + Storage                         Plugin Runtime
   projects · repositories                JSON-RPC 2.0 stdio host
   config · discovery · git               lifecycle · capability checks
   SQLite migrations                      facts · sections · actions
                              |
                  Official plugins: Git, Tasks
```

## Workspace layout

```text
crates/
 ├─ core             domain types, config, discovery, registry, local Git probes
 ├─ storage          SQLite persistence, append-only migrations, repositories
 ├─ cli              rex-explorer binary, commands, sidebar/viewer/status
 │                   renderers, Rex bridge, history scanner
 │  ├─ src/panel/     panel model, sessions, render, run loop, RexClient
 │  │                 worker, input, menu, native menus, files, git_view,
 │  │                 lifecycle, viewer bridge
 │  └─ src/git_workspace/  floating Git workspace pane: state, render,
 │                    input, layer controls, control socket, open path
 ├─ plugin-api       manifest, capabilities, JSON-RPC protocol types
 ├─ plugin-runtime   plugin discovery/validation, process lifecycle, RPC,
 │                   contribution collection, permission policy
 └─ official-plugins shared plugin server plus Git and Tasks plugins

lua/rex-explorer/    Rex action adapter and sidebar lifecycle (pure Lua 5.1)
lua/tests/           deterministic Lua adapter harness
plugins/             official plugin manifests (Git, Tasks)
examples/plugins/    external plugin manifest example
skill/               embedded agent guide (`rex-explorer skill`)
scripts/             live Rex verification helpers
docs/                current documentation; historical notes under docs/archive
```

## Layer rules

- `core` has no UI and no SQLite dependency; it owns domain types and pure logic.
- `storage` implements the core `ProjectStore` boundary over SQLite. Migrations
  are append-only.
- `cli` is the host binary. Lua calls it and decodes JSON. For live Rex state
  (panel session discovery, pane size, action dispatch, viewer placement) the
  CLI shells out to the installed `rex` CLI; it never opens the Rex socket
  directly.
- The sidebar panel and file viewer are normal Rex terminal panes. They use
  primary-screen, line-oriented rendering with no alt-screen. The panel handles
  mouse and a small documented key set on its own tty (see
  `docs/panel-mouse.md`).
- Panel side effects go through the `RexClient` trait. Production uses
  `SystemRexClient` (the installed `rex` CLI); tests inject fakes. One
  background `ActionWorker` serializes external actions while the render loop
  keeps processing local input; `ActionGate` blocks overlapping jobs and
  enforces the 400 ms completion-based navigation debounce. Failed actions stay
  visible as a five-second footer notice and on stderr.
- Transcript history is scanned off the render loop in a background thread,
  waking the panel through the input channel. `HistoryCache` reuses parsed
  transcript heads by `(path, mtime)`, so periodic scans only read new or
  changed files.
- Plugins are separate processes speaking line-delimited JSON-RPC 2.0 over
  stdio. They return structured data only (facts, sections, actions) and never
  emit terminal escape sequences or access SQLite. A plugin crash or malformed
  output is isolated from the host; interactions are bounded by timeouts,
  message-size limits, and contribution budgets.
- Declared plugin permissions (`filesystem`, `process_execution`, `network`) are
  disclosed and recorded; capability flags are enforced for host-mediated
  calls. Permissions are not an OS sandbox in API v1.
- Stored session rows are snapshots of Rex-side facts (`external_id` = session
  label), not liveness claims; live state is re-read from Rex when needed.
- `plugin-api` and `plugin-runtime` do not depend on `cli`.

## Rendering and data flow

- **Sidebar panel:** `crates/cli/src/panel/` gathers projects, live sessions
  and blocks, agents, history, and plugin sections into a pure `PanelModel`
  (`model.rs`, `sessions.rs`), renders a frame plus hit regions (`render.rs`,
  `files.rs`), and runs the refresh loop (`run.rs`) with event-driven wakeups.
  `git_view.rs` resolves the Tab3 repository header and sections on the
  panel's background Git worker. `rex_client.rs` owns `RexClient`,
  `SystemRexClient`, `ActionWorker`, `ActionGate`, and the action
  job/completion types; `native_menu.rs` runs native Rex
  picker/confirm/input dialogs on a dedicated dialog thread (`menu.rs` holds
  their effects), `rex_do.rs` is the shared bounded `rex do` dialog runner
  used with the Git workspace, and `input.rs`, `lifecycle.rs`, and
  `viewer_bridge.rs` cover hit/selection mapping, tab backfill, and viewer
  placement. Live width comes from Rex's `block size` with an
  environment/pty fallback (`docs/right-sidebar.md`).
- **Git workspace pane:** `crates/cli/src/git_workspace/` is the floating
  layer's interactive pane (`rex-explorer git-workspace`, hidden from help).
  It renders its own primary-screen frame with the shared Git palette
  (truecolor when supported, ANSI-16 fallback) and `ESC[K` per
  row, owns the Changes view (grouped status, line stats, diff preview,
  Stage/Unstage/Discard…/Commit…/Amend…/Open diff actions; Commit… first
  picks New commit or Amend <sha> <subject> when amending is available),
  File Diff view (full
  scroll, same work-tree actions for work-tree pairs; revision pairs are
  read-only, Back), Commit Graph view (paged `--date-order --all` history,
  lane allocator with gap columns, lane cap, refs chips, bottom detail strip,
  Open details/Copy SHA, search dialog with `n` next, local-branch ref chips
  checkout), Commit Detail view (subject/meta/refs/body, changed files with
  first-parent merge note, diff preview, Copy SHA/Open diff/Go to parent/Back,
  plus Compare with HEAD/Compare with working tree, Revert…, Cherry-pick…,
  Checkout…, and Amend… on HEAD), and Compare view (revision-pair file list
  and diff preview for
  `<commit>..HEAD` or `<commit>..working tree`). Navigation uses a Back
  stack capped at 50; selection is kept by oid/selection, not row index.
  Amend (message-only or with staged changes) runs through the GitWriter and
  repository lock as `commit --amend --no-reset-author -F -` with the message
  on stdin and the author kept; the input is prefilled with HEAD's full
  message and detached HEAD warns in the confirm. Amend is hidden for unborn
  or merge HEADs and while an operation is in progress, shown disabled with
  "already pushed — amending would require a force push" when HEAD is
  reachable from a remote-tracking ref or upstream, and re-checks HEAD
  (moving it aborts with "HEAD changed, confirm again"), merge/pushed state,
  and in-progress state under the lock. The notice reports old → new short
  SHA and that the old commit is in the reflog.
   Changes and Commit Graph header actions include Fetch, Pull, Push and
  Fetch all (Tab3's `Fetch · Pull · Push` links route to the pane over the
  control socket). Pull is fast-forward only by default; a diverged branch
  opens a pick dialog for Pull with rebase / Pull with merge (the user's
  `pull.rebase` only pre-selects the first item), and conflicts land in the
  existing Continue/Abort banner. Push without an upstream offers Push and
  set upstream (picking the remote when several exist) and never forces.
  Network jobs run through the `GitWriter` with a 120 s network timeout
  (`TIMEOUT_NETWORK`), show `fetching…`/`pulling…`/`pushing…` in the footer
  with a clickable Cancel that kills the process group, and run
  non-interactively (`GIT_TERMINAL_PROMPT=0`, failing `GIT_ASKPASS`,
  `GCM_INTERACTIVE=never`, `SSH_ASKPASS` removed, `-o BatchMode=yes`
  appended to the user's `GIT_SSH_COMMAND`). Credentials are stripped from
  remote URLs before any stderr, notice, timeout argument or JSON; auth
  failures report a terminal-fetch hint instead of hanging.
  In-progress operations (`REVERT_HEAD`, `CHERRY_PICK_HEAD`, `MERGE_HEAD`,
  `rebase-merge/`, `rebase-apply/` in the worktree's own git dir) render a
  workspace banner with the conflict count and clickable Continue (only with
  no conflicted paths) / danger-confirmed Abort, and a matching marker in the
  Tab3 header. Tab3 BRANCHES local rows route a branch-checkout confirmation
  to the workspace pane (the sidebar never writes).
  It handles mouse drag on the
  title/padding rows and minimize/maximize/close controls through
  `session.resize_layer` / `session.set_layer_state` /
  `session.close_layer` (on a background worker), persists bounds after a
  500 ms quiet period, and listens to one session-scoped `rex events` stream
  instead of polling `session.view`. A per-block Unix control socket (0600)
  in a private per-user runtime directory accepts `navigate`/`refresh` JSON
  lines from the sidebar (64 KiB request cap, 5 s idle close, peer uid check)
  and writes a per-block state file (0600, recording `window_id` and
  `block_id`). `ops.rs` owns the single `GitWriter` thread (per-repository
  `flock` lock), the `GitReader` thread (generation-tagged queries for
  changes, diffs, graph pages and commit detail; stale results dropped),
  `OperationState`, and the bounded (5 min, process-group kill) background
  dialog runner (`rex do --json … explorer_git_confirm` /
  `explorer_git_input` / `explorer_git_pick`). All Git commands run with
  `GIT_LITERAL_PATHSPECS=1`; `GIT_EDITOR=true` keeps revert, cherry-pick and
  their `--continue` from ever opening an editor;
  repository context is refreshed on every generation bump, and work-tree
  views re-run the bounded status query every 5 s while visible and on
  focus-in.
  `git-workspace-open` reuses or creates the layer through
  `session.new_layer`; Tab3's Repository header, CHANGES rows,
  COMMITS/BRANCHES/TAGS click targets, and the Lua `explorer_git_open` action
  all call it. Tab3 also renders compact COMMITS (first 20 of HEAD, 4-lane
  cap, 5-row preview with a tail row into the Commit Graph), BRANCHES (local
  then remote, current bold with nonzero upstream
  ahead/behind), TAGS and display-only STASHES, all stamp-gated with CHANGES.
  Core Git reads and writes
  (`stage`/`unstage`/`discard`/`commit`/`amend`/`revert`/`cherry_pick`/
  `checkout_branch`/`checkout_detached`/`continue_operation`/
  `abort_operation`, `compare_changes`, `sync::{fetch, fetch_all, pull,
  push, remotes, branch_remote, preferred_pull_strategy}`, and
  operation-state detection) come from `crates/core/src/git/`. `RepoStamp`
  includes the operation state files so external in-progress changes wake
  both the pane and the sidebar.
- **File viewer:** `crates/cli/src/viewer.rs` renders a line-numbered,
  syntax-highlighted viewport in a separate pane and accepts wheel scrolling.
  For files that differ from Git `HEAD`, `crates/cli/src/diff.rs` (using
  `similar`) builds a read-only working-tree diff that the same viewer renders
  and toggles against the source.
- **Status pane:** `crates/cli/src/render.rs` renders repositories and plugin
  `EXTENSIONS` sections as plain text with optional ANSI color.
- **CLI JSON contract:** commands accept `--format json` and emit the schema in
  `docs/cli-json.md`. Success is exit 0 plus exactly one JSON document on stdout;
  failure is nonzero exit plus readable stderr; optional values are `null`, never
  omitted. Lua consumes this via `rex.json.decode`.
- **History:** `crates/cli/src/history.rs` scans local Claude Code, Codex,
  omp, Goose, grok, droid, opencode, and cline sessions read-only from their
  transcript files and usage databases; `HistoryCache` caches parsed heads by
  `(path, mtime)` (and source database keys) and the live panel scans in a
  background thread. Clicking a Claude/Codex history row resumes it in a new
  Rex window.
- **Platform:** supported on macOS and Linux. Windows is unsupported because
  the panel/plugin runtime relies on Unix process groups, signals, and
  executable permission bits.

## Development tooling

- Rust workspace uses edition 2024 with `.rustfmt.toml`.
- `Makefile` targets: `pre`, `hooks`, `fmt`, `lint`, `test`, `check`, `build`.
- `prek.toml` runs TOML/YAML/JSON checks, merge-conflict and large-file checks,
  incremental `rustfmt --check` on touched Rust files
  (`scripts/check-rustfmt.sh`), `cargo check`, Lua adapter tests, and `sh -n` on
  shell scripts.
- CI runs changed-file rustfmt, Clippy, workspace tests, Lua tests, shell
  checks, `prek run --all-files`, and RustSec `cargo audit`; third-party
  actions are pinned by commit SHA and Dependabot updates Cargo/GitHub Actions
  dependencies weekly. Rust formatting is enforced incrementally rather than
  reformatting legacy files in one pass.
