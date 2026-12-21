# Technical note: mouse input in the right-sidebar panel and file viewer

**Status:** approved by the user (2026-12-16) for panel clicks; extended
2026-12-17 for mouse-wheel scrolling in the file viewer and workspace
content, plus the Workspace Explorer Tab1 row interactions, pointer motion
(hand pointer), and the panel's small keyboard navigation/shortcut set;
extended for native Rex dialog context menus on Tab1 PROJECTS and Tab3
WORKTREES rows; the floating Git workspace pane has its own approved input
set documented in [git-workspace.md](git-workspace.md). Implements what
the archived V3 design spec (`docs/archive/rex-explorer-v3.md` §16 rule 8) asks
for before a new Rex dependency.

## What changes, and what does not

V3 §16 rule 3 forbids three things in the adapter:

> **禁止引入任何 alt-screen 渲染、任何 `crossterm` 事件读取、任何自有键位处理。**

The panel keeps all three bans:

- **No alt-screen.** Every frame is still written to the primary screen with
  a home-anchored rewrite (`ESC[H` … `ESC[J`). Ctrl-C still terminates the
  process with nothing to restore. On a Rex tty each frame is additionally
  bracketed in DEC 2026 synchronized output (`ESC[?2026h` … `ESC[?2026l`)
  so the redraw is presented as one update; terminals ignore the mode if
  unsupported, and piped output never carries it.
- **No `crossterm`.** None is added, and none is present in the tree. Mouse
  reporting is enabled with plain DECSET sequences written to the pane's own
  tty, and the events are read back as raw bytes on the same tty. That is
  the pane's ordinary stdin, not an event library.
- **No implicit key handling; one explicit small set.** The reader still
  parses SGR mouse sequences itself and adds only the user-approved keys
  needed by the focused panel: Up/Down (and `k`/`j`) move the selection,
  Enter opens it, `1`–`9` jump to a visible row, PageUp/PageDown scroll the
  active view, `n` starts a new session, `t`/`f` switch to Terminal/Files
  views, `r` refreshes, `s` toggles help, Esc clears the selection, and `m`
  opens the native Rex picker for the selected project/repository/worktree
  row. The viewer scrolls on the wheel
  and closes on plain `q` or Esc. This is a deliberate, dated extension of the rule 3
  exception; no `crossterm` or alt-screen is introduced.

What rule 3's *spirit* warned against — "a second notion of selected beside
the palette's" — is accepted deliberately here, by the user's decision. The
panel becomes an input surface with its own hit regions. That is a product
change, not a rendering one, and it is why this note exists.

## New Rex dependencies

| API | Already in §3.2? | Used for |
|---|---|---|
| `client.perform` | no | Switching sessions from the panel: asks the Rex app to run its own `session.select` |
| `block.event` | no | Not called by the panel; it is the path the app's real clicks take into the pane (a mouse event becomes SGR on stdin once mouse mode is on). Recorded in `docs/archive/research/rex-ui-capabilities.md` |

`client.perform` is the only new dependency. Its syntax and behaviour were
probed live before this note was written:

```
rex api call client.perform \
  '{"client_id":"client:01a24…","action":"session.select",
    "args":{"session_id":"session:01a27ded-…"},"origin":"cli"}'
# → {"performed_by":"client:01a24…"}
```

Two things that had to be verified, because they decide whether clicking can
work at all:

1. **Only the app can switch what the app shows.** Switching a session is a
   *client* action. From a plain process:
   - `client.perform` answers **403** — `Rex.app is not accepting actions.
     Turn on Remote Control in its Settings under General` — until Remote
     Control is on. With it on, it succeeds.
   - `rex -C <app> client.action session.select` answers **404** — `client
     actions are performed by the client`. The server never performs one.
   - `session.focus_window` succeeds but the app does not follow: it only
     changes the target session's own active window.

   So the panel reaches the app through `client.perform` and nothing else,
   and the feature is inert (with a clear error in the frame) when Remote
   Control is off.

2. **Mouse reporting is off in the panel today.** `com.superlogical.terminal.modes`
   on the live panel pane reports `mouse_event_normal: false` and
   `mouse_format_sgr: false`. The panel must turn both on itself, and it
   must turn them off again on exit — a pane left in mouse mode swallows the
   wheel and the app's own click-to-focus.

