# Sidebar — rex-explorer panel

**Status:** shipped; supports right or left placement (`panel_side`).
**Research:** `docs/archive/research/` — `rex-api-compatibility.md`,
`rex-ui-capabilities.md`, `panel-lifecycle.md`, `renderer-evaluation.md`.
Historical probe notes; current behavior is documented below.

## The model

The sidebar is a **Rex-managed tiled split**, not an imitation sidebar:
rex-explorer owns only a shell block running its own CLI in a pane placed on
the configured side of the active window (right by default; left via
`panel_side`). Rex's native left sidebar is never touched.

- **UI surface:** one pane — `com.superlogical.terminal.shell` block, label
  `rex-explorer panel`, running `rex-explorer panel --refresh 5` through the
  login-shell wrapper (same `cli.argv` every other CLI call uses).
- **Every session has one.** Rex has no server-wide UI surface, so the
  sidebar can only exist as a pane inside a session. The default session
  layout places it, so a session opened from a project or made with "New
  Session" starts with the same sidebar pane rather than a bare shell;
  `explorer_panel` toggles that pane's visibility.
  Before this, the layout's right pane was a `status` pane, which is why
  switching sessions showed a different sidebar.
- **The layout is the session's first window**, not a second tab. New
  sessions are created with `initial_windows`, so a project opened from the
  palette lands in one tab (shell + panel) — not a bare-shell tab with the
  layout's window beside it. An *existing* session is still never
  rearranged: there the layout opens in a new tab.
- **It knows its own session.** A layout is built before its session exists,
  so the pane cannot be told its id. It reads `REX_BLOCK` and asks
  `rex whoami --json` which session owns that block; `--session` remains the
  explicit override for palette actions. No `REX_BLOCK` (a piped run) simply
  means no bold current session and no per-session stored selection.
- **Interaction surface:** Rex's command palette for project work, plus
  mouse clicks, wheel, a motion-driven hand pointer, and a small keyboard
  set on the panel's own rows — folding sessions and projects, selecting
  sessions, switching tabs, selecting projects, scrolling the Tab1
  workspace, and the panel shortcuts (`docs/panel-mouse.md`). The pane does
  not use alt-screen or `crossterm`; V3 §16 rule 3 carries a dated,
  user-approved exception for this input surface (extended 2026-12-17 to
  the small key set and pointer motion).
- **Data:** Tab1 is the **Workspace Explorer**: fixed toolbar, scrollable
  `SPACES`/`AGENTS`/`HISTORY`/`PROJECTS`/`USAGE` content, and a one-line
  shortcut footer anchored at the bottom. `SPACES` lists Rex sessions with
  their windows as containers; `AGENTS` lists agent blocks with status
  urgency groups and parent-child helper trees; projects list their nested
  repositories with branch and aggregated modified counts; `USAGE` shows
  today's per-agent tokens and real recorded cost (magpie-enhanced,
  informational, non-clickable).
  **Strict boundary:** Tab1 owns logical workspace state only — it never
  renders a filesystem tree, filenames, previews, file navigation or
  individual modified filenames, and does not enumerate project directories.
  Tab2 (Files) exclusively owns the filesystem explorer. The registry
  (SQLite) is the source of truth for projects and repositories;
  `rex ls --json` and `rex window ls --json` are the source for sessions and
  tabs; the existing status model supplies the selected project's root path,
  repository count and aggregated dirty count. The pane is still a display.

## The toggle lifecycle (`lua/rex-explorer/panel.lua`)

One action, `explorer_panel` ("Projects: Toggle Panel"), re-discovers the
session's blocks on every invocation via `session.list_blocks` (session-wide,
detached blocks included). It first looks for the panel placed in the active
window, then for a detached panel remembered as hidden in that window, then
falls back to any detached or other-window panel. The default layout already
places a panel in a new session, so in practice the first toggle **hides** it;
the create branch serves sessions made before layouts carried one.

| State found | Action | Result |
|---|---|---|
| Panel placed in the active window | `session.detach_block` after writing a hidden-window marker | hidden — **the process keeps running** (verified), so nothing is lost |
| Panel remembered hidden in this window | `session.move_block` beside the anchor | shown here, same block restored |
| Panel detached or in another window | `session.move_block` beside the anchor | shown here, relocated not recreated |
| No panel block | `session.new_split` beside the active window's focused block (`side=after`, `focus=false`) + `resize_pane` | created on the right |

The discovery key and the layout's label are the same string,
`rex-explorer panel` (`panel.LABEL` == `layout.PANEL_LABEL`), so the toggle
finds a layout-placed panel and never creates a second one.

The block list stays authoritative — no placement or block id is cached for
discovery (`rex.on` works only in `rex do` scripts, and a cached block id is
a staleness liability). The one persisted piece is a tiny hidden-window
marker (`panel-hidden-<session>/<window>` in the CLI data dir) pairing the
window with its deliberately detached block. `M.hide` writes it before
detaching (and removes it if the detach fails), `M.show` clears it, and
`--ensure-tabs` reads it so an intentionally hidden sidebar is not mistaken
for a new tab that needs one. Closing a window or the pane itself leaves a
stale marker that is ignored once the block is gone or placed.

### Width: sized like a sidebar, not like a split

The panel takes a fixed share of the window (`panel_ratio`, default 0.28 —
about 39 columns on the 145-column window this project was tuned on). The
default layout places it at the same share (`layout.default` uses
`1 - panel_ratio` as the split ratio), so a session opened from a project and
a session toggled by hand agree on width.

Placement passes the *before* (anchor) pane's share: `new_split{ratio=0.72}`
settles at before 0.72 / after 0.28, and `move_block{ratio=0.5}` at half each.
The toggle follows placement with an explicit `session.resize_pane` through
`rex-explorer panel --fit-block …`, because resize called directly from config
Lua is refused and the layout settles asynchronously. `--fit-block` shells out
to the `rex` CLI (resolved via `REX_EXPLORER_REX_BIN`, then `PATH`, then the
app-bundle path) and waits briefly before resizing.

The renderer reads the **true rendered width** from its own Rex block every
frame with `rex --autostart=false block call -b <block> size` and renders a
rule at `columns - 1` (clamped to 1–240), so narrow panes never wrap the last
column and layout changes do not leave a black band. When Rex cannot be asked
(pipe/plain run), it falls back to `REX_EXPLORER_COLUMNS`, then `stty size` of
the pane's own tty, then `DIVIDER_WIDTH` (with `RULE_WIDTH_CAP`). The
home-anchored redraw means a wrong width report can never stack frames.

## Renderer rules (`crates/cli/src/panel/`)

- Line-oriented text, primary screen, no alt-screen, Ctrl-C is plain
  SIGINT.
- Every redraw after the first is **home-anchored** (`ESC[H` + per-line
  `ESC[K` + `ESC[J`): cursor at the screen top, print the frame, clear the
  residue. No line-count accounting survives between frames, so a wrong or
  stale width report can never stack frames — the redraw is correct for any
  real width, including wrapped lines. (The previous cursor-up rewrite
  stacked frames whenever the pane's reported width disagreed with its real
  rendering width, which the API-split panes do.)
- Colors opt-in (`--color=auto|always|never`); the rule clamps to the
  reported width, capped at 48 columns (`RULE_WIDTH_CAP`) because API-split
  panes can report stale winsize values.
- **Synchronized output:** every tty frame of the panel, viewer and status
  loop is bracketed in DEC private mode 2026 (`ESC[?2026h` … `ESC[?2026l`)
  when the terminal is Rex (`TERM_PROGRAM=rex` / a `rex` TERM), so a
  home-anchored redraw is presented atomically rather than line by line.
  `REX_EXPLORER_SYNC_OUTPUT=0|1` overrides detection for other terminals or
  to turn it off; piped output never carries escape sequences. The panel
  still never enters alt-screen.
- **Kitty image retransmission:** window logos and toolbar icons are uploaded
  on the first frame, again whenever the pane’s `(rows, cols)` changes, and
  every 6 painted frames as a catch-all (about 30 s when idle at the default
  5 s refresh; the period scales with `--refresh` and is shorter when events
  wake the panel). Retransmissions reuse the same image ids, so the
  placeholder cells keep working.
- Selected project: `--project <id-or-name>` wins; else the selection the
  `explorer_panel_select` action stored for this session; else the most
  recently opened project (recency); else the first listed.
- **Tab1 three-region layout:** the toolbar (plus its one-row spacer) is
  fixed at the top; `SPACES`, `AGENTS`, `HISTORY`, `PROJECTS` and `USAGE`
  share one scrollable middle viewport clipped to the pane height; a one-line shortcut
  footer is anchored at the bottom and never scrolls. Pane height comes from
  `terminal_size()` each frame, so no row count is hardcoded. The frame is
  painted without a trailing newline on a full-height pane so home-anchored
  redraws never scroll the terminal. Long names are middle/end ellipsized to
  the rule width; row clicks are derived from the same render, shifted with
  the viewport, and never target clipped rows or the fixed footer.
