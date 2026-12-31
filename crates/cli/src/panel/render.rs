use super::*;

use crate::appearance::Theme;
use crate::git_palette::{ColorDepth, NoticeKind, Palette, Style};
use crate::git_workspace::render::SyncAction;
use crate::render::sanitize_terminal_text;

/// Wrap `text` in an SGR code when colors are active. Control characters are
/// stripped from `text` first: every painted label, including menu rows, is
/// an output boundary.
pub(crate) fn paint(active: bool, code: &str, text: &str) -> String {
    let text = sanitize_terminal_text(text);
    if active {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text
    }
}

/// Wrap `text` in a 24-bit foreground SGR when colors are active. The tree's
/// file icons carry frex's exact RGB, which the 16/256 palette cannot name.
pub(crate) fn paint_rgb(active: bool, theme: Theme, rgb: (u8, u8, u8), text: &str) -> String {
    let text = sanitize_terminal_text(text);
    if active {
        let (r, g, b) = theme.icon_rgb(rgb);
        format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
    } else {
        text
    }
}

/// Dark-tuned RGB for the ANSI colours Tab1 paints directly. Light palettes
/// often render 32/33/36 too pale against white, so light appearances paint
/// these through the theme's contrast adapter; dark keeps the compact ANSI
/// code.
const ANSI_RED: (u8, u8, u8) = (240, 98, 98);
const ANSI_GREEN: (u8, u8, u8) = (98, 209, 128);
const ANSI_YELLOW: (u8, u8, u8) = (232, 182, 80);
const ANSI_MAGENTA: (u8, u8, u8) = (171, 125, 255);
const ANSI_CYAN: (u8, u8, u8) = (64, 200, 220);
const ANSI_WHITE: (u8, u8, u8) = (229, 229, 229);

fn ansi_theme_rgb(code: &str) -> Option<((u8, u8, u8), bool)> {
    let mut bold = false;
    let mut rgb = None;
    for part in code.split(';') {
        match part {
            "1" => bold = true,
            "31" => rgb = Some(ANSI_RED),
            "32" => rgb = Some(ANSI_GREEN),
            "33" => rgb = Some(ANSI_YELLOW),
            "35" => rgb = Some(ANSI_MAGENTA),
            "36" => rgb = Some(ANSI_CYAN),
            "37" => rgb = Some(ANSI_WHITE),
            _ => {}
        }
    }
    rgb.map(|rgb| (rgb, bold))
}

fn sgr_truecolor(bold: bool, (r, g, b): (u8, u8, u8), text: &str) -> String {
    if bold {
        format!("\x1b[1;38;2;{r};{g};{b}m{text}\x1b[0m")
    } else {
        format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
    }
}

/// Paint text with an ANSI SGR code: identity in dark, themed truecolor in
/// light for the palette colours that would wash out on white.
pub(crate) fn paint_code(color: bool, theme: Theme, code: &str, text: &str) -> String {
    let text = sanitize_terminal_text(text);
    if !color {
        return text;
    }
    if theme.is_light()
        && let Some((rgb, bold)) = ansi_theme_rgb(code)
    {
        return sgr_truecolor(bold, theme.text_rgb(rgb), &text);
    }
    paint(true, code, &text)
}

/// Like [`paint_code`] but adapts with the icon contrast floor.
pub(crate) fn paint_code_icon(color: bool, theme: Theme, code: &str, text: &str) -> String {
    let text = sanitize_terminal_text(text);
    if !color {
        return text;
    }
    if theme.is_light()
        && let Some((rgb, bold)) = ansi_theme_rgb(code)
    {
        return sgr_truecolor(bold, theme.icon_rgb(rgb), &text);
    }
    paint(true, code, &text)
}

/// What a clickable panel row does. Rows the renderer does not list here are
/// inert: a click that lands on one is a no-op, never a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelTarget {
    /// Toggle a session's tab list open or closed.
    Fold { session_id: String },
    /// Toggle an agent's helper tree open or closed.
    FoldAgent { block_id: String },
    /// Select a session through the Rex app (its own `session.select`).
    SelectSession { session_id: String },
    /// Bring this session (and its tab) to the front through the Rex app.
    Switch {
        session_id: String,
        window_id: String,
    },
    /// Switch to an agent's session/window and focus its block.
    FocusBlock {
        session_id: String,
        window_id: String,
        block_id: String,
    },
    /// Resume a local Claude Code/Codex transcript in a new Rex tab.
    OpenHistory {
        agent: String,
        id: String,
        cwd: Option<String>,
    },
    /// Expand or collapse one project's repository rows.
    ToggleProject { name: String },
    /// Select a project and open or switch to its Rex session.
    SelectProject { name: String },
    /// Select the parent project and open or reuse the repository's tab in
    /// that project's Rex session.
    OpenRepo { project: String, repo: String },
    /// One of the toolbar's icons. The action runs outside the panel, so the
    /// click only names it (`ToolbarAction`); this process stays inert.
    Toolbar { action: ToolbarAction },
    /// A row of the file tree: a directory folds open/closed, a file is read
    /// into the content area.
    File { rel: String, is_dir: bool },
    /// The `◂ back` row of a shown file: back to the tree.
    FileBack,
    /// The `+N more` / `◂ show fewer` row of HISTORY: toggle the preview
    /// between the five-row summary and every row the feed carries.
    MoreHistory,
    /// Clicking the Repository header or CHANGES title in Tab3 opens or
    /// reuses the floating Git workspace for that work tree (Changes view).
    OpenGit { repo: std::path::PathBuf },
    /// Clicking a file row in Tab3's CHANGES section opens the workspace on
    /// that file's File Diff view.
    OpenGitFile {
        repo: std::path::PathBuf,
        path: String,
        side: super::git_view::GitChangeSide,
    },
    /// Toggle a Tab3 section (CHANGES, COMMITS, BRANCHES, TAGS, STASHES).
    FoldGit { section: String },
    /// Toggle Tab4's PLUGINS section open or closed.
    FoldPlugins,
    /// Expand (`+N more`) or collapse (`◂ show less`) a Tab3 BRANCHES/TAGS
    /// preview to its full list or back to two rows.
    MoreGit { section: String },
    /// Open a commit in the Git workspace's Commit Detail view.
    OpenGitCommit {
        repo: std::path::PathBuf,
        oid: String,
    },
    /// Clicking a Tab3 local branch row routes a checkout confirm to the
    /// workspace pane (the sidebar never writes).
    OpenGitCheckoutBranch {
        repo: std::path::PathBuf,
        branch: String,
        oid: String,
    },
    /// Right-click/menu target for a Tab3 branch row whose left click is a
    /// commit link (current and remote rows).
    BranchMenu {
        repo: std::path::PathBuf,
        branch: String,
        oid: String,
        remote: bool,
        current: bool,
    },
    /// Open the Git workspace's Commit Graph view (selecting HEAD).
    OpenGitGraph { repo: std::path::PathBuf },
    /// Clicking a Tab3 STASHES row opens the workspace Stash Detail view.
    OpenGitStash {
        repo: std::path::PathBuf,
        index: usize,
        sha: String,
    },
    /// Right-click/menu target for a Tab3 stash row.
    StashMenu {
        repo: std::path::PathBuf,
        index: usize,
        sha: String,
    },
    /// Right-click/menu target for a Tab3 tag row.
    TagMenu {
        repo: std::path::PathBuf,
        name: String,
        oid: String,
    },
    /// Clicking a Tab3 WORKTREES row switches the workspace to that worktree.
    OpenGitWorktree { repo: std::path::PathBuf },
    /// Clicking an initialized Tab3 SUBMODULES row opens that submodule as its
    /// own repository in the Git workspace (re-rooting via the socket path).
    OpenGitSubmodule { repo: std::path::PathBuf },
    /// Right-click/menu target for a Tab3 submodule row.
    SubmoduleMenu {
        repo: std::path::PathBuf,
        path: String,
    },
    /// Clicking the Tab3 WORKTREES heading opens the workspace Worktrees view.
    OpenGitWorktrees { repo: std::path::PathBuf },
    /// Clicking the dim `+ New worktree…` row opens the workspace Worktrees
    /// view and starts its New-worktree dialog chain.
    OpenGitNewWorktree { repo: std::path::PathBuf },
    /// A quiet Fetch / Pull / Push link in Tab3's REPOSITORY header; routed
    /// to the workspace pane, never executed by the sidebar.
    OpenGitSync {
        repo: std::path::PathBuf,
        action: SyncAction,
    },
    /// One of Tab4's view selector titles (shown when several views exist).
    PluginView { plugin_id: String, view_id: String },
    /// A toolbar action of a v2 plugin view.
    PluginToolbar {
        plugin_id: String,
        view_id: String,
        action_id: String,
    },
    /// A row of a v2 plugin view; Enter/click runs its first action.
    PluginRow {
        plugin_id: String,
        view_id: String,
        row_id: String,
    },
    /// One action span on a v2 plugin view row (or its toolbar).
    PluginAction {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        action_id: String,
    },
    /// A row of Tab4's INSTALLED list: Enter/click toggles enable/disable.
    PluginToggle { plugin_id: String },
    /// Tab4's yellow env-not-approved row under the selected view.
    PluginEnvApprove { plugin_id: String },
}

/// What a toolbar icon asks for. Kept separate from `PanelTarget` so the
/// refresh loop can dispatch it without matching on the target variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    /// Show the panel's terminal view (sessions, projects, status).
    ViewTerminal,
    /// Show the file tree of the selected project, with a clicked file's
    /// content in place of the list.
    ViewFiles,
    /// Show Tab3: the Repository header for the focused terminal's repo.
    ViewGit,
    /// Show Tab4: enabled plugin v2 views (only present when at least one is installed).
    ViewPlugins,
    /// Create a new session with the configured layout (`explorer_session_new`).
    NewSession,
    /// Hide/show the panel the way `explorer_panel` does — the process
    /// detaches itself, so the pane stays alive to be shown again.
    TogglePanel,
    /// Re-read everything now instead of waiting for the next tick.
    Refresh,
}

impl ToolbarAction {
    /// The Rex action the click runs, when it is one. The view switches and
    /// the refresh are the panel's own and have no action name.
    pub fn rex_action(self) -> Option<&'static str> {
        match self {
            ToolbarAction::ViewTerminal
            | ToolbarAction::ViewFiles
            | ToolbarAction::ViewGit
            | ToolbarAction::ViewPlugins
            | ToolbarAction::Refresh => None,
            ToolbarAction::NewSession => Some("explorer_session_new"),
            ToolbarAction::TogglePanel => Some("explorer_panel"),
        }
    }
}

/// One row that accepts a click: the 0-based frame line, the columns it
/// covers, and what it does.
///
/// The frame is home-anchored, so the screen row equals this index. A row
/// whose `cols` is `None` accepts the whole line: folding and switching are
/// row concepts, and a click anywhere on the row should mean the row. The
/// toolbar is the exception — several targets share one line — so it always
/// carries an explicit column span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitRow {
    pub row: usize,
    /// Inclusive start and exclusive end, in frame columns.
    pub cols: Option<(usize, usize)>,
    pub target: PanelTarget,
    /// Optional context-menu target used by right-click and `m`; falls back
    /// to `target` when absent.
    pub menu_target: Option<PanelTarget>,
}

impl HitRow {
    /// A target that accepts the whole row.
    pub fn whole_row(row: usize, target: PanelTarget) -> Self {
        Self {
            row,
            cols: None,
            target,
            menu_target: None,
        }
    }

    /// A target on a span of one row, for rows that carry several.
    pub fn span(row: usize, start: usize, end: usize, target: PanelTarget) -> Self {
        Self {
            row,
            cols: Some((start, end)),
            target,
            menu_target: None,
        }
    }

    pub fn with_menu_target(mut self, menu_target: Option<PanelTarget>) -> Self {
        self.menu_target = menu_target;
        self
    }

    /// Whether a click at `(row, col)` lands on this target. A whole-row
    /// target wins over a span on the same row, since a span is only used
    /// where nothing else on that row is clickable.
    pub fn covers(&self, row: usize, col: usize) -> bool {
        if self.row != row {
            return false;
        }
        match self.cols {
            None => true,
            Some((start, end)) => col >= start && col < end,
        }
    }
}

/// A rendered panel frame plus the rows a click can act on and the maximum
/// scroll offset of the workspace content viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelFrame {
    pub text: String,
    pub hits: Vec<HitRow>,
    /// Highest valid scroll offset for the workspace content region; 0 when
    /// everything fits (or the view has no scrollable content).
    pub max_scroll: usize,
}

/// The fold marker for a session row: `▾` open, `▸` closed, `·` when the
/// session has no tabs to fold. Geometric shapes rather than `+`/`-` because
/// they read as a disclosure control at a glance, the way the native sidebar's
/// triangles do.
pub(crate) fn fold_marker(session: &PanelSession, collapsed: bool) -> &'static str {
    if session.tabs.is_empty() {
        "·"
    } else if collapsed {
        "▸"
    } else {
        "▾"
    }
}

/// A section label. Dimmed so the rows below it carry the weight — the native
/// sidebar's group headers are quiet, not shouting.
pub(crate) fn section_header(color: bool, text: &str) -> String {
    paint(color, "2", text)
}

/// Human token count for HISTORY usage: raw below 1000, then `NN.Nk` / `NN.NM`
/// with a trailing `.0` stripped.
pub(crate) fn format_tokens(tokens: u64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }
    if tokens < 999_950 {
        let text = format!("{:.1}", tokens as f64 / 1000.0);
        let trimmed = text.strip_suffix(".0").unwrap_or(text.as_str());
        return format!("{trimmed}k");
    }
    let text = format!("{:.1}", tokens as f64 / 1_000_000.0);
    let trimmed = text.strip_suffix(".0").unwrap_or(text.as_str());
    format!("{trimmed}M")
}

/// Dollar amount for HISTORY usage: two decimals, `$0` for sub-cent positive
/// amounts, `$0.00` for zero/non-finite/negative.
pub(crate) fn format_cost(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        return "$0.00".to_string();
    }
    if cost < 0.01 {
        return "$0".to_string();
    }
    format!("${cost:.2}")
}

/// Compose a row whose left part is `left` and whose `meta` ends flush at
/// column `width`. When the two would collide the meta is dropped rather
/// than left to wrap: a wrapped line breaks the click mapping (see
/// `docs/panel-mouse.md`).
pub(crate) fn with_meta(color: bool, left: String, meta: &str, width: usize) -> String {
    let meta = sanitize_terminal_text(meta);
    if meta.is_empty() {
        return left;
    }
    let left_len = crate::render::visible_len(&left);
    let meta_len = crate::render::visible_len(&meta);
    if left_len + 2 + meta_len > width {
        return left;
    }
    let mut out = left;
    out.push_str(&" ".repeat(width - left_len - meta_len));
    out.push_str(&paint(color, "2", &meta));
    out
}

/// Like `with_meta`, with the meta text's SGR code chosen by the caller
/// (for example amber for a modified count).
pub(crate) fn with_meta_code(
    color: bool,
    theme: Theme,
    left: String,
    meta: &str,
    meta_code: &str,
    width: usize,
) -> String {
    let meta = sanitize_terminal_text(meta);
    if meta.is_empty() {
        return left;
    }
    let left_len = crate::render::visible_len(&left);
    let meta_len = crate::render::visible_len(&meta);
    if left_len + 2 + meta_len > width {
        return left;
    }
    let mut out = left;
    out.push_str(&" ".repeat(width - left_len - meta_len));
    out.push_str(&paint_code(color, theme, meta_code, &meta));
    out
}