## Termios, and a correction to the earlier research

Two things had to be fixed before a click could work at all, and one prior
claim turned out to be wrong.

**The pty starts canonical.** A mouse report has no newline, so in the
default line discipline it never reaches the reader. The panel therefore
sets `ICANON | ECHO` off on its own stdin (`VMIN=1`, `VTIME=0`) and restores
the original settings on drop. Verified live: `terminal.input_mode` on the
live panel reports `{"canonical": false, "echo": false}` while it runs.

**`block.event` mouse events are the real click path (corrected twice).**
A first probe reported no stdin from `block.event` mouse; that pane had not
turned mouse reporting on. Re-probed with `ESC[?1000h ESC[?1006h` on the
target pane, payload `{"x":6,"y":1,"button":"left","action":"press"}`
arrived on stdin as `ESC[<0;7;2M` (payload is 0-based, SGR is 1-based). The
app's real click reaches the pane the same way: the terminal encodes the
mouse event as SGR on the panel's own stdin once mouse mode is on, and
`terminal.write` reaches stdin the same way. With the mode off a mouse
event is accepted (`{}`) and writes nothing. The panel's reader handles
both, and a script can drive the real path with `block.event`.

## Coordinate mapping
The home-anchored redraw makes the mapping exact rather than approximate:
every frame starts at the pane's top row, so **screen row *r* is frame line
*r***. A click's SGR coordinates are 1-based and are converted to 0-based to
index the frame lines.

The risk this creates is the one the redraw was built to avoid: a wrapped
line shifts everything below it. Two mitigations:

- The renderer truncates every row to the reported width (long names end in
  `…`, badges drop rather than wrap), including Tab1 session/project rows and
  Tab2 tree rows. A stale pty width report can still differ from the real
  pane width; a wrapped row would mis-map **that row only** for the remainder
  of the frame — a click lands on the row below. This is a real, accepted
  limitation when width reports are stale, recorded here rather than hidden.
- Clicks are validated against the row they land on: only a row that the
  renderer recorded as a hit target (toolbar slots, session disclosure/select
  spans, window switch rows, project disclosure/select spans, repository
  rows, file tree rows, viewer back) does anything. A mis-mapped click on a
  header, blank or context row is a no-op, never a wrong action.

## Collapse and scroll state

Fold and project expansion are memory-only, per the user's decision: the
panel process keeps the collapsed-session set, the project-open map and the
Tab1 workspace scroll offset across frames and loses them on restart. The
selected project is shared with other processes through the existing
per-session selection file owned by `explorer_panel_select`. Live panels
also share a live-session snapshot: one leader per Rex session holds
`$TMPDIR/rex-explorer-<uid>/panel-leader-<session>.lock` and writes
`<data_dir>/panel-sessions-cache-<session>.json` atomically; followers read
it and take over when the lock is free. The snapshot is a cache of Rex's
listing (it can also say "listing failed"), not user state, and is rewritten
on the next poll.

## Workspace Explorer Tab1 interactions

Tab1 keeps the toolbar fixed at the top, a one-line shortcut hint fixed at
the bottom, and scrolls only the middle workspace content clipped to the
terminal height. Clicks use the same SGR left-press path and row-target
mapping as the original panel:

| Target | Action |
|---|---|
| Session disclosure marker (`▾`/`▸`, columns 2–3) | toggle that session's folded state (`Fold`) |
| Rest of a session row | select the session through `client.perform` → `session.select` with no window (`SelectSession`) |
| Window row | switch to that session/window (`Switch`) |
| Project disclosure marker (columns 2–3) | toggle the project-open map (`ToggleProject`); selected project counts as open by default |
| Rest of a project row | select the project (write the existing per-session selection file and update the running panel's explicit reference) and open or switch to its Rex session through `explorer_open` (`SelectProject`) |
| A repository row | select the parent project and open or reuse its tab in that session through `explorer_open_repo` (`OpenRepo`) |
| Empty `+ New session` row | runs the existing `explorer_session_new` toolbar action |
| Wheel up/down | move the active view's scroll offset by 3 rows per notch (`PanelInput::Scroll`), clamped to `frame.max_scroll` — Tab1 workspace, Tab2 file tree/inline file body, Tab3 repository sections |
| Pointer motion | writes OSC 22 hand cursor (`pointer`) over any hit row and `default` elsewhere; resets on exit; no hover background/tooltip |
| Up/Down, `k`/`j` | move the quiet `›` keyboard selection between clickable rows (fold/select rows choose the select action); selection scrolls away when its row leaves the frame |
| Enter | activate the selected row through the same target dispatch as a click |
| `1`–`9` | activate the visible selectable row by position |
| PageUp/PageDown | scroll the active view 10 rows (Tab1 workspace, Tab2 file tree/inline file, Tab3 repository sections) |
| `n` / `t` / `f` / `r` | new session / Terminal view / Files view / refresh |
| `s` | open/close the full keyboard-help screen (Esc or a click also closes it) |
| `m` | open the native Rex picker for the keyboard-selected project/repository row (Tab1) or worktree row (Tab3); ignored when no matching row is selected |
| Esc | close help or clear the selection; with no selection, focus this panel window's terminal block |
| Right-click a project or repository row (Tab1) or worktree row (Tab3) | open the native Rex picker for that row; right-click elsewhere is ignored |

`SgrReader::feed_inputs` returns left presses, motion, wheel notches, and the
small key set in order; the panel's single input reader sends `PanelInput`
over one channel, so stdin still has one owner. `MouseMode` enables `1006`
(SGR), `1003` (all motion) and `1000` (button events), keeps termios
non-canonical/no-echo, hides the cursor (`?25l`), and on drop restores the
pointer to `default` and the mouse modes/cursor.

Row activations that switch or open a Rex session/window (`SPACES` session and
window rows, `AGENTS` rows, `HISTORY` rows, and `PROJECTS` rows) run on a
single background worker and share a 400 ms debounce measured from completion
of the previous action. A second click — including one queued while the
previous `rex` command was running — is dropped, so a double-click switches
once or resumes one history session instead of opening several. Folds,
toolbar/view changes, and file-tree clicks are local and remain immediate.
Native row menus run their dialogs on a dedicated panel dialog thread through
`rex do --json --autostart=false -s <session> …`, separate from the
`ActionWorker`, so a picker waiting on the user never blocks other sidebar
actions (and vice versa). Registry writes are performed on that dialog thread.
Failed background actions leave the frame intact and show the error in place
of the shortcut footer for five seconds (and on stderr); transcript history is
rescanned off the render loop with a per-file mtime cache.

Hover backgrounds and tooltips remain intentionally absent: motion is used
only for the hand pointer, matching the user's no-filled-hover-box decision.
Selected/keyboard state is glyph colour/bold plus the leading `›` marker.

### Native row menus (Tab1 PROJECTS, Tab3 WORKTREES)

Right-clicking a `PROJECTS` row (or one of its repository rows), or pressing
`m` on the keyboard-selected row, opens a native Rex picker (`rex.ui.pick`,
registered as the UI-only `explorer_pick` Lua action). Rex pickers open
centered in the Rex window, not at the clicked row or cell. The picker runs
through `rex do --json --autostart=false -s <session>` on a dedicated panel
dialog thread; one dialog at a time, and a second request while one is open
shows a `a dialog is already open` notice in the footer. The `ActionWorker`
stays free while the dialog waits.

Tab1 project/repository items and effects:

| Item | Action |
|---|---|
| Open | same as a left-click on the project row: remember selection and run `explorer_open` |
| Open in Files View | remember selection, switch Tab2, clear the shown file/folds |
| Add to Favorites / Remove from Favorites | toggle the registry favorite flag on the dialog thread |
| Rename… | opens `explorer_git_input` (title `Rename project`, prefilled with the current name); non-empty, changed names rename through the registry on the dialog thread; blank or unchanged names do nothing |
| Remove Registration… | opens `explorer_git_confirm` with `danger = true` (Cancel listed first) and detail `Only the registration is removed; files on disk are not deleted.`; confirming removes only the registry row and clears the selection if needed |
| Cancel | closes the picker and changes nothing |

Tab3 WORKTREES items and effects:

| Item | Action |
|---|---|
| Open in new tab | run `rex window new` in the same session |
| Remove… | shown only for clean, non-main, non-current worktrees; routes to the Git workspace pane's worktree-remove confirmation (the sidebar never writes Git state) |
| Copy path | copy the worktree path |
| Cancel | closes the picker and changes nothing |

Cancel, Esc, a `why` reason, timeout, or bad JSON all change nothing. If the
running Rex adapter does not register the dialog action yet (an old config not
reloaded), the footer shows ``reload Rex config (`rex config reload`) to
enable menus`` instead of failing silently. No menu box is drawn inside the panel.

## View clicks

The toolbar's three view icons pick the content area: Workspace Explorer
(Tab1, default), Files Explorer (Tab2) — the file tree of the focused
terminal's working directory (like frex's tree; falls back to the selected
project's root, then the panel's own cwd) — and Git (Tab3), the focused
terminal repository's header and collapsible sections. Each
toolbar button is a 3-column slot (padding, glyph, padding) with 1-column
gaps and a leading margin; all three slot columns are the click target, while
gaps, wider-row columns, and the blank spacer row beneath the toolbar are
inert. Only the glyph itself colours for the selected view (bright cyan vs
dim cyan) — the slot padding stays plain, with no reversed/filled box. Tree rows carry frex's filetype icons (closed/open folders, then name/extension colours) and `@`/`*` symlink/executable suffixes as decoration; a symlink to a directory folds as a directory, with canonical-path cycle refusal. Clicking the folder icon always lands on
the tree, dropping a file left open from before; clicking the file icon
leaves the file view clean too. Re-clicking the active folder icon while a
file is shown returns to the tree — the shown file is part of the view
state, cleared by either icon. (First version kept the shown file across
view switches, so the folder icon re-showed the old file instead of the
tree.)