- Native-sidebar layout, terminal budget: disclosure markers (`▾`/`▸`/`·`),
  dim group headers, bold for the current/selected item, dim right-aligned
  badges that are dropped rather than wrapped. Rex exposes no UI block flavor
  (`block_creator.list` on api_revision 24 lists only fs, onboarding,
  terminal.shell and tunnel), so a pane cannot render Rex widgets; this is
  the closest a terminal gets, not a copy of the native chrome.

## The Workspace Explorer (Tab1)

Tab1 is a compact logical workspace view built from the existing panel model
and renderer (`PanelModel` + `render_panel_frame_with`); it adds no backend
API and no duplicate Git calculation.

```
Workspace Explorer (Tab1)
├── Toolbar (fixed)
├── Scrollable Workspace Content
│   ├── SPACES
│   │   └── Session → Window (container only)
│   ├── AGENTS
│   │   └── Agent block → helper sub-agent tree
│   ├── HISTORY
│   │   └── Recent local Claude Code / Codex transcripts
│   ├── PROJECTS
│   │   └── Project → Repository → Branch / Modified
│   └── USAGE
│       └── Today's per-agent tokens + recorded cost (informational)
└── Shortcut hint (fixed bottom)
```

- **Spaces:** every live Rex session in server order with its disclosure
  marker, label, bold current-session state and right-aligned `←`. Nested
  window rows carry only the program logo, a custom window label renamed in
  Rex (otherwise the focused terminal's title, fallback `Window <id>`) and the
  active `●`/`○` marker — no status badges or urgency grouping. The logo comes
  from the window's focused block:
  Program Status app id first, foreground process second; Rex Kitty graphics
  uses the bundled native PNG placeholders, otherwise the verified brand
  glyphs (`✻` Claude Code, `π` omp/Pi, the Copilot codicon) or cyan terminal
  ``. Folding hides a session's windows; the marker toggles the fold and
  the rest of the row selects the session. A window row switches to that
  session and window.
- **Agents:** one row per non-chrome terminal block that reports a Program
  Status state or is recognised as a coding agent by its logo (plain shells
  are excluded). A window split into several agent panes therefore yields
  several rows; old snapshots with no block records fall back to each tab's
  focused-block fields. Rows show the agent logo, title, suppressed-duplicate
  agent label, approximate first-seen age and the five-state badge; they sort
  into the existing urgency groups (`NEEDS YOU`, `FAILED`, `DONE, NOT READ
  YET`, `WORKING`, `IDLE`, headings hidden below 30 columns). Parent links
  come from Rex's explicit `parent_block_id` when present, otherwise the
  panel infers them from the same signals `rex-extensions/sshtab` uses: a
  new block split from a pane is linked to the sibling block in the tiled
  layout (block ids are time-sortable, so older siblings are the source), and
  a new single-pane window is linked to the previous active window's focused
  block. The per-session leader preserves inferred links and focus state in
  its snapshot across polls. Children render one tree level below their
  parent with `├ `/`└ `/`│ ` connectors; a parent badge rolls up the most
  urgent state in its subtree, a blocked descendant forces the tree open,
  and the parent's fold marker (`▾`/`▸`) hides helpers and shows their count
  (`+N`). Clicking an agent row switches to its session/window and focuses
  that specific block.
- **Per-block collection:**   `rex window ls --json` supplies every placed
  block in a window (flat labels and layout-tree fallback, plus optional
  `parent_block_id`); each non-chrome block's title, Program Status, process
  and working directory are queried best-effort (the cwd only for
  history-backed agents), and the per-session leader preserves
  each block's `first_seen` and parent link across polls. The leader also
  reads the tiled split tree and active/focused window state from the same
  listing to infer parent links when Rex has no provenance; direct
  `panel --snapshot` runs still infer split links from the layout.
  `rex-explorer panel` and the file viewer blocks are skipped.
- **Projects:** every registered project in existing favorites/recency
  order. Each row has a disclosure marker, a frex folder icon (closed/open),
  the project name, `(unavailable)` when applicable and its aggregated
  modified count in amber. A project's repositories are shown when it is
  open (the selected project is open by default; the disclosure marker
  toggles a memory-only per-project map). Repository rows are indented under
  their project and show the git icon, repository name, branch in muted cyan
  when available and a right-aligned amber `N modified` count when known and
  non-zero. Unavailable branch/dirty fields are omitted — never rendered as
  clean or zero. Clicking a project row selects the project and opens or
  switches to its Rex session (`explorer_open`, creating the session with the
  configured layout when none is live); clicking a repository row selects the
  parent project and opens or reuses that repository's tab in the project's
  session (`explorer_open_repo`). No files or individual modified files are
  ever listed here.
- **No bottom project context:** the old Selected Project Context block
  duplicated the project name/modified count already shown in `PROJECTS` and
  the path already shown in Tab2, so it was removed. The selected project
  still drives the panel's default project and the file tree's fallback root
  internally; it gets no separate bottom block. Only the shortening shortcut
  hint remains at the bottom.
- **Empty states:** `SPACES` with an empty live list shows
  `No active sessions` plus a clickable `+ New session` row (runs the
  existing `explorer_session_new` action); `AGENTS` with no agent blocks
  shows `No agents`; `PROJECTS` with no rows shows `No registered projects`;
  `USAGE` is hidden entirely when there are no today sessions and no agent
  rows. Unreadable session/tab/git data degrades without inventing rows or
  zero counts.
- **Scrolling:** mouse wheel notches move the middle workspace viewport three
  rows per notch (clamped to `frame.max_scroll`); the toolbar and footer
  stay fixed. While the content overflows, the fixed toolbar shows a
  dim right-aligned `↑N ↓M` hint for rows hidden above/below (omitted when
  the pane is too narrow for it beside the icons); it is display-only and
  never moves a toolbar hit span. Fold/project expansion and selection
  survive scrolling. In Tab2 the wheel (three rows per notch) and
  PageUp/PageDown scroll the file tree or inline file body inside the pane:
  the toolbar, path header and a shown file's `◂ back` row stay fixed while
  the rows scroll.
- **Tab boundary:** Tab1 ignores `model.files` and renders only spaces,
  agents, history and projects. Tab2 shares the same panel process, toolbar
  and state, but renders only the file explorer and its viewer; Tab3 renders
  only the Git repository header and its sections.
- **Pointer, keyboard and loading:** `MouseMode` enables `1003` motion plus
  `1000` button events and SGR `1006`. Motion is used only to write Rex's
  pointer-shape OSC (`ESC ]22;pointer ST` over clickable rows, `default`
  elsewhere, reset on exit); there is still no hover background, tooltip, or
  filled selection box. The focused panel also accepts a small key set:
  Up/Down or `k`/`j` move a quiet `›` selection marker (Enter opens it),
  `1`-`9` jump to the numbered visible row, PageUp/PageDown scroll the
  workspace, `n` starts a new session, `t`/`f` switch Terminal/Files views,
  `r` refreshes, `s` opens/closes the full keyboard-help screen, `m` opens
  the native Rex picker for the selected project/repository/worktree row, and
  Esc clears the selection before a second Esc moves focus back to the panel
  window's terminal block. A dim shortcut-hint line at the bottom shortens
  with the pane width. After a session/window jump, focus moves to that
  window's terminal block (not the panel) when one can be identified. Section
  model building remains synchronous, but external Rex operations run on one
  background `ActionWorker` through the `RexClient` trait, so clicks and
  repaints stay responsive. `ActionGate` serializes actions and keeps the
  400 ms navigation debounce measured from completion. Failed actions leave
  the frame intact and show a five-second error notice in place of the
  shortcut footer (and write the error to stderr). There is still no spinner or
  loading placeholder.
- **Event-driven wakeups:** only the per-session leader panel follows
  `rex events --all --json`; the panel lists every live session, and `rex
  events --help` says `--session` follows one session and its blocks while
  `--all` follows every server event, so a session-scoped watcher would miss
  title/status/layout changes in other sessions. Relevant changes
  (session/window/tab/layout/focus, title, Program Status, process, cwd,
  create/close/remove events) wake the leader, coalesced to at most one wake
  per 120 ms. The nested `session_event`/`block_event` envelope is unwrapped
  before matching; client join/leave noise from the panel's own `rex` CLI
  calls and pure output/scrollback/stream events are ignored so redraws
  neither churn nor feed back into a loop. The leader polls Rex and writes
  the session snapshot before the frame that handles the wake. Followers run
  no watcher: their wait loop polls the leader lock and snapshot generation
  every 250 ms, wakes on a generation change, and reads the snapshot the
  leader already wrote. If the leader exits, a follower takes over the lock,
  polls Rex, writes the snapshot, and starts its own watcher. The `--refresh`
  tick remains the fallback when Rex is unavailable or the stream ends; piped
  runs and panels without a session id never spawn a watcher.
  Live-verified (2026-12-19): `scripts/verify-event-refresh.sh` started two
  panels in one session with `--refresh 5` and a probe window appeared in
  both SPACES lists in 0.864 s.
- **One session poller per Rex session (leader/follower cache).** A live tty
  panel runs under the same session lock pattern as the backfill: one panel
  per session takes `$TMPDIR/rex-explorer-<uid>/panel-leader-<session>.lock`
  and is the only one that calls `rex ls`/`rex window ls` for the session.
  It writes the full `Vec<PanelSession>` (including a `None` "Rex could not
  be asked" state) atomically to
  `<data_dir>/panel-sessions-cache-<session>.json` on every poll, then writes
  a monotonic generation to
  `<data_dir>/panel-sessions-cache-<session>.stamp`. Other panels in that
  session read the snapshot; their wait loop polls the stamp and the leader
  lock every 250 ms, wakes when the generation changes, and takes over if the
  leader exits. Generation comparison replaces mtime comparison, so a rewrite
  within the same filesystem timestamp tick is still noticed. A missing or
  corrupt snapshot falls back to one direct query rather than claiming zero
  sessions. The leader also preserves each tab's `first_seen` timestamp
  across polls so row ages do not reset; new tabs start at the current time.
  This mirrors rex-agent's one-list-asks-Rex design and the leader owns the
  single events watcher for the session.
- **Wake paths and latency:** an event wakes the leader directly (120 ms
  coalescing), the leader polls Rex and writes the snapshot (about 0.25 s per
  frame with three sessions), and followers notice the new generation on
  their 250 ms poll and read the snapshot. The background history scanner
  fingerprints transcript files every 2 s and forces a full scan every 60 s
  as a fallback for coarse mtimes. The `--refresh` tick remains the final
  fallback; live measurement of the two-panel script above was 0.864 s end
  to end against a 5 s refresh.
- **Agent-facing snapshot and skill:** `rex-explorer panel --snapshot`
  prints the panel's live data as JSON (`version`, `generated_at`,
  `session_id`, `sessions` with raw Program Status strings, block records
  and `first_seen`, `agents` flattened from the blocks with
  `block_id`/`parent_block_id`, `projects`, `selected_project`, `selected`,
  `history`); `rex-explorer
  history` lists recent local agent transcripts; `rex-explorer
  skill` prints the embedded `skill/SKILL.md` guide for agents.

## The HISTORY block

Below `SPACES`/`AGENTS`, when local agent transcripts exist (Claude Code,
Codex, omp, Goose, grok, droid, opencode, cline), Tab1 adds a dim
`HISTORY <n>` heading with a five-row
transcript preview that keeps at least one row for each agent with
transcripts (agent logo, cleaned first-prompt/custom title, agent name,
approximate age, and a ` · <model>` chip when a model is known — the
agent's own recorded model (Claude Code assistant transcripts, Codex
`turn_context`, the omp `session_rollup.models` list's newest entry
(and, while a session is still running — omp writes the rollup only
when a session ends — the model from the live transcript's
`model_change` head event, stripped of its `magpie/` routing alias),
OpenCode/Cline `model` columns, Goose `model_config_json`, or the Grok
session summary), or the one the magpie gateway
(`~/.config/magpie/usage.jsonl`) recorded as served, which wins when
present, drawn with the
same Kitty image / glyph fallback as the agent rows). Clicking
a history row resumes that transcript in a new Rex
window of the current session (`claude --resume <id>` or `codex resume <id>`)
through `rex run`, starting in its recorded working directory when that
directory still exists; the panel then uses the returned window/block ids to
switch the Rex app to that window (`session.select`) and focus the new
terminal block, so the click jumps to the resumed agent. When the feed
carries more rows than the preview shows, a dim `+N more` row follows
them; clicking it expands the preview to every row the feed carries and
becomes `◂ show fewer`, which folds back to the five-row summary. The
toggle is memory-only, like the session and agent folds. Searching
history sessions is not implemented.
`rex-explorer history [--limit N] [--format json]` exposes the same list, and
`panel --snapshot` includes it as `history`. Live panels scan history in a
background thread off the render loop and reuse `HistoryCache` entries keyed
by `(path, mtime)`, so periodic rescans only parse new or updated transcripts;
one-shot `panel --snapshot` still performs a direct scan.

