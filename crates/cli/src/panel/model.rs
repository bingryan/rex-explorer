use super::*;

/// One project row in the `PROJECTS` block.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelProject {
    pub name: String,
    pub favorite: bool,
    pub available: bool,
    /// Session-label snapshot when the project has an open session.
    pub open: Option<String>,
    pub repos: Vec<PanelRepo>,
}

/// One repository row nested under its project.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelRepo {
    pub name: String,
    pub branch: Option<String>,
    pub dirty: Option<u64>,
    /// The repository directory still exists on disk.
    pub exists: bool,
}

/// One Rex session row in the `SESSIONS` block, with its tabs nested under
/// it (Rex's "window" is a tab).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelSession {
    pub label: String,
    pub session_id: String,
    /// The session this panel lives in — the one the app is showing while
    /// the panel is visible. Advisory: Rex's session list carries no
    /// "active" flag, so this is the panel's own session, not a guess at
    /// what the window is displaying.
    pub current: bool,
    /// The session's tabs. Empty when the session has none, and also when
    /// they could not be read — the panel shows the session either way, so
    /// a failed listing costs the tab rows, never the session row.
    pub tabs: Vec<PanelTab>,
}

/// One terminal block inside a window, as the AGENTS list sees it. Every
/// placed block in the window is kept (chrome blocks are filtered by label),
/// so a window split into several agent panes yields several agent rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelBlock {
    pub block_id: String,
    /// The block's own label (`shell`, `rex-explorer panel`, …).
    #[serde(default)]
    pub label: String,
    /// The terminal title the program set, when it set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Raw Program Status state reported by this block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub logo: WindowLogo,
    /// Unix seconds when this block was first seen; preserved by the leader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<u64>,
    /// The block that started this one, when Rex reports it. Absent on Rex
    /// versions that do not record creator provenance yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_block_id: Option<String>,
    /// HistoryFeed agent key detected from this block's program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_agent: Option<String>,
    /// Working directory resolved on the scan thread for a history-backed agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Transcript session id matched for this pane's agent and cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// One tab (a Rex window) nested under its session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelTab {
    pub label: String,
    /// The terminal title of the window's focused block, when a program has
    /// set one. The row shows this instead of the fallback window label.
    pub title: Option<String>,
    pub window_id: String,
    /// The session's active tab. Only meaningful for the session it was
    /// asked about: `window ls` marks one window active per session.
    pub active: bool,
    /// Built-in Program Status state (`idle`, `working`, …) reported by the
    /// window's focused block, when the program publishes one. `None` for a
    /// plain shell or when the block has no status record.
    pub status: Option<String>,
    /// The program logo shown at the row's left, detected from the window's
    /// focused block's Program Status app id or foreground process. Falls
    /// back to the terminal glyph.
    pub logo: WindowLogo,
    /// Unix seconds when this tab was first seen by the session's shared
    /// snapshot. The leader preserves it across polls; a new tab starts now.
    /// `None` in hand-built models and old snapshots, so no age is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<u64>,
    /// Every block placed in this window. Empty for old snapshots and
    /// hand-built models; the AGENTS list then falls back to the tab's own
    /// focused-block fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<PanelBlock>,
}

pub use crate::icons::WindowLogo;

/// Which view the panel's content area is showing.
///
/// The toolbar's first two icons pick it: the terminal icon is the panel as
/// it always was (sessions, projects, the selected project's status), the
/// folder icon swaps the content area for a file tree of the selected
/// project's root. The choice is memory-only, per panel process: it is a
/// view, not a stored setting, and losing it on restart is the same
/// behaviour the folded-session set has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelView {
    /// Sessions, projects and status — the panel's original content.
    #[default]
    Terminal,
    /// The selected project's file tree; a click on a folder opens it, on a
    /// file shows its content in place.
    Files,
    /// Tab3: the Repository header for the focused terminal's repository.
    Git,
    /// Tab4: enabled plugin v2 views (shown only when at least one is installed).
    Plugins,
}