/// Right-align already-painted meta segments while measuring the plain text.
/// `meta_plain` is what decides whether the row fits; `meta_painted` carries
/// the per-segment colours (possibly equal to `meta_plain` when colour is off).
pub(crate) fn with_painted_meta(
    color: bool,
    left: String,
    meta_plain: &str,
    meta_painted: &str,
    width: usize,
) -> String {
    let meta_plain = sanitize_terminal_text(meta_plain);
    if meta_plain.is_empty() {
        return left;
    }
    let left_len = crate::render::visible_len(&left);
    let meta_len = crate::render::visible_len(&meta_plain);
    if left_len + 2 + meta_len > width {
        return left;
    }
    let mut out = left;
    out.push_str(&" ".repeat(width - left_len - meta_len));
    if color {
        out.push_str(meta_painted);
    } else {
        out.push_str(&meta_plain);
    }
    out
}

/// The panel's toolbar: one icon per action, drawn on the first line.
///
/// These are Nerd Font glyphs — the visual language Rex's own sidebar uses
/// and the one `frex` models — chosen over the geometric `▣ ▤ ◈ ↻` because a
/// sidebar of pictograms reads as the app's own chrome rather than as
/// punctuation in a text pane. All five are Font Awesome's solid set so
/// their optical weight and shapes match each other (the earlier first
/// icon came from Codicon and read lighter than the rest).
///
/// Each glyph was measured *in Rex's terminal* with
/// `scripts/measure-glyph-width.py` (cursor position after printing the
/// glyph; raw mode, CPR reply), because the click mapping is column-based: a
/// glyph that occupied two cells would shift every icon after it and send a
/// click to the wrong action. Every candidate — geometric shapes *and* the
/// Private Use Area codepoints — measured 1. Rex draws Nerd Font symbols
/// without a patched font, as `frex`'s `icons.py` also notes.
///
/// The row is `\u{f120}  \u{f07b}  \u{e702}  \u{f067}  \u{f0c9}  \u{f021}` —
/// terminal view, file tree, git view, new session, toggle the panel, refresh — in
/// `TOOLBAR` order. Layout copies the native sidebar's top buttons as far
/// as terminal cells allow: a 3-column button (the 1-cell glyph with one
/// padding column each side), a 1-column gap, 1-column leading margin, and
/// a blank spacer row below (header height ≈ 2 cells). All five icons are
/// the terminal's default foreground — bold (`1;39`) for the active view,
/// dim (`2;39`) for the other view and the utility actions — so it reads on
/// both dark and light backgrounds.
/// When Kitty graphics is available (Rex), the same icons render from bundled
/// white 2x1 PNGs so they match the native logo size; otherwise the 1-cell
/// glyphs fall back at the same column positions. No filled box touches the
/// selected glyph; the click target is the whole 3-column slot.
pub const PLUGIN_TOOLBAR_ICON: &str = "\u{f12e}";

/// The toolbar entries for a frame. The plugin tab exists only when at least
/// one enabled v2 view is installed, and sits after the Git icon.
pub(crate) fn toolbar_entries(show_plugins: bool) -> Vec<(&'static str, ToolbarAction)> {
    let mut entries = Vec::with_capacity(TOOLBAR.len() + 1);
    entries.extend_from_slice(&TOOLBAR[..3]);
    if show_plugins {
        entries.push((PLUGIN_TOOLBAR_ICON, ToolbarAction::ViewPlugins));
    }
    entries.extend_from_slice(&TOOLBAR[3..]);
    entries
}

pub const TOOLBAR: &[(&str, ToolbarAction)] = &[
    // U+F120: terminal — the panel's own view, and the default.
    ("\u{f120}", ToolbarAction::ViewTerminal),
    // U+F07B: folder — the selected project's file tree.
    ("\u{f07b}", ToolbarAction::ViewFiles),
    // U+E702: git — Tab3 Repository header.
    ("\u{e702}", ToolbarAction::ViewGit),
    // U+F067: plus — a new session with the configured layout.
    ("\u{f067}", ToolbarAction::NewSession),
    // U+F0C9: menu — the panel itself, shown or hidden.
    ("\u{f0c9}", ToolbarAction::TogglePanel),
    // U+F021: refresh — redraw now.
    ("\u{f021}", ToolbarAction::Refresh),
];

/// Columns reserved for one toolbar button: the glyph's own cell plus one
/// padding column on each side, so the 1-cell glyph sits in a ~24pt slot.
/// Append the workspace overflow hint to the fixed toolbar row when the
/// scrollable middle is taller than the viewport. The hint is display-only:
/// toolbar hit spans cover only the icon slots, not these columns. It is
/// omitted when the pane is too narrow to hold it beside the icons.
pub(crate) fn with_scroll_hint(
    color: bool,
    toolbar: &str,
    above: usize,
    below: usize,
    width: usize,
) -> String {
    if above == 0 && below == 0 {
        return toolbar.to_string();
    }
    let mut parts = Vec::new();
    if above > 0 {
        parts.push(format!("↑{above}"));
    }
    if below > 0 {
        parts.push(format!("↓{below}"));
    }
    let hint = parts.join(" ");
    let used = crate::render::visible_len(toolbar);
    let hint_len = crate::render::visible_len(&hint);
    if used + 1 + hint_len > width {
        return toolbar.to_string();
    }
    let pad = width - used - hint_len;
    format!("{toolbar}{}{}", " ".repeat(pad), paint(color, "2", &hint))
}

pub(crate) const TOOLBAR_SLOT_COLS: usize = 3;
/// Columns between button slots; with the slot this gives a 4-column
/// (~32pt) center-to-center pitch, matching the native sidebar toolbar.
pub(crate) const TOOLBAR_GAP_COLS: usize = 1;
/// Quiet left margin before the first button.
pub(crate) const TOOLBAR_LEADING_COLS: usize = 1;

/// Terminal rows moved per wheel notch while scrolling the workspace content.
pub(crate) const PANEL_SCROLL_STEP: usize = 3;

/// Fixed rows above Tab2's scrollable tree content: toolbar, spacer, path
/// header.
pub(crate) const FILES_TREE_TOP_ROWS: usize = 3;

/// Minimum time after a navigation click completes before another navigation
/// click is allowed. Rapid double-clicks otherwise run `switch_session` (or
/// resume a HISTORY transcript) several times for one intended gesture.
pub(crate) const NAV_ACTION_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

/// Targets that leave the panel or switch the visible Rex session/window.
/// Folds, menus, toolbar/view changes and file-tree clicks are local and stay
/// immediate.
pub(crate) fn is_debounced_navigation(target: Option<&PanelTarget>) -> bool {
    matches!(
        target,
        Some(
            PanelTarget::SelectSession { .. }
                | PanelTarget::Switch { .. }
                | PanelTarget::FocusBlock { .. }
                | PanelTarget::OpenHistory { .. }
                | PanelTarget::SelectProject { .. }
                | PanelTarget::OpenRepo { .. }
        )
    )
}

/// Whether a navigation action arrived inside the debounce window after the
/// previous one completed. Elapsed time is measured from completion, not
/// start, so clicks queued while a slow `rex` command runs are still dropped.
pub(crate) fn navigation_debounced(
    last: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    last.is_some_and(|at| now.saturating_duration_since(at) < NAV_ACTION_DEBOUNCE)
}

/// Fallback logo for a window row in `SESSIONS`: the same terminal Nerd Font
/// glyph as the toolbar's terminal view, used when the focused block's
/// program has no specific mark (shells, the panel itself, unknown programs).
pub(crate) const WINDOW_LOGO: &str = "\u{f120}";

/// The toolbar action that stands for a view, for the selected marker.
pub(crate) fn icon_for_view(view: PanelView) -> ToolbarAction {
    match view {
        PanelView::Terminal => ToolbarAction::ViewTerminal,
        PanelView::Files => ToolbarAction::ViewFiles,
        PanelView::Git => ToolbarAction::ViewGit,
        PanelView::Plugins => ToolbarAction::ViewPlugins,
    }
}

pub(crate) fn toolbar_row_with(
    color: bool,
    view: PanelView,
    kitty_icons: bool,
    show_plugins: bool,
) -> (String, Vec<(usize, usize, ToolbarAction)>) {
    let mut text = " ".repeat(TOOLBAR_LEADING_COLS);
    let mut spans = Vec::new();
    let selected = icon_for_view(view);
    let entries = toolbar_entries(show_plugins);
    for (index, (glyph, action)) in entries.iter().enumerate() {
        if index > 0 {
            text.push_str(&" ".repeat(TOOLBAR_GAP_COLS));
        }
        let start = crate::render::visible_len(&text);
        let bright = *action == selected;
        text.push(' ');
        let asset_index = TOOLBAR
            .iter()
            .position(|(_, candidate)| candidate == action);
        if kitty_icons && let Some(asset_index) = asset_index {
            // A 2-cell Kitty placeholder fills the glyph cell and its right
            // padding, so the 3-column slot and every click span stay put.
            text.push_str(&crate::kitty::toolbar_placeholder(asset_index, bright));
        } else {
            // All icons use neutral white like the native window logos:
            // bright for the active view, dim for everything else. Padding
            // stays plain — no reversed/filled box around the icon, which
            // read as a hover highlight.
            let code = if bright { "1;39" } else { "2;39" };
            text.push_str(&paint(color, code, glyph));
            text.push(' ');
        }
        spans.push((start, start + TOOLBAR_SLOT_COLS, *action));
    }
    (text, spans)
}

/// The one-line shortcut hint kept at the bottom of Tab1. It shortens with
/// the pane so it never wraps or crowds out the selected-project context.
pub(crate) fn shortcut_hint_line(color: bool, width: usize) -> String {
    const FULL: &str = "↑↓ Enter · 1-9 · n new · t/f · r · s help";
    const MEDIUM: &str = "↑↓ Enter · s help";
    const SHORT: &str = "s help";
    let width = width.max(1);
    let full_len = FULL.chars().count();
    let medium_len = MEDIUM.chars().count();
    let text = if width >= full_len {
        FULL
    } else if width >= medium_len {
        MEDIUM
    } else {
        SHORT
    };
    paint(color, "2", &cut_to(text, width))
}

/// The full keyboard-help screen opened by `s`. It keeps the toolbar so the
/// panel still reads as the same surface, and its footer keeps the close key
/// visible even when the pane is short.
pub fn render_help_frame(
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    view: PanelView,
) -> PanelFrame {
    render_help_frame_with_logos(color, rule_width, height, view, false)
}

pub(crate) fn render_help_frame_with_logos(
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    view: PanelView,
    kitty_icons: bool,
) -> PanelFrame {
    render_help_frame_with_logos_and_plugins(
        color,
        rule_width,
        height,
        view,
        kitty_icons,
        view == PanelView::Plugins,
    )
}

pub(crate) fn render_help_frame_with_logos_and_plugins(
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    view: PanelView,
    kitty_icons: bool,
    show_plugins: bool,
) -> PanelFrame {
    let width = rule_width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut hits: Vec<HitRow> = Vec::new();
    let (toolbar, spans) = toolbar_row_with(color, view, kitty_icons, show_plugins);
    lines.push(toolbar);
    for (start, end, action) in spans {
        hits.push(HitRow::span(0, start, end, PanelTarget::Toolbar { action }));
    }
    lines.push(String::new());
    lines.push(paint(color, "1", &cut_to("KEYBOARD HELP", width)));
    const ROWS: &[(&str, &str)] = &[
        ("↑/↓, j/k", "select a row"),
        ("Enter", "open the selected row"),
        ("1-9", "open the nth visible row"),
        ("PgUp/PgDn", "scroll the sessions area"),
        ("n", "new session"),
        ("t / f", "terminal / files view"),
        ("r", "refresh now"),
        ("Esc", "clear selection, else focus terminal"),
        ("s", "close this help"),
        ("m", "menu for selected row"),
        ("Right-click", "row actions menu"),
    ];
    const PLUGIN_ROWS: &[(&str, &str)] = &[
        ("↑/↓, j/k", "select a row"),
        ("Enter", "run the row's first action"),
        ("keys", "run an action bound to that key"),
        ("m", "menu of all row actions"),
        ("r", "refresh the view"),
        ("PgUp/PgDn", "scroll the view"),
        ("s / Esc", "close this help"),
    ];
    let rows = if view == PanelView::Plugins {
        PLUGIN_ROWS
    } else {
        ROWS
    };
    for (key, description) in rows {
        let line = format!("  {key:<11} {description}");
        lines.push(cut_to(&line, width));
    }
    lines.push(paint(
        color,
        "2",
        &cut_to("  ← marks this panel's session", width),
    ));
    let footer = paint(color, "2", &cut_to("s or Esc closes help", width));
    if let Some(pane_height) = height {
        let pane_height = pane_height.max(1);
        let body_limit = pane_height.saturating_sub(1);
        lines.truncate(body_limit);
        while lines.len() < body_limit {
            lines.push(String::new());
        }
        lines.push(footer);
    } else {
        lines.push(String::new());
        lines.push(footer);
    }
    PanelFrame {
        text: lines.join("\n"),
        hits,
        max_scroll: 0,
    }
}

/// Render the panel with click targets. `collapsed` names the sessions whose
/// tabs are folded away; it is memory-only, owned by the panel process.
pub fn render_panel_frame(
    model: &PanelModel,
    color: bool,
    rule_width: usize,
    collapsed: &HashSet<String>,
) -> PanelFrame {
    render_panel_frame_with(
        model,
        color,
        rule_width,
        None,
        collapsed,
        &HashMap::new(),
        0,
    )
}

/// Render the panel with an optional pane height, project expansion state
/// and workspace scroll offset. Tab1 keeps the toolbar fixed at the top, the
/// selected-project context at the bottom, and scrolls only the middle
/// SESSIONS/PROJECTS content; Tab3 scrolls its repository sections the same
/// way; Tab2 keeps the toolbar and path header fixed and scrolls the file
/// tree or inline file body inside the pane.
pub fn render_panel_frame_with(
    model: &PanelModel,
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    collapsed: &HashSet<String>,
    project_open: &HashMap<String, bool>,
    scroll: usize,
) -> PanelFrame {
    render_panel_frame_with_logos(
        model,
        color,
        rule_width,
        height,
        collapsed,
        project_open,
        scroll,
        false,
        &crate::history::HistoryFeed::default(),
        Palette::from_enabled(color).with_theme(
            crate::appearance::theme_from_env().unwrap_or(crate::appearance::Theme::DARK),
        ),
    )
}

/// Same as [`render_panel_frame_with`], with an explicit choice between Kitty
/// image logos (true) and terminal-glyph fallback (false).
#[allow(clippy::too_many_arguments)]
pub fn render_panel_frame_with_logos(
    model: &PanelModel,
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    collapsed: &HashSet<String>,
    project_open: &HashMap<String, bool>,
    scroll: usize,
    kitty_logos: bool,
    history: &crate::history::HistoryFeed,
    palette: Palette,
) -> PanelFrame {
    render_panel_frame_with_logos_and_status(
        model,
        color,
        rule_width,
        height,
        collapsed,
        project_open,
        scroll,
        kitty_logos,
        history,
        None,
        palette,
        None,
    )
}

/// Same as [`render_panel_frame_with_logos`], with an optional transient
/// status/error line shown in place of the shortcut footer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_panel_frame_with_logos_and_status(
    model: &PanelModel,
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    collapsed: &HashSet<String>,
    project_open: &HashMap<String, bool>,
    scroll: usize,
    kitty_logos: bool,
    history: &crate::history::HistoryFeed,
    status: Option<&str>,
    palette: Palette,
    hover: Option<(usize, usize)>,
) -> PanelFrame {
    render_panel_frame_with_logos_and_status_and_sections(
        model,
        color,
        rule_width,
        height,
        collapsed,
        project_open,
        scroll,
        kitty_logos,
        history,
        status,
        palette,
        hover,
        &SidebarSection::ALL,
    )
}