## The USAGE block

At the bottom of Tab1, after `PROJECTS`, a dim `USAGE <n>` heading (where
`<n>` is the number of active agent rows) introduces today's usage table. A
dim, non-clickable `  today · N agents · X tok` line summarizes all of
today's sessions across the sources, plus ` · $Y` when a cost-bearing source
contributed; when magpie recorded credits today, their total replaces the
native-only cost sum. Below it, one informational row per active agent shows
the agent logo and label and a right-aligned `X tok · $Y` meta string (only
tokens when cost is zero, only cost when tokens are zero). Tokens are today's
source-recorded totals per agent; costs use that agent's positive magpie
credits for today when present (replacing native cost), otherwise the native
recorded cost. Long names and metas shrink or drop the meta rather than wrap.
The block has no click targets and is hidden entirely when there are no today
sessions and no agent rows.

## The SPACES and AGENTS blocks

`SPACES` shows Rex sessions as containers; `AGENTS` shows the agents running
inside them:

```
SPACES                                               2
  · switch-target

  ▾ projects-right-sidebar                             ←
  ├─ <logo>  fix parser ●
  ╰─ <logo>  Window 2551360b ○

AGENTS                                               2
NEEDS YOU
    ✻  fix parser                 Claude Code ▲ needs you
    ✻  Window 2551360b                         ○ idle
```

Reading the marks:

| Mark | Means |
|---|---|
| `▾` / `▸` | the session's tabs are shown / folded away |
| `·` | the session has no tabs, so there is nothing to fold |
| `├─` / `╰─` | dim tree branches hanging tabs off their session, same quiet connectors as the AGENTS tree |
| native logo / `✻` / `π` / `` | left program logo: Kitty-rendered native PNG for all supported agents, otherwise verified brand glyphs (Claude Code, omp, Pi, GitHub Copilot) or cyan terminal fallback |
| `●` (green) / `○` (dim) | that tab is / is not the session's active window, shown after the title |
| `▲ needs you` / `✖ failed` / `✔ done` / `● working` / `○ idle` | right-aligned Program Status badge; tabs sort by urgency within the session |
| `NEEDS YOU` / `FAILED` / `DONE, NOT READ YET` / `WORKING` / `IDLE` | dim session-group headings; sessions group by their most urgent tab and sort most urgent first (headings hidden below 30 columns) |
| `←` | right-aligned cyan arrow marking the panel's own session row |
| `Codex 2m` | optional right-aligned agent label and approximate first-seen age on a tab row; dropped in stages when the pane is narrow, and the agent label is omitted when the title already names it |

A live agent row may be followed by a dim, non-clickable sub-row indented one
tree level deeper, showing `<model> · <cost>` from the newest HISTORY-feed
session for the same agent and working directory; it is omitted when the pane
has no resolved working directory, no matching session, or neither value.

Sessions in the same group are separated by one blank row, and groups by a
blank row plus their heading, so each session reads as its own block. A
session's disclosure marker folds/unfolds its tabs; the
rest of the session row selects the session; a tab's row switches to it (see
**Clicks** below). A session label is bold when it is the panel's own session,
and an active tab's label is bold with a green `●` after the title. Every
window row shows the focused terminal's title (`block call ... title`,
replacing the fallback `Window <id>` label when a program has set one; a
custom Rex window label takes precedence over that title) and
keeps its program logo (the Kitty image of the native asset — or, without
Kitty graphics, the verified brand mark `✻` Claude Code, `π` omp/Pi, the
Copilot codicon, else cyan ``) at the left. When the focused block publishes
a built-in Program Status state, it is printed as a right-aligned
mark + label badge with the five-state colours described above; tabs are
ordered by urgency inside the session. The old constant pane count is gone,
and a window with no status record shows no badge.

The section headers `SESSIONS` and `PROJECTS` are dim so the rows carry the
weight, and every badge (program status, `session: <label>`, `<n> modified`)
ends flush at the pane's right edge. When a row and its badge would collide,
the badge is dropped rather than allowed to wrap — a wrapped line moves every
row below it and breaks the click mapping (see `docs/panel-mouse.md`).

Rex calls a tab a window and a pane a block; the panel uses the person-facing
words so the terms match what the app shows.

- **Source:** `rex ls --json --autostart=false`, spawned from the panel
  process. `--autostart=false` matters: without it a piped `panel` run
  outside Rex would start a server just to ask. No new Rex dependency — the
  panel already shells out to the `rex` CLI for `--fit-block`.