/// One configurable section of the Tab1 workspace sidebar. The order of the
/// configured list is the display order; sections missing from the list are
/// hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Spaces,
    Agents,
    History,
    Projects,
    Usage,
}

impl SidebarSection {
    /// The default order shown when `sidebar.sections` is omitted or empty.
    pub const ALL: [Self; 5] = [
        Self::Spaces,
        Self::Agents,
        Self::History,
        Self::Projects,
        Self::Usage,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Spaces => "spaces",
            Self::Agents => "agents",
            Self::History => "history",
            Self::Projects => "projects",
            Self::Usage => "usage",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "spaces" => Some(Self::Spaces),
            "agents" => Some(Self::Agents),
            "history" => Some(Self::History),
            "projects" => Some(Self::Projects),
            "usage" => Some(Self::Usage),
            _ => None,
        }
    }
}

/// Parse `sidebar.sections`: an ordered list of section ids. An omitted or
/// empty list means all five sections in the default order. Unknown ids are
/// ignored and returned for the caller to warn about; duplicate ids keep
/// their first position only.
pub fn parse_sidebar_sections(ids: &[String]) -> (Vec<SidebarSection>, Vec<String>) {
    if ids.is_empty() {
        return (SidebarSection::ALL.to_vec(), Vec::new());
    }
    let mut sections = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match SidebarSection::from_id(id) {
            Some(section) => {
                if !sections.contains(&section) {
                    sections.push(section);
                }
            }
            None => unknown.push(id.clone()),
        }
    }
    if sections.is_empty() {
        // Every configured id was unknown: fall back to the default view
        // rather than rendering a blank sidebar.
        sections = SidebarSection::ALL.to_vec();
    }
    (sections, unknown)
}

/// Warn once about unknown `sidebar.sections` ids.
pub fn warn_unknown_sidebar_sections(unknown: &[String]) {
    if unknown.is_empty() {
        return;
    }
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let ids = unknown
            .iter()
            .map(|id| format!("{id:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "warning: unknown sidebar.sections {ids}; expected spaces, agents, history, projects, or usage — ignoring"
        );
    }
}

/// Resolve the effective sidebar section order from a loaded config.
pub fn sidebar_sections_from_config(
    config: &rex_explorer_core::config::GlobalConfig,
) -> Vec<SidebarSection> {
    let (sections, unknown) = parse_sidebar_sections(&config.sidebar.sections);
    warn_unknown_sidebar_sections(&unknown);
    sections
}

/// Load the sidebar section order from `config.toml`, defaulting to all
/// sections in the default order when the file is missing or unreadable.
pub fn load_sidebar_sections(path: &std::path::Path) -> Vec<SidebarSection> {
    match rex_explorer_core::config::GlobalConfig::load(path) {
        Ok(config) => sidebar_sections_from_config(&config),
        Err(_) => SidebarSection::ALL.to_vec(),
    }
}

impl std::str::FromStr for PanelView {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim().to_ascii_lowercase().as_str() {
            "terminal" => Ok(PanelView::Terminal),
            "files" => Ok(PanelView::Files),
            "git" => Ok(PanelView::Git),
            "plugins" => Ok(PanelView::Plugins),
            other => Err(format!(
                "no such view: {other} (terminal, files, git, or plugins)"
            )),
        }
    }
}

/// Which side of the window the sidebar sits on. `right` is the historical
/// default; `left` mirrors every placement, viewer split, and width fit.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelSide {
    #[default]
    Right,
    Left,
}