/// Same as [`render_panel_frame_with_logos_and_status`], with an explicit
/// Tab1 workspace sidebar section order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_panel_frame_with_logos_and_status_and_sections(
    model: &PanelModel,
    color: bool,
    rule_width: usize,
    height: Option<usize>,
    collapsed: &HashSet<String>,
    project_open: &HashMap<String, bool>,
    scroll: usize,
    kitty_logos: bool,
    history: &crate::history::HistoryFeed,
    status: Option<&str>,
    palette: Palette,
    hover: Option<(usize, usize)>,
    sidebar_sections: &[SidebarSection],
) -> PanelFrame {
    let rule_width = rule_width.max(1);
    let theme = palette.theme();
    let mut lines: Vec<String> = Vec::new();
    let mut hits: Vec<HitRow> = Vec::new();

    // The toolbar is the first line, always: it is the panel's own chrome,
    // not part of any section, so it stays put as sections come and go.
    let (toolbar, spans) =
        toolbar_row_with(color, model.view, kitty_logos, model.plugin_views.has_tab());
    lines.push(toolbar);
    // One blank row below gives the header native-toolbar breathing room
    // (two terminal rows ≈ the sidebar's top button height).
    lines.push(String::new());
    for (start, end, action) in spans {
        hits.push(HitRow::span(0, start, end, PanelTarget::Toolbar { action }));
    }
    // The file view replaces the content area: the toolbar stays (it is how
    // the person gets back), the path header (and a shown file's back row)
    // stays fixed beneath it, and the tree or file body scrolls inside the
    // pane through the same viewport path Tab1/Tab3 use.
    let (content, content_hits) = if model.view == PanelView::Files {
        let mut content = Vec::new();
        let mut content_hits = Vec::new();
        render_files(
            model,
            color,
            palette,
            rule_width,
            &mut lines,
            &mut hits,
            &mut content,
            &mut content_hits,
        );
        (content, content_hits)
    } else if model.view == PanelView::Git {
        let mut content = Vec::new();
        let mut content_hits = Vec::new();
        let hover_content_row = hover.and_then(|(row, _)| {
            row.checked_sub(lines.len())
                .map(|offset| offset.saturating_add(scroll))
        });
        render_git(
            model,
            palette,
            rule_width,
            collapsed,
            &mut content,
            &mut content_hits,
            hover_content_row,
        );
        (content, content_hits)
    } else if model.view == PanelView::Plugins {
        let mut content = Vec::new();
        let mut content_hits = Vec::new();
        render_plugins(
            model,
            palette,
            rule_width,
            collapsed.contains("plugins:installed"),
            &mut content,
            &mut content_hits,
        );
        (content, content_hits)
    } else {
        workspace_content(
            model,
            color,
            rule_width,
            collapsed,
            project_open,
            kitty_logos,
            history,
            theme,
            sidebar_sections,
        )
    };
    // Tab2/Tab3 scroll their own content without the Tab1 shortcut footer;
    // Tab3/Tab4 still show a failed open/action or plugin notice as a line.
    let footer = if matches!(model.view, PanelView::Git | PanelView::Files) {
        match status {
            Some(message) if model.view == PanelView::Git && !message.trim().is_empty() => {
                Some(paint_code(
                    color,
                    theme,
                    "31",
                    &cut_to(&format!(" ! {message}"), rule_width),
                ))
            }
            _ => None,
        }
    } else {
        Some(match status {
            Some(message) if !message.trim().is_empty() => paint_code(
                color,
                theme,
                "31",
                &cut_to(&format!(" ! {message}"), rule_width),
            ),
            _ => shortcut_hint_line(color, rule_width),
        })
    };
    let top_len = lines.len();

    let Some(pane_height) = height else {
        for line in content {
            lines.push(line);
        }
        hits.extend(content_hits.into_iter().map(|mut hit| {
            hit.row += top_len;
            hit
        }));
        if let Some(footer) = footer {
            lines.push(footer);
        }
        return PanelFrame {
            text: lines.join("\n"),
            hits,
            max_scroll: 0,
        };
    };

    let footer_len = usize::from(footer.is_some() && pane_height > top_len);
    let available = pane_height.saturating_sub(top_len + footer_len);
    let max_scroll = content.len().saturating_sub(available);
    let effective = scroll.min(max_scroll);
    let end = (effective + available).min(content.len());
    if max_scroll > 0 {
        let above = effective;
        let below = content.len().saturating_sub(end);
        lines[0] = with_scroll_hint(color, &lines[0], above, below, rule_width);
    }
    if effective < end {
        for line in &content[effective..end] {
            lines.push(line.clone());
        }
    }
    for mut hit in content_hits {
        if hit.row >= effective && hit.row < end {
            hit.row = top_len + (hit.row - effective);
            hits.push(hit);
        }
    }
    if footer_len > 0
        && let Some(footer) = footer
    {
        let bottom_start = pane_height.saturating_sub(footer_len);
        while lines.len() < bottom_start {
            lines.push(String::new());
        }
        lines.push(footer);
    }
    PanelFrame {
        text: lines.join("\n"),
        hits,
        max_scroll,
    }
}

/// A left label with a right-aligned value, truncated rather than wrapped.
pub(crate) fn aggregate_modified(repos: &[PanelRepo]) -> Option<u64> {
    let mut any = false;
    let mut sum = 0u64;
    for repo in repos {
        if let Some(n) = repo.dirty {
            any = true;
            sum += n;
        }
    }
    any.then_some(sum)
}

/// The parent project's branch/status text for a repository row. Missing
/// data is omitted rather than rendered as clean; only a missing directory
/// or detached HEAD has a short explanatory label.
pub(crate) fn repo_branch_text(repo: &PanelRepo) -> Option<(&str, &'static str)> {
    if !repo.exists {
        return Some(("(missing)", "2"));
    }
    match repo.branch.as_deref() {
        Some(branch) => Some((branch, "36")),
        None if repo.dirty.is_some() => Some(("(detached)", "2")),
        None => None,
    }
}

/// One agent row for the AGENTS list, flattened from a session's tabs or
/// blocks. Windows with no block records fall back to the tab's focused-block
/// fields so old snapshots and hand-built models keep showing their agents.
#[derive(Debug, Clone)]
pub(crate) struct AgentView {
    pub(crate) session_id: String,
    pub(crate) window_id: String,
    pub(crate) block_id: Option<String>,
    pub(crate) label: String,
    pub(crate) title: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) logo: WindowLogo,
    pub(crate) first_seen: Option<u64>,
    pub(crate) parent_block_id: Option<String>,
    pub(crate) active: bool,
    pub(crate) cwd: Option<String>,
    pub(crate) history_agent: Option<String>,
}

/// Model/cost sub-row for a live agent, matched from the newest HistoryFeed
/// row for the same agent and working directory. Multiple live panes in the
/// same cwd with the same agent share that row; accepted for this
/// informational sub-row.
fn live_session_detail(agent: &AgentView, history: &crate::history::HistoryFeed) -> Option<String> {
    let key = agent.history_agent.as_deref()?;
    let cwd = agent.cwd.as_deref()?;
    let row = history
        .rows
        .iter()
        .filter(|row| row.agent.as_str() == key && row.cwd.as_deref() == Some(cwd))
        .max_by(|a, b| {
            a.last_active
                .cmp(&b.last_active)
                .then_with(|| b.id.cmp(&a.id))
        })?;
    let mut parts = Vec::new();
    if let Some(model) = row
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        parts.push(model.to_string());
    }
    if let Some(cost) = row.cost.filter(|cost| cost.is_finite() && *cost > 0.0) {
        parts.push(format_cost(cost));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(crate) fn collect_agents(sessions: &[PanelSession]) -> Vec<AgentView> {
    let mut out = Vec::new();
    for session in sessions {
        for tab in &session.tabs {
            if tab.blocks.is_empty() {
                if tab.status.is_some() || tab.logo.label().is_some() {
                    out.push(AgentView {
                        session_id: session.session_id.clone(),
                        window_id: tab.window_id.clone(),
                        block_id: None,
                        label: tab.label.clone(),
                        title: tab.title.clone(),
                        status: tab.status.clone(),
                        logo: tab.logo,
                        first_seen: tab.first_seen,
                        parent_block_id: None,
                        active: tab.active,
                        cwd: None,
                        history_agent: None,
                    });
                }
                continue;
            }
            for block in &tab.blocks {
                if is_chrome_label(Some(&block.label)) {
                    continue;
                }
                // Agent rule: agents are terminals that report a program
                // state (or are recognised as a coding agent by their logo).
                if block.status.is_none() && block.logo.label().is_none() {
                    continue;
                }
                out.push(AgentView {
                    session_id: session.session_id.clone(),
                    window_id: tab.window_id.clone(),
                    block_id: Some(block.block_id.clone()),
                    label: tab.label.clone(),
                    title: block.title.clone(),
                    status: block.status.clone(),
                    logo: block.logo,
                    first_seen: block.first_seen.or(tab.first_seen),
                    parent_block_id: block.parent_block_id.clone(),
                    active: tab.active,
                    cwd: block.cwd.clone(),
                    history_agent: block.history_agent.clone(),
                });
            }
        }
    }
    out
}

/// Logo prefix for a nested tab/agent row: Kitty placeholder when enabled,
/// otherwise the text glyph padded to the same column width.
pub(crate) fn logo_prefix(
    color: bool,
    logo: &WindowLogo,
    kitty_logos: bool,
    theme: Theme,
) -> (String, usize) {
    let text_logo = match logo.mark() {
        Some(mark) => paint_rgb(color, theme, mark.rgb, mark.glyph),
        None => paint_code_icon(color, theme, "36", WINDOW_LOGO),
    };
    let kitty_logo = kitty_logos
        .then(|| logo.kitty_id().map(crate::kitty::placeholder))
        .flatten();
    match kitty_logo {
        Some(logo) => (format!("{logo} "), 3),
        None => (format!("{text_logo}  "), 3),
    }
}

/// The SPACES section: Rex sessions as containers with their windows nested.
/// No urgency grouping or status badges here — agent state lives in AGENTS.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_spaces(
    sessions: &[PanelSession],
    color: bool,
    width: usize,
    collapsed: &HashSet<String>,
    kitty_logos: bool,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    theme: Theme,
) {
    lines.push(with_meta(
        color,
        section_header(color, "SPACES"),
        &sessions.len().to_string(),
        width,
    ));
    if sessions.is_empty() {
        lines.push(paint(color, "2", &cut_to("  No active sessions", width)));
        let action_row = lines.len();
        lines.push(paint_code(
            color,
            theme,
            "36",
            &cut_to("  + New session", width),
        ));
        hits.push(HitRow::whole_row(
            action_row,
            PanelTarget::Toolbar {
                action: ToolbarAction::NewSession,
            },
        ));
        lines.push(String::new());
        return;
    }
    for (session_index, session) in sessions.iter().enumerate() {
        if session_index > 0 {
            lines.push(String::new());
        }
        let folded = collapsed.contains(&session.session_id);
        let marker = fold_marker(session, folded);
        let row_index = lines.len();
        let here = if session.current { "←" } else { "" };
        let here_len = crate::render::visible_len(here);
        let here_reserve = if !here.is_empty() && 4 + 8 + 2 + here_len <= width {
            here_len + 2
        } else {
            0
        };
        let label = cut_to(&session.label, width.saturating_sub(4 + here_reserve));
        let mut row = format!("  {} ", paint(color, "2", marker));
        if session.current {
            row.push_str(&paint(color, "1", &label));
        } else {
            row.push_str(&label);
        }
        let row = if here_reserve > 0 {
            with_meta_code(color, theme, row, here, "36", width)
        } else {
            row
        };
        lines.push(row);
        if !session.tabs.is_empty() {
            hits.push(HitRow::span(
                row_index,
                2,
                4.min(width),
                PanelTarget::Fold {
                    session_id: session.session_id.clone(),
                },
            ));
            if width > 0 {
                hits.push(HitRow::span(
                    row_index,
                    0,
                    2.min(width),
                    PanelTarget::SelectSession {
                        session_id: session.session_id.clone(),
                    },
                ));
            }
            if width > 4 {
                hits.push(HitRow::span(
                    row_index,
                    4,
                    width,
                    PanelTarget::SelectSession {
                        session_id: session.session_id.clone(),
                    },
                ));
            }
        } else {
            hits.push(HitRow::whole_row(
                row_index,
                PanelTarget::SelectSession {
                    session_id: session.session_id.clone(),
                },
            ));
        }
        if folded {
            continue;
        }
        for (tab_index, tab) in session.tabs.iter().enumerate() {
            let (dot, code) = if tab.active {
                ("●", "32")
            } else {
                ("○", "2")
            };
            // Same quiet tree branches as AGENTS: a tee for middle tabs, a
            // curved elbow for the last one, hanging off the session's fold
            // marker column.
            let branch = if tab_index + 1 == session.tabs.len() {
                "╰─"
            } else {
                "├─"
            };
            let (logo, logo_width) = logo_prefix(color, &tab.logo, kitty_logos, theme);
            let prefix = format!("  {} {logo}", paint(color, "2", branch));
            let prefix_len = 5 + logo_width;
            // Reserve the trailing " ●" active-dot on the cut budget.
            let dot_reserve = 2usize;
            let title_text = space_tab_title(tab);
            let label = cut_to(title_text, width.saturating_sub(prefix_len + dot_reserve));
            let mut nested = prefix;
            if tab.active {
                nested.push_str(&paint(color, "1", &label));
            } else {
                nested.push_str(&label);
            }
            nested.push(' ');
            nested.push_str(&paint_code(color, theme, code, dot));
            hits.push(HitRow::whole_row(
                lines.len(),
                PanelTarget::Switch {
                    session_id: session.session_id.clone(),
                    window_id: tab.window_id.clone(),
                },
            ));
            lines.push(nested);
        }
    }
    lines.push(String::new());
}

pub(crate) fn agent_rank(state: Option<&str>) -> u8 {
    state.map(|raw| status_badge(raw).rank).unwrap_or(5)
}

/// Compute the most urgent raw state in a node's subtree (self included).
/// `None` only when no node in the subtree reports a status.
pub(crate) fn agent_rollups(agents: &[AgentView], children: &[Vec<usize>]) -> Vec<Option<String>> {
    fn walk(
        idx: usize,
        agents: &[AgentView],
        children: &[Vec<usize>],
        seen: &mut HashSet<usize>,
        out: &mut [Option<String>],
    ) -> Option<String> {
        if !seen.insert(idx) {
            return None;
        }
        let mut best = agents[idx].status.clone();
        let mut best_rank = agent_rank(best.as_deref());
        for &child in &children[idx] {
            let Some(candidate) = walk(child, agents, children, seen, out) else {
                continue;
            };
            let rank = agent_rank(Some(candidate.as_str()));
            if rank < best_rank {
                best = Some(candidate);
                best_rank = rank;
            }
        }
        out[idx] = best.clone();
        best
    }
    let mut out = vec![None; agents.len()];
    for idx in 0..agents.len() {
        let mut seen = HashSet::new();
        walk(idx, agents, children, &mut seen, &mut out);
    }
    out
}

pub(crate) fn subtree_has_blocked(
    idx: usize,
    agents: &[AgentView],
    children: &[Vec<usize>],
    seen: &mut HashSet<usize>,
) -> bool {
    for &child in &children[idx] {
        if !seen.insert(child) {
            continue;
        }
        if agents[child]
            .status
            .as_deref()
            .is_some_and(|state| status_badge(state).rank == 0)
            || subtree_has_blocked(child, agents, children, seen)
        {
            return true;
        }
    }
    false
}

pub(crate) struct AgentRenderer<'a> {
    pub(crate) agents: &'a [AgentView],
    pub(crate) children: &'a [Vec<usize>],
    pub(crate) rollups: &'a [Option<String>],
    pub(crate) details: &'a [Option<String>],
    pub(crate) color: bool,
    pub(crate) width: usize,
    pub(crate) collapsed: &'a HashSet<String>,
    pub(crate) kitty_logos: bool,
    pub(crate) theme: Theme,
    pub(crate) lines: &'a mut Vec<String>,
    pub(crate) hits: &'a mut Vec<HitRow>,
}