- **Best effort by construction.** The session list is context, never the
  subject, so a failure (no binary, no server, a failed call) drops the
  block instead of failing the frame. An unreadable list (`None`) and an
  empty server (`Some(vec![])`) render differently on purpose: the first
  says nothing, the second says `No active sessions`. Reporting "no sessions"
  for a list that was never read would be a lie the pane cannot retract.
- **The bold session label is the panel's own session**, not a guess at
  what the window shows: `session.list` returns only ids and labels, with no
  active flag. The adapter passes the session it was given, so a panel
  detached into another window keeps marking the session it lives in.
- **Tabs.** Nested under each session, one `rex window ls --json -s
  <session>` per session: the CLI refuses to run without one session, so
  there is no batch form. At the measured ~20 ms per call this is the same
  order as the per-repository `git` calls the frame already makes; a frame
  costs ~0.25 s with three sessions, against a 5 s refresh. A session whose
  tab listing fails keeps its own row and loses only the nested rows — the
  two are separate best-effort reads by design.
- **`●` is that session's `active_window_id`.** It is per session, so
  exactly one tab per session carries it, and it says nothing about which
  session the app is showing. It sits after the window title; an unset
  terminal title falls back to the window label (`window ls`).
- **Live.** The list is re-read on every refresh tick and on event wakes, so
  a session opened or killed anywhere appears or disappears within one frame
  — no restart, no lost scrollback. Verified live: a probe session killed in
  another terminal vanished from the pane on the next tick.
- **Clicks.** A click on a session's disclosure marker folds or unfolds its
  windows, the rest of the row selects the session, and a window row brings
  that session (and window) to the front. In `PROJECTS`, the project marker
  expands/collapses repositories, the rest of the project row selects the
  project and opens or switches to its session, and a repository row selects
  the parent project and opens or reuses its tab. Right-clicking a project or
  repository row opens a native Rex picker (centered in the Rex window, not
  at the clicked row) for Open, Open in Files View, Add/Remove Favorites,
  Rename…, and Remove Registration… (with a danger confirmation; only the
  registration is removed and files on disk are not deleted). The same picker
  opens for the keyboard-selected row with `m`. The dialog runs on a dedicated
  panel dialog thread through `rex do`, so it never blocks the `ActionWorker`;
  a second menu request while one is open shows a footer notice. If the
  running Rex adapter is old and lacks the action, the footer says to reload
  Rex config (`rex config reload`) instead of failing silently. Session,
  window, agent, history, and project row activations are debounced 400 ms
  after completion so a rapid double-click cannot switch or resume multiple
  times. Rex actions run off the render loop; failures keep the frame and show
  a five-second notice in place of the shortcut footer. History scanning also
  runs in the background with an mtime-keyed per-file cache. The mouse wheel scrolls the active scrolling view — Tab1's middle content,
  Tab2's file tree, Tab3's repository sections — three rows per notch. The
  panel also takes pointer motion (hand cursor only) and the small key set
  documented in `docs/panel-mouse.md` (selection with arrows/`j`/`k` + Enter,
  `1`-`9`, PageUp/PageDown, `n`/`t`/`f`/`r`, `m`, Esc, plus plugin action keys
  in Tab4); there is no drag.
  (The content-area viewer is a separate pane and handles wheel to scroll
  its file.) The design and verification are in `docs/panel-mouse.md`.

## One panel per tab (`--ensure-tabs`)

Rex's own **New Tab** (`client.tab.new`) makes a bare shell window; rex-explorer
is not involved, and no server event reports a tab being created, so a new tab
started without a sidebar. Two facts shaped the fix:

- `window_created` is delivered to a Lua `rex.on` handler, but with only
  `session_id` — no `window_id`, no payload. A listener would have to
  re-read `session.view` and diff, and the listener has to be a long-running
  `rex do` process, which is a fragile thing to require.
- A panel is a whole process, not a pane a running one can clone. Moving the
  existing block with `session.move_block` leaves the old tab bare.

So the **panel fills in the other tabs itself**. With `--ensure-tabs` (set by
`setup({ panel_tabs = true })`), each refresh tick compares the session's
windows against the block labels and, for every tab with no
`rex-explorer panel` block, runs `rex split` with a new `rex-explorer panel`
child. That tab gets its own panel process, exactly like the first one.

Guards, because a panel that spawns panes is a panel that can run away:

- **Only a placed panel backfills.** A detached panel does nothing — it is
  waiting to be moved back, not to spawn siblings.
- **A tab counts as covered by a block label or a hidden-window marker**,
  not by a process: once the new pane exists, later ticks see the label and
  leave it alone; a deliberately hidden panel has a marker naming its window,
  and that tab is skipped until the panel is shown again. Live-verified: a
  new tab gained one panel within one tick and still had exactly one after
  ten more; toggling hide in one tab left it hidden across coordinator ticks,
  and toggling again restored the same block at 0.72/0.28 with one panel and
  one process per window.
- **A detached panel with no marker stops that tick's backfill.** Its original
  window is unknowable from Rex's block list, so creating a panel anywhere
  could duplicate one; the coordinator waits for a marked hide or a show.
- **Off by default.** One panel per session stays the ordinary case; the
  toggle's own panel is created without the flag unless the option is set.
- **One coordinator.** `start_panel_in` starts the backfilled panels *without*
  `--ensure-tabs`, so exactly one process per session does the filling: the
  panel the layout or the toggle created. Adding the flag to every child
  would put several backfillers in one session.
- **One backfill at a time, across processes.** The coordinator's work runs
  under a pid lock at `$TMPDIR/rex-explorer-<uid>/<session>.lock`
  (`crates/cli/src/lock.rs`): the pid is written to a unique file and
  `link()`ed into place, so the file is published complete and a second
  holder gets `EEXIST` instead of a half-written one. A lock whose pid is
  gone (or whose file holds no pid) is taken over. Without it, two panels
  ticking at the same instant both read "this tab has no panel" and both
  split one in — which panel ticks first is not something a panel can know,
  and a table in the Lua config cannot help, since those are separate
  processes (the same race rex-info's D12 documents). A panel that loses the
  lock skips that tick; the winner's split is visible to its next read. The
  lock directory is created `0700` and refused when another user could open
  it or owns it.

The checks are cheap (one `rex window ls` plus one `session.list_blocks` per
tick) and best-effort: a failed read means no backfill on that tick, never a
failed frame.

## Checking a setup (`rex-explorer doctor`)

The failure this exists for: `panel_tabs = true` was documented but never
added to `init.lua`, and the panel processes already running predated the
option — so new tabs silently got no sidebar, with nothing reporting an
error. `rex-explorer doctor` checks the facts that explain that state:

| Check | What it does |
| --- | --- |
| `actions` | `rex config check --json` — asks Rex which actions it actually defined, rather than text-matching `init.lua` (the module may be reached through `pcall`, a helper, or any other loading style). Lists the missing ones. |
| `panels` | `ps` — the running `rex-explorer panel` processes, matched on argv (the binary must be `rex-explorer` and `panel` the word after it, so a shell that merely mentions them is not counted). Fails when `panel_tabs` is on and *no* panel carries `--ensure-tabs`; warns when panels carry it but the config does not. |
| `binary` | the running binary exists. |
| `command` | the `command = …` the config records resolves — and, when it names a version directory (`…/rex-explorer/vX.Y.Z/bin/rex-explorer`), that the directory is the one the running binary fronts. Alive but behind is a warning, not a failure: an upgrade keeps old version directories for rollback, and a config naming one keeps spawning the old release until it is rewired. |
| `stale-panels` | asks Rex (`block ls`, `terminal.process`) about every block labelled exactly `rex-explorer panel`. A live child whose executable path no longer resolves, or a dead child (non-null `last_exit`) with no resolving resume record, is stale. Rex does not expose a dead pane's recorded spawn command (`block inspect` and `session.view` carry metadata only), so a dead pane without an OSC 7577 resume record is reported with the path `unknown (pane has no live child)`. |
| `lock` | the tab backfill's lock directory is private and usable. |

Exits `1` on a failure, `0` otherwise (`--json` for a script). A panel runs
the command it was created with, so after adding `panel_tabs = true` the
existing panels must be closed and opened again — `doctor` says exactly that,
naming their pids. After an upgrade, `rex-explorer upgrade` hands the
post-relink steps to the freshly installed binary by exec'ing it with the
hidden `upgrade --post-install <from>`: that binary rewires a config that
names the old version directory directly (backing `init.lua` up first),
reloads the Rex config, kills only the panel processes the relink just
orphaned (a dev-build or copied panel is left running, and a session whose
block list cannot be read is skipped whole), and recreates each affected
session's panel through `rex do explorer_panel` — so the running panels
land on the new binary with no manual toggle. Running the post-install in
the *new* binary is the point: the rewire and respawn logic is the new
release's, so a first crossing exercises the features the release adds
instead of the old binary's versions of them (the failures that motivated
this). When Rex is unreachable the panels are left running and the output
names the manual fallback instead.