File rows open in the whole content area, not in the sidebar and not in a
small split: the panel detaches the terminal (`session.detach_block`, so the
shell keeps running hidden), starts (or reuses in the window) a block
labelled `rex-explorer viewer` with `rex run --focus=false --label
"rex-explorer viewer" --shell=none -b <own-panel> --split left --ratio 72
-- <exe> view --root <root> <path>`, and then sets the border explicitly
with `session.resize_pane` (72/28) — `--ratio` alone landed at 50/50. The
viewer paints the file into a line-numbered viewport (lines clipped to the
pane width and never wrapped, footer `↑ N above · ↓ M below · lines A-B of C
· wheel ↓ to scroll` while more lines remain above/below, plus the dim
`q or esc to close` hint; repaints on SIGWINCH, no alt-screen), and turns on
the same SGR mouse mode on its own stdin to scroll: wheel up (button 64) and
wheel down (65) move the offset by `SCROLL_STEP` = 3 lines per notch, clamped
between line 1 and the last full page; plain `q` or Esc quits (a lone Esc
waits 40 ms so a split mouse report still parses as a report), while
releases, horizontal wheel (66/67), right/middle buttons and every other
non-mouse byte are ignored, and a report split across reads is kept
pending. Live verified 2026-12-17: wheel down 100 notches moved the range
from `lines 1-47` to `301-347`, a 650-notch burst clamped at `1711-1757`,
wheel up stepped back by 3, a short file ignored the wheel, and switching
files reset the offset to line 1. It listens on
`/tmp/rex-explorer-viewer-<block>.sock`, and repaints when the panel sends
another `{"path":…,"root":…}` line. Clicking the terminal icon closes the
viewer and places the detached terminal back before the panel with
`session.move_block` plus `session.resize_pane` at 72/28, focusing it. The
inline sidebar view remains only as the fallback when Rex is unavailable or
the pane cannot be reached.

## What this does not do