impl<'a> AgentRenderer<'a> {
    pub(crate) fn render_node(
        &mut self,
        idx: usize,
        ancestors_last: &[bool],
        connector: Option<bool>,
        is_last_sibling: bool,
    ) {
        let agent = self.agents[idx].clone();
        let kids = &self.children[idx];
        let color = self.color;
        let width = self.width;
        let forced_open = !kids.is_empty()
            && subtree_has_blocked(idx, self.agents, self.children, &mut HashSet::new());
        let fold_key = format!(
            "agent:{}",
            agent.block_id.as_deref().unwrap_or(&agent.window_id)
        );
        let folded = !kids.is_empty() && !forced_open && self.collapsed.contains(&fold_key);

        // Quiet rounded branches read as a tree instead of a stack of
        // glyphs: the last child gets a curved elbow, middle children get a
        // tee, and ancestor guides use a thin vertical bar. Guides stay dim
        // so the agent title remains the brightest thing on the row.
        let mut tree_plain = String::from("  ");
        let mut tree_painted = String::from("  ");
        for &last in ancestors_last {
            let guide = if last { "  " } else { "│ " };
            tree_plain.push_str(guide);
            if last {
                tree_painted.push_str(guide);
            } else {
                tree_painted.push_str(&paint(color, "2", guide));
            }
        }
        if let Some(last) = connector {
            let branch = if last { "╰─" } else { "├─" };
            tree_plain.push_str(branch);
            tree_painted.push_str(&paint(color, "2", branch));
        }
        let marker = if kids.is_empty() {
            " "
        } else if folded {
            "▸"
        } else {
            "▾"
        };
        let marker_col = crate::render::visible_len(&tree_plain);
        let prefix_plain_len = marker_col + 2 + 3;
        let (logo, _logo_width) = logo_prefix(color, &agent.logo, self.kitty_logos, self.theme);
        let marker_painted = if marker == " " {
            " ".to_string()
        } else {
            paint(color, "2", marker)
        };
        let prefix = format!("{tree_painted}{marker_painted} {logo}");

        let title_text = agent
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(&agent.label);
        let title_lower = title_text.to_ascii_lowercase();
        let agent_label = agent
            .logo
            .label()
            .filter(|name| !title_lower.contains(&name.to_ascii_lowercase()));
        let age = agent
            .first_seen
            .map(|seen| format_age(unix_now_secs().saturating_sub(seen)));
        let rolled = self.rollups[idx].as_deref();
        let badge = rolled.map(status_badge);
        let badge_text = badge
            .as_ref()
            .map(|badge| format!("{} {}", badge.mark, badge.label));
        let badge_code = badge.as_ref().map(|badge| badge.color).unwrap_or("2");
        let hidden_children = if folded {
            let mut seen = HashSet::new();
            fn count_descendants(
                idx: usize,
                children: &[Vec<usize>],
                seen: &mut HashSet<usize>,
            ) -> usize {
                let mut n = 0;
                for &child in &children[idx] {
                    if seen.insert(child) {
                        n += 1 + count_descendants(child, children, seen);
                    }
                }
                n
            }
            let count = count_descendants(idx, self.children, &mut seen);
            Some(format!("+{count}"))
        } else {
            None
        };

        let make_parts = |keep_agent: bool, keep_age: bool| {
            let mut parts: Vec<(String, &str)> = Vec::new();
            if let Some(hidden) = &hidden_children {
                parts.push((hidden.clone(), "2"));
            }
            if keep_agent && let Some(label) = agent_label {
                parts.push((label.to_string(), "2"));
            }
            if keep_age && let Some(age) = &age {
                parts.push((age.clone(), "2"));
            }
            if let Some(badge_text) = &badge_text {
                parts.push((badge_text.clone(), badge_code));
            }
            parts
        };
        let candidates = [(true, true), (false, true), (true, false), (false, false)];
        let min_title = 8usize.min(crate::render::visible_len(title_text));
        let mut meta_parts: Vec<(String, &str)> = Vec::new();
        for (keep_agent, keep_age) in candidates {
            let parts = make_parts(keep_agent, keep_age);
            let plain = parts
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let meta_len = crate::render::visible_len(&plain);
            if !plain.is_empty() && prefix_plain_len + min_title + 2 + meta_len <= width {
                meta_parts = parts;
                break;
            }
        }
        let meta_plain = meta_parts
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let meta_painted = meta_parts
            .iter()
            .map(|(text, code)| paint_code(color, self.theme, code, text))
            .collect::<Vec<_>>()
            .join(" ");
        let meta_len = crate::render::visible_len(&meta_plain);
        let reserve = if meta_plain.is_empty() {
            0
        } else {
            meta_len + 2
        };
        let label = cut_to(title_text, width.saturating_sub(prefix_plain_len + reserve));
        let mut row = prefix;
        if agent.active {
            row.push_str(&paint(color, "1", &label));
        } else {
            row.push_str(&label);
        }
        let row = if reserve > 0 {
            with_painted_meta(color, row, &meta_plain, &meta_painted, width)
        } else {
            row
        };
        let row_index = self.lines.len();
        if !kids.is_empty() {
            self.hits.push(HitRow::span(
                row_index,
                marker_col,
                (marker_col + 1).min(width.max(1)),
                PanelTarget::FoldAgent {
                    block_id: agent
                        .block_id
                        .clone()
                        .unwrap_or_else(|| agent.window_id.clone()),
                },
            ));
        }
        let target = match &agent.block_id {
            Some(block_id) => PanelTarget::FocusBlock {
                session_id: agent.session_id.clone(),
                window_id: agent.window_id.clone(),
                block_id: block_id.clone(),
            },
            None => PanelTarget::Switch {
                session_id: agent.session_id.clone(),
                window_id: agent.window_id.clone(),
            },
        };
        self.hits.push(HitRow::whole_row(row_index, target));
        self.lines.push(row);
        if let Some(detail) = self.details[idx].as_deref() {
            // The sub-row sits between this row and whatever renders below
            // it — this agent's children, or its next sibling — so it
            // repeats the tree guides those rows draw at the same columns:
            // the ancestor bars, this agent's own branch bar when a
            // sibling follows, and the marker-column bar its children hang
            // from. Without them the elbow on the row below floats
            // detached from the tree.
            let mut guide_plain = String::from("  ");
            let mut guide_painted = String::from("  ");
            for &last in ancestors_last {
                let guide = if last { "  " } else { "│ " };
                guide_plain.push_str(guide);
                if last {
                    guide_painted.push_str(guide);
                } else {
                    guide_painted.push_str(&paint(color, "2", guide));
                }
            }
            match connector {
                // Siblings below hang from this agent's branch: keep the
                // bar so their elbows stay attached to it.
                Some(false) => {
                    guide_plain.push_str("│ ");
                    guide_painted.push_str(&paint(color, "2", "│ "));
                }
                Some(true) => {
                    guide_plain.push_str("  ");
                    guide_painted.push_str("  ");
                }
                None => {}
            }
            // Children hang from the marker column; a next root hangs its
            // branch there too, since a root's marker column is also the
            // column the next root's elbow starts from.
            let children_below = !kids.is_empty() && !folded;
            let next_root_below = connector.is_none() && !is_last_sibling;
            if children_below || next_root_below {
                guide_plain.push_str("│ ");
                guide_painted.push_str(&paint(color, "2", "│ "));
            }
            // Same text column as before the guides existed: the detail
            // stays one tree level deeper than the agent's marker.
            let indent_cols = marker_col + 4;
            let pad = indent_cols.saturating_sub(crate::render::visible_len(&guide_plain));
            let available = width.saturating_sub(indent_cols);
            if available > 0 {
                let text = cut_to(detail, available);
                self.lines.push(format!(
                    "{}{}{}",
                    guide_painted,
                    " ".repeat(pad),
                    paint(color, "2", &text)
                ));
            }
        }
        if folded {
            return;
        }
        let child_ancestors: Vec<bool> = if connector.is_some() {
            let mut next = ancestors_last.to_vec();
            next.push(is_last_sibling);
            next
        } else {
            Vec::new()
        };
        for (child_index, &child) in kids.iter().enumerate() {
            let last = child_index + 1 == kids.len();
            self.render_node(child, &child_ancestors, Some(last), last);
        }
    }
}

/// The AGENTS section: one row per agent block, grouped by urgency, with
/// parent-child helper trees when Rex reports `parent_block_id`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_agents(
    sessions: &[PanelSession],
    history: &crate::history::HistoryFeed,
    color: bool,
    width: usize,
    collapsed: &HashSet<String>,
    kitty_logos: bool,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    theme: Theme,
) {
    let agents = collect_agents(sessions);
    lines.push(with_meta(
        color,
        section_header(color, "AGENTS"),
        &agents.len().to_string(),
        width,
    ));
    if agents.is_empty() {
        lines.push(paint(color, "2", &cut_to("  No agents", width)));
        lines.push(String::new());
        return;
    }
    let index_by_block: HashMap<&str, usize> = agents
        .iter()
        .enumerate()
        .filter_map(|(idx, agent)| agent.block_id.as_deref().map(|id| (id, idx)))
        .collect();
    let mut parent_of: Vec<Option<usize>> = vec![None; agents.len()];
    for (idx, agent) in agents.iter().enumerate() {
        if let Some(parent) = agent.parent_block_id.as_deref()
            && let Some(&parent_idx) = index_by_block.get(parent)
            && parent_idx != idx
        {
            parent_of[idx] = Some(parent_idx);
        }
    }
    // Break any parent cycle inserted by bad/old data: such nodes become
    // roots instead of disappearing or recursing forever.
    loop {
        let mut changed = false;
        for idx in 0..agents.len() {
            let mut seen = HashSet::new();
            let mut cur = parent_of[idx];
            while let Some(node) = cur {
                if node == idx {
                    parent_of[idx] = None;
                    changed = true;
                    break;
                }
                if !seen.insert(node) {
                    break;
                }
                cur = parent_of[node];
            }
        }
        if !changed {
            break;
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); agents.len()];
    let mut roots = Vec::new();
    for (idx, parent) in parent_of.iter().enumerate() {
        match parent {
            Some(p) => children[*p].push(idx),
            None => roots.push(idx),
        }
    }
    let rollups = agent_rollups(&agents, &children);
    roots.sort_by_key(|&idx| status_group(rollups[idx].as_deref()).rank);
    let show_groups = width >= SESSION_GROUP_MIN_WIDTH;
    let mut groups: Vec<(StatusGroup, Vec<usize>)> = Vec::new();
    for root in roots {
        let group = status_group(rollups[root].as_deref());
        if let Some((_, members)) = groups.last_mut().filter(|(g, _)| g.rank == group.rank) {
            members.push(root);
        } else {
            groups.push((group, vec![root]));
        }
    }
    let details: Vec<Option<String>> = agents
        .iter()
        .map(|agent| live_session_detail(agent, history))
        .collect();
    let mut renderer = AgentRenderer {
        agents: &agents,
        children: &children,
        rollups: &rollups,
        details: &details,
        color,
        width,
        collapsed,
        kitty_logos,
        theme,
        lines,
        hits,
    };
    for (group_index, (group, members)) in groups.iter().enumerate() {
        if show_groups {
            if group_index > 0 {
                renderer.lines.push(String::new());
            }
            renderer
                .lines
                .push(paint(color, "2", &cut_to(group.title, width)));
        } else if group_index > 0 {
            renderer.lines.push(String::new());
        }
        for (member_index, &root) in members.iter().enumerate() {
            let last = member_index + 1 == members.len();
            renderer.render_node(root, &[], None, last);
        }
    }
    lines.push(String::new());
}

/// The scrollable middle content of Tab1: SESSIONS and PROJECTS, each with
/// row-relative hit targets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn workspace_content(
    model: &PanelModel,
    color: bool,
    width: usize,
    collapsed: &HashSet<String>,
    project_open: &HashMap<String, bool>,
    kitty_logos: bool,
    history: &crate::history::HistoryFeed,
    theme: Theme,
    sidebar_sections: &[SidebarSection],
) -> (Vec<String>, Vec<HitRow>) {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut hits: Vec<HitRow> = Vec::new();

    for section in sidebar_sections {
        match section {
            SidebarSection::Spaces => {
                if let Some(sessions) = &model.sessions {
                    push_blank_before(&mut lines);
                    render_spaces(
                        sessions,
                        color,
                        width,
                        collapsed,
                        kitty_logos,
                        &mut lines,
                        &mut hits,
                        theme,
                    );
                }
            }
            SidebarSection::Agents => {
                if let Some(sessions) = &model.sessions {
                    push_blank_before(&mut lines);
                    render_agents(
                        sessions,
                        history,
                        color,
                        width,
                        collapsed,
                        kitty_logos,
                        &mut lines,
                        &mut hits,
                        theme,
                    );
                }
            }
            SidebarSection::History => {
                if !history.rows.is_empty() {
                    push_blank_before(&mut lines);
                    render_history(
                        history,
                        color,
                        width,
                        collapsed,
                        kitty_logos,
                        &mut lines,
                        &mut hits,
                        theme,
                    );
                }
            }
            SidebarSection::Projects => {
                push_blank_before(&mut lines);
                render_projects(
                    model,
                    color,
                    width,
                    project_open,
                    &mut lines,
                    &mut hits,
                    theme,
                );
            }
            SidebarSection::Usage => {
                if history.today.sessions > 0 || !history.today.per_agent.is_empty() {
                    push_blank_before(&mut lines);
                    render_usage(&history.today, color, width, kitty_logos, &mut lines, theme);
                }
            }
        }
    }

    (lines, hits)
}

fn push_blank_before(lines: &mut Vec<String>) {
    if lines.last().is_some_and(|line| !line.is_empty()) {
        lines.push(String::new());
    }
}

#[allow(clippy::too_many_arguments)]
fn render_history(
    history: &crate::history::HistoryFeed,
    color: bool,
    width: usize,
    collapsed: &HashSet<String>,
    kitty_logos: bool,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    theme: Theme,
) {
    lines.push(with_meta(
        color,
        section_header(color, "HISTORY"),
        &history.rows.len().to_string(),
        width,
    ));
    let now = crate::history::now_secs();
    // The reserved `history` key in the fold set marks the preview
    // expanded: the fold set is the storage of this memory-only
    // toggle, like the session and agent folds. Expanded shows every
    // row the feed carries; collapsed keeps the five-row preview.
    let expanded = collapsed.contains("history");
    let limit = if expanded { history.rows.len() } else { 5 };
    let preview = history_preview(&history.rows, limit);
    let shown = preview.len();
    for session in preview {
        let logo = crate::history::history_logo(session);
        let agent = logo.label().unwrap_or("Agent");
        let (logo, _logo_width) = logo_prefix(color, &logo, kitty_logos, theme);
        let prefix = format!("  {logo}");
        let mut meta = format!(
            "{} {}",
            agent,
            crate::history::last_active_age(session, now)
        );
        if let Some(model) = session
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            meta.push_str(&format!(" · {model}"));
        }
        let meta_len = crate::render::visible_len(&meta);
        let reserve = if 5 + 2 + meta_len <= width.saturating_sub(1) {
            meta_len + 2
        } else {
            0
        };
        let label = cut_to(&session.title, width.saturating_sub(5 + reserve));
        let row = format!("{prefix}{label}");
        let row = if reserve > 0 {
            with_meta(color, row, &meta, width)
        } else {
            row
        };
        let row_index = lines.len();
        lines.push(row);
        hits.push(HitRow::whole_row(
            row_index,
            PanelTarget::OpenHistory {
                agent: session.agent.clone(),
                id: session.id.clone(),
                cwd: session.cwd.clone(),
            },
        ));
    }
    let hidden = history.rows.len() - shown;
    if hidden > 0 || expanded {
        let more_index = lines.len();
        let text = if expanded {
            "  ◂ show fewer"
        } else {
            &format!("  +{hidden} more")
        };
        lines.push(paint(color, "2", &cut_to(text, width)));
        hits.push(HitRow::whole_row(more_index, PanelTarget::MoreHistory));
    }
    lines.push(String::new());
}