impl PanelSide {
    pub fn as_str(self) -> &'static str {
        match self {
            PanelSide::Right => "right",
            PanelSide::Left => "left",
        }
    }

    /// The `--split` argument the `rex split` CLI takes to place the panel.
    pub(crate) fn cli_split(self) -> &'static str {
        match self {
            PanelSide::Right => "right",
            PanelSide::Left => "left",
        }
    }

    /// The `--split` side for content placed beside the panel: opposite the
    /// panel's own side.
    pub(crate) fn content_cli_split(self) -> &'static str {
        match self {
            PanelSide::Right => "left",
            PanelSide::Left => "right",
        }
    }

    /// The `side` argument for `session.move_block` when the moved block is
    /// content placed beside the panel (anchored on the panel): opposite the
    /// panel's own `split_side`, or the panel would swap to the other side.
    pub(crate) fn content_split_side(self) -> &'static str {
        match self {
            PanelSide::Right => "before",
            PanelSide::Left => "after",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "right" => Some(PanelSide::Right),
            "left" => Some(PanelSide::Left),
            _ => None,
        }
    }
}

/// One row of the file tree: a directory or a file, with its depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    /// Path relative to the tree's root, for display and clicks.
    pub rel: String,
    /// Absolute path, for reading a file's content.
    pub path: std::path::PathBuf,
    pub is_dir: bool,
    /// Nesting depth: 0 for a top-level entry.
    pub depth: usize,
    /// The directory is expanded (only meaningful for directories).
    pub open: bool,
    /// The entry itself is a symlink. A symlink to a directory has
    /// `is_dir == true` (and folds like one), with this flag adding the `@`
    /// display marker; the marker does not change `rel`.
    pub is_symlink: bool,
    /// The entry is an executable regular file, shown with a `*` marker.
    pub executable: bool,
    /// The file's size in bytes from the metadata the walk already read. A
    /// symlink to a file carries the target's size; a broken link has none.
    /// Directories leave this empty and use the background size cache.
    pub size: Option<u64>,
    /// A directory's cached background total; `None` until a walk finishes.
    pub dir_size: Option<DirSize>,
    /// The entry is matched by the repository's gitignore rules (or is under
    /// an ignored directory); rendered dim.
    pub ignored: bool,
}

/// The file tree's state for one panel: where it is rooted, what it lists,
/// and which file, if any, is shown in the content area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTree {
    /// The project root the tree is for; `None` when no project is selected.
    pub root: Option<std::path::PathBuf>,
    /// Flattened rows in display order — expanded directories' children
    /// already spliced in, so rendering walks one list.
    pub rows: Vec<FileRow>,
    /// Directories the person opened, by relative path.
    pub expanded: std::collections::HashSet<String>,
    /// A file being shown: its path and the lines read from it.
    pub shown: Option<ShownFile>,
    /// Why the tree could not be built, when it could not.
    pub error: Option<String>,
    /// Which sizes the view renders (`files_size`).
    pub files_size: FilesSize,
    /// Whether git-ignored rows are dimmed (`files_dim_ignored`).
    pub dim_ignored: bool,
}

impl Default for FileTree {
    fn default() -> Self {
        Self {
            root: None,
            rows: Vec::new(),
            expanded: std::collections::HashSet::new(),
            shown: None,
            error: None,
            files_size: FilesSize::All,
            dim_ignored: true,
        }
    }
}

/// A file the person clicked in the tree, with the content read for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownFile {
    pub rel: String,
    pub lines: Vec<String>,
    /// Why the content could not be read, when it could not.
    pub error: Option<String>,
}

/// Everything one panel frame needs. `selected` is the full status model of
/// the selected project (`None` when the registry is empty). `sessions` is
/// every live Rex session (`None` when Rex could not be asked — distinct
/// from an empty server, which renders as "no sessions").
pub struct PanelModel {
    pub sessions: Option<Vec<PanelSession>>,
    pub projects: Vec<PanelProject>,
    pub selected_name: Option<String>,
    pub selected: Option<StatusModel>,
    /// The view the content area shows.
    pub view: PanelView,
    /// The file tree, built only when `view` is `Files`.
    pub files: FileTree,
    /// The Repository header, refreshed only when `view` is `Git`.
    pub git: GitHeader,
    /// Tab4 plugin views: declarations, the selected view index, and the
    /// cached entry (rows plus stale reason) for the selected view.
    pub plugin_views: PluginViewPanel,
}