- It does not add a cursor, selection highlight, or focus ring. The terminal
  cursor itself is hidden (`ESC[?25l`) while the live panel/viewer runs and
  shown again (`ESC[?25h`) on exit — otherwise the terminal draws its cursor
  box below the frame, which read as an input box at the bottom of the
  sidebar. The marks
  stay what they were (a bold label for the panel's own session, `●` for the
  session's active tab); a click switches or folds, it does not select.
- The panel does not handle drag: input is left/right press, motion for the
  hand pointer, wheel for the Tab1 workspace content, and the small keyboard
  set above. The viewer (a separate pane) handles only the mouse wheel for
  scrolling and plain `q`/Esc to close; it ignores clicks, drag, horizontal
  wheel, and every other key.
- It does not change the JSON contract or the plugin API.

## Verification plan

- Rust: hit-region mapping (row → target) unit-tested without a terminal;
  SGR parse cases (`M`/`m`, buttons 0/64/65/66/67, arrow-key `ESC [ A`
  ignored, split reads kept pending); the renderer's row/target list and its
  rendered text stay in step; a click on a non-target row does nothing; the
  viewer's scroll offset, clamping, footer, width clipping and no-trailing-
  newline frame are unit-tested.
- Workspace Explorer Tab1: `crates/cli/src/panel/tests.rs` covers session
  fold/select and window switch targets, project expand/collapse/select and
  repository-row selection, pane counts, active markers, absence of the old
  bottom selected context, footer anchoring across scrolling, viewport
  clamping, long-row truncation at 24/30/56 columns, empty states, and the
  Tab1/Tab2 boundary. Native-menu tests cover the generic Lua picker, the
  dedicated dialog-thread worker against a fake `rex` binary (open, Files
  View, favorite toggle, rename prefill/same/blank/cancel, danger confirm
  remove, cancel paths, repository and worktree rows, missing-action reload
  hint, second-request notice, ActionWorker staying free while a dialog
  waits), and the render check that no drawn menu box remains; `mouse.rs`
  tests cover right-press classification. Debounce tests cover the
  completion-based 400 ms window and target classification. Fake `RexClient`
  tests cover in-flight rejection, completion-based debounce, failed-action
  results without focus, worker dispatch for switch/focus/viewer/restore, and
  the transient footer error notice. History cache tests cover reuse of
  unchanged files and reparsing updated files.
- Live: turn on mouse mode in a throwaway pane, deliver a click through
  `block.event`, confirm the panel's reader sees it and switches. The person
  clicking in the real app remains the one step a script cannot perform —
  the same caveat the research document already records. For the viewer,
  `rex block call write` with SGR wheel sequences verified scrolling to the
  bottom, back up, clamping, no-op on a short file, reset on file switch,
  and terminal restore at 72/28. For Tab1, synthetic SGR wheel sequences and
  clicks through `rex block call write` / `block.event` verify workspace
  scrolling, fixed toolbar/footer, session select/fold, window switch,
  project expand/select, repository select, and Tab2 isolation.

## Sign-off

Approved by the user on 2026-12-16, in the session where the requirement was
stated: clicks in the panel should switch to the corresponding session, and
the V3 §16 rule against input in the pane is theirs to change.

Extended by the user on 2026-12-17: "要显示全部, 行数过多,可以选择往下滚动" —
the file viewer must show every line and let the mouse wheel scroll down
when there are more rows than the pane. Same rule-3 boundary: no alt-screen,
no `crossterm`, no key handling in the viewer at that time; wheel only in the
viewer pane then (plain `q`/Esc quit was added later, noted above).

Extended by the user on 2026-12-17 with the **Workspace Explorer Tab1**
specification: Tab1 owns sessions/windows/projects/nested repositories; Tab2
exclusively owns filesystem browsing; the toolbar and one-line footer stay
fixed while the middle content scrolls with the mouse wheel. Same rule-3
boundary in the viewer: no alt-screen, no `crossterm`; the viewer scrolls on
the wheel and quits on `q`/Esc, while the panel itself also accepts the
keyboard set above and motion for its pointer.

Extended by the user on 2026-12-17 after reviewing `rex-agent`: add the
panel's pointer motion (hand cursor only), small keyboard navigation set,
urgency-sorted Program Status badges, and one-leader-per-session shared
session snapshot; then added session urgency-group headings, the `←`
current-session marker, agent/approximate-age row metadata, the bottom
shortcut-hint footer and `s` help screen, terminal focus after jumps/Esc,
`panel --snapshot`, the embedded `rex-explorer skill` guide, and a
`HISTORY` section for recent local agent transcripts
(`rex-explorer history`), with click-to-resume rows opening a new Rex window
and switching/focusing it.
Same rule-3 boundary: no alt-screen and no `crossterm`.