`rex-explorer doctor --fix` closes every stale `rex-explorer panel` block and
reports the after-state; it does not recreate panels (the next `explorer_panel`
does), and every other check stays report-only. With nothing stale it prints
`nothing to fix`.


## Clicks in the pane

The panel's first line is a **toolbar** — one Font Awesome solid icon per
action (the same glyph family throughout: `\u{f120}` terminal, `\u{f07b}`
folder, `\u{e702}` git, `\u{f067}` plus, `\u{f0c9}` menu, `\u{f021}` refresh), clicked in
place. It borrows the native sidebar toolbar's proportions in terminal cells:
one leading margin column, a 3-column button slot per action (` space + glyph
+ space`), a 1-column gap between slots (4-column ≈32 pt center pitch), and a
blank spacer row below (the header occupies two terminal rows, about the
native top-button height). All toolbar icons use the terminal foreground like
the window logos in `SPACES`/`HISTORY`: the selected view is bold
(`1;39`), the other view and utility actions (plus, menu, refresh) are dim
(`2;39`). In Rex, the icons render from bundled 2x1 PNGs via Kitty graphics
placeholders, matching the native logo size; dark appearances upload the
original white PNGs, light appearances upload recoloured copies tinted for
the background, and theme changes retransmit them immediately. Terminals
without Kitty graphics fall back to 1-cell glyphs in the same 3-column slots.
The padding columns stay uncoloured — there is no reversed or filled box
around the selected icon (it read as a hover highlight). The glyphs are
still terminal symbols when Kitty is unavailable, not SF Symbols — Rex's
native chrome cannot be changed from a pane — so this is a cell-grid
approximation of its size and spacing, not a pixel match. Every other click target is a whole row, and the
file tree's rows are the one exception (see below).

| Icon | Click does |
|---|---|
| `\u{f120}` terminal | Show **Workspace Explorer (Tab1)** — sessions, agents, history and projects — and put the terminal back in the content area (closing the viewer pane if it was open). **The default view.** |
| `\u{f07b}` folder | Show **Files Explorer (Tab2)**: the file tree of the terminal's current working directory (the focused terminal's cwd, like frex's tree; falls back to the selected project's root, then the panel process's cwd). A file left open is dropped, so the icon always lands on the tree |
| `\u{e702}` git | Show **Git (Tab3)**: the Repository header for the focused terminal's repository. Clicking the header opens or reuses the floating Git workspace in the Changes view |
| `\u{f12e}` puzzle | Show **Plugins (Tab4)**: enabled API v2 plugin views. Only present when at least one enabled plugin declares a view (glyph fallback; no Kitty asset) |
| `\u{f067}` plus | Create a new session with the layout (`explorer_session_new`) |
| `\u{f0c9}` menu | Hide the panel (`explorer_panel`; the block detaches and the process keeps running) |
| `\u{f021}` refresh | Redraw now, without waiting for the next tick |
| A session row's `▾`/`▸` marker | Fold or unfold that session's windows |
| The rest of a session row | Select that session through the Rex app |
| A window row | Bring that session and window to the front |
| A project's disclosure marker | Expand or collapse that project's repository rows |
| The rest of a project row | Select that project and open or switch to its Rex session (`explorer_open`) |
| A repository row | Select the parent project and open or reuse its tab in that session (`explorer_open_repo`) |
| A tree row (files view) | A directory expands/collapses (closed/open folder icon); a file opens its content in a viewer pane in the content area (above the terminal, like frex). Right-clicking the row (or pressing `m` on the selected row) opens a native menu: Open, Add to .gitignore…, Add to local exclude…, Copy path |
| The shown file's `◂ back` row | Fallback only (no Rex): return from the inline file view to the tree |

### The views

The content area has four views (Tab4 appears only with plugin views), and the
first three icons plus the conditional plugin icon pick between them.
The current view's icon is bold foreground while the other view and utility
icons are dim, matching the logos used in `SPACES`/`HISTORY`; the 3-column
slot's padding stays uncoloured (no filled/reversed hover box).

- **Workspace Explorer (Tab1, default):** the toolbar shows the terminal
  glyph as its existing action semantics (`ViewTerminal`), but the view is
  now the Workspace Explorer: sessions, agents, history, projects and nested
  repositories (see **The Workspace Explorer (Tab1)** above). It contains no
  file tree, filenames or previews.
- **Plugins (Tab4):** enabled API v2 plugin views. When several views are
  declared a selector row switches between them; otherwise the first view
  shows directly. The content area renders the view title, its toolbar actions
  compactly (`{key} {label}` when the action declares a key, the label alone
  otherwise), an optional `stale · <reason>` line, and each
  group's rows (title, colored `[badge]` chips, dim subtitle). Hit targets are
  `PluginView`, `PluginToolbar`, and whole-row `PluginRow` spans (there are no
  per-row action spans); a row click or Enter runs the row's first action.
  Per-row action `key`s dispatch directly from the view model on the selected
  row, then toolbar action keys dispatch the same way — independent of what
  the renderer drew. `m`/right-click opens a native picker of the row's
  actions. Actions declaring `confirm`/`input`/`choices` run the native Rex
  dialogs first (cancel sends nothing). `r` refreshes the view and reloads the
  catalog. A `run_in_pane` split opens beside the panel and a tab effect
  reuses the history-resume tab path. All plugin fetches and actions run on
  background workers; the footer shows `running…` while an action is in flight
  and five-second notices for results/errors/invalid effects.