#[allow(clippy::too_many_arguments)]
fn render_projects(
    model: &PanelModel,
    color: bool,
    width: usize,
    project_open: &HashMap<String, bool>,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    theme: Theme,
) {
    lines.push(with_meta(
        color,
        section_header(color, "PROJECTS"),
        &model.projects.len().to_string(),
        width,
    ));
    if model.projects.is_empty() {
        lines.push(paint(
            color,
            "2",
            &cut_to("  No registered projects", width),
        ));
    } else {
        for project in &model.projects {
            let selected = Some(project.name.as_str()) == model.selected_name.as_deref();
            let has_repos = !project.repos.is_empty();
            let open = project_open.get(&project.name).copied().unwrap_or(selected);
            let marker = if !has_repos {
                "·"
            } else if open {
                "▾"
            } else {
                "▸"
            };
            let folder = crate::icons::icon_for("folder", true, open && has_repos);
            let row_index = lines.len();
            let mut plain_label = project.name.clone();
            if !project.available {
                plain_label.push_str(" (unavailable)");
            }
            let meta = aggregate_modified(&project.repos)
                .filter(|n| *n > 0)
                .map(|n| format!("{n} modified"))
                .unwrap_or_default();
            let meta_len = crate::render::visible_len(&meta);
            let reserve = if meta.is_empty() {
                0
            } else if 6 + 2 + meta_len <= width {
                meta_len + 2
            } else {
                0
            };
            let label = cut_to(&plain_label, width.saturating_sub(6 + reserve));
            let mut row = format!(
                "  {} {} ",
                paint(color, "2", marker),
                paint_rgb(color, theme, folder.rgb, folder.glyph)
            );
            if selected {
                row.push_str(&paint(color, "1", &label));
            } else {
                row.push_str(&label);
            }
            let row = if reserve > 0 {
                with_meta_code(color, theme, row, &meta, "33", width)
            } else {
                row
            };
            lines.push(row);
            if has_repos {
                hits.push(HitRow::span(
                    row_index,
                    2,
                    4.min(width),
                    PanelTarget::ToggleProject {
                        name: project.name.clone(),
                    },
                ));
                if width > 0 {
                    hits.push(HitRow::span(
                        row_index,
                        0,
                        2.min(width),
                        PanelTarget::SelectProject {
                            name: project.name.clone(),
                        },
                    ));
                }
                if width > 4 {
                    hits.push(HitRow::span(
                        row_index,
                        4,
                        width,
                        PanelTarget::SelectProject {
                            name: project.name.clone(),
                        },
                    ));
                }
            } else {
                hits.push(HitRow::whole_row(
                    row_index,
                    PanelTarget::SelectProject {
                        name: project.name.clone(),
                    },
                ));
            }
            if !(open && has_repos) {
                continue;
            }
            for repo in &project.repos {
                let repo_row = lines.len();
                let git = crate::icons::git_icon();
                let prefix = format!("    {} ", paint_rgb(color, theme, git.rgb, git.glyph));
                let prefix_len = 6;
                let meta = repo
                    .dirty
                    .filter(|n| *n > 0)
                    .map(|n| format!("{n} modified"))
                    .unwrap_or_default();
                let meta_len = crate::render::visible_len(&meta);
                let reserve = if meta.is_empty() {
                    0
                } else if prefix_len + 2 + meta_len <= width {
                    meta_len + 2
                } else {
                    0
                };
                let room = width.saturating_sub(prefix_len + reserve);
                let repo_name = sanitize_terminal_text(&repo.name);
                let branch_info =
                    repo_branch_text(repo).map(|(text, code)| (sanitize_terminal_text(text), code));
                let name_len = crate::render::visible_len(&repo_name);
                let branch_len = branch_info
                    .as_ref()
                    .map(|(text, _)| crate::render::visible_len(text))
                    .unwrap_or(0);
                let mut name_part = repo_name.clone();
                let mut branch_part: Option<(String, &str)> = None;
                if let Some((branch, branch_code)) = branch_info {
                    if name_len + 1 + branch_len <= room {
                        branch_part = Some((branch, branch_code));
                    } else if room >= 1 + branch_len + 4 {
                        name_part = cut_to(&repo_name, room - 1 - branch_len);
                        branch_part = Some((branch, branch_code));
                    }
                }
                if branch_part.is_none() {
                    name_part = cut_to(&name_part, room);
                }
                let mut nested = prefix;
                nested.push_str(&name_part);
                if let Some((branch, branch_code)) = branch_part {
                    nested.push(' ');
                    nested.push_str(&paint_code(color, theme, branch_code, &branch));
                }
                let nested = if reserve > 0 {
                    with_meta_code(color, theme, nested, &meta, "33", width)
                } else {
                    nested
                };
                hits.push(HitRow::whole_row(
                    repo_row,
                    PanelTarget::OpenRepo {
                        project: project.name.clone(),
                        repo: repo.name.clone(),
                    },
                ));
                lines.push(nested);
            }
        }
    }
}

fn render_usage(
    today: &crate::history::TodaySummary,
    color: bool,
    width: usize,
    kitty_logos: bool,
    lines: &mut Vec<String>,
    theme: Theme,
) {
    lines.push(with_meta(
        color,
        section_header(color, "USAGE"),
        &today.per_agent.len().to_string(),
        width,
    ));
    if today.sessions > 0 {
        let agents = today.agents;
        let agent_label = if agents == 1 { "agent" } else { "agents" };
        let mut text = format!(
            "  today · {agents} {agent_label} · {} tok",
            format_tokens(today.tokens)
        );
        // Magpie gateway credits are real billing across routed providers;
        // when present today, prefer them over the native-only cost sum
        // (never add both: routed requests would be counted twice).
        let today_cost = today
            .magpie_credits
            .filter(|credits| *credits > 0.0)
            .or(today.cost);
        if let Some(cost) = today_cost {
            text.push_str(&format!(" · {}", format_cost(cost)));
        }
        lines.push(paint(color, "2", &cut_to(&text, width)));
    }
    for usage in &today.per_agent {
        let logo = crate::history::history_logo_for_agent(&usage.agent);
        let label = logo.label().unwrap_or(usage.agent.as_str());
        let (logo, _logo_width) = logo_prefix(color, &logo, kitty_logos, theme);
        let mut parts: Vec<String> = Vec::new();
        if usage.tokens > 0 {
            parts.push(format!("{} tok", format_tokens(usage.tokens)));
        }
        if usage.cost > 0.0 {
            parts.push(format_cost(usage.cost));
        }
        let meta = parts.join(" · ");
        let meta_len = crate::render::visible_len(&meta);
        let reserve = if !meta.is_empty() && 5 + 2 + meta_len <= width.saturating_sub(1) {
            meta_len + 2
        } else {
            0
        };
        let label = cut_to(label, width.saturating_sub(5 + reserve));
        let row = format!("  {logo}{label}");
        let row = if reserve > 0 {
            with_meta(color, row, &meta, width)
        } else {
            row
        };
        lines.push(row);
    }
}

/// Cut `text` to `width` columns, ending in `…` when it had to be cut.
/// `text` must be unpainted: the caller paints the result, so no colour is
/// left unterminated by the ellipsis.
///
/// The frame is home-anchored and the click mapping is row-based, so a line
/// that wraps silently shifts every row below it by one and sends a click to
/// the wrong row. The file view's rows are the ones that can be longer than
/// the pane (a path, a source line), so they are cut here rather than left to
/// the terminal.
pub(crate) fn cut_to(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let text = sanitize_terminal_text(text);
    if crate::render::visible_len(&text) <= width {
        return text;
    }
    // The ellipsis takes one cell of the width it is added to. Stop at the
    // last whole character that fits; a wide CJK glyph is never split in
    // half, since half a glyph would still occupy two cells on screen and
    // wrap the row.
    let room = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let cells = crate::render::visible_len(&c.to_string());
        if used + cells > room {
            break;
        }
        out.push(c);
        used += cells;
    }
    out.push('…');
    out
}

/// Cut `text` to `width` columns preferring a word boundary. When it has to
/// be shortened, the prefix ends at the last space that leaves room for the
/// trailing `…`; a single long token falls back to `cut_to`'s character cut.
/// Multibyte glyphs are never split.
pub(crate) fn cut_word(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let text = sanitize_terminal_text(text);
    if crate::render::visible_len(&text) <= width {
        return text;
    }
    let room = width - 1;
    let mut used = 0usize;
    let mut last_space: Option<usize> = None;
    for (byte_index, c) in text.char_indices() {
        let cells = crate::render::visible_len(&c.to_string());
        if used + cells > room {
            break;
        }
        if c == ' ' {
            last_space = Some(byte_index);
        }
        used += cells;
    }
    if let Some(byte_index) = last_space {
        let prefix = text[..byte_index].trim_end_matches(' ');
        if !prefix.is_empty() {
            return format!("{prefix}…");
        }
    }
    cut_to(&text, width)
}

/// Fit a plugin subtitle into `budget` cells. Subtitles separate fields with
/// `" · "`; when the full text does not fit, trailing fields are dropped one
/// at a time (keeping the first) and a trailing `…` marks the omission when
/// it fits. A single field that still does not fit is cut at a word boundary.
fn fit_subtitle(text: &str, budget: usize) -> String {
    let text = crate::render::sanitize_plugin_text(text);
    if crate::render::visible_len(&text) <= budget {
        return text;
    }
    let segments: Vec<&str> = text.split(" · ").collect();
    if segments.len() == 1 {
        return cut_word(&text, budget);
    }
    for keep in (1..segments.len()).rev() {
        let joined = segments[..keep].join(" · ");
        let len = crate::render::visible_len(&joined);
        if len <= budget {
            let mut out = joined;
            if len < budget {
                out.push('…');
            }
            return out;
        }
    }
    cut_word(segments[0], budget)
}

/// The file view's header: the home-contracted path (`~/VSCode/...`), cut
/// from the middle when it is wider than the pane so the trailing file name
/// survives and the line cannot wrap.
pub(crate) fn file_path_header(color: bool, path: &std::path::Path, rule_width: usize) -> String {
    let shown = crate::render::contract_home(path);
    paint(color, "2", &fit_path(&shown, rule_width))
}

/// Fit `path` into `width` cells, keeping its leading `~/` (or root) and its
/// tail behind an ellipsis when it has to be shortened.
pub(crate) fn fit_path(path: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let path = sanitize_terminal_text(path);
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= width {
        return path;
    }
    if width == 1 {
        return "…".to_string();
    }
    let head_len = if path.starts_with("~/") && width >= 4 {
        2
    } else {
        1
    };
    let tail_len = width.saturating_sub(head_len + 1);
    let head: String = chars.iter().take(head_len).collect();
    let tail: String = chars
        .iter()
        .skip(chars.len().saturating_sub(tail_len))
        .collect();
    format!("{head}…{tail}")
}

/// The dirty marker on the Repository header in Tab3.
pub(crate) const DIRTY_MARKER: &str = "●";

/// Paint the compact graph prefix of a Tab3 commit row, coloring each glyph
/// by its lane. `graph_lanes` is parallel to `graph`; older fixtures without
/// lane metadata fall back to the cell column (every lane is two cells).
fn paint_compact_graph(palette: Palette, row: &GitCommitRow) -> String {
    let mut out = String::new();
    for (index, ch) in row.graph.chars().enumerate() {
        if ch == ' ' {
            out.push(' ');
        } else if ch == '…' {
            out.push_str(&palette.dim("…"));
        } else {
            let lane = row
                .graph_lanes
                .get(index)
                .copied()
                .flatten()
                .unwrap_or((index / 2) as u16);
            out.push_str(&palette.lane(lane, &ch.to_string()));
        }
    }
    out
}

/// The REPOSITORY header's second line: branch (or detached SHA / unborn
/// branch), dirty change count, and upstream arrows, dropping the least
/// important segments before the branch itself when the pane is narrow.
fn render_git_head_line(info: &GitHeaderInfo, palette: Palette, width: usize) -> String {
    let (branch_plain, branch_painted) = match info.head_kind {
        GitHeadKind::Unborn => {
            let name = info.head.strip_prefix("unborn ").unwrap_or(&info.head);
            let plain = format!("  {name} (no commits)");
            let painted = palette.dim(&plain);
            (plain, painted)
        }
        GitHeadKind::Detached => {
            let plain = format!("  {}", info.head);
            let painted = palette.sha(&plain);
            (plain, painted)
        }
        GitHeadKind::Branch => {
            let plain = format!("  {}", info.head);
            let painted = palette.branch(true, &plain);
            (plain, painted)
        }
    };
    let branch_len = crate::render::visible_len(&branch_plain);
    if branch_len > width {
        return palette.meta(&cut_to(&branch_plain, width));
    }
    let (changes_plain, changes_painted) = if info.dirty {
        let plain = format!("  {DIRTY_MARKER} {} changes", info.changes.total());
        let painted = palette.notice(NoticeKind::Waiting, &plain);
        (plain, painted)
    } else {
        (String::new(), String::new())
    };
    let (upstream_plain, upstream_painted) = match info.upstream {
        Some((ahead, behind)) if ahead > 0 || behind > 0 => {
            let plain = format!("  ↑{ahead} ↓{behind}");
            let painted = palette.meta(&plain);
            (plain, painted)
        }
        _ => (String::new(), String::new()),
    };
    let changes_len = crate::render::visible_len(&changes_plain);
    let upstream_len = crate::render::visible_len(&upstream_plain);
    if branch_len + changes_len + upstream_len <= width {
        format!("{branch_painted}{changes_painted}{upstream_painted}")
    } else if branch_len + upstream_len <= width {
        format!("{branch_painted}{upstream_painted}")
    } else {
        branch_painted
    }
}

/// Right-hand stats for one change row: `+a −d`, `bin`, or nothing for an
/// untracked file or one whose diff stats are unknown.
fn git_change_stats(row: &GitChangeRow, palette: Palette) -> (String, String) {
    if row.side == GitChangeSide::Untracked {
        return (String::new(), String::new());
    }
    if row.binary {
        return ("bin".to_string(), palette.meta("bin"));
    }
    match (row.additions, row.deletions) {
        (Some(additions), Some(deletions)) => {
            let plus = format!("+{additions}");
            let minus = format!("−{deletions}");
            let plain = format!("{plus} {minus}");
            let painted = format!("{} {}", palette.plus(&plus), palette.minus(&minus));
            (plain, painted)
        }
        (Some(additions), None) => {
            let plus = format!("+{additions}");
            let painted = palette.plus(&plus);
            (plus, painted)
        }
        (None, Some(deletions)) => {
            let minus = format!("−{deletions}");
            let painted = palette.minus(&minus);
            (minus, painted)
        }
        (None, None) => (String::new(), String::new()),
    }
}