/// Declared v2 plugin views and the cached result for the selected one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginViewPanel {
    pub views: Vec<rex_explorer_plugin_api::InstalledView>,
    pub selected: Option<usize>,
    pub entry: Option<ViewEntry>,
    /// Every installed plugin, enabled and disabled alike (sorted by id).
    pub installed: Vec<InstalledPluginSummary>,
    /// Env names the selected view's plugin still lacks approval for.
    pub unapproved_env: Vec<String>,
}

impl PluginViewPanel {
    /// The selected view declaration, falling back to the first view.
    pub fn selected_view(&self) -> Option<&rex_explorer_plugin_api::InstalledView> {
        let index = self
            .selected
            .filter(|index| *index < self.views.len())
            .unwrap_or(0);
        self.views.get(index)
    }

    pub fn has_views(&self) -> bool {
        !self.views.is_empty()
    }

    /// Tab4 stays reachable while there is any enabled view OR any installed
    /// plugin row to toggle; an installed-but-disabled list must not lock the
    /// user out of re-enabling it.
    pub fn has_tab(&self) -> bool {
        self.has_views() || !self.installed.is_empty()
    }

    /// Plugins falls back to Terminal only when Tab4 has nothing to show.
    pub fn resolve_view(&self, view: PanelView) -> PanelView {
        if view == PanelView::Plugins && !self.has_tab() {
            PanelView::Terminal
        } else {
            view
        }
    }

    /// True when the view currently selected in Tab4 is exactly this one.
    pub fn shows_view(&self, plugin_id: &str, view_id: &str) -> bool {
        self.selected_view().is_some_and(|installed| {
            installed.plugin_id == plugin_id && installed.declaration.id == view_id
        })
    }
}

/// The program and built-in state from one block's Program Status reply.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgramStatusInfo {
    pub app: Option<String>,
    pub state: Option<String>,
}

/// Parse the reporter app and state from a `program_status` reply. Prefers
/// `effective_app` over raw `app` and keeps the first record with either a
/// reporter or a state, so a terminal with no reporting program yields `None`.
pub fn parse_program_status(json: &str) -> Option<ProgramStatusInfo> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let records = value.get("records")?.as_array()?;
    records.iter().find_map(|record| {
        let app = ["effective_app", "app"].into_iter().find_map(|key| {
            record
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|app| !app.trim().is_empty())
                .map(str::to_string)
        });
        let state = record
            .get("state")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|state| !state.is_empty())
            .map(str::to_string);
        (app.is_some() || state.is_some()).then_some(ProgramStatusInfo { app, state })
    })
}

pub(crate) struct BlockProcessInfo {
    pub name: Option<String>,
    pub cwd: Option<String>,
}

pub(crate) fn block_process_info(
    rex: &str,
    session_id: &str,
    block_id: &str,
) -> Option<BlockProcessInfo> {
    let out = std::process::Command::new(rex)
        .args([
            "--autostart=false",
            "-s",
            session_id,
            "api",
            "call",
            "com.superlogical.terminal.process",
        ])
        .arg(serde_json::json!({ "block_id": block_id }).to_string())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let name = parse_process_name(&text);
    let cwd = parse_process_cwd(&text).map(|path| path.to_string_lossy().into_owned());
    (name.is_some() || cwd.is_some()).then_some(BlockProcessInfo { name, cwd })
}

/// The reporting app from a `com.superlogical.terminal.program_status`
/// reply: prefers `effective_app` (what Rex resolved the emitter to) over
/// the raw `app`, across all live records.
pub fn parse_program_status_app(json: &str) -> Option<String> {
    parse_program_status(json).and_then(|info| info.app)
}