- **Git (Tab3)** shows the Repository header and the CHANGES section:
  repository name, branch (detached short SHA or `unborn <branch>`),
  `↑ahead ↓behind` when an upstream exists, and a dirty marker (`●`). The
  repository follows the Files rule: the focused terminal's cwd resolved to
  its work tree root, else the selected project's root; a non-repo cwd shows
  a dim `not a git repository`. The repository resolution (`rex window ls` /
  focused-block cwd) and the Git probes run on a background worker, never on
  the render loop; the focused-block cwd is cached and re-resolved on the
  existing Rex events, focus return, and project/view changes rather than
  every tick. The header is gated by the process-free `RepoStamp` (index,
  HEAD, refs), so history/refs changes cost no `git` process when unchanged;
  because work-tree edits do not move that stamp, the dirty marker also runs
  a bounded `status` on a 5 s timer and immediately when focus returns to the
  panel — expect the `●` dirty marker and CHANGES counts to lag a work-tree
  edit by up to 5 s. When an operation is in progress (revert, cherry-pick,
  merge, rebase state files in the worktree's git dir), a marker row under
  the branch reads `Cherry-pick in progress · 2 conflicts` (count omitted at
  zero); clicking it opens the floating workspace, whose banner carries the
  Continue (only with no conflicts) and danger-confirmed Abort actions.
  A quiet `Fetch · Pull · Push` row sits directly under the branch line;
  clicking a link opens or reuses the floating workspace and routes the sync
  action to it over the control socket (the sidebar never writes). The
  workspace's Changes and Commit Graph headers also expose Fetch, Pull, Push
  and Fetch all, with `fetching…`/`pulling…`/`pushing…` progress and a
  clickable Cancel while a network job runs.
  Under the header, `▾ CHANGES N` (open by default, fold
  state memory-only like the other sections) lists `Staged / Unstaged /
  Untracked` counts (plus `Conflicted` when present) and up to 10 files as
  `kind  path` (renames `old → new`, paths middle-ellipsized on narrow panes).
  The row matching the workspace state file's `selected_file` in this panel's
  window is bold. Clicking the `CHANGES` heading toggles the section; the
  `+N more` row (when more than 10 files are changed) opens or reuses the
  floating Git workspace layer for the Changes view; clicking a file row opens
  the workspace directly on that file's File Diff view with its side
  (`git-workspace-open`, run on the panel's `ActionWorker`). The Repository
  name and branch rows likewise open the workspace's Changes view.
  Under CHANGES, `▾ COMMITS` (open by default) shows the first 20 commits of
  HEAD as a compact graph capped at 4 lanes (`…` when deeper), one line per
  commit `graph  subject  rel-time` (relative time hidden below 40 columns).
  Clicking a commit opens the workspace's Commit Graph position as a Commit
  Detail view. The section previews 5 rows and ends with a dim tail row
  `+N more in graph ›` (N = loaded − 5) that opens the workspace Commit
  Graph view (selecting HEAD); with 5 or fewer commits it reads
  `open graph ›`. Narrow widths shorten the tail to `+N in graph ›`, then
  `+N ›`. `BRANCHES` and `TAGS` preview 2 rows by default with a dim
  `+N more` / `◂ show less` row (both turn bold on hover, not accent);
  `STASHES` is folded by default. `BRANCHES` lists local then remote
  branches (current bold with `●`, `↑a ↓b` dim when an upstream exists and
  ahead or behind is nonzero; clicking a non-current local branch routes a
  checkout confirmation to the workspace pane — the sidebar never writes;
  current/remote rows still open that tip's Commit Detail), `TAGS`
  lists `name  short-sha` (click opens Commit Detail), and `STASHES` lists
  `stash@{n}  message  rel-time` as display-only dim rows.
  Like CHANGES, the log/refs/stash queries run only when the `RepoStamp`
  changes (no git process on an unchanged stamp), and the 5 s dirty-status
  refresh updates only counts/dirty without re-running them.
  `SUBMODULES N` sits after `BRANCHES` and is hidden entirely when the
  repository has no gitlinks. Its rows show the path, a state chip
  (`uninitialized`, `moved`, `conflict`, `dirty`, `ok`, or `not checked`),
  `recorded → checked-out` short SHAs when moved, and a dim
  `run git submodule update --init` hint on uninitialized rows; the heading
  folds the section. Clicking an initialized row opens the submodule as its
  own repository in the floating Git workspace (re-rooting via the socket
  `switch repo` path). Right-clicking a row (or `m`) opens a native picker:
  Open in Git workspace, Open in new tab, Copy path for initialized rows;
  only Copy path for uninitialized rows. The section is read-only (never
  `submodule update/init/sync/foreach`, never fetches), is computed with the
  header sections on a `RepoStamp` change rather than the 5 s status tick,
  and nested submodules appear only under an initialized parent (depth 3,
  200 entries, shared 5 s probe budget; unprobed rows show `not checked`).
  Between `BRANCHES` and `TAGS`, `WORKTREES N` is always shown. It starts
  folded when the repo has only the main worktree (and no prunable entry),
  and expanded otherwise; clicking the heading folds/unfolds it. Expanded
  content previews 3 rows (current first, then by most recent HEAD commit
  date) with `+N more` / `◂ show less`, then a dim `+ New worktree…` row that
  opens the workspace Worktrees view and starts its New-worktree dialog
  chain. Rows show the current `●` and bold name, branch (green), detached
  short SHA (blue) or `bare` (dim), `● N` dirty count (amber), `↑a ↓b` when
  nonzero, dim `locked`/`prunable` tags, and the parent dir dim when two
  worktree names collide. Clicking a row switches the floating Git workspace
  to that worktree (Changes view). Right-clicking a row (or pressing `m` on
  the keyboard-selected row) opens a native Rex picker, centered in the Rex
  window: Open in new tab (`rex window new` in the same session), Remove…
  (only for clean, non-main, non-current worktrees; the sidebar routes it to
  the workspace pane's confirm dialog and never writes Git state), and Copy
  path. The worktree admin dir mtime is part of `RepoStamp`; the 5 s status
  probe runs at most one git process per worktree and only while the section
  is expanded. The Changes view header also carries a `Worktrees` link
  unconditionally. The `RepoStamp` also fingerprints the in-progress
  operation state files, so the header marker appears and clears without a
  git process on an unchanged repository.
- **Files** replaces the whole content area with the file tree of the
  terminal's current working directory — the focused pane of the panel's
  window (or the sibling pane when the panel itself has focus), asked of
  Rex via `com.superlogical.terminal.process`: `foreground.cwd`, else the
  first ancestor with a cwd. This is frex's rule: the tree shows where the
  terminal is, not a registered project. It is resolved every refresh tick,
  so `cd` in the terminal re-roots the tree (resetting the Files scroll
  offset to the top); when Rex cannot be asked (a
  piped `panel --view files`), it falls back to the selected project's
  registered root, then the process's own cwd (the toolbar stays — it is
  how you get back). Directories come before files,
  alphabetically; hidden entries are left out; a row's indentation is its
  depth. Each row carries an icon before its name from the frex icon table
  (`crates/cli/src/icons.rs`, 24-bit RGB on truecolor terminals; folders
  use closed/open folder glyphs, otherwise extension then filename then a
  generic file glyph — Rust, Lua, Markdown, TOML/config, lock files and the
  rest). The icon and the `@` (symlink) / `*` (executable) suffixes are
  decoration only: `rel` and the row's click target never include them, and
  truncation budgets one cell for the glyph, one for the space, the indent
  and any suffix so a row cannot wrap. File rows show their size from the
  metadata the tree walk already stats (a symlink to a file shows its
  target's size; a broken link shows none), right-aligned in a dim column of
  at most six cells plus one separating space (`812`, `4.2K`, `1.3M`, `2.0G`;
  1024-based, one decimal under 10). The column appears only when the pane is
  at least 30 columns wide; names keep priority, rows never wrap, and every
  row is clipped to the pane width. Directory rows show a recursive total
  computed in the background: one worker thread walks with the `ignore`
  crate's parallel walker, counting hidden files and applying no gitignore
  rules (the same total `du` reports), using allocated blocks (`st_blocks *
  512` on Unix) and counting hard links once. One walk fills every
  subdirectory it visits, so expanding a child is a cache hit; walks are
  capped at 100,000 entries and 2 s, render `≥1.2G` when capped and keep a
  partial total when an entry is unreadable, and cancel queued/in-flight work
  when the terminal re-roots the tree. The cache is keyed by canonical
  directory path, lives in the panel process across ticks, view switches,
  folds, scrolling and re-roots, holds at most 4,096 entries (LRU), and uses
  a 60 s stale-while-revalidate TTL: an expired value keeps rendering while a
  refresh is queued, and only never-computed directories show `…`. The manual
  refresh (`r` / the toolbar refresh) invalidates entries under the current
  root and requeues the visible directories. Git-ignored entries are dimmed
  (name, icon, `@`/`*` suffix and size) using the palette's meta/dim style
  (ANSI-16 SGR 2, truecolor palette meta RGB, no color with `--color never`).
  The matcher set per repository root combines every `.gitignore` on the path
  from the repository root to each listed directory (deeper files override
  shallower ones, `!` negations work), `.git/info/exclude`, and the global
  `core.excludesFile` (read once via `git config --get core.excludesFile`,
  default `$XDG_CONFIG_HOME/git/ignore`); matchers rebuild on the background
  thread only when a tracked file's mtime changes. An ignored directory makes
  all its shown descendants ignored, and paths outside a git repository are
  never ignored. Dimming is a color-only cue (no marker glyph): terminals
  without color show no distinction. Right-clicking a file or directory row
  (or pressing `m` on the selected row) opens a native Rex picker: Open,
  Add to .gitignore…, Add to local exclude…, and Copy path. The ignore entries
  appear only inside a Git work tree (the menu itself stays available without
  one, with just Open and Copy path); dimmed/ignored rows hide them, and rows
  whose path passes through a symlinked directory hide them too. Rows inside a
  nested repository target that repository. The second picker offers
  `This file` (plus `All *.ext` when the basename has an extension) for files
  and `This folder` for directories; a symlink row always offers only
  `This file` (no trailing slash, even when it points at a directory). The
  sidebar never writes Git
  state: the choice routes a `NavigateTarget::AddIgnore` request to the Git
  workspace over its control socket, which appends the rule under the
  repository lock and shows the notice (`Added /a.txt to .gitignore`, an
  already-present notice, and a tracked-files warning when the rule matches
  tracked paths until `git rm --cached`). The next `IgnoreCache` stamp refresh
  dims the row. The view's header is the
  home-contracted root path (`~/VScode/...`) with no icon;
  a path wider than the pane keeps its `~/` head and its file-name tail
  behind a middle ellipsis so nothing wraps. A shown file's header carries
  its home-contracted full path, with a `◂ back` row beneath it. A symlink whose target is a
  directory is treated as a directory (marked `@`, folds like one); walking
  uses canonical paths to stop a symlink cycle and the same depth/entry
  caps. Clicking a directory splices its children in; clicking a file opens
  it in a **viewer pane that takes the whole content area**, VS Code-style:
  the sidebar's clicked content decides what the content area shows. The
  terminal pane is detached (it keeps running, hidden) and a
  `rex-explorer viewer` block is split to the left of the panel at 72/28, so
  the viewer fills everything except the sidebar column. Later file clicks
  reuse the same viewer over its socket and switch the file in place. The
  viewer shows the path relative to the tree root, a count of lines, and a
  line-numbered viewport whose lines are clipped to the pane's width (long
  lines end in `…` and never wrap, so the frame stays exactly the pane's
  height), syntax-highlighted with syntect (bundled Sublime syntaxes plus a small
  TOML syntax for Cargo.toml/Cargo.lock, `base16-ocean.dark` on dark
  backgrounds and `InspiredGitHub` on light backgrounds, 24-bit SGR, plain
  fallback for unknown extensions). **Read-only diff:** clicking a
  file that differs from its Git `HEAD` blob (modified or untracked, including
  files under a workspace subdirectory of a repository) opens a working-tree
  vs `HEAD` diff instead — `diff vs HEAD · +A -R` header, a single
  line-number column (new-file number for context/additions, blank for
  removals), green `+` additions and red `-` deletions. The diff shows the
  whole file with changed lines inline: unchanged regions are never folded
  into context-limited hunks. Diff rows keep syntax highlighting (same syntax
  set/theme as the source view); added/removed rows get a subtle green/red
  background tint plus a coloured `+`/`-` sign so syntax colours stay visible
  (dark tints on dark backgrounds, pale red/green tints on light ones).
  It is computed with the `similar` crate (Patience algorithm, indent
  heuristic).
  Clicking the same file again toggles between the diff and the source view;
  an unchanged file, a binary/non-UTF-8 file, or a file outside Git opens the
  source directly. The diff is rebuilt on file changes just like the source
  view; it is display-only (no edits or hunk application). The mouse wheel
  scrolls the viewport three lines per notch through every line of the
  file or diff; the footer reports `↑ N above`, `↓ M below`,
  `lines A-B of C` and `wheel ↓ to scroll` when there is more above/below,
  and the scroll offset clamps at the top and at the last full page. In a
  live Rex pane the footer also carries the dim `q or esc to close` hint;
  plain `q` or Esc exits the viewer and closes the pane. The non-Rex
  one-shot `view <file>` print path has no hint and no key reader.
  Switching files over the socket resets the scroll to line 1; a resize
  repaints and clamps the offset. It also watches the open file: a cheap stat
  every 120 ms notices a changed size, mtime or inode, waits 100 ms for the
  change to settle (the autoread debounce: atomic-save renames produce
  several stamps), then re-reads and repaints while keeping the scroll offset
  (clamped if the file shrank).
  All viewer frames use synchronized output when available. The sidebar stays on the tree, still
  rooted at the terminal's working directory (the detached terminal is
  queried for its cwd). Clicking the terminal icon closes the viewer and
  moves the detached terminal back to the left of the panel at 72/28. The
  tree is rebuilt every refresh tick, so a file written by the shell appears
  on its own; the expanded-folder set is kept across ticks, each frame's
  hit rows are re-derived from the row's `rel` (so a click follows a moved
   row), and if a refresh fails the last good rows stay on screen with a
  `showing last tree` note instead of blanking to an error. The tree scrolls
  inside the pane instead of pushing the toolbar and path header into
  scrollback: the toolbar (with its `↑N ↓M` overflow hint), path header and a
  shown file's `◂ back` row stay fixed, the wheel and PageUp/PageDown move the
  viewport, expanding a folder keeps the clicked row on its screen line,
  collapsing clamps the offset to the shorter tree, and re-rooting (`cd`)
  resets it to the top.
- **Quick-open (`explorer_file_open`) shares the viewer.** The palette action
  uses the session's stored panel selection (or `args.project_id`); when
  neither exists it opens the project picker. It asks `rex-explorer files` for
  the project root's relative paths (hidden entries excluded, depth 12, at
  most 2,000 rows; larger projects first prompt for a path filter), then
  filters/picks in Rex's picker. The chosen file goes through
  `rex-explorer open-file`, which reuses the viewer socket/pane when open or
  opens it beside the action's window panel; with no panel it splits beside
  the action block without detaching it. Quick-open's root is the project's
  registered root, not the terminal's cwd, so it never changes the panel
  file tree's root.