fn render_git_changes(
    info: &GitHeaderInfo,
    palette: Palette,
    width: usize,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
) {
    let changes = &info.changes;
    if changes.total() == 0 {
        lines.push(palette.dim(&cut_to("  working tree clean", width)));
        return;
    }
    let selected = changes.selected_file.as_deref();
    let selected_side = changes.selected_side;
    let groups = [
        (GitChangeSide::Staged, changes.staged, "Staged"),
        (GitChangeSide::Unstaged, changes.unstaged, "Unstaged"),
        (GitChangeSide::Untracked, changes.untracked, "Untracked"),
        (GitChangeSide::Conflicted, changes.conflicted, "Conflicted"),
    ];
    const MAX_ROWS: usize = 10;
    let mut shown = 0usize;
    for (side, count, label) in groups {
        if count == 0 || shown >= MAX_ROWS {
            continue;
        }
        lines.push(palette.dim(&cut_to(&format!("  {label}"), width)));
        for row in changes.files.iter().filter(|row| row.side == side) {
            if shown >= MAX_ROWS {
                break;
            }
            let row_index = lines.len();
            // `    ` + kind + `  `
            let prefix_len = 7usize;
            let (stats_plain, stats_painted) = git_change_stats(row, palette);
            let stats_len = crate::render::visible_len(&stats_plain);
            let include_stats = stats_len > 0 && width >= prefix_len + stats_len + 3;
            let budget = if include_stats {
                width - prefix_len - stats_len - 2
            } else {
                width.saturating_sub(prefix_len)
            };
            let display = row.display_path();
            let fitted = fit_path(&display, budget);
            let line = if prefix_len > width {
                palette.meta(&cut_to(&format!("    {}  {display}", row.kind), width))
            } else {
                let path = if selected == Some(row.path.as_str()) && selected_side == Some(row.side)
                {
                    palette.bold(&fitted)
                } else {
                    fitted.clone()
                };
                let mut line = format!(
                    "    {}  {path}",
                    palette.change(row.kind, &row.kind.to_string())
                );
                if include_stats {
                    let used = prefix_len + crate::render::visible_len(&fitted) + stats_len;
                    line.push_str(&" ".repeat(width.saturating_sub(used)));
                    line.push_str(&stats_painted);
                }
                line
            };
            lines.push(line);
            hits.push(HitRow::whole_row(
                row_index,
                PanelTarget::OpenGitFile {
                    repo: info.root.clone(),
                    path: row.path.clone(),
                    side: row.side,
                },
            ));
            shown += 1;
        }
    }
    let hidden = changes.total().saturating_sub(shown);
    if hidden > 0 {
        let row_index = lines.len();
        lines.push(palette.dim(&cut_to(&format!("  +{hidden} more"), width)));
        hits.push(HitRow::whole_row(
            row_index,
            PanelTarget::OpenGit {
                repo: info.root.clone(),
            },
        ));
    }
}

fn render_git_commits(
    info: &GitHeaderInfo,
    commits: &[&GitCommitRow],
    palette: Palette,
    width: usize,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
) {
    let now = chrono::Utc::now().timestamp();
    let rels: Vec<String> = commits
        .iter()
        .map(|row| panel_rel_time(now, row.author_time))
        .collect();
    let show_time = width >= 26;
    let time_col = rels
        .iter()
        .map(|rel| crate::render::visible_len(rel))
        .max()
        .unwrap_or(0)
        .max(3);
    for (index, row) in commits.iter().enumerate() {
        let highlighted = info
            .selected_sha
            .as_deref()
            .map_or(index == 0, |sha| row.oid == sha);
        let subject = sanitize_terminal_text(&row.subject);
        let graph_len = crate::render::visible_len(&row.graph);
        let prefix_len = 2 + graph_len + 1;
        let rel = &rels[index];
        let row_index = lines.len();
        let line = if prefix_len >= width {
            let plain = format!("  {} {subject}", row.graph);
            palette.meta(&cut_to(&plain, width))
        } else {
            let subject_budget = if show_time {
                width.saturating_sub(prefix_len + 1 + time_col)
            } else {
                width - prefix_len
            };
            let fitted = cut_to(&subject, subject_budget);
            let mut line = String::from("  ");
            line.push_str(&paint_compact_graph(palette, row));
            line.push(' ');
            if highlighted {
                line.push_str(&palette.bold(&fitted));
            } else {
                line.push_str(&fitted);
            }
            if show_time {
                let used = prefix_len + crate::render::visible_len(&fitted);
                let pad = width.saturating_sub(used + crate::render::visible_len(rel));
                line.push_str(&" ".repeat(pad));
                line.push_str(&palette.meta(rel));
            }
            line
        };
        lines.push(line);
        hits.push(HitRow::whole_row(
            row_index,
            PanelTarget::OpenGitCommit {
                repo: info.root.clone(),
                oid: row.oid.clone(),
            },
        ));
    }
}

/// BRANCHES order: current first, then other locals by committer date, then
/// remotes by committer date.
fn ordered_branches(info: &GitHeaderInfo) -> Vec<&GitBranchRow> {
    let mut current = Vec::new();
    let mut locals = Vec::new();
    let mut remotes = Vec::new();
    for branch in &info.branches {
        if branch.current {
            current.push(branch);
        } else if branch.remote {
            remotes.push(branch);
        } else {
            locals.push(branch);
        }
    }
    locals.sort_by_key(|branch| std::cmp::Reverse(branch.commit_time));
    remotes.sort_by_key(|branch| std::cmp::Reverse(branch.commit_time));
    current.into_iter().chain(locals).chain(remotes).collect()
}

/// WORKTREES order: current worktree first, then by most recent HEAD commit
/// date (ties by path).
fn ordered_worktrees(info: &GitHeaderInfo) -> Vec<&GitWorktreeRow> {
    let mut worktrees: Vec<&GitWorktreeRow> = info.worktrees.iter().collect();
    worktrees.sort_by(|left, right| {
        right
            .is_current
            .cmp(&left.is_current)
            .then_with(|| right.head_time.cmp(&left.head_time))
            .then_with(|| left.path.cmp(&right.path))
    });
    worktrees
}

fn submodule_chip(
    entry: &rex_explorer_core::git::submodule::SubmoduleEntry,
) -> (String, Style<'static>) {
    use rex_explorer_core::git::submodule::SubmoduleState;
    if entry.not_checked {
        return ("not checked".to_string(), Style::Meta);
    }
    match entry.state {
        SubmoduleState::Conflict => ("conflict".to_string(), Style::Notice(NoticeKind::Error)),
        SubmoduleState::Uninitialized => ("uninitialized".to_string(), Style::Dim),
        SubmoduleState::Moved => {
            if entry.dirty {
                (
                    "moved · dirty".to_string(),
                    Style::Notice(NoticeKind::Waiting),
                )
            } else {
                ("moved".to_string(), Style::Notice(NoticeKind::Waiting))
            }
        }
        SubmoduleState::UpToDate if entry.dirty => {
            ("dirty".to_string(), Style::Notice(NoticeKind::Waiting))
        }
        SubmoduleState::UpToDate => ("ok".to_string(), Style::Branch { head: false }),
    }
}

fn render_git_submodule_row(
    entry: &rex_explorer_core::git::submodule::SubmoduleEntry,
    palette: Palette,
    width: usize,
) -> String {
    use rex_explorer_core::git::submodule::SubmoduleState;
    let path = sanitize_terminal_text(&entry.path);
    let (chip, chip_style) = submodule_chip(entry);
    let mut segments: Vec<(String, Style<'_>)> = vec![
        (format!("  {path}"), Style::Default),
        (format!("  {chip}"), chip_style),
    ];
    if entry.state == SubmoduleState::Moved {
        let recorded: String = entry.recorded.as_str().chars().take(7).collect();
        let checked: String = entry
            .checked_out
            .as_ref()
            .map(|oid| oid.as_str().chars().take(7).collect())
            .unwrap_or_else(|| "-------".to_string());
        segments.push((format!("  {recorded} → {checked}"), Style::Sha));
    }
    if entry.state == SubmoduleState::Uninitialized && !entry.not_checked {
        segments.push(("  run git submodule update --init".to_string(), Style::Dim));
    }
    let plain: String = segments.iter().map(|(text, _)| text.as_str()).collect();
    if crate::render::visible_len(&plain) > width {
        palette.meta(&cut_to(&plain, width))
    } else {
        segments
            .into_iter()
            .map(|(text, style)| palette.paint(style, &text))
            .collect()
    }
}