/// The built-in Program Status state (`idle`, `working`, …) from the same
/// reply shape, when present.
pub fn parse_program_status_state(json: &str) -> Option<String> {
    parse_program_status(json).and_then(|info| info.state)
}

/// How one Program Status state is shown in the panel. The raw state stays
/// unchanged in the model (and in JSON); this is the presentation layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBadge {
    pub mark: &'static str,
    pub label: String,
    pub color: &'static str,
    /// Lower is more urgent. Unknown states sort after the five known ones.
    pub rank: u8,
}

/// Present the five Program Status states the same way Rex's own session
/// list does: blocked becomes `needs you`, error is shown as `failed`, and
/// each state gets a distinct mark and colour. Unknown values are shown
/// verbatim rather than hidden or guessed.
pub fn status_badge(state: &str) -> StatusBadge {
    let normalized = state.trim().to_ascii_lowercase();
    let (mark, label, color, rank) = match normalized.as_str() {
        "blocked" | "needs you" | "needs_you" => ("▲", "needs you", "1;33", 0),
        "error" | "failed" => ("✖", "failed", "1;31", 1),
        "done" => ("✔", "done", "32", 2),
        "working" => ("●", "working", "36", 3),
        "idle" => ("○", "idle", "2", 4),
        _ => ("?", "", "2", 5),
    };
    let label = if label.is_empty() {
        state.trim().to_string()
    } else {
        label.to_string()
    };
    StatusBadge {
        mark,
        label,
        color,
        rank,
    }
}

/// A top-level SESSIONS group header, ordered by urgency like rex-agent's
/// list. Rows keep the raw program state; this only chooses the heading the
/// session sits under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusGroup {
    /// Lower is more urgent.
    pub rank: u8,
    pub title: &'static str,
}

/// Width below which session group headings are dropped so a narrow pane
/// spends its rows on real rows instead.
pub const SESSION_GROUP_MIN_WIDTH: usize = 30;

/// The heading for one Program Status state (or a row with no status, which
/// groups with idle).
pub fn status_group(state: Option<&str>) -> StatusGroup {
    let rank = state.map(|raw| status_badge(raw).rank).unwrap_or(4);
    match rank {
        0 => StatusGroup {
            rank: 0,
            title: "NEEDS YOU",
        },
        1 => StatusGroup {
            rank: 1,
            title: "FAILED",
        },
        2 => StatusGroup {
            rank: 2,
            title: "DONE, NOT READ YET",
        },
        3 => StatusGroup {
            rank: 3,
            title: "WORKING",
        },
        _ => StatusGroup {
            rank: 4,
            title: "IDLE",
        },
    }
}

/// A session's group is its most urgent tab; a session with no tabs groups
/// with idle. Stable sorting inside a group leaves server order intact.
pub fn session_status_group(session: &PanelSession) -> StatusGroup {
    session
        .tabs
        .iter()
        .map(|tab| status_group(tab.status.as_deref()))
        .min_by_key(|group| group.rank)
        .unwrap_or_else(|| status_group(None))
}

/// The foreground process name from a `com.superlogical.terminal.process`
/// reply, falling back to `argv0` when the process name is missing.
pub fn parse_process_name(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let foreground = value.get("foreground")?;
    ["name", "argv0"].into_iter().find_map(|key| {
        foreground
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|name| !name.trim().is_empty())
            .map(str::to_string)
    })
}

/// Map a Program Status app id or foreground program name to the window-row
/// logo the same way the native sidebar shows a program mark. The mapping
/// lives in `icons::WindowLogo::from_program`; shells and unknown programs
/// keep the terminal fallback.
pub fn window_logo_for_program(program: &str) -> WindowLogo {
    WindowLogo::from_program(program)
}

/// The trailing six characters of a `window:<uuid>` id, mirroring the
/// session fallback for an unlabelled tab.
pub(crate) fn short_window_id(window_id: &str) -> String {
    short_tail(window_id, "window:")
}