- **Inline view is the fallback.** When Rex cannot be asked (a piped
  `panel --view files`, no `REX_BLOCK`), a clicked file is shown in the
  sidebar in place of the tree, with a line-number gutter and a `◂ back` row
  above the scrollable file body — the pane is ~40 columns, so neither the
  list nor the file would be readable side by side.
- **Bounds, not guesses.** The tree stops at depth 12 and 200 entries per
  directory, and refuses to re-enter a directory already on the current
  descent chain (canonical-path cycle check); a file is read up to 64 KiB
  (with a line saying it continues), tabs become four spaces, and a NUL in
  the first 8 KiB means "binary file" rather than control bytes sprayed
  into the pane.
- **Size and ignore options.** `files_size = "all" | "files" | "off"`
  (default `"all"`) controls the size column: `"files"` shows file sizes only
  and hides directory sizes with no directory walks, and `"off"` hides the
  column and starts no walks. `files_dim_ignored = true | false` (default
  `true`); `false` skips gitignore matcher building entirely. Both are
  passed by `setup` through the panel/layout command line and the
  `--ensure-tabs` backfill.
- **The view is memory-only**, like the fold set: a panel restarted comes
  back on the terminal view with every folder closed. Clicking either view
  icon drops a shown file, so the folder icon again shows the tree (a
  second click on it while a file is open returns to the tree). `panel
  --view files` opens it on the tree (a one-shot render there shows the top
  level, since there is no click to expand with).

- **Every button slot is its own target.** Each toolbar button owns a
  3-column slot — padding, glyph, padding — and all three columns hit that
  action. The leading margin (`0`), the gaps between slots (`4`, `8`, `12`,
  `16`), everything past the last slot (`≥20`), and the blank spacer row
  below are inert. That is why `HitRow` carries an optional column span: a
  whole-row target (fold, switch) matches any column, a toolbar button only
  its slot.
- **The glyphs are Nerd Font symbols, not ASCII punctuation.** They are the
  visual language Rex's own sidebar uses (and the one `frex` models), so a
  sidebar of pictograms reads as the app's chrome rather than as punctuation
  in a text pane. Rex draws them without a patched font (`frex`'s
  `icons.py` records the same). The toolbar uses Font Awesome solid glyphs
  consistently as a terminal approximation of Rex's SF Symbols; it does not
  copy SF Symbol shapes, which a cell grid cannot draw.
- **Column width was measured, not assumed.** `scripts/measure-glyph-width.py`
  asks the terminal for the cursor position after printing each glyph
  (raw mode, CPR reply) — geometric shapes and Private Use Area codepoints
  all measured 1 in Rex on 2026-12-16. A glyph that occupied two cells would
  shift every icon after it and send clicks to the wrong action, so a new
  icon must be measured the same way before it goes in the table. The file
  tree's frex-derived glyphs are budgeted the same way (one cell for the
  icon, one for its following space), and the tree tests assert rendered
  rows never exceed the rule width even with indentation, icons and `@`/`*`
  markers.
- **The actions are Rex's, not the panel's.** A click on the plus or the menu
  runs the app's own Lua action through a separate `rex do` process in the
  panel's session, so it has the user's permission and the action keeps its
  picker, its wording and its behaviour. The three view icons and the refresh
  are the panel's own and run nothing outside the process.
- **Mouse, pointer motion and a small key set are the inputs.** No drag and
  no visible terminal cursor: the cursor is hidden (`ESC[?25l`) while the
  panel runs and shown again on exit. `MouseMode` enables SGR `1006`, motion
  `1003` and button `1000`; the panel takes left presses, wheel, motion (for
  the hand pointer only), and the documented navigation/shortcut keys. The
  viewer (separate pane) takes the wheel to scroll its file only and ignores
  clicks/keys. V3 §16 rule 3 carries a dated, user-approved exception for
  this input surface (see `docs/panel-mouse.md`); it still does not add
  alt-screen or `crossterm`.
- **A click or event wakes the panel immediately.** The wait between refresh
  ticks is a `recv_timeout` on the reader's channel, so a click is applied
  within one short pass — not up to `--refresh` seconds later (which read as
  a dead button). A session event wakes the leader's channel with a `Wake`
  marker (coalesced 120 ms), and followers wake from the leader's snapshot
  generation within ~250 ms, so title/status/tab changes refresh promptly
  everywhere. The
  `recv_timeout` consumed to wake the loop is carried into the next pass,
  not dropped: a first version of this piped clicks through a shared queue
  and the `recv` that woke the loop silently ate the message that woke it —
  clicks arrived, the log proved the reader parsed them, and nothing
  happened. Verified live end to end (2026-12-16): a synthetic SGR press
  delivered by `rex send` to a live panel switched the view, opened the
  file, and went back through the `◂ back` row.
- **Folding is memory-only.** The panel process keeps the collapsed set
  across frames and forgets it on restart — no state file.
- **Switching goes through the app.** A click cannot switch anything itself:
  `session.select` is a *client* action, and the server answers
  `404 client actions are performed by the client` if asked directly. The
  panel therefore calls `client.perform` with the app's client id, which the
  app answers by doing its own `session.select`. That requires **Remote
  Control** to be on in Rex → Settings → General; with it off the app refuses
  (`403`) and the panel prints the reason and keeps running.