fn render_git_worktree_row(
    worktree: &GitWorktreeRow,
    name_collision: bool,
    palette: Palette,
    width: usize,
) -> String {
    let name = sanitize_terminal_text(&worktree.name);
    let mut segments: Vec<(String, Style<'_>)> = Vec::new();
    if worktree.is_current {
        segments.push((format!("  {DIRTY_MARKER} "), Style::Branch { head: true }));
    } else {
        segments.push(("    ".to_string(), Style::Default));
    }
    segments.push((
        name,
        if worktree.is_current {
            Style::Bold
        } else {
            Style::Default
        },
    ));
    if name_collision && let Some(parent) = &worktree.parent {
        segments.push((format!(" {}", sanitize_terminal_text(parent)), Style::Dim));
    }
    if worktree.bare {
        segments.push(("  bare".to_string(), Style::Dim));
    } else if worktree.detached {
        let short: String = worktree
            .head
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(7)
            .collect();
        if !short.is_empty() {
            segments.push((format!("  {short}"), Style::Sha));
        }
    } else if let Some(branch) = &worktree.branch {
        segments.push((
            format!("  {}", sanitize_terminal_text(branch)),
            Style::Branch { head: false },
        ));
    }
    if worktree.summary_error {
        segments.push(("  ?".to_string(), Style::Meta));
    } else {
        if worktree.dirty_count > 0 {
            segments.push((
                format!("  {DIRTY_MARKER} {}", worktree.dirty_count),
                Style::Notice(NoticeKind::Waiting),
            ));
        }
        if let (Some(ahead), Some(behind)) = (worktree.ahead, worktree.behind)
            && (ahead > 0 || behind > 0)
        {
            segments.push((format!("  ↑{ahead} ↓{behind}"), Style::Meta));
        }
    }
    if worktree.locked.is_some() {
        segments.push(("  locked".to_string(), Style::Dim));
    }
    if worktree.prunable.is_some() {
        segments.push(("  prunable".to_string(), Style::Dim));
    }
    let plain: String = segments.iter().map(|(text, _)| text.as_str()).collect();
    if crate::render::visible_len(&plain) > width {
        palette.meta(&cut_to(&plain, width))
    } else {
        segments
            .into_iter()
            .map(|(text, style)| palette.paint(style, &text))
            .collect()
    }
}

/// TAGS order: most recent tagger/committer date first.
fn ordered_tags(info: &GitHeaderInfo) -> Vec<&GitTagRow> {
    let mut tags: Vec<&GitTagRow> = info.tags.iter().collect();
    tags.sort_by_key(|tag| std::cmp::Reverse(tag.time));
    tags
}

/// A dim tail row (`+N more`, `◂ show less`, `+N more in graph ›`) that turns
/// bold (default foreground) while hovered.
fn render_git_tail_row(
    palette: Palette,
    width: usize,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    label: &str,
    target: PanelTarget,
    hover_content_row: Option<usize>,
) {
    let row_index = lines.len();
    let text = cut_to(&format!("  {label}"), width);
    let line = if hover_content_row == Some(row_index) {
        palette.bold(&text)
    } else {
        palette.dim(&text)
    };
    lines.push(line);
    hits.push(HitRow::whole_row(row_index, target));
}

/// The dim `+N more` / `◂ show less` row under a BRANCHES/TAGS preview.
fn render_git_more_row(
    palette: Palette,
    width: usize,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    section: &str,
    label: &str,
    hover_content_row: Option<usize>,
) {
    render_git_tail_row(
        palette,
        width,
        lines,
        hits,
        label,
        PanelTarget::MoreGit {
            section: section.to_string(),
        },
        hover_content_row,
    );
}

/// The COMMITS preview tail: `+N more in graph ›` (shortened at narrow
/// widths), or `open graph ›` when all commits already fit.
fn commits_tail_label(loaded: usize, width: usize) -> String {
    if loaded <= 5 {
        return "open graph ›".to_string();
    }
    let hidden = loaded - 5;
    if width >= 34 {
        format!("+{hidden} more in graph ›")
    } else if width >= 24 {
        format!("+{hidden} in graph ›")
    } else {
        format!("+{hidden} ›")
    }
}

/// Tab3's content: Repository header, CHANGES, COMMITS, and the ref sections.
/// Non-repo roots show a dim note instead of an empty pane.
pub(crate) fn render_git(
    model: &PanelModel,
    palette: Palette,
    rule_width: usize,
    collapsed: &HashSet<String>,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
    hover_content_row: Option<usize>,
) {
    let width = rule_width.max(1);
    let color = palette.depth() != ColorDepth::None;
    lines.push(section_header(color, "REPOSITORY"));
    match &model.git {
        GitHeader::NotRepository => {
            lines.push(palette.dim(&cut_to("  not a git repository", width)));
        }
        GitHeader::Repository(info) => {
            let name_row = lines.len();
            lines.push(palette.bold(&cut_to(&format!("  {}", info.name), width)));
            hits.push(HitRow::whole_row(
                name_row,
                PanelTarget::OpenGit {
                    repo: info.root.clone(),
                },
            ));
            let branch_row = lines.len();
            lines.push(render_git_head_line(info, palette, width));
            hits.push(HitRow::whole_row(
                branch_row,
                PanelTarget::OpenGit {
                    repo: info.root.clone(),
                },
            ));
            let sync_row = lines.len();
            let sync_links = [
                (SyncAction::Fetch, "Fetch"),
                (SyncAction::Pull, "Pull"),
                (SyncAction::Push, "Push"),
            ];
            let sync_plain = "  Fetch · Pull · Push";
            if width >= crate::render::visible_len(sync_plain) {
                let mut row = String::from("  ");
                let mut col = 2usize;
                for (index, (action, label)) in sync_links.iter().enumerate() {
                    if index > 0 {
                        row.push_str(&palette.dim(" · "));
                        col += 3;
                    }
                    let start = col;
                    col += label.chars().count();
                    row.push_str(&palette.meta(label));
                    hits.push(HitRow::span(
                        sync_row,
                        start,
                        col,
                        PanelTarget::OpenGitSync {
                            repo: info.root.clone(),
                            action: *action,
                        },
                    ));
                }
                lines.push(row);
            } else {
                lines.push(palette.dim(&cut_to(sync_plain, width)));
            }
            if let Some(kind) = info.in_progress {
                let marker_row = lines.len();
                let conflicts = info.changes.conflicted;
                let text = if conflicts > 0 {
                    format!(
                        "  {} in progress · {conflicts} {}",
                        kind.label(),
                        if conflicts == 1 {
                            "conflict"
                        } else {
                            "conflicts"
                        }
                    )
                } else {
                    format!("  {} in progress", kind.label())
                };
                lines.push(palette.notice(NoticeKind::Waiting, &cut_to(&text, width)));
                hits.push(HitRow::whole_row(
                    marker_row,
                    PanelTarget::OpenGit {
                        repo: info.root.clone(),
                    },
                ));
            }
            lines.push(String::new());

            // CHANGES section (open by default).
            let changes = &info.changes;
            let folded = collapsed.contains("git:changes");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "CHANGES"),
                &changes.total().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "changes".to_string(),
                },
            ));
            if !folded {
                render_git_changes(info, palette, width, lines, hits);
            }
            lines.push(String::new());

            // COMMITS section (open by default): compact graph with a 5-row
            // preview and a tail row into the workspace Commit Graph.
            let commits: Vec<&GitCommitRow> = info.commits.iter().take(20).collect();
            let folded = collapsed.contains("git:commits");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "COMMITS"),
                &commits.len().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "commits".to_string(),
                },
            ));
            if !folded {
                let preview: Vec<&GitCommitRow> = commits.iter().copied().take(5).collect();
                render_git_commits(info, &preview, palette, width, lines, hits);
                render_git_tail_row(
                    palette,
                    width,
                    lines,
                    hits,
                    &commits_tail_label(commits.len(), width),
                    PanelTarget::OpenGitGraph {
                        repo: info.root.clone(),
                    },
                    hover_content_row,
                );
            }
            lines.push(String::new());

            // BRANCHES / TAGS (open by default with a 2-row preview; the
            // heading folds the whole section). STASHES stays folded by
            // default with its existing presence-opens state.
            let branches_folded = collapsed.contains("git:branches");
            let branches_expanded = collapsed.contains("git:branches:all");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "BRANCHES"),
                &info.branches.len().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "branches".to_string(),
                },
            ));
            if !branches_folded {
                let ordered = ordered_branches(info);
                let has_other_locals = ordered
                    .iter()
                    .any(|branch| !branch.current && !branch.remote);
                let preview: Vec<&GitBranchRow> = if has_other_locals {
                    ordered
                        .iter()
                        .copied()
                        .filter(|branch| !branch.remote)
                        .take(2)
                        .collect()
                } else {
                    ordered.iter().copied().take(2).collect()
                };
                let shown: &[&GitBranchRow] = if branches_expanded {
                    &ordered
                } else {
                    &preview
                };
                let hidden = if branches_expanded {
                    0
                } else {
                    info.branches.len().saturating_sub(preview.len())
                };
                for branch in shown {
                    let name = sanitize_terminal_text(&branch.name);
                    let mut segments: Vec<(String, Style<'_>)> = Vec::new();
                    if branch.current {
                        segments.push((format!("  {DIRTY_MARKER} "), Style::Branch { head: true }));
                    } else {
                        segments.push(("    ".to_string(), Style::Default));
                    }
                    let style = if branch.remote {
                        Style::Remote
                    } else {
                        Style::Branch {
                            head: branch.current,
                        }
                    };
                    segments.push((name, style));
                    if let Some((ahead, behind)) = branch.upstream
                        && (ahead > 0 || behind > 0)
                    {
                        segments.push((format!("  ↑{ahead} ↓{behind}"), Style::Meta));
                    }
                    let plain: String = segments.iter().map(|(text, _)| text.as_str()).collect();
                    let row_index = lines.len();
                    let line = if crate::render::visible_len(&plain) > width {
                        palette.meta(&cut_to(&plain, width))
                    } else {
                        segments
                            .into_iter()
                            .map(|(text, style)| palette.paint(style, &text))
                            .collect()
                    };
                    lines.push(line);
                    let (target, menu_target) = if !branch.remote && !branch.current {
                        (
                            PanelTarget::OpenGitCheckoutBranch {
                                repo: info.root.clone(),
                                branch: branch.name.clone(),
                                oid: branch.oid.clone(),
                            },
                            None,
                        )
                    } else {
                        (
                            PanelTarget::OpenGitCommit {
                                repo: info.root.clone(),
                                oid: branch.oid.clone(),
                            },
                            Some(PanelTarget::BranchMenu {
                                repo: info.root.clone(),
                                branch: branch.name.clone(),
                                oid: branch.oid.clone(),
                                remote: branch.remote,
                                current: branch.current,
                            }),
                        )
                    };
                    hits.push(HitRow::whole_row(row_index, target).with_menu_target(menu_target));
                }
                if branches_expanded && info.branches.len() > 2 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "branches",
                        "◂ show less",
                        hover_content_row,
                    );
                } else if hidden > 0 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "branches",
                        &format!("+{hidden} more"),
                        hover_content_row,
                    );
                }
            }
            lines.push(String::new());

            // SUBMODULES is hidden entirely when the repository has no
            // gitlinks; rows open the submodule as its own workspace repo.
            if !info.submodules.is_empty() {
                let folded = collapsed.contains("git:submodules");
                let heading_row = lines.len();
                lines.push(with_meta(
                    color,
                    section_header(color, "SUBMODULES"),
                    &info.submodules.len().to_string(),
                    width,
                ));
                hits.push(HitRow::whole_row(
                    heading_row,
                    PanelTarget::FoldGit {
                        section: "submodules".to_string(),
                    },
                ));
                if !folded {
                    for entry in &info.submodules {
                        let row_index = lines.len();
                        let line = render_git_submodule_row(entry, palette, width);
                        lines.push(line);
                        let menu = PanelTarget::SubmoduleMenu {
                            repo: info.root.clone(),
                            path: entry.path.clone(),
                        };
                        if entry.state
                            == rex_explorer_core::git::submodule::SubmoduleState::Uninitialized
                        {
                            hits.push(HitRow::whole_row(row_index, menu));
                        } else {
                            hits.push(
                                HitRow::whole_row(
                                    row_index,
                                    PanelTarget::OpenGitSubmodule {
                                        repo: info.root.join(&entry.path),
                                    },
                                )
                                .with_menu_target(Some(menu)),
                            );
                        }
                    }
                }
                lines.push(String::new());
            }

            // WORKTREES sits between BRANCHES and TAGS and is always shown so
            // the first worktree can be created. A single-main repository
            // starts folded; multiple or prunable worktrees start expanded.
            let worktrees_folded = super::git_view::worktrees_folded(&info.worktrees, collapsed);
            let worktrees_expanded = collapsed.contains("git:worktrees:all");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "WORKTREES"),
                &info.worktrees.len().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "worktrees".to_string(),
                },
            ));
            if !worktrees_folded {
                let ordered = ordered_worktrees(info);
                let preview: Vec<&GitWorktreeRow> = ordered.iter().copied().take(3).collect();
                let shown: &[&GitWorktreeRow] = if worktrees_expanded {
                    &ordered
                } else {
                    &preview
                };
                let hidden = if worktrees_expanded {
                    0
                } else {
                    ordered.len().saturating_sub(preview.len())
                };
                let mut name_counts: HashMap<&str, usize> = HashMap::new();
                for worktree in &info.worktrees {
                    *name_counts.entry(worktree.name.as_str()).or_default() += 1;
                }
                for worktree in shown {
                    let collisions = name_counts
                        .get(worktree.name.as_str())
                        .copied()
                        .unwrap_or(0)
                        > 1;
                    let row_index = lines.len();
                    let line = render_git_worktree_row(worktree, collisions, palette, width);
                    lines.push(line);
                    hits.push(HitRow::whole_row(
                        row_index,
                        PanelTarget::OpenGitWorktree {
                            repo: worktree.path.clone(),
                        },
                    ));
                }
                if worktrees_expanded && ordered.len() > 3 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "worktrees",
                        "◂ show less",
                        hover_content_row,
                    );
                } else if hidden > 0 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "worktrees",
                        &format!("+{hidden} more"),
                        hover_content_row,
                    );
                }
                render_git_tail_row(
                    palette,
                    width,
                    lines,
                    hits,
                    "+ New worktree…",
                    PanelTarget::OpenGitNewWorktree {
                        repo: info.root.clone(),
                    },
                    hover_content_row,
                );
            }
            lines.push(String::new());

            let tags_folded = collapsed.contains("git:tags");
            let tags_expanded = collapsed.contains("git:tags:all");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "TAGS"),
                &info.tags.len().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "tags".to_string(),
                },
            ));
            if !tags_folded {
                let ordered = ordered_tags(info);
                let preview: Vec<&GitTagRow> = ordered.iter().copied().take(2).collect();
                let shown: &[&GitTagRow] = if tags_expanded { &ordered } else { &preview };
                let hidden = if tags_expanded {
                    0
                } else {
                    info.tags.len().saturating_sub(preview.len())
                };
                for tag in shown {
                    let short: String = tag.oid.chars().take(7).collect();
                    let name = sanitize_terminal_text(&tag.name);
                    let plain = format!("  {name}  {short}");
                    let row_index = lines.len();
                    let line = if crate::render::visible_len(&plain) > width {
                        palette.meta(&cut_to(&plain, width))
                    } else {
                        format!("  {}  {}", palette.tag(&name), palette.sha(&short))
                    };
                    lines.push(line);
                    hits.push(
                        HitRow::whole_row(
                            row_index,
                            PanelTarget::OpenGitCommit {
                                repo: info.root.clone(),
                                oid: tag.oid.clone(),
                            },
                        )
                        .with_menu_target(Some(PanelTarget::TagMenu {
                            repo: info.root.clone(),
                            name: tag.name.clone(),
                            oid: tag.oid.clone(),
                        })),
                    );
                }
                if tags_expanded && info.tags.len() > 2 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "tags",
                        "◂ show less",
                        hover_content_row,
                    );
                } else if hidden > 0 {
                    render_git_more_row(
                        palette,
                        width,
                        lines,
                        hits,
                        "tags",
                        &format!("+{hidden} more"),
                        hover_content_row,
                    );
                }
            }
            lines.push(String::new());

            let stashes_open = collapsed.contains("git:stashes");
            let heading_row = lines.len();
            lines.push(with_meta(
                color,
                section_header(color, "STASHES"),
                &info.stashes.len().to_string(),
                width,
            ));
            hits.push(HitRow::whole_row(
                heading_row,
                PanelTarget::FoldGit {
                    section: "stashes".to_string(),
                },
            ));
            if stashes_open {
                let now = chrono::Utc::now().timestamp();
                for stash in &info.stashes {
                    let rel = panel_rel_time(now, stash.author_time);
                    let plain = sanitize_terminal_text(&format!(
                        "  {}  {}  {rel}",
                        stash.name, stash.subject
                    ));
                    let row_index = lines.len();
                    lines.push(palette.dim(&cut_to(&plain, width)));
                    hits.push(
                        HitRow::whole_row(
                            row_index,
                            PanelTarget::OpenGitStash {
                                repo: info.root.clone(),
                                index: stash.index,
                                sha: stash.sha.clone(),
                            },
                        )
                        .with_menu_target(Some(PanelTarget::StashMenu {
                            repo: info.root.clone(),
                            index: stash.index,
                            sha: stash.sha.clone(),
                        })),
                    );
                }
            }
        }
    }
}

fn panel_rel_time(now: i64, timestamp: i64) -> String {
    let delta = (now - timestamp).max(0);
    if delta < 60 {
        "now".to_string()
    } else if delta < 3600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3600)
    } else if delta < 30 * 86_400 {
        format!("{}d", delta / 86_400)
    } else if delta < 365 * 86_400 {
        format!("{}mo", delta / (30 * 86_400))
    } else {
        format!("{}y", delta / (365 * 86_400))
    }
}

fn badge_tone_code(tone: rex_explorer_plugin_api::ViewTone) -> &'static str {
    use rex_explorer_plugin_api::ViewTone;
    match tone {
        ViewTone::Ok => "32",
        ViewTone::Warn => "33",
        ViewTone::Error => "31",
        ViewTone::Muted => "2",
        ViewTone::Accent => "35",
    }
}

#[allow(clippy::too_many_arguments)]
fn push_plugin_action_spans(
    hits: &mut Vec<HitRow>,
    line: &mut String,
    col: &mut usize,
    row_index: usize,
    width: usize,
    actions: &[rex_explorer_plugin_api::ViewAction],
    plugin_id: &str,
    view_id: &str,
    color: bool,
    theme: Theme,
) -> bool {
    let mut any = false;
    let mut first = true;
    for action in actions {
        let label = crate::render::sanitize_plugin_text(&action.label);
        if label.is_empty() {
            continue;
        }
        let key = action
            .key
            .as_deref()
            .map(crate::render::sanitize_plugin_text)
            .filter(|key| !key.is_empty());
        let sep_len = if first { 0 } else { 3 };
        let remaining = width.saturating_sub(*col + sep_len);
        let (rendered, rendered_len) = match &key {
            Some(key) => {
                let key_len = crate::render::visible_len(key);
                let pair_len = key_len + 1 + crate::render::visible_len(&label);
                if pair_len <= remaining {
                    let rendered = format!(
                        "{} {}",
                        paint_code(color, theme, "1;36", key),
                        paint_code(color, theme, "36", &label)
                    );
                    (rendered, pair_len)
                } else if key_len <= remaining {
                    (paint_code(color, theme, "1;36", key), key_len)
                } else {
                    break;
                }
            }
            None => {
                let label_len = crate::render::visible_len(&label);
                if label_len <= remaining {
                    (paint_code(color, theme, "36", &label), label_len)
                } else {
                    break;
                }
            }
        };
        if !first {
            line.push_str(&paint(color, "2", " · "));
            *col += 3;
        }
        let start = *col;
        *col += rendered_len;
        line.push_str(&rendered);
        let target = PanelTarget::PluginToolbar {
            plugin_id: plugin_id.to_string(),
            view_id: view_id.to_string(),
            action_id: action.id.clone(),
        };
        hits.push(HitRow::span(row_index, start, *col, target));
        any = true;
        first = false;
    }
    any
}