/// Rex gives every unnamed tab a generated `Window <hex>` label. Any other
/// window label is a user rename and belongs in SPACES ahead of the focused
/// terminal's title; the generated label is only a last-resort fallback.
pub(crate) fn is_default_window_label(label: &str, window_id: &str) -> bool {
    if label == short_window_id(window_id) {
        return true;
    }
    let Some(rest) = label.strip_prefix("Window ") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn space_tab_title(tab: &PanelTab) -> &str {
    let label = tab.label.trim();
    if !label.is_empty() && !is_default_window_label(label, &tab.window_id) {
        return label;
    }
    tab.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(label)
}

/// The trailing six characters of a `session:<uuid>` id — the same short id
/// `rex ls` prints, enough to tell two unlabelled sessions apart without
/// spending a row on a full uuid.
pub(crate) fn short_session_id(session_id: &str) -> String {
    short_tail(session_id, "session:")
}

pub(crate) fn short_tail(id: &str, prefix: &str) -> String {
    let tail: String = id
        .trim_start_matches(prefix)
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        id.to_string()
    } else {
        tail
    }
}

/// Gather the panel model. `selected_ref` names the selected project
/// (id or name); when `None`, the most recently opened project is selected,
/// falling back to the first listed project. `sections` supplies the
/// selected project's plugin section contributions. `sessions` is every
/// live Rex session, already in Rex's own order (`None` when they could not
/// be listed).
pub fn build_panel_model(
    registry: &Registry,
    selected_ref: Option<&str>,
    sessions: Option<Vec<PanelSession>>,
    sections: impl FnOnce(&Project) -> Vec<rex_explorer_plugin_api::SectionContribution>,
) -> rex_explorer_core::Result<PanelModel> {
    // `list` is the registry's stored order; the panel re-orders to match
    // the picker: favorites first, then recency, then name.
    let mut projects = registry.list()?;
    projects.sort_by(|a, b| {
        b.favorite
            .cmp(&a.favorite)
            .then(b.last_opened_at.cmp(&a.last_opened_at))
            .then_with(|| a.name.cmp(&b.name))
    });

    let selected = match selected_ref {
        Some(name_or_id) => Some(crate::commands::resolve(registry, name_or_id)?),
        None => projects
            .iter()
            .filter(|p| p.last_opened_at.is_some())
            .max_by_key(|p| p.last_opened_at)
            .or_else(|| projects.first())
            .cloned(),
    };

    let mut rows = Vec::new();
    for project in &projects {
        let open = registry
            .sessions_for(project.id)?
            .into_iter()
            .find(|s| s.active)
            .map(|s| s.name);
        rows.push(PanelProject {
            name: project.name.clone(),
            favorite: project.favorite,
            available: project.available,
            open,
            repos: repo_rows(registry, project)?,
        });
    }

    Ok(PanelModel {
        sessions,
        projects: rows,
        selected_name: selected.as_ref().map(|p| p.name.clone()),
        selected: match &selected {
            Some(project) => Some(build_model_with_sections(
                registry,
                project,
                sections(project),
            )?),
            None => None,
        },
        // The file tree is built by the callers that show it, since only
        // they know the view and which directories the person expanded.
        view: PanelView::default(),
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    })
}

/// The directory a project's tree is rooted at: its own `root_path`, which
/// is where the project was registered. A project that only exists as a row
/// (no directory on disk) gets `None`, and the content area says so.
pub fn project_root(registry: &Registry, project_ref: Option<&str>) -> Option<std::path::PathBuf> {
    let selected = match project_ref {
        Some(reference) => crate::commands::resolve(registry, reference).ok()?,
        None => {
            let projects = registry.list().ok()?;
            projects
                .iter()
                .filter(|p| p.last_opened_at.is_some())
                .max_by_key(|p| p.last_opened_at)
                .or_else(|| projects.first())
                .cloned()?
        }
    };
    selected.root_path.is_dir().then_some(selected.root_path)
}