- **Only marked rows act.** A click that lands on a header, the empty
  context/status row, a gap between toolbar icons, or a blank line does
  nothing. A wrapped line shifts the rows below it, so a click can land one
  row off; it lands on a target or on nothing, never on a *different*
  unintended action than the geometry suggests (which is only guaranteed for
  rows whose content fits the pane).

## Switching sessions

Two palette actions, both registered in `lua/rex-explorer/init.lua`:

| Action | Interaction | Behavior |
|---|---|---|
| `explorer_session_switch` | picker | Lists every live session (the current one first, labelled `current`) and foregrounds the pick through `rex.client.queue("session.select")` |
| `explorer_session_new` | input | Takes a label, creates the session through `session.create`, foregrounds it |

`explorer_session_switch` also accepts an optional `args.session_id`, which
skips the picker — that is the form a key binding uses:

```lua
-- rex.bind("alt+1", "explorer_session_switch", { session_id = "session:01a2…" })
```

A directed id must name a live session: a stale binding is an error, not a
silent no-op. Scripts (which have no `client_id`) are told they cannot
switch the app, rather than failing quietly.

## Selecting a project in a live panel

`explorer_panel_select` ("Projects: Select Panel Project…") picks a project
and writes it to a per-session selection file; the running panel re-reads
that file on every refresh tick, so the change lands without restarting the
pane and without losing its scrollback.

- The file is `<data_dir>/panel-selection-<sanitized session id>` — one
  plain-text line, the project id. Sanitization keeps it a single path
  component (`session:01a2…` → `session-01a2…`), so a malformed id cannot
  escape the directory.
- The CLI owns the path computation (`panel::selection_path`), so the Lua
  adapter never needs to know where the data directory is: it calls
  `rex-explorer panel --select <id> --session <session>`.
- `--select` resolves the project first, so a typo is an error rather than
  a panel that silently falls back to recency. An empty value clears the
  stored selection.
- A missing or unreadable file means "no stored selection" — the recency
  default applies, exactly as before the feature existed.

## Configuration

`general.theme` in `<data_dir>/config.toml` controls the panel, Git
workspace, and file viewer/diff colours:

- `"auto"` (the default; legacy `"default"` is treated as `"auto"`) — start
  dark, query the terminal background with OSC 11, and switch to light when
  the reply is light (WCAG relative luminance above 0.5). The query never
  blocks the first frame; an unanswered query keeps dark after 300 ms. Panes
  re-query when they regain focus, so a terminal theme switch is picked up
  without restarting them.
- `"dark"` / `"light"` — fixed appearance, no OSC 11 query.

In light mode the dark-tuned colours are not replaced by a second palette:
each RGB keeps its OKLCH hue and is darkened step-wise until it reaches WCAG
contrast ≥ 3.0 against the background for icons, window marks, and Git lanes,
or ≥ 4.5 for text-bearing colours (SHA, branch, tag, meta text, diff
`+`/`-`). Diff row backgrounds switch to pale tints, bright-white toolbar
emphasis uses the default foreground with bold instead of ANSI `97`, Tab1's
direct ANSI colours map to contrast-adapted truecolor, and syntect switches to
its bundled `InspiredGitHub` theme. Kitty PNG toolbar icons and agent window
logos are recoloured with a dark tint on light backgrounds (alpha preserved,
contrast ≥ 3:1 for bright images and ≥ 2:1 for dim variants) and retransmitted
when the appearance changes; dark uploads the original bytes. The
`REX_EXPLORER_APPEARANCE=dark|light` environment variable overrides the config
for tests and scripts. One-shot and piped output never sends the query.
Rex's own chrome is outside this setting.

`setup` options (the action passes them through): `command` (the CLI
binary, as before), `panel` (default `true`; `false` opens new sessions as
a single shell instead of shell + sidebar — the `explorer_panel` action still
creates one on demand, so it is a default, not a lock), `panel_side`
(`"right"` by default, or `"left"` to mirror the sidebar), `panel_ratio` (the
panel's share of the window width, default 0.28), `panel_refresh` (seconds
between redraws, default 5), `panel_tabs` (default `false`; `true` makes the
panel fill in every other tab of its session — see **One panel per tab**),
`files_size` (`"all"` by default, `"files"` for file sizes only, `"off"` for
no size column), `files_dim_ignored` (`true` by default; `false` leaves
git-ignored rows undimmed and skips matcher building),
`panel_key` (the toggle shortcut: default platform-native — `cmd+shift+e` on
macOS, `ctrl+shift+e` on Linux — VS Code's Focus on Explorer view chord;
`false` or `""` disables it, any other
string overrides it), and `panel_menu_key` (the sidebar action menu: no
default — `cmd+shift+p` / `ctrl+shift+p` is Rex's command palette and a
plugin must not claim it; a non-empty string opts in, `false` or `""`
stays unbound).

`panel_side = "left"` mirrors every placement path: the default session
layout puts the panel before the shell, the toggle creates/moves it on the
left with the before-side share, `--ensure-tabs` backfills new tabs on that
side, and the file viewer/terminal placement swaps around it. Existing
running panels keep their launch-time side; restart them or toggle the panel
off/on to move it. A custom `layout` description still controls its own
pane order.

`explorer_panel_menu` ("Sidebar: Actions…", unbound by default; opt in with
`panel_menu_key`) opens a Rex picker with
three actions: toggle the sidebar, move it left, or move it right. Moving
stores the side for the current session (`rex-explorer panel --set-side …`),
so running panels update their viewer/backfill placement on the next tick,
moves the existing panel block immediately (or creates one if none exists),
and updates the shared setup options for later toggles/layouts in the same
config generation. Use `panel_side` in `setup` to make the choice persist
across config reloads.

```lua
require("rex-explorer").setup({
  command = "…/rex-explorer",
  panel = false,        -- new sessions get no sidebar
  panel_side = "left",  -- optional: default is "right"
  panel_tabs = true,    -- every tab of a session gets one
  -- panel_key = "alt+b",       -- optional custom toggle binding
  -- panel_menu_key = "cmd+shift+p", -- optional custom sidebar menu binding
})
```

`panel` and `panel_side` are read on every `layout.default(opts)` call, so
`rex config reload` is enough to change them for new sessions — no restart,
and existing sessions are untouched (they are only rearranged by
`explorer_layout`). Existing panel panes keep the side they were started
with until restarted or toggled off/on.

`setup` binds the platform toggle shortcut to `explorer_panel` by default
(verified live in `rex keymap`: `alt+cmd+p` on this macOS host). The binding
is skipped gracefully when `rex.bind` is unavailable; other actions keep
their user-chosen bindings.

## Verification

- Rust: `cargo test --workspace --locked` covers CLI JSON
  contracts, panel snapshots and hit targets, fake-client `RexClient` worker
  and debounce behavior, sidebar lifecycle/backfill, width parsing, file
  tree/viewer, history scanning and cache invalidation, plugins, storage, and
  core discovery/Git behavior.
- Clippy: `cargo clippy --workspace --all-targets --locked -- -D warnings`.
- Formatting/hooks: `scripts/check-rustfmt.sh` (also `make fmt`) and
  `prek run --all-files`.
- Lua: `luajit lua/tests/test_rex_explorer.lua` covers actions, pickers, session
  layout/switch, sidebar toggle/move/menu, plugin action registration, and
  degraded mode.
- Live: `rex-explorer doctor` checks actions, running panels, binary, stale
  panel panes, and the backfill lock. Historical probe and acceptance records are in
  `docs/archive/research/` and `docs/archive/mvp-acceptance.md`.

## Verifying the selection path end to end

The one step no script can perform is the click itself: Rex's picker is
drawn by the app and answered by a person. Everything on either side of
that click is scriptable, and
`scripts/verify-panel-select.sh <DEFAULT_PROJECT> <TARGET_PROJECT>` checks
it against a live server:

1. `explorer_panel_select` is registered in the palette (where the click
   would land).
2. *(opt-in, `CHECK_PICKER=1`)* The action run the way the palette runs it —
   `client.action … origin=palette`, in the app's own client context —
   **times out waiting for a person** rather than erroring. It is opt-in
   because it has a side effect: the app really shows the picker, and the
   CLI's timeout does not close it. **The modal stays open until a person
   dismisses it**, and until then further `client.action` calls come back
   empty (`{"client_actions":[]}`). That is Rex's behaviour, not the
   panel's, and it is why the default run skips this step.
3. The write the picker performs (`panel --select <TARGET> --session …`)
   retargets a **live** panel within one refresh tick, with no restart.
4. Clearing the selection falls back to the recency default.
5. No selection file is left behind.

Run it with the panel open (`explorer_panel` first). It exits non-zero on
any failure, including a project name the CLI refuses.

Caveat, learned the hard way: a picker opened through `client.action` (or
left waiting by `rex do`) stays modal in the app after the CLI times out,
and a leftover modal silently swallows the next prompt request. If a
selection stops responding, dismiss whatever the app is showing first.