/// Render Tab4: a plugin v2 view. Every plugin-supplied string is sanitized
/// before it reaches the frame; badges use the light/dark palette helpers.
pub(crate) fn render_plugins(
    model: &PanelModel,
    palette: Palette,
    rule_width: usize,
    folded: bool,
    lines: &mut Vec<String>,
    hits: &mut Vec<HitRow>,
) {
    let width = rule_width.max(1);
    let color = palette.depth() != ColorDepth::None;
    let theme = palette.theme();
    let panel = &model.plugin_views;
    if !panel.installed.is_empty() {
        let marker = if folded { "▸" } else { "▾" };
        let label = format!("  {marker} PLUGINS");
        let heading_row = lines.len();
        lines.push(with_meta(
            color,
            section_header(color, &label),
            &panel.installed.len().to_string(),
            width,
        ));
        hits.push(HitRow::whole_row(heading_row, PanelTarget::FoldPlugins));
        // Folded: the header is the whole section; plugin rows are not
        // rendered and carry no click targets.
        if !folded {
            for summary in &panel.installed {
                let row_index = lines.len();
                let id = crate::render::sanitize_plugin_text(&summary.id);
                let version = crate::render::sanitize_plugin_text(&summary.version);
                let version = version.trim();
                if !summary.valid {
                    let mut text = format!("  [×] {id}");
                    if !version.is_empty() {
                        text.push(' ');
                        text.push_str(version);
                    }
                    text.push_str(" (invalid)");
                    lines.push(paint(color, "2", &cut_to(&text, width)));
                    continue;
                }
                let glyph = if summary.enabled { "[●]" } else { "[○]" };
                let mut text = format!("  {glyph} {id}");
                if !version.is_empty() {
                    text.push(' ');
                    text.push_str(version);
                }
                let env_suffix = if summary.enabled && !summary.env_passthrough.is_empty() {
                    Some(if summary.missing_env.is_empty() {
                        " · env ✓"
                    } else {
                        " · env ✗"
                    })
                } else {
                    None
                };
                let code = if summary.enabled { "1" } else { "2" };
                let action = if summary.enabled { "disable" } else { "enable" };
                let action_suffix = format!(" · {action}");
                let target = PanelTarget::PluginToggle {
                    plugin_id: summary.id.clone(),
                };
                let base_len = crate::render::visible_len(&text);
                let env_len = env_suffix.map(crate::render::visible_len).unwrap_or(0);
                let action_len = crate::render::visible_len(&action_suffix);
                // Tight rows drop the env glyph before the action word, and the
                // action word is shown whole or not at all.
                if base_len + env_len + action_len <= width {
                    let mut row = paint(color, code, &text);
                    if let Some(env) = env_suffix {
                        row.push_str(&paint(color, "2", env));
                    }
                    row.push_str(&paint(color, "2", &action_suffix));
                    // " · " is three cells; the span covers the action word.
                    let start = base_len + env_len + 3;
                    hits.push(HitRow::span(
                        row_index,
                        start,
                        start + crate::render::visible_len(action),
                        target.clone(),
                    ));
                    lines.push(row);
                } else if base_len + action_len <= width {
                    let mut row = paint(color, code, &text);
                    row.push_str(&paint(color, "2", &action_suffix));
                    let start = base_len + 3;
                    hits.push(HitRow::span(
                        row_index,
                        start,
                        start + crate::render::visible_len(action),
                        target.clone(),
                    ));
                    lines.push(row);
                } else {
                    lines.push(paint(color, code, &cut_to(&text, width)));
                }
                hits.push(HitRow::whole_row(row_index, target));
            }
        }
    }
    if panel.views.is_empty() {
        lines.push(paint(
            color,
            "2",
            &cut_to("  No plugin views installed", width),
        ));
        return;
    }
    if panel.views.len() > 1 {
        let row_index = lines.len();
        let selected = panel.selected.unwrap_or(0);
        let mut row = String::from("  ");
        let mut col = 2usize;
        for (index, installed) in panel.views.iter().enumerate() {
            if index > 0 {
                if col + 3 >= width {
                    break;
                }
                row.push_str(&paint(color, "2", " · "));
                col += 3;
            }
            let title = crate::render::sanitize_plugin_text(&installed.declaration.title);
            let budget = width.saturating_sub(col);
            if budget == 0 {
                break;
            }
            let title = cut_to(&title, budget);
            let len = crate::render::visible_len(&title);
            if len == 0 {
                break;
            }
            let start = col;
            col += len;
            if index == selected {
                row.push_str(&paint_code(color, theme, "1;36", &title));
            } else {
                row.push_str(&paint(color, "2", &title));
            }
            hits.push(HitRow::span(
                row_index,
                start,
                col,
                PanelTarget::PluginView {
                    plugin_id: installed.plugin_id.clone(),
                    view_id: installed.declaration.id.clone(),
                },
            ));
        }
        lines.push(row);
    }
    let Some(installed) = panel.selected_view() else {
        return;
    };
    let plugin_id = installed.plugin_id.clone();
    let view_id = installed.declaration.id.clone();
    let declaration_title = crate::render::sanitize_plugin_text(&installed.declaration.title);
    let heading = |lines: &mut Vec<String>| {
        lines.push(paint(
            color,
            "1",
            &cut_to(&format!("  {declaration_title}"), width),
        ));
    };
    let render_env_row = |lines: &mut Vec<String>, hits: &mut Vec<HitRow>| {
        if panel.unapproved_env.is_empty() {
            return;
        }
        let names: Vec<String> = panel
            .unapproved_env
            .iter()
            .map(|name| crate::render::sanitize_plugin_text(name))
            .collect();
        let text = cut_to(
            &format!(
                "  env not approved: {} · Enter to approve",
                names.join(", ")
            ),
            width,
        );
        let row_index = lines.len();
        lines.push(paint_code(color, theme, "33", &text));
        hits.push(HitRow::whole_row(
            row_index,
            PanelTarget::PluginEnvApprove {
                plugin_id: plugin_id.clone(),
            },
        ));
    };
    let Some(entry) = &panel.entry else {
        heading(lines);
        render_env_row(&mut *lines, &mut *hits);
        lines.push(paint(color, "2", &cut_to("  loading…", width)));
        return;
    };
    if let Some(reason) = &entry.stale {
        let reason = crate::render::sanitize_plugin_text(reason);
        let text = cut_to(&format!("  stale · {reason}"), width);
        lines.push(paint_code(color, theme, "33", &text));
    }
    let Some(view) = &entry.view else {
        heading(lines);
        render_env_row(&mut *lines, &mut *hits);
        if entry.stale.is_none() {
            lines.push(paint(color, "2", &cut_to("  loading…", width)));
        }
        return;
    };
    let view_title = crate::render::sanitize_plugin_text(&view.title);
    lines.push(paint(
        color,
        "1",
        &cut_to(&format!("  {view_title}"), width),
    ));
    render_env_row(&mut *lines, &mut *hits);
    if let Some(error) = &view.error_text {
        let error = crate::render::sanitize_plugin_text(error);
        let text = cut_to(&format!("  {error}"), width);
        if !text.trim().is_empty() {
            lines.push(paint_code(color, theme, "31", &text));
        }
    }
    if !view.toolbar.is_empty() {
        let row_index = lines.len();
        let mut row = String::from("  ");
        let mut col = 2usize;
        let mut action_hits = Vec::new();
        push_plugin_action_spans(
            &mut action_hits,
            &mut row,
            &mut col,
            row_index,
            width,
            &view.toolbar,
            &plugin_id,
            &view_id,
            color,
            theme,
        );
        if col > 2 {
            lines.push(row);
            hits.extend(action_hits);
        }
    }
    let mut rendered_rows = 0usize;
    for group in &view.groups {
        if group.rows.is_empty() {
            continue;
        }
        let group_title = crate::render::sanitize_plugin_text(&group.title);
        let label = cut_word(&format!("  {group_title}"), width);
        lines.push(with_meta(
            color,
            section_header(color, &label),
            &group.rows.len().to_string(),
            width,
        ));
        for row in &group.rows {
            rendered_rows += 1;
            let row_index = lines.len();
            let title = crate::render::sanitize_plugin_text(&row.title);
            // Badges live in a right-aligned zone capped at 3/5 of the row,
            // with the indent (2) and gap (1) charged to the zone side, so the
            // title budget keeps at least 2/5 of the width. Plugin order is
            // priority: the zone stops at the first chip that does not fit.
            let zone_max = if width >= 16 {
                (width * 3 / 5).saturating_sub(3)
            } else {
                0
            };
            let mut chips: Vec<(String, usize)> = Vec::new();
            let mut zone_len = 0usize;
            if zone_max > 0 {
                for badge in &row.badges {
                    let text = crate::render::sanitize_plugin_text(&badge.text);
                    if text.is_empty() {
                        continue;
                    }
                    let sep = usize::from(!chips.is_empty());
                    let full_chip = format!("[{text}]");
                    let full_len = crate::render::visible_len(&full_chip);
                    let chip_text = if zone_len + sep + full_len <= zone_max {
                        text
                    } else if chips.is_empty() {
                        // An over-long single chip is cut to the zone budget,
                        // then re-checked against it.
                        let cut = cut_to(&text, zone_max.saturating_sub(2));
                        if cut.is_empty() {
                            break;
                        }
                        cut
                    } else {
                        break;
                    };
                    let chip = format!("[{chip_text}]");
                    let chip_len = crate::render::visible_len(&chip);
                    if zone_len + sep + chip_len > zone_max {
                        break;
                    }
                    let painted = paint_code(color, theme, badge_tone_code(badge.tone), &chip);
                    chips.push((painted, chip_len));
                    zone_len += sep + chip_len;
                }
            }
            let title_budget = if zone_len > 0 {
                width.saturating_sub(2 + zone_len + 1)
            } else {
                width.saturating_sub(2)
            };
            let title = cut_word(&title, title_budget);
            let mut line = format!("  {}", paint(color, "1", &title));
            if zone_len > 0 {
                let col = 2 + crate::render::visible_len(&title);
                let gap = width.saturating_sub(col + zone_len);
                line.push_str(&" ".repeat(gap));
                for (index, (chip, _)) in chips.iter().enumerate() {
                    if index > 0 {
                        line.push(' ');
                    }
                    line.push_str(chip);
                }
            }
            hits.push(HitRow::whole_row(
                row_index,
                PanelTarget::PluginRow {
                    plugin_id: plugin_id.clone(),
                    view_id: view_id.clone(),
                    row_id: row.id.clone(),
                },
            ));
            lines.push(line);
            if let Some(subtitle) = &row.subtitle {
                let subtitle = crate::render::sanitize_plugin_text(subtitle);
                let subtitle = fit_subtitle(&subtitle, width.saturating_sub(4));
                if !subtitle.is_empty() {
                    lines.push(paint(color, "2", &format!("    {subtitle}")));
                }
            }
        }
    }
    if rendered_rows == 0
        && let Some(text) = view
            .empty_text
            .as_deref()
            .or_else(|| view.error_text.is_none().then_some("Nothing to show"))
    {
        let text = crate::render::sanitize_plugin_text(text);
        let line = if width >= 2 {
            format!("  {}", cut_word(&text, width - 2))
        } else {
            cut_to(&format!("  {text}"), width)
        };
        lines.push(paint(color, "2", &line));
    }
}

/// File tree and inline file content for Tab2: a fixed path header above the
/// content. While a file is shown the tree is not drawn — the pane is ~40
/// columns, and splitting it between a list and a file would leave neither
/// readable; the file's own header names the folder to go back to.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_files(
    model: &PanelModel,
    color: bool,
    palette: Palette,
    rule_width: usize,
    header: &mut Vec<String>,
    header_hits: &mut Vec<HitRow>,
    content: &mut Vec<String>,
    content_hits: &mut Vec<HitRow>,
) {
    let tree = &model.files;
    let Some(root) = &tree.root else {
        header.push(section_header(color, "FILES"));
        content.push(paint(color, "2", "  (no project selected)"));
        return;
    };
    // A shown file takes the whole content area, under its own path header;
    // the path header and back row sit above the scrollable file body.
    if let Some(shown) = &tree.shown {
        header.push(file_path_header(color, &root.join(&shown.rel), rule_width));
        header.push(paint(color, "2", "  ◂ back"));
        header_hits.push(HitRow::whole_row(header.len() - 1, PanelTarget::FileBack));
        if let Some(error) = &shown.error {
            content.push(paint_code(
                color,
                palette.theme(),
                "33",
                &format!("  {error}"),
            ));
            return;
        }
        for (index, line) in shown.lines.iter().enumerate() {
            // A line number in the gutter, dim: the pane has room for it and
            // it makes a long file navigable by eye.
            let gutter = format!("{:>4} ", index + 1);
            let room = rule_width.saturating_sub(gutter.len());
            content.push(paint(color, "2", &gutter) + &cut_to(line, room));
        }
        if shown.lines.is_empty() {
            content.push(paint(color, "2", "  (empty file)"));
        }
        return;
    }

    header.push(file_path_header(color, root, rule_width));
    // A failed refresh keeps the last good rows (refresh_file_tree) and
    // appends the reason; only a tree with no rows at all is error-only.
    if let Some(error) = &tree.error
        && tree.rows.is_empty()
    {
        content.push(paint_code(
            color,
            palette.theme(),
            "33",
            &cut_to(&format!("  {error}"), rule_width),
        ));
        return;
    }
    if tree.rows.is_empty() {
        content.push(paint(color, "2", "  (empty directory)"));
        return;
    }
    // The size column needs room for a 6-cell value plus its separator; below
    // 30 columns the names keep the whole row instead.
    const SIZE_MIN_WIDTH: usize = 30;
    const SIZE_FIELD_CELLS: usize = 6;
    let show_size = tree.files_size != FilesSize::Off && rule_width >= SIZE_MIN_WIDTH;
    let size_column = if show_size { SIZE_FIELD_CELLS + 1 } else { 0 };
    for row in &tree.rows {
        let base = row.rel.rsplit('/').next().unwrap_or(&row.rel);
        let icon = crate::icons::icon_for(base, row.is_dir, row.open);
        // `@` marks a symlink and `*` an executable, like a shell listing.
        // They are display-only suffixes; the click target below stays the
        // bare relative path.
        let suffix = match (row.is_symlink, row.executable) {
            (true, true) => "@*",
            (true, false) => "@",
            (false, true) => "*",
            (false, false) => "",
        };
        let suffix = if rule_width > 2 + suffix.chars().count() {
            suffix
        } else {
            ""
        };
        // One measured display column for the Nerd Font glyph (all the
        // glyphs in the table are PUA symbols Rex draws one cell wide, the
        // same as the toolbar), one for the space after it, plus any
        // suffix. Indentation is clamped so a deep row in a narrow pane
        // still cannot wrap and shift the rows below it.
        const ICON_CELLS: usize = 1;
        let suffix_cells = suffix.chars().count();
        let fixed = ICON_CELLS + 1 + suffix_cells;
        let indent_cols = ((row.depth + 1) * 2).min(rule_width.saturating_sub(fixed));
        let room_with_size = rule_width.saturating_sub(indent_cols + fixed + size_column);
        let show_row_size = show_size && room_with_size >= 4;
        let room = if show_row_size {
            room_with_size
        } else {
            rule_width.saturating_sub(indent_cols + fixed)
        };
        let label = cut_to(base, room);
        let label_cells = crate::render::visible_len(&label);
        let indent = " ".repeat(indent_cols);
        let ignored = row.ignored && tree.dim_ignored;
        let icon_glyph = if ignored {
            palette.meta(icon.glyph)
        } else {
            paint_rgb(color, palette.theme(), icon.rgb, icon.glyph)
        };
        let icon_text = format!("{icon_glyph} ");
        let label_text = if ignored {
            palette.meta(&label)
        } else if row.is_dir {
            paint_code(color, palette.theme(), "36", &label)
        } else {
            label
        };
        let suffix_text = if suffix.is_empty() {
            String::new()
        } else if ignored {
            palette.meta(suffix)
        } else {
            paint_code(color, palette.theme(), "33", suffix)
        };
        let mut text = format!("{indent}{icon_text}{label_text}{suffix_text}");
        if show_row_size {
            let size_text = if row.is_dir {
                if tree.files_size == FilesSize::Files {
                    String::new()
                } else {
                    match row.dir_size {
                        Some(size) if size.capped => format!("≥{}", format_size(size.total)),
                        Some(size) => format_size(size.total),
                        None => "…".to_string(),
                    }
                }
            } else {
                row.size.map(format_size).unwrap_or_default()
            };
            if !size_text.is_empty() {
                let used = indent_cols + fixed + label_cells;
                let size_cells = crate::render::visible_len(&size_text);
                let pad = rule_width.saturating_sub(used + size_cells);
                text.push_str(&" ".repeat(pad));
                if ignored {
                    text.push_str(&palette.meta(&size_text));
                } else {
                    text.push_str(&paint(color, "2", &size_text));
                }
            }
        }
        content_hits.push(HitRow::whole_row(
            content.len(),
            PanelTarget::File {
                rel: row.rel.clone(),
                is_dir: row.is_dir,
            },
        ));
        content.push(text);
    }
    if let Some(error) = &tree.error {
        content.push(paint(
            color,
            "33",
            &cut_to(&format!("  {error}"), rule_width),
        ));
    }
}

/// Render the panel as plain line-oriented text (no trailing newline).
/// Mirrors `render::render_with_width` rules: the rule clamps to
/// `rule_width`, colors are embedded only when `color` is true, and no
/// alt-screen sequence is ever emitted. A convenience over
/// [`render_panel_frame`] for callers that need no click targets; it folds
/// nothing.
pub fn render_panel(model: &PanelModel, color: bool, rule_width: usize) -> String {
    render_panel_frame(model, color, rule_width, &Default::default()).text
}

/// Visible width of a plain rendered line once its right-alignment padding
/// is collapsed to a minimal two-column gap and rules are ignored.
pub(crate) fn measured_content_width(line: &str) -> usize {
    let line = line.trim_end_matches(' ');
    if line.trim().is_empty() || line.chars().all(|c| c == '─' || c == ' ') {
        return 0;
    }
    let mut width = 0usize;
    let mut spaces = 0usize;
    let mut started = false;
    for ch in line.chars() {
        if ch == ' ' {
            spaces += 1;
            continue;
        }
        if !started {
            width += spaces;
            started = true;
        } else if spaces > 0 {
            width += spaces.min(2);
        }
        spaces = 0;
        width += 1;
    }
    width
}

/// Bounds for the content-driven width: the widest line the panel renders,
/// plus one column of slack. Used by `panel --columns` (a diagnostic; the
/// live panel is sized to a share of the window by the Lua adapter, see
/// docs/right-sidebar.md).
pub const MIN_COLUMNS: usize = 24;
pub const MAX_COLUMNS: usize = 40;

/// The width the panel should occupy for `model`: content-driven, clamped.
pub fn fit_columns(model: &PanelModel) -> usize {
    // Render at a wide rule so the rule does not drive the measurement;
    // the rule is decoration and the fit clamps anyway.
    // Right-aligned values and full-width rules are layout, not required
    // width: collapse alignment runs and ignore rule-only lines so the fit
    // still reflects the actual content.
    let widest = render_panel(model, false, MAX_COLUMNS)
        .lines()
        .map(measured_content_width)
        .max()
        .unwrap_or(0);
    (widest + 1).clamp(MIN_COLUMNS, MAX_COLUMNS)
}

/// `panel --columns`: print the column count the content wants, and exit —
/// a diagnostic, not part of the live sizing path (the adapter sizes the
/// split to a share of the window; see docs/right-sidebar.md).
pub fn print_columns(
    registry: &Registry,
    project_ref: Option<String>,
    sessions: Option<Vec<PanelSession>>,
    sections: impl Fn(&Project) -> Vec<rex_explorer_plugin_api::SectionContribution>,
) -> anyhow::Result<()> {
    let model = build_panel_model(registry, project_ref.as_deref(), sessions, sections)?;
    println!("{}", fit_columns(&model));
    Ok(())
}
