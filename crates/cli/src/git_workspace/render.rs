//! Pure frame renderer for the Git workspace pane.
//!
//! Rules (design §10.4 + D5): default fg/bg, palette colors (truecolor when
//! supported, otherwise ANSI 16), bold for the view title / selected row /
//! HEAD, metadata in the palette's meta color, two-column side padding, one
//! blank row between regions, every row ends with `ESC[K`. Dynamic text passes
//! through [`sanitize_terminal_line`] before any styling is added.

use rex_explorer_core::git::blame::BlameLine;
use rex_explorer_core::git::commit::{CommitDetail, GitCommit, SignatureStatus, SignatureValidity};
use rex_explorer_core::git::compare::BranchCompare;
use rex_explorer_core::git::in_progress::InProgressKind;
use rex_explorer_core::git::patch::{LineRef, PatchSource, WholeFileReason};
use rex_explorer_core::git::reflog::ReflogAction as ReflogChipAction;
use rex_explorer_core::git::refs::{GitRef, RefKind};
use rex_explorer_core::git::repo::{Head, Oid, RepoPath};
use rex_explorer_core::git::stash::{StashDetail, StashPart};
use rex_explorer_core::git::status::FileChange;

use crate::diff::{FileDiff, PatchRow, PatchView};
use crate::git_palette::{ColorDepth, NoticeKind, Palette, Style};
use crate::icons::{Icon, WindowLogo};
use crate::render::sanitize_terminal_line;
use crate::viewer::DiffRowMark;

use super::conflict_action;
use super::reset_action;
use super::state::{
    ChangeRow, ChangesDisplayRow, ChangesSide, CommitAgentLink, CompareTab, GitWorkspaceState,
    Side, ViewState, WorktreeAgentLink, WorktreeRow,
};

pub const ICON: char = '\u{e702}';
const LEFT_PAD: &str = "  ";
const RIGHT_PAD: &str = "  ";
pub const TITLE_CONTROLS: &str = "—   ⤢   ✕";
const GRAPH_FOOTER_HINT: &str =
    "Enter details · x reset · f filter · / find · n next · g reflog · r refresh · q close";
const REFLOG_FOOTER_HINT: &str =
    "Enter open commit · m menu · y copy SHA · b back · r refresh · q close";
const COMMIT_FOOTER_HINT: &str = "x reset · y copy SHA · Enter diff · b back · r refresh · q close";
const HISTORY_FOOTER_HINT: &str =
    "Enter open commit · v view file · h history · b back · r refresh · q close";
/// Fixed rows of the Changes view (0-based terminal rows).
pub const CHANGES_HEADER_ROW: usize = 3;
pub const CHANGES_ACTIONS_ROW: usize = 4;
pub const CHANGES_ERROR_ROW: usize = 5;
pub const CHANGES_LIST_START: usize = 6;
/// Fixed rows of the Commit Graph view.
pub const GRAPH_ACTIONS_ROW: usize = 3;
pub const GRAPH_FILTER_ROW: usize = 4;
pub const GRAPH_LIST_START: usize = 5;
pub const GRAPH_DETAIL_ROWS: usize = 4;
pub const GRAPH_DETAIL_BLOCK: usize = GRAPH_DETAIL_ROWS + 1;
pub const GRAPH_MAX_LANES: usize = 10;
/// Fixed rows of the Commit Detail view.
pub const COMMIT_ACTIONS_ROW: usize = 3;
pub const COMMIT_SECONDARY_ACTIONS_ROW: usize = 4;
pub const COMMIT_RESET_ACTION_ROW: usize = 5;
pub const COMMIT_SUBJECT_ROW: usize = 6;
pub const COMMIT_META_ROW: usize = 7;
pub const COMMIT_REFS_ROW: usize = 8;
pub const COMMIT_AGENT_ROW: usize = 9;
pub const COMMIT_CONTENT_START: usize = 10;
/// Fixed rows of the Session Changes view (same shape as Compare).
pub const SESSION_HEADER_ROW: usize = 3;
pub const SESSION_ACTIONS_ROW: usize = 4;
pub const SESSION_ERROR_ROW: usize = 5;
pub const SESSION_LIST_START: usize = 6;
/// Fixed rows of the Compare view.
pub const BANNER_ROW: usize = 2;
pub const COMPARE_HEADER_ROW: usize = 3;
pub const COMPARE_ACTIONS_ROW: usize = 4;
pub const COMPARE_ERROR_ROW: usize = 5;
pub const COMPARE_LIST_START: usize = 6;
/// Fixed rows of the Worktrees view.
pub const WORKTREES_ACTIONS_ROW: usize = 3;
pub const WORKTREES_LIST_START: usize = 4;
/// Fixed rows of the File History view.
pub const HISTORY_HEADER_ROW: usize = 3;
pub const HISTORY_ACTIONS_ROW: usize = 4;
pub const HISTORY_ERROR_ROW: usize = 5;
pub const HISTORY_LIST_START: usize = 6;
/// Fixed rows of the read-only Blob view.
pub const BLOB_HEADER_ROW: usize = 3;
pub const BLOB_ACTIONS_ROW: usize = 4;
pub const BLOB_ERROR_ROW: usize = 5;
pub const BLOB_LIST_START: usize = 6;
/// Fixed rows of the Branch Compare view.
pub const BRANCH_COMPARE_HEADER_ROW: usize = 3;
pub const BRANCH_COMPARE_TABS_ROW: usize = 4;
pub const BRANCH_COMPARE_ACTIONS_ROW: usize = 5;
pub const BRANCH_COMPARE_ERROR_ROW: usize = 6;
pub const BRANCH_COMPARE_LIST_START: usize = 7;
/// Fixed rows of the Blame view.
pub const BLAME_HEADER_ROW: usize = 3;
pub const BLAME_ACTIONS_ROW: usize = 4;
pub const BLAME_ERROR_ROW: usize = 5;
pub const BLAME_LIST_START: usize = 6;

/// Fixed rows of the Reflog view.
pub const REFLOG_HEADER_ROW: usize = 3;
pub const REFLOG_ACTIONS_ROW: usize = 4;
pub const REFLOG_LIST_START: usize = 5;

pub const STASH_ACTIONS_ROW: usize = 3;
pub const STASH_HEADER_ROW: usize = 4;
pub const STASH_META_ROW: usize = 5;
pub const STASH_CONTENT_START: usize = 6;
const BRANCH_GLYPH: &str = "\u{e725}";
const TAG_GLYPH: &str = "\u{f02b}";
const MERGE_GLYPH: &str = "\u{f419}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesAction {
    Stage,
    Unstage,
    Discard,
    StageMode,
    UnstageMode,
    DiscardMode,
    KeepOurs,
    KeepTheirs,
    KeepFile,
    DeleteFile,
    MarkResolved,
    OpenEditor,
    Commit,
    Amend,
    OpenDiff,
    History,
    Blame,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphAction {
    OpenDetails,
    Compare,
    CopySha,
    NewBranch,
    Reflog,
}

/// Hit-testable controls in the active-filter chip row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphFilterAction {
    RemoveAuthor,
    RemovePath(usize),
    RemoveSince,
    RemoveUntil,
    RemovePickaxe,
    Clear,
}

/// Row actions offered by the Reflog view (buttons and native `m` menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflogAction {
    OpenCommit,
    CreateBranch,
    Checkout,
    Reset,
    CopySha,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitAction {
    CopySha,
    OpenDiff,
    History,
    Blame,
    Amend,
    Parent(usize),
    CompareHead,
    CompareTree,
    Revert,
    CherryPick,
    Checkout,
    Reset,
    Back,
    NewBranch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareAction {
    OpenDiff,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAction {
    OpenDiff,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryAction {
    OpenCommit,
    ViewFile,
    Blame,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCompareAction {
    OpenDiff,
    OpenCommit,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlameAction {
    OpenDiff,
    BlameParent,
    OpenCommit,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashDetailAction {
    Apply,
    Pop,
    Drop,
    Branch,
    OpenDiff,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerAction {
    Continue,
    Skip,
    Abort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreesAction {
    Switch,
    OpenInNewTab,
    NewWorktree,
    Remove,
    Prune,
    OpenAgentSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    Fetch,
    Pull,
    Push,
    FetchAll,
}

/// A quiet link rendered on a hunk header row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkLink {
    Stage,
    Unstage,
    Discard,
}

/// A clicked hunk-header link: which hunk and which action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HunkClick {
    pub hunk: usize,
    pub link: HunkLink,
}

impl SyncAction {
    pub fn label(self) -> &'static str {
        match self {
            SyncAction::Fetch => "Fetch",
            SyncAction::Pull => "Pull",
            SyncAction::Push => "Push",
            SyncAction::FetchAll => "Fetch all",
        }
    }

    pub fn wire_name(self) -> &'static str {
        match self {
            SyncAction::Fetch => "fetch",
            SyncAction::Pull => "pull",
            SyncAction::Push => "push",
            SyncAction::FetchAll => "fetch_all",
        }
    }

    pub fn from_wire(name: &str) -> Option<Self> {
        match name {
            "fetch" => Some(SyncAction::Fetch),
            "pull" => Some(SyncAction::Pull),
            "push" => Some(SyncAction::Push),
            "fetch_all" | "fetch-all" => Some(SyncAction::FetchAll),
            _ => None,
        }
    }
}

/// Why pull/push is unavailable for the current HEAD (detached/unborn).
pub fn sync_disabled_reason(state: &GitWorkspaceState, action: SyncAction) -> Option<&'static str> {
    match action {
        SyncAction::Fetch | SyncAction::FetchAll => None,
        SyncAction::Pull | SyncAction::Push => match &state.repo.head {
            Head::Detached(_) => Some("detached HEAD — check out a branch first"),
            Head::Unborn(_) => Some("branch has no commits yet"),
            Head::Branch(_) => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangesHeaderLink {
    Worktrees,
    Stash,
    SetUpstream,
    Sync(SyncAction),
}
const CLEAR: &str = "\x1b[2J\x1b[H";

/// Width tiers: below 64 columns the metadata column is hidden; below 40 the
/// refs column is hidden too. In the shell these carry the repository name
/// (metadata) and the branch (refs).
pub fn shows_metadata_column(cols: usize) -> bool {
    cols >= 64
}

pub fn shows_refs(cols: usize) -> bool {
    cols >= 40
}

fn chars_len(text: &str) -> usize {
    text.chars().count()
}

fn truncate_plain(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = chars_len(text);
    if count <= max {
        return text.to_string();
    }
    if max == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Append `text` fitted to the remaining visible cells, painting it through
/// `style`. Keeps colored rows aligned without re-implementing truncation.
fn push_fitted(
    palette: Palette,
    out: &mut String,
    used: &mut usize,
    width: usize,
    text: &str,
    style: Style<'_>,
) {
    push_fitted_painted(out, used, width, text, |fitted| {
        palette.paint(style, fitted)
    });
}

/// Like [`push_fitted`], with a caller-supplied painter for brand colours.
fn push_fitted_painted(
    out: &mut String,
    used: &mut usize,
    width: usize,
    text: &str,
    paint: impl FnOnce(&str) -> String,
) {
    let remaining = width.saturating_sub(*used);
    if remaining == 0 {
        return;
    }
    let fitted = truncate_plain(text, remaining);
    if fitted.is_empty() {
        return;
    }
    *used += chars_len(&fitted);
    out.push_str(&paint(&fitted));
}

fn pad_len(cols: usize) -> usize {
    if cols >= LEFT_PAD.len() + RIGHT_PAD.len() {
        LEFT_PAD.len()
    } else {
        0
    }
}

fn content_width(cols: usize) -> usize {
    cols.saturating_sub(2 * pad_len(cols)).max(1)
}

fn finish_row(content: &str, cols: usize) -> String {
    let pad = if pad_len(cols) > 0 {
        (LEFT_PAD, RIGHT_PAD)
    } else {
        ("", "")
    };
    format!("{}{content}{}\x1b[K", pad.0, pad.1)
}

/// Like [`finish_row`] but replaces the first left-padding cell with the
/// selected-row bar. Visible width stays two cells, so alignment is unchanged.
fn finish_selected_row(content: &str, cols: usize, palette: Palette) -> String {
    if pad_len(cols) == 0 {
        return format!("{content}\x1b[K");
    }
    format!(
        "{}{content}{RIGHT_PAD}\x1b[K",
        format_args!("{} ", palette.selected_bar("▎"))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleControl {
    Minimize,
    Maximize,
    Close,
}

/// Which title-bar control, if any, occupies `col` on the title row.
pub fn title_control_at(cols: usize, col: usize) -> Option<TitleControl> {
    let width = content_width(cols);
    let pad = pad_len(cols);
    if col < pad || col >= pad + width {
        return None;
    }
    let controls_len = chars_len(TITLE_CONTROLS);
    let start = if width <= controls_len + 1 {
        pad
    } else {
        pad + width - controls_len
    };
    if col == start {
        Some(TitleControl::Minimize)
    } else if col == start + 4 {
        Some(TitleControl::Maximize)
    } else if col == start + 8 {
        Some(TitleControl::Close)
    } else {
        None
    }
}

fn title_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let controls_len = chars_len(TITLE_CONTROLS);
    if width <= controls_len + 1 {
        return truncate_plain(TITLE_CONTROLS, width);
    }
    let max_left = width - controls_len - 1;

    let filtered_title;
    let title = if matches!(state.view, ViewState::Graph { .. }) && state.graph.filter.is_active() {
        filtered_title = format!("{} · filtered view", state.view.title());
        filtered_title.as_str()
    } else {
        state.view.title()
    };
    let repo = sanitize_terminal_line(&state.repo_name());
    let branch = sanitize_terminal_line(&state.branch_label());

    // Icon + two spaces + title are mandatory; repo and branch follow only
    // when the width tier allows them and they fit.
    let mut left_styled = String::new();
    let mut left_len = 0usize;
    let icon = ICON.to_string();
    left_styled.push_str(&palette.accent(&icon));
    left_len += 1;
    left_styled.push_str("  ");
    left_len += 2;
    let title_budget = max_left.saturating_sub(left_len);
    let title_text = truncate_plain(title, title_budget);
    left_styled.push_str(&palette.bold(&title_text));
    left_len += chars_len(&title_text);

    let mut add_optional = |text: &str, style: Style<'_>| {
        if text.is_empty() {
            return;
        }
        let remaining = max_left.saturating_sub(left_len + 3);
        if remaining == 0 {
            return;
        }
        let fitted = truncate_plain(text, remaining);
        left_styled.push_str("   ");
        left_len += 3;
        left_styled.push_str(&palette.paint(style, &fitted));
        left_len += chars_len(&fitted);
    };
    if shows_metadata_column(cols) {
        add_optional(&repo, Style::Meta);
    }
    if shows_refs(cols) {
        add_optional(&branch, Style::Branch { head: true });
    }

    let pad = width.saturating_sub(left_len + controls_len);
    format!("{left_styled}{}{TITLE_CONTROLS}", " ".repeat(pad))
}

fn context_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let root = sanitize_terminal_line(&state.repo.root.display().to_string());
    let branch = sanitize_terminal_line(&state.branch_label());
    let plain = truncate_plain(&format!("repo: {root}   branch: {branch}"), width);
    palette.dim(&plain)
}

fn placeholder_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let target = sanitize_terminal_line(&state.view.placeholder_target());
    let title = state.view.title();
    let plain = truncate_plain(&format!("{title} — {target} (placeholder)"), width);
    palette.dim(&plain)
}

fn banner_content(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(BannerAction, usize, usize)>) {
    let Some(kind) = state.in_progress.kind else {
        return (String::new(), Vec::new());
    };
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let empty = state.in_progress.empty && kind.skip_available();
    let prefix = if empty {
        match kind {
            InProgressKind::CherryPick => "Cherry-pick is empty (already applied)".to_string(),
            _ => format!("{} is empty", kind.label()),
        }
    } else {
        format!("{} in progress", kind.label())
    };
    let budget = max_col.saturating_sub(col);
    let fitted = truncate_plain(&prefix, budget);
    content.push_str(&palette.notice(NoticeKind::Waiting, &fitted));
    col += chars_len(&fitted);
    if col >= max_col {
        return (content, spans);
    }
    if let Some(hint) = kind.manual_hint() {
        let text = format!(" · {hint}");
        let budget = max_col.saturating_sub(col);
        let fitted = truncate_plain(&text, budget);
        content.push_str(&palette.meta(&fitted));
        return (content, spans);
    }
    if !empty {
        let conflict_text = match state.in_progress.conflicts {
            Some(1) => " · 1 conflict".to_string(),
            Some(count) => format!(" · {count} conflicts"),
            None => " · checking conflicts…".to_string(),
        };
        let budget = max_col.saturating_sub(col);
        let fitted = truncate_plain(&conflict_text, budget);
        content.push_str(&palette.meta(&fitted));
        col += chars_len(&fitted);
    }
    let continue_enabled = state.in_progress.continue_enabled();
    let actions: &[(BannerAction, &str, bool)] = if empty {
        &[
            (BannerAction::Skip, "Skip", true),
            (BannerAction::Abort, "Abort", kind.abort_available()),
        ]
    } else {
        &[
            (BannerAction::Continue, "Continue", continue_enabled),
            (BannerAction::Abort, "Abort", kind.abort_available()),
        ]
    };
    for &(action, label, enabled) in actions {
        if col + 3 + chars_len(label) > max_col {
            break;
        }
        content.push_str(&palette.dim(" · "));
        col += 3;
        spans.push((action, col, col + chars_len(label)));
        if enabled {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += chars_len(label);
    }
    (content, spans)
}

pub fn banner_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<BannerAction> {
    if row != BANNER_ROW || state.in_progress.kind.is_none() {
        return None;
    }
    let (_, spans) = banner_content(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && (*action != BannerAction::Continue || state.in_progress.continue_enabled())
        })
        .map(|(action, _, _)| action)
}

fn footer_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    if let Some(notice) = &state.notice {
        let text = sanitize_terminal_line(notice);
        return palette.notice(NoticeKind::Error, &truncate_plain(&text, width));
    }
    if let Some(active) = state.op.active_notice() {
        let text = truncate_plain(active, width);
        let mut out = palette.notice(NoticeKind::Waiting, &text);
        if state.op.cancel.is_some() && text == active && chars_len(active) + 3 + 6 <= width {
            out.push_str(&palette.dim(" · "));
            out.push_str(&palette.accent("Cancel"));
        }
        return out;
    }
    if let Some(result) = &state.op.last_result {
        let text = sanitize_terminal_line(&result.message);
        let text = truncate_plain(&text, width);
        return palette.notice(
            if result.ok {
                NoticeKind::Success
            } else {
                NoticeKind::Error
            },
            &text,
        );
    }
    if let Some(reason) = state.amend_disabled_reason() {
        return palette.dim(&truncate_plain(&reason, width));
    }
    if matches!(state.view, ViewState::Graph { .. }) {
        if state.graph.filter.is_active() && (state.graph.loading || state.graph.loading_more) {
            let text = "Searching…";
            let mut out = palette.notice(NoticeKind::Waiting, &truncate_plain(text, width));
            if state.graph.cancel.is_some() && chars_len(text) + 3 + 6 <= width {
                out.push_str(&palette.dim(" · "));
                out.push_str(&palette.accent("Cancel"));
            }
            return out;
        }
        if state.graph.loading_more {
            return palette.dim(&truncate_plain("loading more…", width));
        }
        if state.graph.paused || state.graph.cancelled {
            let text = "Search cancelled";
            let mut out = palette.dim(&truncate_plain(text, width));
            let link = "Load more";
            if truncate_plain(text, width) == text && chars_len(text) + 3 + chars_len(link) <= width
            {
                out.push_str(&palette.dim(" · "));
                out.push_str(&palette.accent(link));
            }
            return out;
        }
        if state.graph.generation.is_some() && !state.graph.has_more {
            let text = if state.graph.shallow {
                "shallow history"
            } else {
                "end of history"
            };
            return palette.dim(&truncate_plain(text, width));
        }
    }
    let hint = match state.view {
        ViewState::Changes { .. } => action_hints(&changes_action_list(state)),
        ViewState::FileDiff { .. } => file_diff_footer_hint(state),
        ViewState::Compare { .. } => "Enter diff · b back · r refresh · q close".to_string(),
        ViewState::SessionChanges { .. } => "Enter diff · b back · r refresh · q close".to_string(),
        ViewState::Graph { .. } => GRAPH_FOOTER_HINT.to_string(),
        ViewState::Commit { .. } => COMMIT_FOOTER_HINT.to_string(),
        ViewState::Worktrees { .. } => worktrees_hints(&worktrees_action_list(state)),
        ViewState::History { .. } => HISTORY_FOOTER_HINT.to_string(),
        ViewState::Blob { .. } => "b back · ↑/↓ scroll · r refresh · q close".to_string(),
        ViewState::BranchCompare { tab, .. } => match tab {
            CompareTab::Commits => {
                "Enter commit · click tabs · b back · r refresh · q close".to_string()
            }
            _ => "Enter diff · click tabs · b back · r refresh · q close".to_string(),
        },
        ViewState::Blame { .. } => {
            "Enter diff · p parent blame · b back · r refresh · q close".to_string()
        }
        ViewState::Stash { .. } => "Enter diff · b back · r refresh · q close".to_string(),
        ViewState::Reflog { .. } => REFLOG_FOOTER_HINT.to_string(),
    };
    palette.dim(&truncate_plain(&hint, width))
}

/// Footer key hints for the actions actually offered (enabled) in this view.
fn action_hints(actions: &[(ChangesAction, String, bool)]) -> String {
    let conflict_menu = actions.iter().any(|(action, _, enabled)| {
        *enabled && matches!(action, ChangesAction::KeepFile | ChangesAction::DeleteFile)
    });
    let mut parts: Vec<&str> = actions
        .iter()
        .filter(|(action, _, enabled)| {
            *enabled
                && !matches!(
                    action,
                    ChangesAction::Amend
                        | ChangesAction::History
                        | ChangesAction::Blame
                        | ChangesAction::StageMode
                        | ChangesAction::UnstageMode
                        | ChangesAction::DiscardMode
                        | ChangesAction::KeepFile
                        | ChangesAction::DeleteFile
                )
        })
        .map(|(action, label, _)| match action {
            ChangesAction::Stage => "s stage",
            ChangesAction::Unstage => "u unstage",
            ChangesAction::Discard => "d discard",
            ChangesAction::StageMode
            | ChangesAction::UnstageMode
            | ChangesAction::DiscardMode
            | ChangesAction::Amend => "",
            ChangesAction::KeepOurs => "o keep ours",
            ChangesAction::KeepTheirs => "O keep theirs",
            ChangesAction::MarkResolved => "a resolve",
            ChangesAction::OpenEditor => "e edit",
            ChangesAction::KeepFile | ChangesAction::DeleteFile => "m menu",
            ChangesAction::Commit => "c commit",
            ChangesAction::OpenDiff if label == "Open submodule" => "Enter submodule",
            ChangesAction::OpenDiff => "Enter diff",
            ChangesAction::History | ChangesAction::Blame => "",
            ChangesAction::Back => "b back",
        })
        .collect();
    if conflict_menu {
        parts.push("m menu");
    }
    parts.push("r refresh");
    parts.push("q close");
    parts.join(" · ")
}

fn plural_files(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn stash_creatable(state: &GitWorkspaceState) -> bool {
    state.changes.status.as_ref().is_some_and(|status| {
        !status.staged.is_empty() || !status.unstaged.is_empty() || !status.untracked.is_empty()
    })
}

fn changes_header_links(state: &GitWorkspaceState) -> Vec<(ChangesHeaderLink, &'static str, bool)> {
    let mut links = Vec::new();
    links.push((ChangesHeaderLink::Worktrees, "Worktrees", true));
    links.push((ChangesHeaderLink::Stash, "Stash…", stash_creatable(state)));
    if matches!(state.repo.head, Head::Branch(_)) && state.repo.upstream.is_none() {
        links.push((ChangesHeaderLink::SetUpstream, "Set upstream…", true));
    }
    for action in [
        SyncAction::Fetch,
        SyncAction::Pull,
        SyncAction::Push,
        SyncAction::FetchAll,
    ] {
        links.push((
            ChangesHeaderLink::Sync(action),
            action.label(),
            sync_disabled_reason(state, action).is_none(),
        ));
    }
    links
}

fn changes_header_plain_len(state: &GitWorkspaceState) -> usize {
    let branch = sanitize_terminal_line(&state.branch_label());
    let (count, additions, deletions) = state.changes_summary();
    chars_len(&branch)
        + 2
        + chars_len(&plural_files(count))
        + 3
        + chars_len(&format!("+{additions}"))
        + 1
        + chars_len(&format!("−{deletions}"))
}

fn changes_header_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(ChangesHeaderLink, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let branch = sanitize_terminal_line(&state.branch_label());
    let (count, additions, deletions) = state.changes_summary();
    let files = plural_files(count);
    let plus = format!("+{additions}");
    let minus = format!("−{deletions}");
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &branch,
        Style::Branch { head: true },
    );
    push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, &files, Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, &plus, Style::Plus);
    push_fitted(palette, &mut out, &mut used, width, " ", Style::Default);
    push_fitted(palette, &mut out, &mut used, width, &minus, Style::Minus);
    let mut plain_used = changes_header_plain_len(state);
    let mut spans = Vec::new();
    for (link, label, enabled) in changes_header_links(state) {
        let len = chars_len(label);
        if plain_used + 2 + len > width {
            break;
        }
        let start = pad + plain_used + 2;
        out.push_str(&palette.dim("  "));
        if enabled {
            out.push_str(&palette.accent(label));
        } else {
            out.push_str(&palette.dim(label));
        }
        spans.push((link, start, start + len));
        plain_used += 2 + len;
    }
    (out, spans)
}

fn changes_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    changes_header_layout(state, cols, palette).0
}

/// Whether the `Worktrees` link in the Changes header occupies `col`.
pub fn changes_worktrees_link_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> bool {
    if row != CHANGES_HEADER_ROW {
        return false;
    }
    let (_, spans) = changes_header_layout(state, cols, Palette::new(ColorDepth::None));
    spans.iter().any(|(link, start, end)| {
        *link == ChangesHeaderLink::Worktrees && col >= *start && col < *end
    })
}

/// Whether the enabled `Stash…` link in the Changes header occupies `col`.
pub fn changes_stash_link_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> bool {
    if row != CHANGES_HEADER_ROW || !stash_creatable(state) {
        return false;
    }
    let (_, spans) = changes_header_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .iter()
        .any(|(link, start, end)| *link == ChangesHeaderLink::Stash && col >= *start && col < *end)
}

/// Whether the `Set upstream…` link in the Changes header occupies `col`.
pub fn changes_set_upstream_link_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> bool {
    if row != CHANGES_HEADER_ROW {
        return false;
    }
    let (_, spans) = changes_header_layout(state, cols, Palette::new(ColorDepth::None));
    spans.iter().any(|(link, start, end)| {
        *link == ChangesHeaderLink::SetUpstream && col >= *start && col < *end
    })
}

/// Which sync link (if any) occupies `col` in the Changes header.
pub fn changes_sync_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<SyncAction> {
    if row != CHANGES_HEADER_ROW {
        return None;
    }
    let (_, spans) = changes_header_layout(state, cols, Palette::new(ColorDepth::None));
    spans.into_iter().find_map(|(link, start, end)| match link {
        ChangesHeaderLink::Sync(action) if col >= start && col < end => Some(action),
        _ => None,
    })
}

/// Whether the footer's `Cancel` link occupies `(row, col)`.
pub fn footer_cancel_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> bool {
    if row + 1 != rows.max(1) {
        return false;
    }
    let width = content_width(cols);
    if state.op.cancel.is_none() {
        let searching = matches!(state.view, ViewState::Graph { .. })
            && state.graph.filter.is_active()
            && (state.graph.loading || state.graph.loading_more)
            && state.graph.cancel.is_some();
        if !searching {
            return false;
        }
        let text = "Searching…";
        if truncate_plain(text, width) != text {
            return false;
        }
        let len = chars_len(text);
        if len + 3 + 6 > width {
            return false;
        }
        let start = pad_len(cols) + len + 3;
        return col >= start && col < start + 6;
    }
    let Some(active) = state.op.active_notice() else {
        return false;
    };
    if truncate_plain(active, width) != active {
        return false;
    }
    let len = chars_len(active);
    if len + 3 + 6 > width {
        return false;
    }
    let start = pad_len(cols) + len + 3;
    col >= start && col < start + 6
}

/// Whether the Graph footer's `Load more` link after a cancelled search
/// occupies `(row, col)`.
pub fn graph_load_more_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> bool {
    if row + 1 != rows.max(1)
        || !matches!(state.view, ViewState::Graph { .. })
        || state.graph.loading
        || state.graph.loading_more
        || !(state.graph.paused || state.graph.cancelled)
    {
        return false;
    }
    let width = content_width(cols);
    let text = "Search cancelled";
    let link = "Load more";
    if truncate_plain(text, width) != text || chars_len(text) + 3 + chars_len(link) > width {
        return false;
    }
    let start = pad_len(cols) + chars_len(text) + 3;
    col >= start && col < start + chars_len(link)
}

/// Whether a Changes action is enabled for the current selection/state.
pub fn changes_action_enabled(state: &GitWorkspaceState, action: ChangesAction) -> bool {
    let selected = state.selected_change();
    match action {
        ChangesAction::Stage => selected
            .as_ref()
            .is_some_and(|row| !matches!(row.side, ChangesSide::Staged | ChangesSide::Conflicted)),
        ChangesAction::Unstage => selected
            .as_ref()
            .is_some_and(|row| row.side == ChangesSide::Staged),
        ChangesAction::Discard => selected
            .as_ref()
            .is_some_and(|row| row.side == ChangesSide::Unstaged),
        ChangesAction::KeepOurs
        | ChangesAction::KeepTheirs
        | ChangesAction::KeepFile
        | ChangesAction::DeleteFile
        | ChangesAction::MarkResolved
        | ChangesAction::OpenEditor => conflict_actions_for_state(state)
            .iter()
            .any(|(candidate, _, enabled)| *enabled && *candidate == action),
        ChangesAction::StageMode => {
            mode_change_patch(state).is_some_and(|(side, _)| side == ChangesSide::Unstaged)
        }
        ChangesAction::UnstageMode => {
            mode_change_patch(state).is_some_and(|(side, _)| side == ChangesSide::Staged)
        }
        ChangesAction::DiscardMode => {
            mode_change_patch(state).is_some_and(|(side, _)| side == ChangesSide::Unstaged)
        }
        ChangesAction::Commit => state
            .changes
            .status
            .as_ref()
            .is_some_and(|status| !status.staged.is_empty()),
        ChangesAction::Amend => state.amend_enabled(),
        ChangesAction::OpenDiff => selected.is_some(),
        ChangesAction::History | ChangesAction::Blame => {
            matches!(state.view, ViewState::FileDiff { .. })
        }
        ChangesAction::Back => matches!(state.view, ViewState::FileDiff { .. }),
    }
}

/// The loaded patch with a mode change plus text hunks, if the current view
/// has one. Used to offer the mode-only whole-file actions.
fn mode_change_patch(state: &GitWorkspaceState) -> Option<(ChangesSide, &PatchView)> {
    match &state.view {
        ViewState::Changes { .. } => {
            let selected = state.selected_change()?;
            let preview = &state.changes.preview;
            if preview.side != Some(selected.side) || preview.path.as_ref() != Some(&selected.path)
            {
                return None;
            }
            let patch = preview.patch.as_ref()?;
            if !patch.has_hunks() || patch.parsed.mode_change.is_none() {
                return None;
            }
            Some((selected.side, patch))
        }
        ViewState::FileDiff { .. } => {
            let (side, path) = state.file_diff_target()?;
            if state
                .file_diff
                .path
                .as_ref()
                .is_some_and(|loaded| *loaded != path)
            {
                return None;
            }
            let patch = state.file_diff.patch.as_ref()?;
            if !patch.has_hunks() || patch.parsed.mode_change.is_none() {
                return None;
            }
            Some((side, patch))
        }
        _ => None,
    }
}

fn mode_action_label(action: ChangesAction, patch: &PatchView) -> String {
    match action {
        ChangesAction::StageMode => match &patch.parsed.mode_change {
            Some(mode) => format!(
                "Stage mode change ({} → {})",
                mode.old_short(),
                mode.new_short()
            ),
            None => "Stage mode change".to_string(),
        },
        ChangesAction::UnstageMode => "Unstage mode change".to_string(),
        ChangesAction::DiscardMode => "Discard mode change…".to_string(),
        _ => String::new(),
    }
}

fn push_mode_actions(list: &mut Vec<(ChangesAction, String, bool)>, state: &GitWorkspaceState) {
    let Some((side, patch)) = mode_change_patch(state) else {
        return;
    };
    match side {
        ChangesSide::Unstaged => {
            list.push((
                ChangesAction::StageMode,
                mode_action_label(ChangesAction::StageMode, patch),
                true,
            ));
            list.push((
                ChangesAction::DiscardMode,
                mode_action_label(ChangesAction::DiscardMode, patch),
                true,
            ));
        }
        ChangesSide::Staged => {
            list.push((
                ChangesAction::UnstageMode,
                mode_action_label(ChangesAction::UnstageMode, patch),
                true,
            ));
        }
        _ => {}
    }
}

/// Conflict-resolution buttons for the selected conflicted row or File Diff.
fn conflict_actions_for_state(state: &GitWorkspaceState) -> Vec<(ChangesAction, String, bool)> {
    let Some(entry) = state.selected_conflict_entry() else {
        return Vec::new();
    };
    let labels = &state.changes.side_labels;
    let mut list = Vec::new();
    if entry.kind.has_ours() && entry.kind.has_theirs() {
        list.push((
            ChangesAction::KeepOurs,
            format!(
                "Keep {}",
                conflict_action::truncate_side_label(&labels.ours)
            ),
            true,
        ));
        list.push((
            ChangesAction::KeepTheirs,
            format!(
                "Keep {}",
                conflict_action::truncate_side_label(&labels.theirs)
            ),
            true,
        ));
        list.push((
            ChangesAction::MarkResolved,
            "Mark resolved".to_string(),
            true,
        ));
    } else if entry.kind.has_ours() || entry.kind.has_theirs() {
        list.push((ChangesAction::KeepFile, "Keep file".to_string(), true));
        list.push((ChangesAction::DeleteFile, "Delete file".to_string(), true));
    } else {
        list.push((ChangesAction::DeleteFile, "Delete file".to_string(), true));
    }
    if entry.kind.has_ours() || entry.kind.has_theirs() {
        list.push((
            ChangesAction::OpenEditor,
            "Open in editor".to_string(),
            true,
        ));
    }
    list
}

fn changes_action_list(state: &GitWorkspaceState) -> Vec<(ChangesAction, String, bool)> {
    let selected = state.selected_change();
    let side = selected.as_ref().map(|row| row.side);
    let mut list = Vec::new();
    if side != Some(ChangesSide::Conflicted) {
        list.push((
            ChangesAction::Stage,
            "Stage".to_string(),
            changes_action_enabled(state, ChangesAction::Stage),
        ));
        if !matches!(side, Some(ChangesSide::Untracked)) {
            list.push((
                ChangesAction::Unstage,
                "Unstage".to_string(),
                changes_action_enabled(state, ChangesAction::Unstage),
            ));
        }
        // Discard is only meaningful on the unstaged side; hidden elsewhere.
        if side == Some(ChangesSide::Unstaged) {
            list.push((
                ChangesAction::Discard,
                "Discard…".to_string(),
                changes_action_enabled(state, ChangesAction::Discard),
            ));
        }
        push_mode_actions(&mut list, state);
    } else {
        list.extend(conflict_actions_for_state(state));
    }
    list.push((
        ChangesAction::Commit,
        "Commit…".to_string(),
        changes_action_enabled(state, ChangesAction::Commit),
    ));
    if state.amend_offered() {
        list.push((
            ChangesAction::Amend,
            "Amend…".to_string(),
            changes_action_enabled(state, ChangesAction::Amend),
        ));
    }
    let open_label = if selected.as_ref().is_some_and(|row| row.submodule) {
        "Open submodule"
    } else {
        "Open diff"
    };
    list.push((
        ChangesAction::OpenDiff,
        open_label.to_string(),
        changes_action_enabled(state, ChangesAction::OpenDiff),
    ));
    list
}

fn changes_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(ChangesAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = changes_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if *action == ChangesAction::Stage {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    if let Some(note) = whole_file_note(state) {
        push_note(palette, &mut content, &mut col, max_col, &spans, note);
    }
    (content, spans)
}

/// Append a dim note after the action links when it fits.
fn push_note(
    palette: Palette,
    content: &mut String,
    col: &mut usize,
    max_col: usize,
    spans: &[(ChangesAction, usize, usize)],
    note: &str,
) {
    let sep_len = if spans.is_empty() { 0 } else { 3 };
    let len = chars_len(note);
    if *col + sep_len + len > max_col {
        return;
    }
    if sep_len > 0 {
        content.push_str(&palette.dim(" · "));
        *col += sep_len;
    }
    content.push_str(&palette.dim(note));
    *col += len;
}

/// Which action link (if any) occupies `col` on `row` in the Changes view.
pub fn changes_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<ChangesAction> {
    if row != CHANGES_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = changes_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start && col < *end && changes_action_enabled(state, *action)
        })
        .map(|(action, _, _)| action)
}

/// Height of the Changes list region for a pane `rows` high.
pub fn changes_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let available = body_rows.saturating_sub(CHANGES_LIST_START);
    if available == 0 {
        0
    } else if available >= 6 {
        (available / 2).max(3)
    } else {
        available.saturating_sub(1).max(1).min(available)
    }
}

fn changes_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::Changes { scroll, .. } => *scroll,
        _ => 0,
    }
}

/// Which file row (if any) occupies `row` in the Changes list.
pub fn changes_row_at(
    state: &GitWorkspaceState,
    rows: usize,
    row: usize,
) -> Option<(Side, RepoPath)> {
    if row < CHANGES_LIST_START {
        return None;
    }
    let height = changes_list_height(rows);
    let offset = row - CHANGES_LIST_START;
    if offset >= height {
        return None;
    }
    let index = changes_scroll(state) + offset;
    let display = state.changes_display_rows();
    match display.get(index) {
        Some(ChangesDisplayRow::File(file)) => Some(file.selection()),
        _ => None,
    }
}

fn short_oid(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

fn submodule_marker(row: &ChangeRow) -> String {
    let mut text = String::from("submodule");
    if let Some(recorded) = &row.recorded {
        text.push(' ');
        text.push_str(&short_oid(recorded));
        if let Some(checked_out) = &row.checked_out
            && checked_out != recorded
        {
            text.push_str(" → ");
            text.push_str(&short_oid(checked_out));
        }
    }
    text
}

fn changes_row_content(
    row: &ChangesDisplayRow,
    selected: Option<&ChangeRow>,
    palette: Palette,
) -> String {
    match row {
        ChangesDisplayRow::Group { side, count } => {
            palette.dim(&format!("{} {count}", side.label()))
        }
        ChangesDisplayRow::File(file) => {
            let letter = file.kind.letter();
            let path = sanitize_terminal_line(&file.display_path());
            let mut out = String::new();
            out.push_str(&palette.change(letter, &letter.to_string()));
            out.push_str("  ");
            if selected == Some(file) {
                out.push_str(&palette.bold(&path));
            } else {
                out.push_str(&path);
            }
            if file.submodule {
                out.push_str("  ");
                out.push_str(&palette.meta(&submodule_marker(file)));
            } else if file.binary {
                out.push_str("  ");
                out.push_str(&palette.meta("bin"));
            } else if let (Some(additions), Some(deletions)) = (file.additions, file.deletions) {
                out.push_str("  ");
                out.push_str(&palette.plus(&format!("+{additions}")));
                out.push(' ');
                out.push_str(&palette.minus(&format!("−{deletions}")));
            }
            out
        }
    }
}

fn changes_preview_heading(
    state: &GitWorkspaceState,
    selected: Option<&ChangeRow>,
    palette: Palette,
) -> String {
    let Some(selected) = selected else {
        return String::new();
    };
    let mut out = String::new();
    if selected.submodule {
        out.push_str(&palette.meta("Submodule · "));
        out.push_str(&palette.meta(&sanitize_terminal_line(&selected.display_path())));
        return out;
    }
    out.push_str(&palette.meta("Diff · "));
    out.push_str(&palette.meta(&sanitize_terminal_line(&selected.display_path())));
    if let Some(diff) = &state.changes.preview.file {
        out.push_str(&palette.meta(" · "));
        out.push_str(&palette.plus(&format!("+{}", diff.additions)));
        out.push(' ');
        out.push_str(&palette.minus(&format!("−{}", diff.deletions)));
    }
    out
}

const DIFF_BODY_PREFIX_COLS: usize = 8;
const HUNK_LINK_GAP_COLS: usize = 2;

fn hunk_link_labels(source: PatchSource) -> &'static [(HunkLink, &'static str)] {
    match source {
        PatchSource::Unstaged => &[
            (HunkLink::Stage, "Stage hunk"),
            (HunkLink::Discard, "Discard hunk…"),
        ],
        PatchSource::Staged => &[(HunkLink::Unstage, "Unstage hunk")],
    }
}

fn hunk_link_spans(
    header: &str,
    patch: &PatchView,
    width: usize,
) -> Vec<(HunkLink, &'static str, usize, usize)> {
    if !patch.has_hunks() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut col = DIFF_BODY_PREFIX_COLS + chars_len(header) + HUNK_LINK_GAP_COLS;
    for (index, (link, label)) in hunk_link_labels(patch.source).iter().enumerate() {
        let separator = if index == 0 { 0 } else { 3 };
        let len = chars_len(label);
        if col + separator + len > width {
            break;
        }
        col += separator;
        spans.push((*link, *label, col, col + len));
        col += len;
    }
    spans
}

fn paint_hunk_links(palette: Palette, spans: &[(HunkLink, &'static str, usize, usize)]) -> String {
    if spans.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str("  ");
    for (index, (link, label, _, _)) in spans.iter().enumerate() {
        if index > 0 {
            out.push_str(&palette.dim(" · "));
        }
        match link {
            HunkLink::Stage | HunkLink::Unstage => out.push_str(&palette.accent(label)),
            HunkLink::Discard => out.push_str(label),
        }
    }
    out
}

fn is_conflict_marker_line(text: &str) -> bool {
    text.starts_with("<<<<<<< ") || text.starts_with("=======") || text.starts_with(">>>>>>> ")
}

fn diff_marks(
    file: &FileDiff,
    patch: Option<&PatchView>,
    width: usize,
    palette: Palette,
    interactive: bool,
) -> Vec<DiffRowMark> {
    let mut marks = vec![DiffRowMark::default(); file.lines.len()];
    if patch.and_then(|patch| patch.whole_file) == Some(WholeFileReason::Conflicted) {
        for (index, line) in file.lines.iter().enumerate() {
            if is_conflict_marker_line(&line.text) {
                marks[index].body = Some(palette.warn(&line.text));
                marks[index].gutter = Some(palette.warn("▎"));
            }
        }
    }
    let Some(patch) = patch else {
        return marks;
    };
    if patch.rows.len() != file.lines.len() {
        return marks;
    }
    for (index, row) in patch.rows.iter().enumerate() {
        match row {
            PatchRow::Hunk { .. } => {
                if patch.has_hunks() {
                    let spans = hunk_link_spans(&file.lines[index].text, patch, width);
                    if !spans.is_empty() {
                        marks[index].suffix = Some(paint_hunk_links(palette, &spans));
                    }
                }
            }
            PatchRow::Changed { hunk, line } if interactive => {
                let target = LineRef {
                    hunk: *hunk,
                    line: *line,
                };
                if patch.selected.contains(&target) {
                    marks[index].gutter = Some(palette.selected_bar("▎"));
                } else if patch.cursor == Some(target) {
                    marks[index].gutter = Some(palette.accent("›"));
                }
            }
            _ => {}
        }
    }
    marks
}

fn paint_workspace_diff(
    file: &FileDiff,
    patch: Option<&PatchView>,
    offset: usize,
    limit: usize,
    width: usize,
    palette: Palette,
    interactive: bool,
) -> Vec<String> {
    let marks = diff_marks(file, patch, width, palette, interactive);
    let color = palette.depth() != ColorDepth::None;
    crate::viewer::paint_diff_rows_marked(
        &file.header_path(),
        &file.lines,
        offset,
        limit,
        color,
        &marks,
        palette.theme(),
    )
    .into_iter()
    .map(|line| crate::viewer::clip_line(&line, width))
    .collect()
}

fn whole_file_note(state: &GitWorkspaceState) -> Option<&'static str> {
    let patch = match &state.view {
        ViewState::FileDiff { .. } => state.file_diff.patch.as_ref()?,
        ViewState::Changes { .. } => state.changes.preview.patch.as_ref()?,
        _ => return None,
    };
    let reason = patch.whole_file?;
    (reason != WholeFileReason::Conflicted).then_some(reason.message())
}

fn file_diff_footer_hint(state: &GitWorkspaceState) -> String {
    let hint = action_hints(&file_diff_action_list(state));
    let Some(patch) = state
        .file_diff
        .patch
        .as_ref()
        .filter(|patch| patch.has_hunks())
    else {
        return hint;
    };
    let prefix = if patch.selected.is_empty() {
        "↑↓ lines · space toggle · a hunk"
    } else {
        "↑↓ lines · space select · a hunk · Esc clear"
    };
    format!("{prefix} · {hint}")
}

fn submodule_preview_rows(
    row: &ChangeRow,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    let mut lines = vec![palette.meta(&truncate_plain(
        &format!(
            "submodule · {}",
            sanitize_terminal_line(&row.display_path())
        ),
        width,
    ))];
    if max_rows > 1 {
        let recorded = row
            .recorded
            .as_ref()
            .map(short_oid)
            .unwrap_or_else(|| "unknown".to_string());
        lines.push(palette.meta(&truncate_plain(&format!("recorded {recorded}"), width)));
    }
    if max_rows > 2 {
        let checked = row
            .checked_out
            .as_ref()
            .map(short_oid)
            .unwrap_or_else(|| "not checked out".to_string());
        lines.push(palette.meta(&truncate_plain(&format!("checked out {checked}"), width)));
    }
    if max_rows > 3 {
        let hint = if row.checked_out.is_none() {
            "run git submodule update --init to check it out"
        } else {
            "Enter opens the submodule in this workspace"
        };
        lines.push(palette.dim(&truncate_plain(hint, width)));
    }
    lines.truncate(max_rows);
    lines
}

fn changes_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    let Some(selected) = state.selected_change() else {
        return vec![palette.dim(&truncate_plain("Select a file to preview its diff", width))];
    };
    if selected.submodule {
        return submodule_preview_rows(&selected, width, max_rows, palette);
    }
    let preview = &state.changes.preview;
    if preview.loading {
        return vec![palette.dim(&truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![palette.notice(NoticeKind::Error, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => paint_workspace_diff(
            diff,
            preview.patch.as_ref(),
            0,
            max_rows,
            width,
            palette,
            false,
        ),
        None => vec![palette.dim(&truncate_plain("No diff to show", width))],
    }
}

fn changes_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    // Row 3: header.
    out.push(changes_header_content(state, cols, palette));
    // Row 4: action links.
    let (actions, _) = changes_actions_layout(state, cols, palette);
    out.push(actions);
    // Row 5: red error notice (last good data stays rendered below).
    let error_row = state
        .changes
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);

    let list_height = changes_list_height(rows);
    let display = state.changes_display_rows();
    if state.changes.status.is_none() {
        let message = if state.changes.loading {
            palette.dim(&truncate_plain("Loading changes…", width))
        } else if state.changes.error.is_some() {
            String::new()
        } else {
            palette.dim(&truncate_plain("Loading changes…", width))
        };
        if out.len() < target {
            out.push(message);
        }
        while out.len() < target {
            out.push(String::new());
        }
        out.truncate(target);
        return out;
    }
    if display.is_empty() {
        if out.len() < target {
            out.push(palette.dim(&truncate_plain("Working tree clean", width)));
        }
        while out.len() < target {
            out.push(String::new());
        }
        out.truncate(target);
        return out;
    }
    let selected = state.selected_change();
    let scroll = changes_scroll(state);
    for offset in 0..list_height {
        if out.len() >= target {
            break;
        }
        let content = display
            .get(scroll + offset)
            .map(|row| changes_row_content(row, selected.as_ref(), palette))
            .unwrap_or_default();
        out.push(content);
    }
    // Blank row + preview heading.
    if out.len() < target {
        out.push(String::new());
    }
    if out.len() < target {
        out.push(changes_preview_heading(state, selected.as_ref(), palette));
    }
    let max_preview = target.saturating_sub(out.len());
    if max_preview > 0 {
        let lines = changes_preview_rows(state, width, max_preview, palette);
        for index in 0..max_preview {
            out.push(lines.get(index).cloned().unwrap_or_default());
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn compare_action_list(state: &GitWorkspaceState) -> Vec<(CompareAction, &'static str, bool)> {
    vec![
        (
            CompareAction::OpenDiff,
            "Open diff",
            state.selected_compare_file().is_some(),
        ),
        (CompareAction::Back, "Back", true),
    ]
}

fn compare_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(CompareAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = compare_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn compare_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<CompareAction> {
    if row != COMPARE_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = compare_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && compare_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

fn compare_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let ViewState::Compare { commit, target, .. } = &state.view else {
        return String::new();
    };
    let base = short_sha(commit);
    let range = format!("..{}", target.label());
    let (count, additions, deletions) = state.compare_summary();
    let files = plural_files(count);
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, &base, Style::Sha);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &range,
        Style::Branch { head: true },
    );
    push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, &files, Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &format!("+{additions}"),
        Style::Plus,
    );
    push_fitted(palette, &mut out, &mut used, width, " ", Style::Default);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &format!("−{deletions}"),
        Style::Minus,
    );
    out
}

pub fn compare_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let available = body_rows.saturating_sub(COMPARE_LIST_START);
    if available == 0 {
        0
    } else if available >= 6 {
        (available / 2).max(3)
    } else {
        available.saturating_sub(1).max(1).min(available)
    }
}

fn compare_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::Compare { scroll, .. } => *scroll,
        _ => 0,
    }
}

pub fn compare_row_at(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<RepoPath> {
    if row < COMPARE_LIST_START {
        return None;
    }
    let height = compare_list_height(rows);
    let offset = row - COMPARE_LIST_START;
    if offset >= height {
        return None;
    }
    let index = compare_scroll(state) + offset;
    state
        .compare
        .files
        .as_ref()?
        .get(index)
        .map(|change| change.path.clone())
}

fn compare_row_content(change: &FileChange, selected: bool, palette: Palette) -> String {
    let letter = change_letter(change.kind);
    let path = sanitize_terminal_line(&commit_change_path(change));
    let mut out = String::new();
    out.push_str(&palette.change(letter, &letter.to_string()));
    out.push_str("  ");
    if selected {
        out.push_str(&palette.bold(&path));
    } else {
        out.push_str(&path);
    }
    if change.binary {
        out.push_str("  ");
        out.push_str(&palette.meta("bin"));
    } else if let (Some(additions), Some(deletions)) = (change.additions, change.deletions) {
        out.push_str("  ");
        out.push_str(&palette.plus(&format!("+{additions}")));
        out.push(' ');
        out.push_str(&palette.minus(&format!("−{deletions}")));
    }
    out
}

fn compare_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if state.selected_compare_file().is_none() {
        return vec![palette.dim(&truncate_plain("Select a file to preview its diff", width))];
    }
    let preview = &state.compare.preview;
    if preview.loading {
        return vec![palette.dim(&truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![palette.notice(NoticeKind::Error, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => {
            let color = palette.depth() != ColorDepth::None;
            crate::viewer::paint_diff_rows(
                &diff.header_path(),
                &diff.lines,
                0,
                max_rows,
                color,
                palette.theme(),
            )
            .into_iter()
            .map(|line| crate::viewer::clip_line(&line, width))
            .collect()
        }
        None => vec![palette.dim(&truncate_plain("No diff to show", width))],
    }
}

fn compare_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(COMPARE_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(compare_header_content(state, cols, palette));
    let (actions, _) = compare_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = state
        .compare
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);
    let list_height = compare_list_height(rows);
    let selected = state.selected_compare_file().map(|change| &change.path);
    let scroll = compare_scroll(state);
    match &state.compare.files {
        None => {
            let message = if state.compare.error.is_some() {
                String::new()
            } else {
                palette.dim(&truncate_plain("Loading changes…", width))
            };
            if out.len() < target {
                out.push(message);
            }
        }
        Some(files) if files.is_empty() => {
            if out.len() < target {
                out.push(palette.dim(&truncate_plain("No changes", width)));
            }
        }
        Some(files) => {
            for offset in 0..list_height {
                if out.len() >= target {
                    break;
                }
                let content = files
                    .get(scroll + offset)
                    .map(|change| {
                        compare_row_content(change, selected == Some(&change.path), palette)
                    })
                    .unwrap_or_default();
                out.push(content);
            }
        }
    }
    if out.len() < target {
        out.push(String::new());
    }
    if out.len() < target {
        let heading = match state.selected_compare_file() {
            Some(change) => {
                let mut out = String::new();
                out.push_str(&palette.meta("Diff · "));
                out.push_str(&palette.meta(&sanitize_terminal_line(&commit_change_path(change))));
                if let Some(diff) = &state.compare.preview.file {
                    out.push_str(&palette.meta(" · "));
                    out.push_str(&palette.plus(&format!("+{}", diff.additions)));
                    out.push(' ');
                    out.push_str(&palette.minus(&format!("−{}", diff.deletions)));
                }
                out
            }
            None => String::new(),
        };
        out.push(heading);
    }
    let max_preview = target.saturating_sub(out.len());
    if max_preview > 0 {
        let lines = compare_preview_rows(state, width, max_preview, palette);
        for index in 0..max_preview {
            out.push(lines.get(index).cloned().unwrap_or_default());
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn session_action_list(state: &GitWorkspaceState) -> Vec<(SessionAction, &'static str, bool)> {
    vec![
        (
            SessionAction::OpenDiff,
            "Open diff",
            state.selected_session_file().is_some(),
        ),
        (SessionAction::Back, "Back", true),
    ]
}

fn session_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(SessionAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = session_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn session_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<SessionAction> {
    if row != SESSION_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = session_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && session_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

/// Short, distinguishing 8-character label for a transcript session id.
///
/// omp ids are prefixed by a timestamp with the real id after the last `_`
/// (`2026-12-24T11-06-08-125Z_01a2a7ba-d17d-...`); file-backed ids use a
/// path separator. Take the part after the last `_`, `/` or `\` first, then
/// the first 8 characters. UUID-shaped ids have no separator and keep their
/// first 8 characters (`eb9ebac9-8eda-...` → `eb9ebac9`).
fn session_label(session_id: &str) -> String {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return "?".to_string();
    }
    let remainder = match session_id.rfind('_') {
        Some(index) => &session_id[index + 1..],
        None => match session_id.rfind(['/', '\\']) {
            Some(index) => &session_id[index + 1..],
            None => session_id,
        },
    };
    let remainder = if remainder.is_empty() {
        session_id
    } else {
        remainder
    };
    remainder.chars().take(8).collect()
}

fn session_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let (view_agent, view_session, view_base) = match &state.view {
        ViewState::SessionChanges {
            agent,
            session_id,
            base_oid,
            ..
        } => (agent.clone(), session_id.clone(), base_oid.clone()),
        _ => (String::new(), String::new(), None),
    };
    let agent = state
        .session
        .agent
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or(view_agent);
    let session = state
        .session
        .session_id
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or(view_session);
    let base = state.session.base.clone().or(view_base);
    let from_first_commit = state.session.from_first_commit;
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        "Session Changes",
        Style::Bold,
    );
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &sanitize_terminal_line(&agent),
        Style::Default,
    );
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &sanitize_terminal_line(&session_label(&session)),
        Style::Meta,
    );
    if from_first_commit {
        push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            "from the first commit",
            Style::Meta,
        );
    } else if let Some(base) = base {
        push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &short_sha(&base),
            Style::Sha,
        );
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            "..HEAD",
            Style::Branch { head: true },
        );
    }
    out
}

pub fn session_list_height(rows: usize) -> usize {
    compare_list_height(rows)
}

fn session_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::SessionChanges { scroll, .. } => *scroll,
        _ => 0,
    }
}

pub fn session_row_at(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<RepoPath> {
    if row < SESSION_LIST_START {
        return None;
    }
    let height = session_list_height(rows);
    let offset = row - SESSION_LIST_START;
    if offset >= height {
        return None;
    }
    let index = session_scroll(state) + offset;
    state
        .session
        .files
        .as_ref()?
        .get(index)
        .map(|change| change.path.clone())
}

fn session_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if state.selected_session_file().is_none() {
        return vec![palette.dim(&truncate_plain("Select a file to preview its diff", width))];
    }
    let preview = &state.session.preview;
    if preview.loading {
        return vec![palette.dim(&truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![palette.notice(NoticeKind::Error, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => {
            let color = palette.depth() != ColorDepth::None;
            crate::viewer::paint_diff_rows(
                &diff.header_path(),
                &diff.lines,
                0,
                max_rows,
                color,
                palette.theme(),
            )
            .into_iter()
            .map(|line| crate::viewer::clip_line(&line, width))
            .collect()
        }
        None => vec![palette.dim(&truncate_plain("No diff to show", width))],
    }
}

fn session_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(SESSION_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(session_header_content(state, cols, palette));
    let (actions, _) = session_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = state
        .session
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);
    if state.session.no_tracked {
        if out.len() < target {
            out.push(palette.dim(&truncate_plain(
                "no tracked commits for this session",
                width,
            )));
        }
        while out.len() < target {
            out.push(String::new());
        }
        out.truncate(target);
        return out;
    }
    let list_height = session_list_height(rows);
    let selected = state.selected_session_file().map(|change| &change.path);
    let scroll = session_scroll(state);
    match &state.session.files {
        None => {
            let message = if state.session.error.is_some() {
                String::new()
            } else {
                palette.dim(&truncate_plain("Loading session changes…", width))
            };
            if out.len() < target {
                out.push(message);
            }
        }
        Some(files) if files.is_empty() => {
            if out.len() < target {
                out.push(palette.dim(&truncate_plain("No changes", width)));
            }
        }
        Some(files) => {
            for offset in 0..list_height {
                if out.len() >= target {
                    break;
                }
                let content = files
                    .get(scroll + offset)
                    .map(|change| {
                        compare_row_content(change, selected == Some(&change.path), palette)
                    })
                    .unwrap_or_default();
                out.push(content);
            }
        }
    }
    if out.len() < target {
        out.push(String::new());
    }
    if out.len() < target {
        let heading = match state.selected_session_file() {
            Some(change) => {
                let mut out = String::new();
                out.push_str(&palette.meta("Diff · "));
                out.push_str(&palette.meta(&sanitize_terminal_line(&commit_change_path(change))));
                if let Some(diff) = &state.session.preview.file {
                    out.push_str(&palette.meta(" · "));
                    out.push_str(&palette.plus(&format!("+{}", diff.additions)));
                    out.push(' ');
                    out.push_str(&palette.minus(&format!("−{}", diff.deletions)));
                }
                out
            }
            None => String::new(),
        };
        out.push(heading);
    }
    let max_preview = target.saturating_sub(out.len());
    if max_preview > 0 {
        let lines = session_preview_rows(state, width, max_preview, palette);
        for index in 0..max_preview {
            out.push(lines.get(index).cloned().unwrap_or_default());
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn branch_compare_header_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Option<(usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let ViewState::BranchCompare { base, target, .. } = &state.view else {
        return (String::new(), None);
    };
    let base_text = sanitize_terminal_line(base);
    let target_text = sanitize_terminal_line(target);
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &base_text,
        Style::Branch { head: false },
    );
    push_fitted(palette, &mut out, &mut used, width, " ← ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &target_text,
        Style::Branch { head: true },
    );
    let mut swap_span = None;
    if let Some(data) = &state.branch_compare.data {
        let counts = format!("  ↑{} ↓{}", data.ahead, data.behind);
        if used + chars_len(&counts) <= width {
            push_fitted(palette, &mut out, &mut used, width, &counts, Style::Meta);
        }
    }
    if used + 2 + 4 <= width {
        out.push_str(&palette.dim("  "));
        used += 2;
        swap_span = Some((pad + used, pad + used + 4));
        out.push_str(&palette.accent("swap"));
    }
    (out, swap_span)
}

fn branch_compare_header_content(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> String {
    branch_compare_header_layout(state, cols, palette).0
}

/// Whether the header `swap` link occupies `(row, col)`.
pub fn branch_compare_swap_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> bool {
    if row != BRANCH_COMPARE_HEADER_ROW {
        return false;
    }
    let (_, span) = branch_compare_header_layout(state, cols, Palette::new(ColorDepth::None));
    span.is_some_and(|(start, end)| col >= start && col < end)
}

fn branch_compare_tabs_layout(
    cols: usize,
    active: CompareTab,
    palette: Palette,
) -> (String, Vec<(CompareTab, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let tabs = [
        CompareTab::MergeBase,
        CompareTab::Direct,
        CompareTab::Commits,
    ];
    for (index, tab) in tabs.iter().enumerate() {
        let label = tab.label();
        let len = chars_len(label);
        let sep_len = if index + 1 < tabs.len() { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*tab, col, col + len));
        if *tab == active {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < tabs.len() {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn branch_compare_tab_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<CompareTab> {
    if row != BRANCH_COMPARE_TABS_ROW {
        return None;
    }
    let ViewState::BranchCompare { tab, .. } = &state.view else {
        return None;
    };
    let (_, spans) = branch_compare_tabs_layout(cols, *tab, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(_, start, end)| col >= *start && col < *end)
        .map(|(tab, _, _)| tab)
}

fn branch_compare_action_list(
    state: &GitWorkspaceState,
) -> Vec<(BranchCompareAction, &'static str, bool)> {
    let ViewState::BranchCompare { tab, .. } = &state.view else {
        return Vec::new();
    };
    match tab {
        CompareTab::Commits => vec![
            (
                BranchCompareAction::OpenCommit,
                "Open commit",
                state.selected_branch_compare_commit().is_some(),
            ),
            (BranchCompareAction::Back, "Back", true),
        ],
        _ => vec![
            (
                BranchCompareAction::OpenDiff,
                "Open diff",
                state.selected_branch_compare_file().is_some(),
            ),
            (BranchCompareAction::Back, "Back", true),
        ],
    }
}

fn branch_compare_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(BranchCompareAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = branch_compare_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(
                action,
                BranchCompareAction::OpenDiff
                    | BranchCompareAction::OpenCommit
                    | BranchCompareAction::Back
            ) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn branch_compare_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<BranchCompareAction> {
    if row != BRANCH_COMPARE_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = branch_compare_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && branch_compare_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

pub fn branch_compare_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let available = body_rows.saturating_sub(BRANCH_COMPARE_LIST_START);
    if available == 0 {
        0
    } else if available >= 6 {
        (available / 2).max(3)
    } else {
        available.saturating_sub(1).max(1).min(available)
    }
}

fn branch_compare_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::BranchCompare { scroll, .. } => *scroll,
        _ => 0,
    }
}

pub fn branch_compare_file_row_at(
    state: &GitWorkspaceState,
    rows: usize,
    row: usize,
) -> Option<RepoPath> {
    if row < BRANCH_COMPARE_LIST_START {
        return None;
    }
    let height = branch_compare_list_height(rows);
    let offset = row - BRANCH_COMPARE_LIST_START;
    if offset >= height {
        return None;
    }
    let index = branch_compare_scroll(state) + offset;
    state
        .branch_compare_files()?
        .get(index)
        .map(|change| change.path.clone())
}

enum BranchCommitLine<'a> {
    Heading(String),
    Commit(&'a GitCommit),
}

fn branch_compare_commit_lines(data: &BranchCompare) -> Vec<BranchCommitLine<'_>> {
    let mut lines = Vec::new();
    let target_label = sanitize_terminal_line(&data.target_label);
    lines.push(BranchCommitLine::Heading(format!(
        "Only in {} · {}",
        target_label,
        data.target_only.len()
    )));
    if data.target_only.is_empty() {
        lines.push(BranchCommitLine::Heading("  no commits".to_string()));
    }
    for commit in &data.target_only {
        lines.push(BranchCommitLine::Commit(commit));
    }
    let base_label = sanitize_terminal_line(&data.base_label);
    lines.push(BranchCommitLine::Heading(format!(
        "Only in {} · {}",
        base_label,
        data.base_only.len()
    )));
    if data.base_only.is_empty() {
        lines.push(BranchCommitLine::Heading("  no commits".to_string()));
    }
    for commit in &data.base_only {
        lines.push(BranchCommitLine::Commit(commit));
    }
    lines
}

pub fn branch_compare_commit_row_at(
    state: &GitWorkspaceState,
    rows: usize,
    row: usize,
) -> Option<Oid> {
    if row < BRANCH_COMPARE_LIST_START {
        return None;
    }
    let height = branch_compare_list_height(rows);
    let offset = row - BRANCH_COMPARE_LIST_START;
    if offset >= height {
        return None;
    }
    let data = state.branch_compare.data.as_ref()?;
    let index = branch_compare_scroll(state) + offset;
    match branch_compare_commit_lines(data).get(index)? {
        BranchCommitLine::Commit(commit) => Some(commit.id.clone()),
        BranchCommitLine::Heading(_) => None,
    }
}

fn branch_compare_commit_row_content(
    commit: &GitCommit,
    selected: bool,
    cols: usize,
    palette: Palette,
) -> String {
    let width = content_width(cols);
    let subject = sanitize_terminal_line(&commit.subject);
    let author = sanitize_terminal_line(&commit.author_name);
    let rel = rel_time(chrono::Utc::now().timestamp(), commit.author_time);
    let sha = short_sha(&commit.id);
    let mut suffix = String::new();
    if shows_metadata_column(cols) {
        suffix.push_str("  ");
        suffix.push_str(&author);
        suffix.push_str("  ");
        suffix.push_str(&rel);
    }
    if shows_refs(cols) {
        suffix.push_str("  ");
        suffix.push_str(&sha);
    }
    let subject_budget = width.saturating_sub(2 + chars_len(&suffix)).max(1);
    let subject = truncate_plain(&subject, subject_budget);
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, "● ", Style::Lane(0));
    if selected {
        out.push_str(&palette.bold(&subject));
    } else if commit.parents.len() > 1 {
        out.push_str(&palette.dim(&subject));
    } else {
        out.push_str(&subject);
    }
    used += chars_len(&subject);
    if used + chars_len(&suffix) <= width {
        if shows_metadata_column(cols) {
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                &author,
                Style::Author(&author),
            );
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(palette, &mut out, &mut used, width, &rel, Style::Meta);
        }
        if shows_refs(cols) {
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(palette, &mut out, &mut used, width, &sha, Style::Sha);
        }
    }
    out
}

fn branch_compare_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if state.selected_branch_compare_file().is_none() {
        return vec![palette.dim(&truncate_plain("Select a file to preview its diff", width))];
    }
    let preview = &state.branch_compare.preview;
    if preview.loading {
        return vec![palette.dim(&truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![palette.notice(NoticeKind::Error, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => {
            let color = palette.depth() != ColorDepth::None;
            crate::viewer::paint_diff_rows(
                &diff.header_path(),
                &diff.lines,
                0,
                max_rows,
                color,
                palette.theme(),
            )
            .into_iter()
            .map(|line| crate::viewer::clip_line(&line, width))
            .collect()
        }
        None => vec![palette.dim(&truncate_plain("No diff to show", width))],
    }
}

fn branch_compare_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(BRANCH_COMPARE_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(branch_compare_header_content(state, cols, palette));
    let ViewState::BranchCompare { tab, .. } = &state.view else {
        return out;
    };
    let tab = *tab;
    let (tabs, _) = branch_compare_tabs_layout(cols, tab, palette);
    out.push(tabs);
    let (actions, _) = branch_compare_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = if let Some(error) = &state.branch_compare.error {
        let text = sanitize_terminal_line(error);
        palette.notice(
            NoticeKind::Error,
            &truncate_plain(&format!("error: {text}"), width),
        )
    } else if state
        .branch_compare
        .data
        .as_ref()
        .is_some_and(|data| data.merge_base.is_none())
    {
        palette.meta(&truncate_plain(
            "no merge base — showing direct diff only",
            width,
        ))
    } else {
        String::new()
    };
    out.push(error_row);
    let data = state.branch_compare.data.as_ref();
    let loading = state.branch_compare.loading;
    if data.is_none() {
        let message = if loading {
            palette.dim(&truncate_plain("Loading comparison…", width))
        } else {
            String::new()
        };
        if out.len() < target {
            out.push(message);
        }
    } else if let Some(data) = data {
        let list_height = branch_compare_list_height(rows);
        let scroll = branch_compare_scroll(state);
        match tab {
            CompareTab::Commits => {
                let lines = branch_compare_commit_lines(data);
                let selected = state
                    .selected_branch_compare_commit()
                    .map(|commit| commit.id.clone());
                for offset in 0..list_height {
                    if out.len() >= target {
                        break;
                    }
                    let content = match lines.get(scroll + offset) {
                        Some(BranchCommitLine::Heading(label)) => {
                            palette.meta(&truncate_plain(label, width))
                        }
                        Some(BranchCommitLine::Commit(commit)) => {
                            let is_selected = selected.as_ref() == Some(&commit.id);
                            branch_compare_commit_row_content(commit, is_selected, cols, palette)
                        }
                        None => String::new(),
                    };
                    out.push(content);
                }
                if state.branch_compare.loading_more && out.len() < target {
                    out.push(palette.dim(&truncate_plain("loading more…", width)));
                }
            }
            CompareTab::MergeBase | CompareTab::Direct => {
                let files: &[FileChange] = match tab {
                    CompareTab::MergeBase => data.merge_base_changes.as_deref().unwrap_or(&[]),
                    _ => data.direct_changes.as_slice(),
                };
                let selected = state
                    .selected_branch_compare_file()
                    .map(|change| &change.path);
                if tab == CompareTab::MergeBase && data.merge_base.is_none() {
                    if out.len() < target {
                        out.push(palette.dim(&truncate_plain(
                            "No merge base between these branches",
                            width,
                        )));
                    }
                } else if files.is_empty() {
                    if out.len() < target {
                        out.push(palette.dim(&truncate_plain("No changes", width)));
                    }
                } else {
                    for offset in 0..list_height {
                        if out.len() >= target {
                            break;
                        }
                        let content = files
                            .get(scroll + offset)
                            .map(|change| {
                                compare_row_content(change, selected == Some(&change.path), palette)
                            })
                            .unwrap_or_default();
                        out.push(content);
                    }
                }
                if state.branch_compare.loading_more && out.len() < target {
                    out.push(palette.dim(&truncate_plain("loading more…", width)));
                }
                if out.len() < target {
                    out.push(String::new());
                }
                if out.len() < target {
                    let heading = match state.selected_branch_compare_file() {
                        Some(change) => {
                            let mut heading = String::new();
                            heading.push_str(&palette.meta("Diff · "));
                            heading.push_str(
                                &palette.meta(&sanitize_terminal_line(&commit_change_path(change))),
                            );
                            if let Some(diff) = &state.branch_compare.preview.file {
                                heading.push_str(&palette.meta(" · "));
                                heading.push_str(&palette.plus(&format!("+{}", diff.additions)));
                                heading.push(' ');
                                heading.push_str(&palette.minus(&format!("−{}", diff.deletions)));
                            }
                            heading
                        }
                        None => String::new(),
                    };
                    out.push(heading);
                }
                let max_preview = target.saturating_sub(out.len());
                if max_preview > 0 {
                    let lines = branch_compare_preview_rows(state, width, max_preview, palette);
                    for index in 0..max_preview {
                        out.push(lines.get(index).cloned().unwrap_or_default());
                    }
                }
            }
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

/// Whether a worktree row can be removed: clean, unlocked, non-main,
/// non-current, and present on disk.
pub fn worktree_removable(row: &WorktreeRow) -> bool {
    !row.is_main
        && !row.is_current
        && row.locked.is_none()
        && row.prunable.is_none()
        && !row.missing
        && !row.summary_error
        && row.dirty_count == 0
}

fn worktrees_action_list(state: &GitWorkspaceState) -> Vec<(WorktreesAction, &'static str, bool)> {
    let selected = state.selected_worktree();
    let switchable = selected
        .is_some_and(|row| !row.is_current && !row.bare && !row.missing && row.prunable.is_none());
    let openable = selected.is_some_and(|row| !row.missing && row.prunable.is_none());
    let removable = selected.is_some_and(worktree_removable);
    let prunable = state
        .worktrees
        .rows
        .iter()
        .any(|row| row.prunable.is_some());
    let mut actions = vec![
        (WorktreesAction::Switch, "Switch", switchable),
        (WorktreesAction::OpenInNewTab, "Open in new tab", openable),
        (WorktreesAction::NewWorktree, "New worktree…", true),
        (WorktreesAction::Remove, "Remove…", removable),
        (WorktreesAction::Prune, "Prune", prunable),
    ];
    if selected.is_some_and(|row| state.worktree_agent(&row.path).is_some()) {
        actions.push((
            WorktreesAction::OpenAgentSession,
            "Open agent session…",
            true,
        ));
    }
    actions
}

fn worktrees_hints(actions: &[(WorktreesAction, &'static str, bool)]) -> String {
    let mut parts: Vec<&str> = actions
        .iter()
        .filter(|(_, _, enabled)| *enabled)
        .map(|(action, _, _)| match action {
            WorktreesAction::Switch => "Enter switch",
            WorktreesAction::OpenInNewTab => "t new tab",
            WorktreesAction::NewWorktree => "n new worktree",
            WorktreesAction::Remove => "d remove",
            WorktreesAction::Prune => "p prune",
            WorktreesAction::OpenAgentSession => "a agent",
        })
        .collect();
    parts.push("r refresh");
    parts.push("q close");
    parts.join(" · ")
}

fn worktrees_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(WorktreesAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = worktrees_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if *action == WorktreesAction::Switch {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

/// Which action link (if any) occupies `col` on `row` in the Worktrees view.
pub fn worktrees_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<WorktreesAction> {
    if row != WORKTREES_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = worktrees_actions_layout(state, cols, Palette::new(ColorDepth::None));
    let actions = worktrees_action_list(state);
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && actions
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

pub fn worktrees_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(WORKTREES_LIST_START)
}

fn worktrees_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::Worktrees { scroll, .. } => *scroll,
        _ => 0,
    }
}

/// Which worktree row (if any) occupies `row` in the Worktrees list.
pub fn worktree_row_at(
    state: &GitWorkspaceState,
    rows: usize,
    row: usize,
) -> Option<std::path::PathBuf> {
    if row < WORKTREES_LIST_START {
        return None;
    }
    let height = worktrees_list_height(rows);
    let offset = row - WORKTREES_LIST_START;
    if offset >= height {
        return None;
    }
    let index = worktrees_scroll(state) + offset;
    state
        .worktrees
        .rows
        .get(index)
        .map(|worktree| worktree.path.clone())
}

fn worktree_row_content(
    row: &WorktreeRow,
    selected: bool,
    palette: Palette,
    cols: usize,
    agent: Option<&WorktreeAgentLink>,
) -> String {
    let width = content_width(cols);
    let mut out = String::new();
    let mut used = 0usize;
    if row.is_current {
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            "● ",
            Style::Branch { head: true },
        );
    } else {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
    }
    let name = sanitize_terminal_line(&row.name);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &name,
        if row.is_current || selected {
            Style::Bold
        } else {
            Style::Default
        },
    );
    if row.bare {
        push_fitted(palette, &mut out, &mut used, width, "  bare", Style::Dim);
    } else if row.detached {
        let short: String = row.head.as_deref().unwrap_or("").chars().take(7).collect();
        if !short.is_empty() {
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
            push_fitted(palette, &mut out, &mut used, width, &short, Style::Sha);
        }
    } else if let Some(branch) = &row.branch {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &sanitize_terminal_line(branch),
            Style::Branch {
                head: row.is_current,
            },
        );
    }
    if let Some(link) = agent {
        let agent = sanitize_terminal_line(&link.agent);
        let text = match link
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(status) => format!("  {agent} · {}", sanitize_terminal_line(status)),
            None => format!("  {agent}"),
        };
        push_fitted(palette, &mut out, &mut used, width, &text, Style::Dim);
    }
    push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &sanitize_terminal_line(&row.path.display().to_string()),
        Style::Meta,
    );
    if row.summary_error {
        push_fitted(palette, &mut out, &mut used, width, "  ?", Style::Meta);
    } else {
        if row.dirty_count > 0 {
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                &format!("  ● {}", row.dirty_count),
                Style::Notice(NoticeKind::Waiting),
            );
        }
        if let (Some(ahead), Some(behind)) = (row.ahead, row.behind)
            && (ahead > 0 || behind > 0)
        {
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                &format!("  ↑{ahead} ↓{behind}"),
                Style::Meta,
            );
        }
    }
    if row.locked.is_some() {
        push_fitted(palette, &mut out, &mut used, width, "  locked", Style::Dim);
    }
    if row.prunable.is_some() {
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            "  prunable",
            Style::Dim,
        );
    }
    out
}

fn worktrees_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<(String, bool)> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(WORKTREES_ACTIONS_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<(String, bool)> = Vec::with_capacity(target);
    let (actions, _) = worktrees_actions_layout(state, cols, palette);
    out.push((actions, false));
    if let Some(error) = &state.worktrees.error {
        let text = sanitize_terminal_line(error);
        out.push((
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            ),
            false,
        ));
    } else if state.worktrees.rows.is_empty() {
        let message = if state.worktrees.loading {
            "Loading worktrees…"
        } else {
            "No worktrees"
        };
        out.push((palette.dim(&truncate_plain(message, width)), false));
    }
    let list_height = worktrees_list_height(rows);
    let scroll = worktrees_scroll(state);
    let selected = state.selected_worktree().map(|row| row.path.clone());
    for offset in 0..list_height {
        if out.len() >= target {
            break;
        }
        let Some(row) = state.worktrees.rows.get(scroll + offset) else {
            out.push((String::new(), false));
            continue;
        };
        let is_selected = selected.as_ref() == Some(&row.path);
        out.push((
            worktree_row_content(
                row,
                is_selected,
                palette,
                cols,
                state.worktree_agent(&row.path),
            ),
            is_selected,
        ));
    }
    while out.len() < target {
        out.push((String::new(), false));
    }
    out.truncate(target);
    out
}

fn file_diff_action_list(state: &GitWorkspaceState) -> Vec<(ChangesAction, String, bool)> {
    let target = state.file_diff_target();
    let mut list = Vec::new();
    if let Some((side, _)) = &target {
        match side {
            ChangesSide::Staged => {
                list.push((ChangesAction::Stage, "Stage".to_string(), false));
                list.push((ChangesAction::Unstage, "Unstage".to_string(), true));
            }
            ChangesSide::Unstaged => {
                list.push((ChangesAction::Stage, "Stage".to_string(), true));
                list.push((ChangesAction::Unstage, "Unstage".to_string(), false));
                list.push((ChangesAction::Discard, "Discard…".to_string(), true));
            }
            ChangesSide::Untracked => {
                list.push((ChangesAction::Stage, "Stage".to_string(), true));
            }
            ChangesSide::Conflicted => {
                list.extend(conflict_actions_for_state(state));
            }
        }
    }
    push_mode_actions(&mut list, state);
    list.push((ChangesAction::History, "History".to_string(), true));
    list.push((ChangesAction::Blame, "Blame".to_string(), true));
    list.push((ChangesAction::Back, "Back".to_string(), true));
    list
}

fn file_diff_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(ChangesAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = file_diff_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(
                action,
                ChangesAction::Stage
                    | ChangesAction::Back
                    | ChangesAction::History
                    | ChangesAction::Blame
            ) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    if let Some(note) = whole_file_note(state) {
        push_note(palette, &mut content, &mut col, max_col, &spans, note);
    }
    (content, spans)
}

/// Which action link (if any) occupies `col` on `row` in the File Diff view.
pub fn file_diff_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<ChangesAction> {
    if row != CHANGES_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = file_diff_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start && col < *end && file_diff_action_enabled(state, *action)
        })
        .map(|(action, _, _)| action)
}

fn file_diff_action_enabled(state: &GitWorkspaceState, action: ChangesAction) -> bool {
    file_diff_action_list(state)
        .into_iter()
        .find(|(candidate, _, _)| *candidate == action)
        .is_some_and(|(_, _, enabled)| enabled)
}

fn file_diff_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let path = match &state.file_diff.file {
        Some(file) => file.header_path(),
        None => match &state.view {
            ViewState::FileDiff { path, .. } => path.display_lossy(),
            _ => String::new(),
        },
    };
    let path = sanitize_terminal_line(&path);
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, &path, Style::Bold);
    if let Some(file) = &state.file_diff.file {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &format!("+{}", file.additions),
            Style::Plus,
        );
        push_fitted(palette, &mut out, &mut used, width, " ", Style::Default);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &format!("−{}", file.deletions),
            Style::Minus,
        );
    }
    out
}

/// Visible diff-line rows in the File Diff view for a pane `rows` high.
pub fn file_diff_line_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    target.saturating_sub(3)
}

fn changes_preview_start_row(rows: usize) -> Option<usize> {
    if rows < 2 {
        return None;
    }
    let body_rows = rows - 1;
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    let list_height = changes_list_height(rows);
    let before_preview = 5 + list_height;
    (before_preview < target).then_some(3 + before_preview)
}

fn hunk_click_at(
    patch: &PatchView,
    file: &FileDiff,
    diff_row: usize,
    width: usize,
    content_col: usize,
) -> Option<HunkClick> {
    if !patch.has_hunks() {
        return None;
    }
    let Some(PatchRow::Hunk { index: hunk }) = patch.rows.get(diff_row).copied() else {
        return None;
    };
    let header = &file.lines.get(diff_row)?.text;
    hunk_link_spans(header, patch, width)
        .into_iter()
        .find(|(_, _, start, end)| content_col >= *start && content_col < *end)
        .map(|(link, _, _, _)| HunkClick { hunk, link })
}

/// Which hunk-header link (if any) occupies `(row, col)` in File Diff.
pub fn file_diff_hunk_link_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<HunkClick> {
    let ViewState::FileDiff { scroll, .. } = &state.view else {
        return None;
    };
    let file = state.file_diff.file.as_ref()?;
    let patch = state.file_diff.patch.as_ref()?;
    let offset = row.checked_sub(CHANGES_LIST_START)?;
    if offset >= file_diff_line_height(rows) {
        return None;
    }
    let diff_row = scroll.checked_add(offset)?;
    let content_col = col.checked_sub(pad_len(cols))?;
    hunk_click_at(patch, file, diff_row, content_width(cols), content_col)
}

/// Which changed line (if any) occupies `(row, col)` in File Diff.
pub fn file_diff_line_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<LineRef> {
    let ViewState::FileDiff { scroll, .. } = &state.view else {
        return None;
    };
    let file = state.file_diff.file.as_ref()?;
    let patch = state.file_diff.patch.as_ref()?;
    if !patch.has_hunks() || col < pad_len(cols) || col >= pad_len(cols) + content_width(cols) {
        return None;
    }
    let offset = row.checked_sub(CHANGES_LIST_START)?;
    if offset >= file_diff_line_height(rows) {
        return None;
    }
    let diff_row = scroll.checked_add(offset)?;
    if diff_row >= file.lines.len() {
        return None;
    }
    match patch.rows.get(diff_row).copied()? {
        PatchRow::Changed { hunk, line } => Some(LineRef { hunk, line }),
        _ => None,
    }
}

/// Which hunk-header link (if any) occupies `(row, col)` in the Changes preview.
pub fn changes_preview_hunk_link_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<HunkClick> {
    let ViewState::Changes { .. } = &state.view else {
        return None;
    };
    state.selected_change()?;
    let file = state.changes.preview.file.as_ref()?;
    let patch = state.changes.preview.patch.as_ref()?;
    if row >= rows.saturating_sub(1) {
        return None;
    }
    let start = changes_preview_start_row(rows)?;
    let diff_row = row.checked_sub(start)?;
    if diff_row >= file.lines.len() {
        return None;
    }
    let content_col = col.checked_sub(pad_len(cols))?;
    hunk_click_at(patch, file, diff_row, content_width(cols), content_col)
}

fn file_diff_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(file_diff_header_content(state, cols, palette));
    let (actions, _) = file_diff_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = state
        .file_diff
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);
    let scroll = match &state.view {
        ViewState::FileDiff { scroll, .. } => *scroll,
        _ => 0,
    };
    let max_lines = target.saturating_sub(out.len());
    if max_lines > 0 {
        if state.file_diff.loading && state.file_diff.file.is_none() {
            out.push(palette.dim(&truncate_plain("Loading diff…", width)));
        } else if let Some(error) = &state.file_diff.error
            && state.file_diff.file.is_none()
        {
            let text = sanitize_terminal_line(error);
            out.push(palette.notice(NoticeKind::Error, &truncate_plain(&text, width)));
        } else if let Some(file) = &state.file_diff.file {
            let painted = paint_workspace_diff(
                file,
                state.file_diff.patch.as_ref(),
                scroll,
                max_lines,
                width,
                palette,
                true,
            );
            for line in painted {
                out.push(line);
            }
        } else {
            out.push(palette.dim(&truncate_plain("No diff to show", width)));
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn short_sha(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

fn rel_time(now: i64, timestamp: i64) -> String {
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

fn format_date(timestamp: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Colour role for one Commit Detail signature label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureTone {
    Ok,
    Error,
    Warn,
    Muted,
}

/// Author-line signature label and colour role; `None` for unsigned commits.
pub fn signature_summary(status: &SignatureStatus) -> Option<(String, SignatureTone)> {
    match status.validity {
        SignatureValidity::Good => {
            let signer = status
                .signer
                .as_deref()
                .map(sanitize_terminal_line)
                .filter(|signer| !signer.is_empty());
            let label = match signer {
                Some(signer) => format!("signature: Good ({signer})"),
                None => "signature: Good".to_string(),
            };
            Some((label, SignatureTone::Ok))
        }
        SignatureValidity::Bad => Some(("signature: Bad".to_string(), SignatureTone::Error)),
        SignatureValidity::Unknown => Some((
            "signature: unknown validity".to_string(),
            SignatureTone::Warn,
        )),
        SignatureValidity::Expired => Some(("signature: expired".to_string(), SignatureTone::Warn)),
        SignatureValidity::ExpiredKey => {
            Some(("signature: expired key".to_string(), SignatureTone::Warn))
        }
        SignatureValidity::Revoked => {
            Some(("signature: revoked".to_string(), SignatureTone::Error))
        }
        SignatureValidity::CannotCheck => {
            Some(("signature: unavailable".to_string(), SignatureTone::Muted))
        }
        SignatureValidity::None => None,
    }
}

fn skips_head_chip(refs: &[&GitRef], git_ref: &GitRef) -> bool {
    git_ref.kind == RefKind::Head
        && refs
            .iter()
            .any(|other| other.kind == RefKind::LocalBranch && other.target == git_ref.target)
}

fn ref_chips(refs: &[&GitRef], head: Option<&Oid>, palette: Palette) -> (String, usize) {
    let mut styled = String::new();
    let mut len = 0usize;
    for git_ref in refs {
        if skips_head_chip(refs, git_ref) {
            continue;
        }
        let name = sanitize_terminal_line(&git_ref.name);
        let plain = match git_ref.kind {
            RefKind::Tag => format!("{TAG_GLYPH} {name}"),
            RefKind::Head | RefKind::LocalBranch | RefKind::RemoteBranch => {
                format!("{BRANCH_GLYPH} {name}")
            }
        };
        let is_head = head.is_some_and(|head| head == &git_ref.target);
        let chip = match git_ref.kind {
            RefKind::LocalBranch if is_head => palette.branch(true, &plain),
            RefKind::LocalBranch => palette.branch(false, &plain),
            RefKind::Head => palette.branch(true, &plain),
            RefKind::RemoteBranch => palette.remote(&plain),
            RefKind::Tag => palette.tag(&plain),
        };
        if len > 0 {
            styled.push(' ');
            len += 1;
        }
        styled.push_str(&chip);
        len += chars_len(&plain);
    }
    (styled, len)
}

/// Character spans `(start, end, ref)` of the rendered chips, relative to the
/// start of the chip text.
fn ref_chip_spans(refs: &[&GitRef], _head: Option<&Oid>) -> Vec<(usize, usize, GitRef)> {
    let mut spans = Vec::new();
    let mut len = 0usize;
    for git_ref in refs {
        if skips_head_chip(refs, git_ref) {
            continue;
        }
        let name = sanitize_terminal_line(&git_ref.name);
        let plain_len = 1 + 1 + chars_len(&name);
        if len > 0 {
            len += 1;
        }
        spans.push((len, len + plain_len, (*git_ref).clone()));
        len += plain_len;
    }
    spans
}

fn graph_prefix(
    state: &GitWorkspaceState,
    row: &rex_explorer_core::git::graph::GraphRow,
    palette: Palette,
) -> (String, usize) {
    let mut styled = String::new();
    let mut len = 0usize;
    for cell in row.cells.iter().take(GRAPH_MAX_LANES) {
        let glyph = cell.glyph.to_string();
        styled.push_str(&palette.lane(cell.lane, &glyph));
        len += 1;
        if let Some(right) = cell.right {
            styled.push_str(&palette.lane(right, "─"));
        } else {
            styled.push(' ');
        }
        len += 1;
    }
    if row.cells.len() > GRAPH_MAX_LANES {
        styled.push_str(&palette.dim("…"));
        len += 1;
    }
    let target = state.graph.max_cells.min(GRAPH_MAX_LANES) * 2 + usize::from(state.graph.overflow);
    if len < target {
        styled.push_str(&" ".repeat(target - len));
        len = target;
    }
    (styled, len)
}

fn graph_row_content(
    state: &GitWorkspaceState,
    row: &rex_explorer_core::git::graph::GraphRow,
    cols: usize,
    palette: Palette,
) -> (String, bool, Option<(usize, usize)>) {
    let width = content_width(cols);
    let (prefix, prefix_len) = graph_prefix(state, row, palette);
    let Some(index) = row.commit else {
        return (prefix, false, None);
    };
    let Some(commit) = state.graph.commits.get(index) else {
        return (prefix, false, None);
    };
    let selected = matches!(
        &state.view,
        ViewState::Graph { selected: Some(oid), .. } if oid == &commit.id
    );
    let is_head = state.graph.head.as_ref() == Some(&commit.id);
    let (refs_styled, refs_len) = if shows_refs(cols) {
        let refs = state.graph.refs_for(&commit.id);
        ref_chips(&refs, state.graph.head.as_ref(), palette)
    } else {
        (String::new(), 0)
    };
    let author = sanitize_terminal_line(&commit.author_name);
    let author_display = truncate_plain(&author, 12);
    let rel = rel_time(chrono::Utc::now().timestamp(), commit.author_time);
    let sha = short_sha(&commit.id);
    let right_plain = if shows_metadata_column(cols) {
        format!("{author_display}  {rel}  {sha}")
    } else {
        String::new()
    };
    let right_len = chars_len(&right_plain);
    let right_reserve = if right_len > 0 { right_len + 2 } else { 0 };
    let refs_sep = usize::from(refs_len > 0);
    let agent_link = state.agent.commits.get(&commit.id);
    let badge_reserve = agent_link
        .map(|link| 1 + agent_badge_width(link))
        .unwrap_or(0);
    let subject_budget = width
        .saturating_sub(prefix_len + refs_len + refs_sep + right_reserve + badge_reserve)
        .max(1);
    let subject_plain = sanitize_terminal_line(&commit.subject);
    let subject_text = truncate_plain(&subject_plain, subject_budget);
    let subject_styled = if selected || is_head {
        palette.bold(&subject_text)
    } else if commit.parents.len() > 1 {
        palette.dim(&subject_text)
    } else {
        subject_text.clone()
    };
    let mut line = prefix;
    line.push_str(&refs_styled);
    if refs_len > 0 {
        line.push(' ');
    }
    line.push_str(&subject_styled);
    let mut line_len = prefix_len + refs_len + refs_sep + chars_len(&subject_text);
    let mut badge_span = None;
    if let Some(link) = agent_link {
        let available = width.saturating_sub(line_len + 1);
        let (badge, badge_len) = agent_badge_painted(link, available, palette);
        if badge_len > 0 {
            line.push(' ');
            let start = line_len + 1;
            line.push_str(&badge);
            line_len = start + badge_len;
            badge_span = Some((start, line_len));
        }
    }
    if right_len > 0 && line_len + 2 + right_len <= width {
        line.push_str(&" ".repeat(width - line_len - right_len));
        line.push_str(&palette.author(&author, &author_display));
        line.push_str(&palette.meta("  "));
        line.push_str(&palette.meta(&rel));
        line.push_str(&palette.meta("  "));
        line.push_str(&palette.sha(&sha));
    }
    (line, selected, badge_span)
}

fn graph_ref_chip_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
    kind: Option<RefKind>,
) -> Option<GitRef> {
    if !shows_refs(cols) || row < GRAPH_LIST_START {
        return None;
    }
    let height = graph_list_height(rows);
    let offset = row - GRAPH_LIST_START;
    if offset >= height {
        return None;
    }
    let top = match &state.view {
        ViewState::Graph { top, .. } => *top,
        _ => 0,
    };
    let graph_row = state.graph.rows.get(top + offset)?;
    let commit_index = graph_row.commit?;
    let commit = state.graph.commits.get(commit_index)?;
    let (_, prefix_len) = graph_prefix(state, graph_row, Palette::new(ColorDepth::None));
    let refs = state.graph.refs_for(&commit.id);
    let spans = ref_chip_spans(&refs, state.graph.head.as_ref());
    let start = pad_len(cols) + prefix_len;
    spans
        .into_iter()
        .find(|(span_start, span_end, git_ref)| {
            kind.is_none_or(|kind| git_ref.kind == kind)
                && col >= start + span_start
                && col < start + span_end
        })
        .map(|(_, _, git_ref)| git_ref)
}

/// Local-branch chip under `(row, col)` in the Graph list, for checkout.
pub fn graph_ref_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<GitRef> {
    graph_ref_chip_at(state, cols, rows, row, col, Some(RefKind::LocalBranch))
}

/// Any ref chip (local/remote/tag/HEAD) under `(row, col)` in the Graph.
pub fn graph_any_ref_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<GitRef> {
    graph_ref_chip_at(state, cols, rows, row, col, None)
}

/// Tag chip under `(row, col)` in the Graph list.
pub fn graph_tag_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<GitRef> {
    graph_ref_chip_at(state, cols, rows, row, col, Some(RefKind::Tag))
}

/// Tag chip on the Commit Detail refs row under `(row, col)`.
pub fn commit_tag_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<GitRef> {
    if row != COMMIT_REFS_ROW || !shows_refs(cols) {
        return None;
    }
    let detail = state.commit.detail.as_ref()?;
    let refs: Vec<&GitRef> = state
        .commit
        .refs
        .iter()
        .filter(|git_ref| git_ref.target == detail.commit.id)
        .collect();
    let spans = ref_chip_spans(&refs, Some(&detail.commit.id));
    let start = pad_len(cols);
    let max_col = start + content_width(cols);
    if col >= max_col {
        return None;
    }
    spans
        .into_iter()
        .find(|(span_start, span_end, git_ref)| {
            git_ref.kind == RefKind::Tag && col >= start + span_start && col < start + span_end
        })
        .map(|(_, _, git_ref)| git_ref)
}

/// The single-cell brand glyph for an agent, when `icons.rs` has a verified
/// mark for it. Brands without a real mark return `None`.
fn agent_badge_glyph(agent: &str) -> Option<Icon> {
    WindowLogo::from_program(agent).mark()
}

/// Session label for the badge; empty when the link carries no session id so
/// no trailing separator is painted.
fn agent_badge_session(link: &CommitAgentLink) -> String {
    if link.session_id.trim().is_empty() {
        String::new()
    } else {
        session_label(&sanitize_terminal_line(&link.session_id))
    }
}

/// Visible width of the untruncated badge for `link`.
fn agent_badge_width(link: &CommitAgentLink) -> usize {
    let agent = sanitize_terminal_line(&link.agent);
    let glyph_len = agent_badge_glyph(&link.agent)
        .filter(|mark| chars_len(mark.glyph) == 1)
        .map_or(0, |mark| chars_len(mark.glyph) + 1);
    let session = agent_badge_session(link);
    let session_len = if session.is_empty() {
        0
    } else {
        chars_len(&session) + 1
    };
    glyph_len + chars_len(&agent) + session_len + if link.live { 0 } else { chars_len(" (closed)") }
}

/// Painted agent badge fitted to at most `max_cells` visible characters:
/// the brand glyph in its icon colour, the agent name in the brand colour
/// (bold live, dim closed), the session label dim, and `(closed)` dim. The
/// drop order under width pressure is glyph, then session label, then
/// `(closed)`, with the agent name last.
fn agent_badge_painted(
    link: &CommitAgentLink,
    max_cells: usize,
    palette: Palette,
) -> (String, usize) {
    if max_cells == 0 {
        return (String::new(), 0);
    }
    let agent = sanitize_terminal_line(&link.agent);
    let session = agent_badge_session(link);
    let closed = if link.live { "" } else { " (closed)" };
    let mark = agent_badge_glyph(&link.agent).filter(|mark| chars_len(mark.glyph) == 1);
    let glyph_len = mark.map_or(0, |mark| chars_len(mark.glyph) + 1);
    let full_len = agent_badge_width(link);
    let name_len = chars_len(&agent);
    let session_len = if session.is_empty() {
        0
    } else {
        1 + chars_len(&session)
    };
    let closed_len = chars_len(closed);
    let mut out = String::new();
    let mut used = 0usize;
    if full_len <= max_cells
        && let Some(mark) = mark
    {
        out.push_str(&palette.icon(mark.rgb, mark.glyph));
        out.push(' ');
        used += glyph_len;
    }
    let remaining = max_cells.saturating_sub(used);
    if remaining == 0 {
        return (out, used);
    }
    let name_owned;
    let name: &str = if name_len <= remaining {
        &agent
    } else {
        name_owned = truncate_plain(&agent, remaining);
        &name_owned
    };
    let closed_fits = closed_len > 0 && name_len + closed_len <= remaining;
    let session_fits = !session.is_empty() && name_len + closed_len + session_len <= remaining;
    if !name.is_empty() {
        let painted = match mark {
            Some(mark) if link.live => palette.icon_bold(mark.rgb, name),
            Some(mark) => palette.icon_dim(mark.rgb, name),
            None if link.live => palette.bold(name),
            None => palette.dim(name),
        };
        out.push_str(&painted);
        used += chars_len(name);
    }
    if session_fits {
        out.push(' ');
        out.push_str(&palette.meta(&session));
        used += session_len;
    }
    if closed_fits {
        out.push_str(&palette.dim(closed));
        used += closed_len;
    }
    (out, used)
}

/// Commit whose agent badge is under `(row, col)` in the Graph list.
pub fn graph_agent_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<CommitAgentLink> {
    if row < GRAPH_LIST_START {
        return None;
    }
    let height = graph_list_height(rows);
    let offset = row - GRAPH_LIST_START;
    if offset >= height {
        return None;
    }
    let top = match &state.view {
        ViewState::Graph { top, .. } => *top,
        _ => 0,
    };
    let graph_row = state.graph.rows.get(top + offset)?;
    let commit_index = graph_row.commit?;
    let commit = state.graph.commits.get(commit_index)?;
    let link = state.agent.commits.get(&commit.id)?;
    let (_, _, badge_span) =
        graph_row_content(state, graph_row, cols, Palette::new(ColorDepth::None));
    let (start, end) = badge_span?;
    let start = pad_len(cols) + start;
    let end = pad_len(cols) + end;
    (col >= start && col < end).then(|| link.clone())
}

fn graph_action_list(state: &GitWorkspaceState) -> Vec<(GraphAction, &'static str, bool)> {
    let enabled = state.selected_graph_commit().is_some();
    vec![
        (GraphAction::OpenDetails, "Open details", enabled),
        (GraphAction::Compare, "Compare…", enabled),
        (GraphAction::CopySha, "Copy SHA", enabled),
        (GraphAction::NewBranch, "New branch here…", enabled),
        (GraphAction::Reflog, "Reflog", true),
    ]
}

struct GraphHeaderLayout {
    content: String,
    actions: Vec<(GraphAction, usize, usize)>,
    sync: Vec<(SyncAction, usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
enum GraphHeaderItem {
    Action(GraphAction, &'static str, bool),
    Sync(SyncAction),
}

fn graph_header_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> GraphHeaderLayout {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut sync_spans = Vec::new();
    let mut col = pad;
    let mut reflog = None;
    let mut items: Vec<GraphHeaderItem> = Vec::new();
    for (action, label, enabled) in graph_action_list(state) {
        if action == GraphAction::Reflog {
            reflog = Some(GraphHeaderItem::Action(action, label, enabled));
        } else {
            items.push(GraphHeaderItem::Action(action, label, enabled));
        }
    }
    for action in [
        SyncAction::Fetch,
        SyncAction::Pull,
        SyncAction::Push,
        SyncAction::FetchAll,
    ] {
        items.push(GraphHeaderItem::Sync(action));
    }
    if let Some(item) = reflog {
        items.push(item);
    }
    let mut drew_any = false;
    for item in items {
        let (label, enabled) = match item {
            GraphHeaderItem::Action(_, label, enabled) => (label, enabled),
            GraphHeaderItem::Sync(action) => (
                action.label(),
                sync_disabled_reason(state, action).is_none(),
            ),
        };
        let len = chars_len(label);
        let sep_len = if drew_any { 3 } else { 0 };
        if col + sep_len + len > max_col {
            break;
        }
        if drew_any {
            content.push_str(&palette.dim(" · "));
            col += sep_len;
        }
        match item {
            GraphHeaderItem::Action(action, _, _) => {
                spans.push((action, col, col + len));
                if enabled {
                    if matches!(
                        action,
                        GraphAction::OpenDetails
                            | GraphAction::Compare
                            | GraphAction::NewBranch
                            | GraphAction::Reflog
                    ) {
                        content.push_str(&palette.accent(label));
                    } else {
                        content.push_str(label);
                    }
                } else {
                    content.push_str(&palette.dim(label));
                }
            }
            GraphHeaderItem::Sync(action) => {
                sync_spans.push((action, col, col + len));
                if enabled {
                    content.push_str(&palette.accent(label));
                } else {
                    content.push_str(&palette.dim(label));
                }
            }
        }
        col += len;
        drew_any = true;
    }
    GraphHeaderLayout {
        content,
        actions: spans,
        sync: sync_spans,
    }
}

pub fn graph_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<GraphAction> {
    if row != GRAPH_ACTIONS_ROW {
        return None;
    }
    let spans = graph_header_layout(state, cols, Palette::new(ColorDepth::None)).actions;
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && graph_action_list(state)
                    .iter()
                    .any(|(a, _, enabled)| a == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

/// Which sync link (if any) occupies `col` on the Graph actions row.
pub fn graph_sync_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<SyncAction> {
    if row != GRAPH_ACTIONS_ROW {
        return None;
    }
    let spans = graph_header_layout(state, cols, Palette::new(ColorDepth::None)).sync;
    spans
        .into_iter()
        .find(|(_, start, end)| col >= *start && col < *end)
        .map(|(action, _, _)| action)
}

/// Height of the Graph commit list for a pane `rows` high.
pub fn graph_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(GRAPH_LIST_START + GRAPH_DETAIL_BLOCK)
}

pub fn graph_row_at(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<Oid> {
    if row < GRAPH_LIST_START {
        return None;
    }
    let height = graph_list_height(rows);
    let offset = row - GRAPH_LIST_START;
    if offset >= height {
        return None;
    }
    let top = match &state.view {
        ViewState::Graph { top, .. } => *top,
        _ => 0,
    };
    let index = top + offset;
    let graph_row = state.graph.rows.get(index)?;
    let commit_index = graph_row.commit?;
    state
        .graph
        .commits
        .get(commit_index)
        .map(|commit| commit.id.clone())
}

fn graph_filter_entries(state: &GitWorkspaceState) -> Vec<(GraphFilterAction, String)> {
    let filter = &state.graph.filter;
    let mut entries = Vec::new();
    if let Some(author) = &filter.author {
        let value = truncate_plain(&sanitize_terminal_line(author), 24);
        entries.push((
            GraphFilterAction::RemoveAuthor,
            format!("author: {value} ✕"),
        ));
    }
    for (index, path) in filter.paths.iter().enumerate() {
        let value = truncate_plain(&sanitize_terminal_line(&path.display_lossy()), 24);
        entries.push((
            GraphFilterAction::RemovePath(index),
            format!("path: {value} ✕"),
        ));
    }
    if let Some(since) = &filter.since {
        let value = truncate_plain(&sanitize_terminal_line(since), 24);
        entries.push((GraphFilterAction::RemoveSince, format!("since: {value} ✕")));
    }
    if let Some(until) = &filter.until {
        let value = truncate_plain(&sanitize_terminal_line(until), 24);
        entries.push((GraphFilterAction::RemoveUntil, format!("until: {value} ✕")));
    }
    if let Some(pickaxe) = &filter.pickaxe {
        let value = truncate_plain(&sanitize_terminal_line(pickaxe), 24);
        entries.push((
            GraphFilterAction::RemovePickaxe,
            format!("contains: {value} ✕"),
        ));
    }
    entries
}

fn graph_filter_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(GraphFilterAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    if !state.graph.filter.is_active() {
        return (content, spans);
    }
    let mut drew = false;
    for (action, raw_label) in graph_filter_entries(state) {
        let sep = if drew { 2 } else { 0 };
        let available = max_col.saturating_sub(col + sep);
        if available < 2 {
            break;
        }
        let raw_len = chars_len(&raw_label);
        let label = if raw_len > available {
            let body: String = raw_label.chars().take(raw_len - 1).collect();
            format!("{}✕", truncate_plain(&body, available - 1))
        } else {
            raw_label
        };
        let len = chars_len(&label);
        if drew {
            content.push_str("  ");
            col += 2;
        }
        let body: String = label.chars().take(len - 1).collect();
        content.push_str(&palette.meta(&body));
        content.push_str(&palette.accent("✕"));
        spans.push((action, col + len - 1, col + len));
        col += len;
        drew = true;
    }
    if drew {
        let clear = "Clear";
        if col + 2 + chars_len(clear) <= max_col {
            content.push_str("  ");
            col += 2;
            spans.push((GraphFilterAction::Clear, col, col + chars_len(clear)));
            content.push_str(&palette.accent(clear));
        }
    }
    (content, spans)
}

/// Filter chip ✕ or `Clear` link under `(row, col)` in the Graph view.
pub fn graph_filter_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<GraphFilterAction> {
    if row != GRAPH_FILTER_ROW || !state.graph.filter.is_active() {
        return None;
    }
    let (_, spans) = graph_filter_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(_, start, end)| col >= *start && col < *end)
        .map(|(action, _, _)| action)
}

fn graph_detail_rows(state: &GitWorkspaceState, cols: usize, palette: Palette) -> Vec<String> {
    let width = content_width(cols);
    let Some(commit) = state.selected_graph_commit() else {
        return vec![palette.dim(&truncate_plain("Select a commit", width))];
    };
    let mut rows = Vec::with_capacity(GRAPH_DETAIL_ROWS);
    rows.push(palette.bold(&truncate_plain(
        &sanitize_terminal_line(&commit.subject),
        width,
    )));
    let author = sanitize_terminal_line(&commit.author_name);
    let date = format_date(commit.author_time);
    let sha = short_sha(&commit.id);
    let mut meta = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut meta,
        &mut used,
        width,
        &author,
        Style::Author(&author),
    );
    push_fitted(palette, &mut meta, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut meta, &mut used, width, &date, Style::Meta);
    push_fitted(palette, &mut meta, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut meta, &mut used, width, &sha, Style::Sha);
    rows.push(meta);
    if shows_refs(cols) {
        let refs = state.graph.refs_for(&commit.id);
        let (chips, _) = ref_chips(&refs, state.graph.head.as_ref(), palette);
        rows.push(crate::viewer::clip_line(&chips, width));
    } else {
        rows.push(String::new());
    }
    let mut parents = String::new();
    let mut used = 0usize;
    if commit.parents.is_empty() {
        push_fitted(
            palette,
            &mut parents,
            &mut used,
            width,
            "root commit",
            Style::Meta,
        );
    } else {
        let prefix = if commit.parents.len() > 1 {
            format!("{MERGE_GLYPH} ")
        } else {
            "parent ".to_string()
        };
        push_fitted(
            palette,
            &mut parents,
            &mut used,
            width,
            &prefix,
            Style::Meta,
        );
        for (index, parent) in commit.parents.iter().enumerate() {
            if index > 0 {
                push_fitted(palette, &mut parents, &mut used, width, " · ", Style::Meta);
            }
            let sha = short_sha(parent);
            push_fitted(palette, &mut parents, &mut used, width, &sha, Style::Sha);
            let subject = state
                .graph
                .commit(parent)
                .map(|commit| sanitize_terminal_line(&commit.subject))
                .unwrap_or_default();
            if !subject.is_empty() {
                push_fitted(palette, &mut parents, &mut used, width, " ", Style::Default);
                push_fitted(
                    palette,
                    &mut parents,
                    &mut used,
                    width,
                    &subject,
                    Style::Meta,
                );
            }
        }
    }
    rows.push(parents);
    rows
}

fn graph_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<(String, bool)> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(GRAPH_ACTIONS_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<(String, bool)> = Vec::with_capacity(target);
    let actions = graph_header_layout(state, cols, palette).content;
    out.push((actions, false));
    let (filter_row, _) = graph_filter_layout(state, cols, palette);
    out.push((filter_row, false));
    let list_height = graph_list_height(rows);
    let top = match &state.view {
        ViewState::Graph { top, .. } => *top,
        _ => 0,
    };
    if state.graph.rows.is_empty() {
        let message = if state.graph.loading {
            let text = if state.graph.filter.is_active() {
                "Searching…"
            } else {
                "Loading history…"
            };
            palette.dim(&truncate_plain(text, width))
        } else if state.graph.cancelled {
            palette.dim(&truncate_plain("Search cancelled", width))
        } else if let Some(error) = &state.graph.error {
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {}", sanitize_terminal_line(error)), width),
            )
        } else {
            palette.dim(&truncate_plain("No commits", width))
        };
        out.push((message, false));
    } else {
        for offset in 0..list_height {
            if out.len() >= target {
                break;
            }
            let index = top + offset;
            let (content, selected) = state
                .graph
                .rows
                .get(index)
                .map(|row| {
                    let (content, selected, _) = graph_row_content(state, row, cols, palette);
                    (crate::viewer::clip_line(&content, width), selected)
                })
                .unwrap_or_default();
            out.push((content, selected));
        }
    }
    if out.len() < target {
        out.push((String::new(), false));
    }
    for line in graph_detail_rows(state, cols, palette) {
        if out.len() >= target {
            break;
        }
        out.push((line, false));
    }
    while out.len() < target {
        out.push((String::new(), false));
    }
    out.truncate(target);
    out
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for raw in text.lines() {
        let clean = sanitize_terminal_line(raw);
        if clean.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line = String::new();
        for word in clean.split_whitespace() {
            let mut rest = word;
            if !line.is_empty() && chars_len(&line) + 1 + chars_len(rest) <= width {
                line.push(' ');
                line.push_str(rest);
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            while chars_len(rest) > width {
                let chunk: String = rest.chars().take(width).collect();
                out.push(chunk);
                rest = rest
                    .char_indices()
                    .nth(width)
                    .map(|(index, _)| &rest[index..])
                    .unwrap_or("");
            }
            line.push_str(rest);
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

fn change_letter(kind: rex_explorer_core::git::status::ChangeKind) -> char {
    use rex_explorer_core::git::status::ChangeKind;
    match kind {
        ChangeKind::Added => 'A',
        ChangeKind::Modified => 'M',
        ChangeKind::Deleted => 'D',
        ChangeKind::Renamed => 'R',
        ChangeKind::Copied => 'C',
        ChangeKind::TypeChanged => 'T',
    }
}

fn commit_change_path(change: &FileChange) -> String {
    match &change.old_path {
        Some(old) if old != &change.path => {
            format!("{} → {}", old.display_lossy(), change.path.display_lossy())
        }
        _ => change.path.display_lossy(),
    }
}

fn commit_file_row(change: &FileChange, width: usize, selected: bool, palette: Palette) -> String {
    let letter = change_letter(change.kind);
    let path = sanitize_terminal_line(&commit_change_path(change));
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &letter.to_string(),
        Style::Change(letter),
    );
    push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
    let path_style = if selected {
        Style::Bold
    } else {
        Style::Default
    };
    push_fitted(palette, &mut out, &mut used, width, &path, path_style);
    if change.binary {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
        push_fitted(palette, &mut out, &mut used, width, "bin", Style::Meta);
    } else if let (Some(additions), Some(deletions)) = (change.additions, change.deletions) {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &format!("+{additions}"),
            Style::Plus,
        );
        push_fitted(palette, &mut out, &mut used, width, " ", Style::Default);
        push_fitted(
            palette,
            &mut out,
            &mut used,
            width,
            &format!("−{deletions}"),
            Style::Minus,
        );
    }
    out
}

fn commit_action_list(state: &GitWorkspaceState) -> Vec<(CommitAction, String, bool)> {
    let has_detail = state.commit.detail.is_some();
    let mut list = Vec::new();
    list.push((CommitAction::CopySha, "Copy SHA".to_string(), has_detail));
    if has_detail && state.viewing_head_commit() && state.amend_offered() {
        list.push((
            CommitAction::Amend,
            "Amend…".to_string(),
            state.amend_enabled(),
        ));
    }
    list.push((
        CommitAction::OpenDiff,
        "Open diff".to_string(),
        state.commit_diff_pair().is_some(),
    ));
    list.push((
        CommitAction::History,
        "History".to_string(),
        has_detail && state.selected_commit_file().is_some(),
    ));
    list.push((
        CommitAction::Blame,
        "Blame".to_string(),
        has_detail && state.selected_commit_file().is_some(),
    ));
    if let Some(detail) = &state.commit.detail {
        for (index, parent) in detail.commit.parents.iter().enumerate() {
            list.push((
                CommitAction::Parent(index),
                format!("Go to parent {}", short_sha(parent)),
                true,
            ));
        }
    }
    list.push((CommitAction::Back, "Back".to_string(), true));
    if has_detail {
        list.push((
            CommitAction::NewBranch,
            "New branch here…".to_string(),
            true,
        ));
    }
    list
}

fn commit_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(CommitAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = commit_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(
                action,
                CommitAction::OpenDiff
                    | CommitAction::Back
                    | CommitAction::History
                    | CommitAction::Blame
                    | CommitAction::NewBranch
                    | CommitAction::Reset
            ) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

fn commit_secondary_action_list(
    state: &GitWorkspaceState,
) -> Vec<(CommitAction, &'static str, bool)> {
    let has_detail = state.commit.detail.is_some();
    vec![
        (CommitAction::CompareHead, "Compare with HEAD", has_detail),
        (
            CommitAction::CompareTree,
            "Compare with working tree",
            has_detail,
        ),
        (CommitAction::Revert, "Revert…", has_detail),
        (CommitAction::CherryPick, "Cherry-pick…", has_detail),
        (CommitAction::Checkout, "Checkout…", has_detail),
    ]
}

fn commit_secondary_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(CommitAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = commit_secondary_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if *action == CommitAction::CompareHead {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

fn commit_reset_action_list(state: &GitWorkspaceState) -> Vec<(CommitAction, &'static str, bool)> {
    vec![(
        CommitAction::Reset,
        reset_action::RESET_LABEL,
        state.commit.detail.is_some(),
    )]
}

fn commit_reset_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(CommitAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    for (action, label, enabled) in commit_reset_action_list(state) {
        let len = chars_len(label);
        if col + len > max_col {
            break;
        }
        spans.push((action, col, col + len));
        if enabled {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
    }
    (content, spans)
}

pub fn commit_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<CommitAction> {
    let (spans, actions) = if row == COMMIT_ACTIONS_ROW {
        let (_, spans) = commit_actions_layout(state, cols, Palette::new(ColorDepth::None));
        let actions = commit_action_list(state)
            .into_iter()
            .map(|(action, _, enabled)| (action, enabled))
            .collect::<Vec<_>>();
        (spans, actions)
    } else if row == COMMIT_SECONDARY_ACTIONS_ROW {
        let (_, spans) =
            commit_secondary_actions_layout(state, cols, Palette::new(ColorDepth::None));
        let actions = commit_secondary_action_list(state)
            .into_iter()
            .map(|(action, _, enabled)| (action, enabled))
            .collect::<Vec<_>>();
        (spans, actions)
    } else if row == COMMIT_RESET_ACTION_ROW {
        let (_, spans) = commit_reset_actions_layout(state, cols, Palette::new(ColorDepth::None));
        let actions = commit_reset_action_list(state)
            .into_iter()
            .map(|(action, _, enabled)| (action, enabled))
            .collect::<Vec<_>>();
        (spans, actions)
    } else {
        return None;
    };
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && actions
                    .iter()
                    .any(|(candidate, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

struct CommitLayoutInfo {
    body_lines: Vec<String>,
    body_present: bool,
    merge_note: bool,
    files_start: usize,
    files_count: usize,
    preview_start: usize,
    preview_count: usize,
    total: usize,
}

fn commit_layout_info(
    state: &GitWorkspaceState,
    detail: &CommitDetail,
    width: usize,
) -> CommitLayoutInfo {
    let body_lines = detail
        .commit
        .body
        .as_deref()
        .map(|body| wrap_text(body, width))
        .unwrap_or_default();
    let body_present = !body_lines.is_empty();
    let merge_note = detail.commit.parents.len() > 1;
    let files_start = body_lines.len() + usize::from(body_present) + usize::from(merge_note);
    let has_files = !detail.files.is_empty();
    let files_count = if has_files { detail.files.len() } else { 1 };
    let after_files = files_start + files_count;
    let preview_start = if has_files {
        after_files + 2
    } else {
        after_files
    };
    let preview_count = if !has_files {
        0
    } else if state.commit.preview.loading || state.commit.preview.error.is_some() {
        1
    } else {
        match &state.commit.preview.file {
            Some(file) if !file.lines.is_empty() => file.lines.len(),
            _ => 1,
        }
    };
    CommitLayoutInfo {
        body_lines,
        body_present,
        merge_note,
        files_start,
        files_count,
        preview_start,
        preview_count,
        total: preview_start + preview_count,
    }
}

pub fn commit_content_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(COMMIT_CONTENT_START)
}

pub fn commit_file_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
) -> Option<RepoPath> {
    if row < COMMIT_CONTENT_START {
        return None;
    }
    let detail = state.commit.detail.as_ref()?;
    let height = commit_content_height(rows);
    let offset = row - COMMIT_CONTENT_START;
    if offset >= height {
        return None;
    }
    let scroll = match &state.view {
        ViewState::Commit { scroll, .. } => *scroll,
        _ => 0,
    };
    let logical = scroll + offset;
    let info = commit_layout_info(state, detail, content_width(cols));
    if detail.files.is_empty()
        || logical < info.files_start
        || logical >= info.files_start + detail.files.len()
    {
        return None;
    }
    detail
        .files
        .get(logical - info.files_start)
        .map(|change| change.path.clone())
}

fn commit_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(COMMIT_ACTIONS_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    let (actions, _) = commit_actions_layout(state, cols, palette);
    out.push(actions);
    let (secondary_actions, _) = commit_secondary_actions_layout(state, cols, palette);
    out.push(secondary_actions);
    let (reset_actions, _) = commit_reset_actions_layout(state, cols, palette);
    out.push(reset_actions);
    let detail = state.commit.detail.as_ref();
    let subject_line = match detail {
        Some(detail) => palette.bold(&truncate_plain(
            &sanitize_terminal_line(&detail.commit.subject),
            width,
        )),
        None if state.commit.loading => palette.dim(&truncate_plain("Loading commit…", width)),
        None => palette.notice(
            NoticeKind::Error,
            &truncate_plain("commit no longer reachable", width),
        ),
    };
    out.push(subject_line);
    let meta_line = match detail {
        Some(detail) => {
            let author = sanitize_terminal_line(&detail.commit.author_name);
            let email = if cols >= 80 {
                detail
                    .commit
                    .author_email
                    .as_ref()
                    .map(|email| format!(" <{}>", sanitize_terminal_line(email)))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let date = format_date(detail.commit.author_time);
            let sha = short_sha(&detail.commit.id);
            let mut meta = String::new();
            let mut used = 0usize;
            push_fitted(
                palette,
                &mut meta,
                &mut used,
                width,
                &author,
                Style::Author(&author),
            );
            if !email.is_empty() {
                push_fitted(palette, &mut meta, &mut used, width, &email, Style::Meta);
            }
            push_fitted(palette, &mut meta, &mut used, width, " · ", Style::Meta);
            push_fitted(palette, &mut meta, &mut used, width, &date, Style::Meta);
            push_fitted(palette, &mut meta, &mut used, width, " · ", Style::Meta);
            push_fitted(palette, &mut meta, &mut used, width, &sha, Style::Sha);
            if let Some(status) = &state.commit.signature.status
                && let Some((label, tone)) = signature_summary(status)
            {
                let style = match tone {
                    SignatureTone::Ok => Style::Notice(NoticeKind::Success),
                    SignatureTone::Error => Style::Notice(NoticeKind::Error),
                    SignatureTone::Warn => Style::Notice(NoticeKind::Waiting),
                    SignatureTone::Muted => Style::Meta,
                };
                push_fitted(palette, &mut meta, &mut used, width, "  ", Style::Meta);
                push_fitted(palette, &mut meta, &mut used, width, &label, style);
            }
            if let Some(link) = state.agent.commits.get(&detail.commit.id) {
                push_fitted(palette, &mut meta, &mut used, width, "  ", Style::Meta);
                let remaining = width.saturating_sub(used);
                let (badge, badge_len) = agent_badge_painted(link, remaining, palette);
                if badge_len > 0 {
                    meta.push_str(&badge);
                }
            }
            meta
        }
        None => match &state.commit.error {
            Some(error) => palette.dim(&truncate_plain(&sanitize_terminal_line(error), width)),
            None => String::new(),
        },
    };
    out.push(meta_line);
    let refs_line = match detail {
        Some(detail) if shows_refs(cols) => {
            let refs: Vec<&GitRef> = state
                .commit
                .refs
                .iter()
                .filter(|git_ref| git_ref.target == detail.commit.id)
                .collect();
            let (chips, _) = ref_chips(&refs, Some(&detail.commit.id), palette);
            crate::viewer::clip_line(&chips, width)
        }
        _ => String::new(),
    };
    out.push(refs_line);
    let agent_line = match detail {
        Some(detail) => match state.agent.commits.get(&detail.commit.id) {
            Some(link) => commit_agent_line(link, width, palette),
            None => String::new(),
        },
        None => String::new(),
    };
    out.push(agent_line);

    let Some(detail) = detail else {
        if !state.commit.loading && target > out.len() {
            out.push(palette.dim(&truncate_plain(
                "The commit may have been garbage-collected or the repository changed.",
                width,
            )));
        }
        while out.len() < target {
            out.push(String::new());
        }
        out.truncate(target);
        return out;
    };
    let info = commit_layout_info(state, detail, width);
    let content_rows = target.saturating_sub(out.len());
    let scroll = match &state.view {
        ViewState::Commit { scroll, .. } => *scroll,
        _ => 0,
    };
    let mut preview_cache: Vec<(usize, String)> = Vec::new();
    if info.preview_count > 0
        && !state.commit.preview.loading
        && state.commit.preview.error.is_none()
        && let Some(file) = &state.commit.preview.file
    {
        let start = scroll.max(info.preview_start);
        let end = (scroll + content_rows).min(info.preview_start + info.preview_count);
        if start < end {
            let offset = start - info.preview_start;
            let count = end - start;
            let color = palette.depth() != ColorDepth::None;
            let painted = crate::viewer::paint_diff_rows(
                &file.header_path(),
                &file.lines,
                offset,
                count,
                color,
                palette.theme(),
            );
            for (index, line) in painted.into_iter().enumerate() {
                preview_cache.push((start + index, crate::viewer::clip_line(&line, width)));
            }
        }
    }
    let selected_file = match &state.view {
        ViewState::Commit { selected_file, .. } => selected_file.as_ref(),
        _ => None,
    };
    for offset in 0..content_rows {
        let logical = scroll + offset;
        if logical >= info.total {
            out.push(String::new());
            continue;
        }
        let line = if logical < info.body_lines.len() {
            info.body_lines[logical].clone()
        } else if info.body_present && logical == info.body_lines.len() {
            String::new()
        } else if info.merge_note
            && logical == info.body_lines.len() + usize::from(info.body_present)
        {
            palette.dim(&truncate_plain("changes vs first parent", width))
        } else if logical >= info.files_start && logical < info.files_start + info.files_count {
            if detail.files.is_empty() {
                palette.dim(&truncate_plain("No changed files", width))
            } else {
                let change = &detail.files[logical - info.files_start];
                commit_file_row(change, width, selected_file == Some(&change.path), palette)
            }
        } else if logical == info.files_start + info.files_count && !detail.files.is_empty() {
            String::new()
        } else if logical == info.files_start + info.files_count + 1 && !detail.files.is_empty() {
            let text = state
                .selected_commit_file()
                .map(|change| format!("Diff · {}", commit_change_path(change)))
                .unwrap_or_else(|| "Diff".to_string());
            palette.dim(&truncate_plain(&text, width))
        } else if logical >= info.preview_start {
            if let Some((_, line)) = preview_cache.iter().find(|(index, _)| *index == logical) {
                line.clone()
            } else if state.commit.preview.loading {
                palette.dim(&truncate_plain("Loading diff…", width))
            } else if let Some(error) = &state.commit.preview.error {
                palette.notice(
                    NoticeKind::Error,
                    &truncate_plain(&sanitize_terminal_line(error), width),
                )
            } else if state
                .commit
                .preview
                .file
                .as_ref()
                .is_some_and(|file| !file.lines.is_empty())
            {
                String::new()
            } else {
                palette.dim(&truncate_plain("No diff to show", width))
            }
        } else {
            String::new()
        };
        out.push(line);
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn commit_agent_line(link: &CommitAgentLink, width: usize, palette: Palette) -> String {
    let agent = sanitize_terminal_line(&link.agent);
    let session = session_label(&sanitize_terminal_line(&link.session_id));
    let state_word = if link.live { "live" } else { "closed" };
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, "Agent  ", Style::Meta);
    match agent_badge_glyph(&link.agent).filter(|mark| chars_len(mark.glyph) == 1) {
        Some(mark) => {
            let glyph_len = chars_len(mark.glyph);
            let remaining = width.saturating_sub(used);
            // Keep at least one cell for the name before spending width on
            // the glyph + separator.
            if remaining > glyph_len + 1 {
                out.push_str(&palette.icon(mark.rgb, mark.glyph));
                out.push(' ');
                used += glyph_len + 1;
            }
            push_fitted_painted(&mut out, &mut used, width, &agent, |text| {
                if link.live {
                    palette.icon_bold(mark.rgb, text)
                } else {
                    palette.icon_dim(mark.rgb, text)
                }
            });
        }
        None => {
            push_fitted_painted(&mut out, &mut used, width, &agent, |text| {
                if link.live {
                    palette.bold(text)
                } else {
                    palette.dim(text)
                }
            });
        }
    }
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, &session, Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, state_word, Style::Meta);
    out
}

/// Agent attribution for the commit detail badge/Agent line under `row`.
pub fn commit_agent_at(state: &GitWorkspaceState, row: usize) -> Option<CommitAgentLink> {
    if row != COMMIT_AGENT_ROW && row != COMMIT_META_ROW {
        return None;
    }
    let detail = state.commit.detail.as_ref()?;
    state.commit_agent(&detail.commit.id).cloned()
}

fn history_action_list(state: &GitWorkspaceState) -> Vec<(HistoryAction, &'static str, bool)> {
    let has = state.selected_history_entry().is_some();
    vec![
        (HistoryAction::OpenCommit, "Open commit", has),
        (HistoryAction::Back, "Back", true),
        (HistoryAction::ViewFile, "View file at this revision", has),
        (HistoryAction::Blame, "Blame at this revision", has),
    ]
}

fn history_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(HistoryAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = history_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(
                action,
                HistoryAction::OpenCommit | HistoryAction::Blame | HistoryAction::Back
            ) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn history_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<HistoryAction> {
    if row != HISTORY_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = history_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && history_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

fn history_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let ViewState::History { path, .. } = &state.view else {
        return String::new();
    };
    let path = sanitize_terminal_line(&path.display_lossy());
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, &path, Style::Bold);
    if state.history.generation.is_some() {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
        let count = state.history.entries.len();
        let label = if count == 1 {
            "1 commit".to_string()
        } else {
            format!("{count} commits")
        };
        push_fitted(palette, &mut out, &mut used, width, &label, Style::Meta);
    }
    out
}

pub fn history_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let available = body_rows.saturating_sub(HISTORY_LIST_START);
    if available == 0 {
        0
    } else if available >= 6 {
        (available / 2).max(3)
    } else {
        available.saturating_sub(1).max(1).min(available)
    }
}

fn history_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::History { scroll, .. } => *scroll,
        _ => 0,
    }
}

pub fn history_row_at(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<Oid> {
    if row < HISTORY_LIST_START {
        return None;
    }
    let height = history_list_height(rows);
    let offset = row - HISTORY_LIST_START;
    if offset >= height {
        return None;
    }
    let index = history_scroll(state) + offset;
    state
        .history
        .entries
        .get(index)
        .map(|entry| entry.commit.id.clone())
}

fn history_row_content(
    entry: &rex_explorer_core::git::history::FileHistoryEntry,
    cols: usize,
    selected: bool,
    palette: Palette,
) -> String {
    let width = content_width(cols);
    let kind = change_letter(entry.kind);
    let subject = sanitize_terminal_line(&entry.commit.subject);
    let rename = entry
        .old_path
        .as_ref()
        .filter(|old| *old != &entry.path)
        .map(|old| format!("{} → {}", old.display_lossy(), entry.path.display_lossy()));
    let rename = rename.map(|text| sanitize_terminal_line(&text));
    let author = sanitize_terminal_line(&entry.commit.author_name);
    let rel = rel_time(chrono::Utc::now().timestamp(), entry.commit.author_time);
    let sha = short_sha(&entry.commit.id);
    let mut suffix = String::new();
    if shows_metadata_column(cols) {
        suffix.push_str("  ");
        suffix.push_str(&author);
        suffix.push_str("  ");
        suffix.push_str(&rel);
    }
    if shows_refs(cols) {
        suffix.push_str("  ");
        suffix.push_str(&sha);
    }
    let rename_len = rename.as_ref().map_or(0, |text| chars_len(text) + 2);
    let suffix_len = chars_len(&suffix);
    let subject_budget = width.saturating_sub(1 + 2 + rename_len + suffix_len).max(1);
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &kind.to_string(),
        Style::Change(kind),
    );
    push_fitted(palette, &mut out, &mut used, width, "  ", Style::Default);
    let subject = truncate_plain(&subject, subject_budget);
    if selected {
        out.push_str(&palette.bold(&subject));
    } else if entry.commit.parents.len() > 1 {
        out.push_str(&palette.dim(&subject));
    } else {
        out.push_str(&subject);
    }
    used += chars_len(&subject);
    if let Some(rename) = &rename
        && used + 2 + chars_len(rename) + suffix_len <= width
    {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
        push_fitted(palette, &mut out, &mut used, width, rename, Style::Meta);
    }
    if used + suffix_len <= width {
        if shows_metadata_column(cols) {
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                &author,
                Style::Author(&author),
            );
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(palette, &mut out, &mut used, width, &rel, Style::Meta);
        }
        if shows_refs(cols) {
            push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
            push_fitted(palette, &mut out, &mut used, width, &sha, Style::Sha);
        }
    }
    out
}

fn history_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    palette: Palette,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if state.selected_history_entry().is_none() {
        return vec![palette.dim(&truncate_plain(
            "Select a commit to preview its diff",
            width,
        ))];
    }
    let preview = &state.history.preview;
    if preview.loading {
        return vec![palette.dim(&truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![palette.notice(NoticeKind::Error, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => {
            let color = palette.depth() != ColorDepth::None;
            crate::viewer::paint_diff_rows(
                &diff.header_path(),
                &diff.lines,
                0,
                max_rows,
                color,
                palette.theme(),
            )
            .into_iter()
            .map(|line| crate::viewer::clip_line(&line, width))
            .collect()
        }
        None => vec![palette.dim(&truncate_plain("No diff to show", width))],
    }
}

fn history_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(HISTORY_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(history_header_content(state, cols, palette));
    let (actions, _) = history_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = state
        .history
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);
    let list_height = history_list_height(rows);
    let selected = state
        .selected_history_entry()
        .map(|entry| entry.commit.id.clone());
    let scroll = history_scroll(state);
    if state.history.entries.is_empty() {
        let message = if state.history.loading {
            palette.dim(&truncate_plain("Loading file history…", width))
        } else if state.history.error.is_some() {
            String::new()
        } else if state.history.generation.is_some() {
            palette.dim(&truncate_plain("No commits touch this file", width))
        } else {
            String::new()
        };
        if out.len() < target {
            out.push(message);
        }
    } else {
        for offset in 0..list_height {
            if out.len() >= target {
                break;
            }
            let content = state
                .history
                .entries
                .get(scroll + offset)
                .map(|entry| {
                    let is_selected = selected.as_ref() == Some(&entry.commit.id);
                    history_row_content(entry, cols, is_selected, palette)
                })
                .unwrap_or_default();
            out.push(content);
        }
        if state.history.loading_more && out.len() < target {
            out.push(palette.dim(&truncate_plain("loading more…", width)));
        }
    }
    if out.len() < target {
        out.push(String::new());
    }
    if out.len() < target {
        let heading = match state.selected_history_entry() {
            Some(entry) => {
                let mut out = String::new();
                out.push_str(&palette.meta("Diff · "));
                out.push_str(&palette.meta(&sanitize_terminal_line(&entry.path.display_lossy())));
                out.push_str(&palette.meta(" @ "));
                out.push_str(&palette.sha(&short_sha(&entry.commit.id)));
                if let Some(diff) = &state.history.preview.file {
                    out.push_str(&palette.meta(" · "));
                    out.push_str(&palette.plus(&format!("+{}", diff.additions)));
                    out.push(' ');
                    out.push_str(&palette.minus(&format!("−{}", diff.deletions)));
                }
                out
            }
            None => String::new(),
        };
        out.push(heading);
    }
    let max_preview = target.saturating_sub(out.len());
    if max_preview > 0 {
        let lines = history_preview_rows(state, width, max_preview, palette);
        for index in 0..max_preview {
            out.push(lines.get(index).cloned().unwrap_or_default());
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn blob_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let ViewState::Blob { rev, path, .. } = &state.view else {
        return String::new();
    };
    let path = sanitize_terminal_line(&path.display_lossy());
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, &path, Style::Bold);
    push_fitted(palette, &mut out, &mut used, width, "  @ ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &short_sha(rev),
        Style::Sha,
    );
    out
}

fn blob_action_content(cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let _ = width;
    palette.accent("Back")
}

pub fn blob_back_at(cols: usize, row: usize, col: usize) -> bool {
    if row != BLOB_ACTIONS_ROW {
        return false;
    }
    let pad = pad_len(cols);
    col >= pad && col < pad + 4
}

fn blob_body(state: &GitWorkspaceState, cols: usize, rows: usize, palette: Palette) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(BLOB_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(blob_header_content(state, cols, palette));
    out.push(blob_action_content(cols, palette));
    let notice = if let Some(error) = &state.blob.error {
        let text = sanitize_terminal_line(error);
        palette.notice(NoticeKind::Error, &truncate_plain(&text, width))
    } else if state.blob.data.as_ref().is_some_and(|data| data.truncated) {
        palette.meta(&truncate_plain("file truncated at 64 KiB", width))
    } else {
        String::new()
    };
    out.push(notice);
    let scroll = match &state.view {
        ViewState::Blob { scroll, .. } => *scroll,
        _ => 0,
    };
    let max_lines = target.saturating_sub(out.len());
    if max_lines > 0 {
        if state.blob.loading && state.blob.data.is_none() {
            out.push(palette.dim(&truncate_plain("Loading file…", width)));
        } else if state.blob.error.is_some() && state.blob.data.is_none() {
            // The error row above already names it.
        } else if let Some(data) = &state.blob.data {
            if data.bytes.iter().take(8192).any(|byte| *byte == 0) {
                out.push(palette.dim(&truncate_plain("binary file — not shown", width)));
            } else {
                let text = String::from_utf8_lossy(&data.bytes);
                let lines: Vec<String> = text
                    .split('\n')
                    .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
                    .collect();
                let lines = if text.ends_with('\n') && lines.len() > 1 {
                    lines[..lines.len() - 1].to_vec()
                } else {
                    lines
                };
                let rel = match &state.view {
                    ViewState::Blob { path, .. } => path.display_lossy(),
                    _ => String::new(),
                };
                let color = palette.depth() != ColorDepth::None;
                let painted = crate::viewer::highlight_lines(
                    &rel,
                    &lines,
                    scroll,
                    max_lines,
                    color,
                    palette.theme(),
                );
                for (offset, line) in painted.into_iter().enumerate() {
                    let number = scroll + offset + 1;
                    let gutter = palette.dim(&format!("{number:>4} "));
                    out.push(format!(
                        "{gutter}{}",
                        crate::viewer::clip_line(&line, width.saturating_sub(5))
                    ));
                }
            }
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn blame_action_list(state: &GitWorkspaceState) -> Vec<(BlameAction, &'static str, bool)> {
    let line = state.selected_blame_line();
    let has_line = line.is_some();
    let committed = line.is_some_and(|line| !line.uncommitted);
    let has_previous = line.is_some_and(|line| line.previous.is_some());
    vec![
        (BlameAction::OpenDiff, "Open diff", has_line),
        (BlameAction::BlameParent, "Blame parent", has_previous),
        (BlameAction::OpenCommit, "Open commit", committed),
        (BlameAction::Back, "Back", true),
    ]
}

fn blame_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(BlameAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = blame_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(action, BlameAction::OpenDiff | BlameAction::Back) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn blame_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<BlameAction> {
    if row != BLAME_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = blame_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && blame_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

fn blame_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let ViewState::Blame { path, rev, .. } = &state.view else {
        return String::new();
    };
    let path_text = sanitize_terminal_line(&path.display_lossy());
    let mut out = String::new();
    let mut used = 0usize;
    push_fitted(palette, &mut out, &mut used, width, &path_text, Style::Bold);
    match rev {
        Some(rev) => {
            push_fitted(palette, &mut out, &mut used, width, "  @ ", Style::Meta);
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                &short_sha(rev),
                Style::Sha,
            );
        }
        None => {
            push_fitted(
                palette,
                &mut out,
                &mut used,
                width,
                "  (working tree)",
                Style::Meta,
            );
        }
    }
    if let Some(blame) = &state.blame.data {
        push_fitted(palette, &mut out, &mut used, width, "  ", Style::Meta);
        let count = blame.lines.len();
        let label = if count == 1 {
            "1 line".to_string()
        } else {
            format!("{count} lines")
        };
        push_fitted(palette, &mut out, &mut used, width, &label, Style::Meta);
    }
    out
}

pub fn blame_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(BLAME_LIST_START)
}

fn blame_scroll(state: &GitWorkspaceState) -> usize {
    match &state.view {
        ViewState::Blame { scroll, .. } => *scroll,
        _ => 0,
    }
}

fn blame_gutter_width(state: &GitWorkspaceState, cols: usize) -> usize {
    if shows_metadata_column(cols) {
        7 + 1 + 10 + 1 + 4 + 3
    } else if shows_refs(cols) {
        let uncommitted = state
            .blame
            .data
            .as_ref()
            .is_some_and(|blame| blame.lines.iter().any(|line| line.uncommitted));
        if uncommitted { 13 + 3 } else { 7 + 3 }
    } else {
        0
    }
}

fn blame_gutter_text(
    state: &GitWorkspaceState,
    line: &BlameLine,
    previous_commit: Option<&Oid>,
    cols: usize,
    palette: Palette,
) -> String {
    let width = blame_gutter_width(state, cols);
    if width == 0 {
        return String::new();
    }
    let sep_len = 3;
    let body_width = width - sep_len;
    if previous_commit == Some(&line.commit) {
        return format!("{}{}", " ".repeat(body_width), palette.dim(" │ "));
    }
    if line.uncommitted {
        let text = truncate_plain("Not committed", body_width);
        let pad = body_width.saturating_sub(chars_len(&text));
        return format!(
            "{}{}{}",
            " ".repeat(pad),
            palette.meta(&text),
            palette.dim(" │ ")
        );
    }
    let sha = short_sha(&line.commit);
    if shows_metadata_column(cols) {
        let author = truncate_plain(&sanitize_terminal_line(&line.author), 10);
        let age = rel_time(chrono::Utc::now().timestamp(), line.author_time);
        let age = truncate_plain(&age, 4);
        format!(
            "{}{} {}{} {}{}",
            palette.sha(&format!("{sha:>7}")),
            " ",
            palette.author(&line.author, &format!("{author:<10}")),
            " ",
            palette.meta(&format!("{age:>4}")),
            palette.dim(" │ "),
        )
    } else {
        let pad = body_width.saturating_sub(chars_len(&sha));
        format!(
            "{}{}{}",
            " ".repeat(pad),
            palette.sha(&sha),
            palette.dim(" │ ")
        )
    }
}

pub fn blame_row_line(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<u32> {
    if row < BLAME_LIST_START {
        return None;
    }
    let height = blame_list_height(rows);
    let offset = row - BLAME_LIST_START;
    if offset >= height {
        return None;
    }
    let index = blame_scroll(state) + offset;
    state
        .blame
        .data
        .as_ref()?
        .lines
        .get(index)
        .map(|line| line.final_line)
}

/// Commit under the attribution gutter at `(row, col)`, when the line is
/// committed (uncommitted lines have no commit to open).
pub fn blame_gutter_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> Option<Oid> {
    let gutter = blame_gutter_width(state, cols);
    if gutter == 0 {
        return None;
    }
    let content_col = col.checked_sub(pad_len(cols))?;
    if content_col >= gutter {
        return None;
    }
    if row < BLAME_LIST_START {
        return None;
    }
    let height = blame_list_height(rows);
    let offset = row - BLAME_LIST_START;
    if offset >= height {
        return None;
    }
    let index = blame_scroll(state) + offset;
    let line = state.blame.data.as_ref()?.lines.get(index)?;
    (!line.uncommitted).then(|| line.commit.clone())
}

fn blame_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(BLAME_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(blame_header_content(state, cols, palette));
    let (actions, _) = blame_actions_layout(state, cols, palette);
    out.push(actions);
    let error_row = state
        .blame
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {text}"), width),
            )
        })
        .unwrap_or_default();
    out.push(error_row);
    let max_lines = target.saturating_sub(out.len());
    if max_lines > 0 {
        if state.blame.loading && state.blame.data.is_none() {
            out.push(palette.dim(&truncate_plain("Loading blame…", width)));
        } else if state.blame.error.is_some() && state.blame.data.is_none() {
            // The error row above already names it.
        } else if let Some(blame) = &state.blame.data {
            let scroll = blame_scroll(state);
            let selected = state.selected_blame_line().map(|line| line.final_line);
            let rel = match &state.view {
                ViewState::Blame { path, .. } => path.display_lossy(),
                _ => String::new(),
            };
            let contents: Vec<String> = blame
                .lines
                .iter()
                .map(|line| sanitize_terminal_line(&line.content))
                .collect();
            let color = palette.depth() != ColorDepth::None;
            let painted = crate::viewer::highlight_lines(
                &rel,
                &contents,
                scroll,
                max_lines,
                color,
                palette.theme(),
            );
            let gutter_width = blame_gutter_width(state, cols);
            let code_width = width.saturating_sub(gutter_width + 2);
            for (offset, code) in painted.into_iter().enumerate() {
                let index = scroll + offset;
                let Some(line) = blame.lines.get(index) else {
                    break;
                };
                let previous_commit = index
                    .checked_sub(1)
                    .and_then(|prev| blame.lines.get(prev))
                    .map(|prev| &prev.commit);
                let gutter = blame_gutter_text(state, line, previous_commit, cols, palette);
                let is_selected = selected == Some(line.final_line);
                let marker = if is_selected {
                    palette.accent("› ")
                } else {
                    "  ".to_string()
                };
                let code = crate::viewer::clip_line(&code, code_width);
                out.push(format!("{gutter}{marker}{code}"));
            }
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn stash_part_label(part: StashPart) -> &'static str {
    match part {
        StashPart::Staged => "Staged",
        StashPart::Unstaged => "Unstaged",
        StashPart::Untracked => "Untracked",
    }
}

fn stash_part_changes(detail: &StashDetail, part: StashPart) -> &[FileChange] {
    match part {
        StashPart::Staged => &detail.staged,
        StashPart::Unstaged => &detail.unstaged,
        StashPart::Untracked => &detail.untracked,
    }
}

fn stash_action_list(state: &GitWorkspaceState) -> Vec<(StashDetailAction, &'static str, bool)> {
    let has_detail = state.stash.detail.is_some();
    let has_file = state.stash_diff_target().is_some();
    vec![
        (StashDetailAction::Apply, "Apply", has_detail),
        (StashDetailAction::Pop, "Pop", has_detail),
        (StashDetailAction::Drop, "Drop…", has_detail),
        (StashDetailAction::Branch, "Branch…", has_detail),
        (StashDetailAction::OpenDiff, "Open diff", has_file),
        (StashDetailAction::Back, "Back", true),
    ]
}

fn stash_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(StashDetailAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = stash_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            if matches!(
                action,
                StashDetailAction::OpenDiff | StashDetailAction::Branch | StashDetailAction::Back
            ) {
                content.push_str(&palette.accent(label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn stash_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<StashDetailAction> {
    if row != STASH_ACTIONS_ROW {
        return None;
    }
    let (_, spans) = stash_actions_layout(state, cols, Palette::new(ColorDepth::None));
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && stash_action_list(state)
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

enum StashLine {
    Group(StashPart),
    File(StashPart, RepoPath),
    Empty,
    Blank,
    PreviewHeading(StashPart, RepoPath),
}

struct StashLayout {
    prefix: Vec<StashLine>,
    preview_start: usize,
    preview_count: usize,
    total: usize,
}

fn stash_layout(state: &GitWorkspaceState, _cols: usize) -> StashLayout {
    let Some(detail) = &state.stash.detail else {
        return StashLayout {
            prefix: Vec::new(),
            preview_start: 0,
            preview_count: 0,
            total: 0,
        };
    };
    let mut prefix = Vec::new();
    for part in [StashPart::Staged, StashPart::Unstaged, StashPart::Untracked] {
        let changes = stash_part_changes(detail, part);
        if changes.is_empty() {
            continue;
        }
        prefix.push(StashLine::Group(part));
        for change in changes {
            prefix.push(StashLine::File(part, change.path.clone()));
        }
    }
    if prefix.is_empty() {
        prefix.push(StashLine::Empty);
    }
    let selected = state
        .selected_stash_file()
        .map(|(part, change)| (part, change.path.clone()));
    if let Some((part, path)) = &selected {
        prefix.push(StashLine::Blank);
        prefix.push(StashLine::PreviewHeading(*part, path.clone()));
    }
    let preview_start = prefix.len();
    let preview_count = if selected.is_some() {
        if state.stash.preview.loading || state.stash.preview.error.is_some() {
            1
        } else {
            match &state.stash.preview.file {
                Some(file) if !file.lines.is_empty() => file.lines.len(),
                _ => 1,
            }
        }
    } else {
        0
    };
    let total = preview_start + preview_count;
    StashLayout {
        prefix,
        preview_start,
        preview_count,
        total,
    }
}

pub fn stash_content_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(STASH_CONTENT_START)
}

pub fn stash_file_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
) -> Option<(StashPart, RepoPath)> {
    if row < STASH_CONTENT_START {
        return None;
    }
    let height = stash_content_height(rows);
    let offset = row - STASH_CONTENT_START;
    if offset >= height {
        return None;
    }
    let scroll = match &state.view {
        ViewState::Stash { scroll, .. } => *scroll,
        _ => 0,
    };
    let logical = scroll + offset;
    let layout = stash_layout(state, cols);
    match layout.prefix.get(logical) {
        Some(StashLine::File(part, path)) => Some((*part, path.clone())),
        _ => None,
    }
}

/// Scroll offset that keeps the selected stash file inside the visible
/// content window.
pub fn stash_selection_scroll(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
) -> Option<usize> {
    let height = stash_content_height(rows);
    if height == 0 {
        return None;
    }
    let (part, path) = state
        .selected_stash_file()
        .map(|(part, change)| (part, change.path.clone()))?;
    let layout = stash_layout(state, cols);
    let index = layout.prefix.iter().position(|line| {
        matches!(line, StashLine::File(candidate, file) if *candidate == part && *file == path)
    })?;
    let scroll = match &state.view {
        ViewState::Stash { scroll, .. } => *scroll,
        _ => 0,
    };
    Some(if index < scroll {
        index
    } else if index >= scroll + height {
        index + 1 - height
    } else {
        scroll
    })
}

fn stash_header_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    let index = match &state.view {
        ViewState::Stash { index, .. } => *index,
        _ => 0,
    };
    let name = format!("stash@{{{index}}}");
    let text = match &state.stash.detail {
        Some(detail) => {
            let message = sanitize_terminal_line(&detail.message);
            format!("{name}  {message}")
        }
        None if state.stash.loading => "Loading stash…".to_string(),
        None => name,
    };
    if state.stash.detail.is_some() {
        palette.bold(&truncate_plain(&text, width))
    } else if state.stash.loading {
        palette.dim(&truncate_plain(&text, width))
    } else {
        palette.bold(&truncate_plain(&text, width))
    }
}

fn stash_meta_content(state: &GitWorkspaceState, cols: usize, palette: Palette) -> String {
    let width = content_width(cols);
    if let Some(error) = &state.stash.error {
        let text = sanitize_terminal_line(error);
        return palette.notice(
            NoticeKind::Error,
            &truncate_plain(&format!("error: {text}"), width),
        );
    }
    let Some(detail) = &state.stash.detail else {
        return String::new();
    };
    let mut out = String::new();
    let mut used = 0usize;
    let branch = detail
        .branch
        .as_deref()
        .map(sanitize_terminal_line)
        .unwrap_or_else(|| "(detached)".to_string());
    push_fitted(palette, &mut out, &mut used, width, "branch ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &branch,
        Style::Branch { head: false },
    );
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &format_date(detail.author_time),
        Style::Meta,
    );
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(palette, &mut out, &mut used, width, "base ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &short_sha(&detail.base),
        Style::Sha,
    );
    push_fitted(palette, &mut out, &mut used, width, " · ", Style::Meta);
    push_fitted(
        palette,
        &mut out,
        &mut used,
        width,
        &short_sha(&detail.sha),
        Style::Sha,
    );
    out
}

fn stash_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(STASH_ACTIONS_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    let (actions, _) = stash_actions_layout(state, cols, palette);
    out.push(actions);
    out.push(stash_header_content(state, cols, palette));
    out.push(stash_meta_content(state, cols, palette));
    let Some(detail) = state.stash.detail.as_ref() else {
        if !state.stash.loading && state.stash.error.is_none() && out.len() < target {
            out.push(palette.dim(&truncate_plain(
                "The stash may have been dropped or the repository changed.",
                width,
            )));
        }
        while out.len() < target {
            out.push(String::new());
        }
        out.truncate(target);
        return out;
    };
    let layout = stash_layout(state, cols);
    let content_rows = target.saturating_sub(out.len());
    let scroll = match &state.view {
        ViewState::Stash { scroll, .. } => *scroll,
        _ => 0,
    };
    let preview = &state.stash.preview;
    let mut preview_cache: Vec<(usize, String)> = Vec::new();
    if layout.preview_count > 0
        && !preview.loading
        && preview.error.is_none()
        && let Some(file) = &preview.file
    {
        let start = scroll.max(layout.preview_start);
        let end = (scroll + content_rows).min(layout.preview_start + layout.preview_count);
        if start < end {
            let offset = start - layout.preview_start;
            let count = end - start;
            let color = palette.depth() != ColorDepth::None;
            let painted = crate::viewer::paint_diff_rows(
                &file.header_path(),
                &file.lines,
                offset,
                count,
                color,
                palette.theme(),
            );
            for (index, line) in painted.into_iter().enumerate() {
                preview_cache.push((start + index, crate::viewer::clip_line(&line, width)));
            }
        }
    }
    let selected = state
        .selected_stash_file()
        .map(|(part, change)| (part, change.path.clone()));
    for offset in 0..content_rows {
        let logical = scroll + offset;
        if logical >= layout.total {
            out.push(String::new());
            continue;
        }
        let line = if logical < layout.prefix.len() {
            match &layout.prefix[logical] {
                StashLine::Group(part) => {
                    let count = stash_part_changes(detail, *part).len();
                    palette.meta(&truncate_plain(
                        &format!("{} ({count})", stash_part_label(*part)),
                        width,
                    ))
                }
                StashLine::File(part, path) => stash_part_changes(detail, *part)
                    .iter()
                    .find(|change| &change.path == path)
                    .map(|change| {
                        let is_selected = selected.as_ref() == Some(&(*part, change.path.clone()));
                        commit_file_row(change, width, is_selected, palette)
                    })
                    .unwrap_or_default(),
                StashLine::Empty => palette.dim(&truncate_plain("No changed files", width)),
                StashLine::Blank => String::new(),
                StashLine::PreviewHeading(part, path) => {
                    let text = sanitize_terminal_line(&format!(
                        "Diff · {} ({})",
                        path.display_lossy(),
                        stash_part_label(*part)
                    ));
                    let mut line = palette.meta(&truncate_plain(&text, width));
                    if let Some(file) = &preview.file {
                        let stats = format!("  +{} −{}", file.additions, file.deletions);
                        if chars_len(&text) + chars_len(&stats) <= width {
                            line.push_str(&palette.plus(&format!("  +{}", file.additions)));
                            line.push(' ');
                            line.push_str(&palette.minus(&format!("−{}", file.deletions)));
                        }
                    }
                    line
                }
            }
        } else if let Some((_, line)) = preview_cache.iter().find(|(index, _)| *index == logical) {
            line.clone()
        } else if preview.loading {
            palette.dim(&truncate_plain("Loading diff…", width))
        } else if let Some(error) = &preview.error {
            let text = sanitize_terminal_line(error);
            palette.notice(NoticeKind::Error, &truncate_plain(&text, width))
        } else if preview
            .file
            .as_ref()
            .is_some_and(|file| !file.lines.is_empty())
        {
            String::new()
        } else {
            palette.dim(&truncate_plain("No diff to show", width))
        };
        out.push(line);
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

fn reflog_short_ref(ref_name: &str) -> String {
    if ref_name == "HEAD" {
        "HEAD".to_string()
    } else {
        ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_name)
            .to_string()
    }
}

fn reflog_ref_label(state: &GitWorkspaceState) -> String {
    match &state.view {
        ViewState::Reflog { ref_name, .. } => {
            format!("{} ▾", sanitize_terminal_line(&reflog_short_ref(ref_name)))
        }
        _ => String::new(),
    }
}

fn reflog_header_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, usize, usize) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let label = truncate_plain(&reflog_ref_label(state), width);
    let label_len = chars_len(&label);
    let end = pad + label_len;
    let mut content = palette.accent(&label);
    if let Some(note) = state
        .reflog
        .note
        .as_deref()
        .map(sanitize_terminal_line)
        .filter(|note| !note.is_empty())
    {
        let remaining = width.saturating_sub(label_len);
        if remaining > 2 {
            content.push_str("  ");
            content.push_str(&palette.dim(&truncate_plain(&note, remaining - 2)));
        }
    }
    (content, pad, end)
}

/// Whether `(row, col)` hits the Reflog header ref selector link.
pub fn reflog_ref_link_at(state: &GitWorkspaceState, cols: usize, row: usize, col: usize) -> bool {
    if row != REFLOG_HEADER_ROW || !matches!(state.view, ViewState::Reflog { .. }) {
        return false;
    }
    let (_, start, end) = reflog_header_layout(state, cols, Palette::new(ColorDepth::None));
    col >= start && col < end
}

fn reflog_error_footer_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> Option<(String, usize, usize)> {
    let error = state.reflog.error.as_ref()?;
    if state.reflog.entries.is_empty() {
        return None;
    }
    let width = content_width(cols);
    let pad = pad_len(cols);
    let retry = "Retry";
    let sep = " · ";
    let suffix_len = chars_len(sep) + chars_len(retry);
    let text = format!("error: {}", sanitize_terminal_line(error));
    if width <= suffix_len {
        let content = palette.notice(NoticeKind::Error, &truncate_plain(&text, width));
        return Some((content, pad, pad));
    }
    let truncated = truncate_plain(&text, width - suffix_len);
    let mut content = palette.notice(NoticeKind::Error, &truncated);
    let mut col = pad + chars_len(&truncated);
    content.push_str(&palette.dim(sep));
    col += chars_len(sep);
    content.push_str(&palette.accent(retry));
    Some((content, col, col + chars_len(retry)))
}

/// Whether the Reflog load-more error footer's `Retry` link occupies
/// `(row, col)`.
pub fn reflog_retry_at(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    row: usize,
    col: usize,
) -> bool {
    if !matches!(state.view, ViewState::Reflog { .. }) {
        return false;
    }
    let height = reflog_list_height(rows);
    if height == 0 || row != REFLOG_LIST_START + height - 1 {
        return false;
    }
    let Some((_, start, end)) =
        reflog_error_footer_layout(state, cols, Palette::new(ColorDepth::None))
    else {
        return false;
    };
    col >= start && col < end
}

/// Row actions offered for the currently selected Reflog entry (`(action,
/// label, enabled)`). A missing object only offers Copy SHA.
pub fn reflog_action_list(state: &GitWorkspaceState) -> Vec<(ReflogAction, &'static str, bool)> {
    let selected = state.selected_reflog_entry();
    let has_selection = selected.is_some();
    let exists = selected.is_some_and(|entry| entry.exists);
    vec![
        (ReflogAction::OpenCommit, "Open commit", exists),
        (ReflogAction::CreateBranch, "Create branch here…", exists),
        (ReflogAction::Checkout, "Checkout", exists),
        (ReflogAction::Reset, "Reset current branch to here…", exists),
        (ReflogAction::CopySha, "Copy SHA", has_selection),
    ]
}

fn reflog_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    palette: Palette,
) -> (String, Vec<(ReflogAction, usize, usize)>) {
    let width = content_width(cols);
    let pad = pad_len(cols);
    let max_col = pad + width;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut col = pad;
    let actions = reflog_action_list(state);
    let total = actions.len();
    for (index, (action, label, enabled)) in actions.iter().enumerate() {
        let len = chars_len(label);
        let sep_len = if index + 1 < total { 3 } else { 0 };
        if col + len + sep_len > max_col {
            break;
        }
        spans.push((*action, col, col + len));
        if *enabled {
            content.push_str(&palette.accent(label));
        } else {
            content.push_str(&palette.dim(label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&palette.dim(" · "));
            col += 3;
        }
    }
    (content, spans)
}

pub fn reflog_action_at(
    state: &GitWorkspaceState,
    cols: usize,
    row: usize,
    col: usize,
) -> Option<ReflogAction> {
    if row != REFLOG_ACTIONS_ROW || !matches!(state.view, ViewState::Reflog { .. }) {
        return None;
    }
    let (_, spans) = reflog_actions_layout(state, cols, Palette::new(ColorDepth::None));
    let actions = reflog_action_list(state);
    spans
        .into_iter()
        .find(|(action, start, end)| {
            col >= *start
                && col < *end
                && actions
                    .iter()
                    .any(|(candidate, _, enabled)| candidate == action && *enabled)
        })
        .map(|(action, _, _)| action)
}

/// Height of the Reflog entry list for a pane `rows` high.
pub fn reflog_list_height(rows: usize) -> usize {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    body_rows.saturating_sub(REFLOG_LIST_START)
}

pub fn reflog_row_at(state: &GitWorkspaceState, rows: usize, row: usize) -> Option<usize> {
    if row < REFLOG_LIST_START {
        return None;
    }
    let height = reflog_list_height(rows);
    let offset = row - REFLOG_LIST_START;
    if offset >= height {
        return None;
    }
    let scroll = match &state.view {
        ViewState::Reflog { scroll, .. } => *scroll,
        _ => 0,
    };
    let index = scroll + offset;
    (index < state.reflog.entries.len()).then_some(index)
}

fn reflog_chip_style(action: ReflogChipAction) -> Style<'static> {
    match action {
        ReflogChipAction::Commit | ReflogChipAction::Amend | ReflogChipAction::CherryPick => {
            Style::Plus
        }
        ReflogChipAction::Checkout => Style::Accent,
        ReflogChipAction::Reset => Style::Tag,
        ReflogChipAction::Rebase => Style::Upstream,
        ReflogChipAction::Merge | ReflogChipAction::Pull => Style::Remote,
        ReflogChipAction::Other => Style::Meta,
    }
}

fn reflog_row_content(
    state: &GitWorkspaceState,
    index: usize,
    cols: usize,
    palette: Palette,
) -> (String, bool) {
    let width = content_width(cols);
    let Some(entry) = state.reflog.entries.get(index) else {
        return (String::new(), false);
    };
    let selected = matches!(
        &state.view,
        ViewState::Reflog { selected: Some(selected), .. } if *selected == index
    );
    let selector_width = state
        .reflog
        .entries
        .iter()
        .map(|entry| chars_len(&sanitize_terminal_line(&entry.selector)))
        .max()
        .unwrap_or(1)
        .clamp(1, 24);
    let selector = truncate_plain(&sanitize_terminal_line(&entry.selector), selector_width);
    let selector_padded = format!(
        "{selector}{}",
        " ".repeat(selector_width.saturating_sub(chars_len(&selector)))
    );
    let chip_width = 11usize;
    let chip = truncate_plain(
        &format!(
            "{:<chip_width$}",
            entry.action.label(),
            chip_width = chip_width
        ),
        chip_width,
    );
    let sha = short_sha(&entry.sha);
    let message = sanitize_terminal_line(&entry.message);
    let now = chrono::Utc::now().timestamp();
    let right_plain = if entry.exists {
        rel_time(now, entry.committed_at)
    } else if entry.present {
        "not a commit".to_string()
    } else {
        "gone".to_string()
    };
    let right_len = chars_len(&right_plain);
    let left_len = selector_width + 2 + chip_width + 2 + 7 + 2;
    let msg_budget = width.saturating_sub(left_len + right_len + 2).max(1);
    let message = truncate_plain(&message, msg_budget);
    let message_len = chars_len(&message);
    let mut line = String::new();
    if entry.exists {
        line.push_str(&palette.branch(false, &selector_padded));
        line.push_str("  ");
        line.push_str(&palette.paint(reflog_chip_style(entry.action), &chip));
        line.push_str("  ");
        line.push_str(&palette.sha(&sha));
        line.push_str("  ");
        if selected {
            line.push_str(&palette.bold(&message));
        } else {
            line.push_str(&message);
        }
    } else {
        line.push_str(&palette.dim(&selector_padded));
        line.push_str("  ");
        line.push_str(&palette.dim(&chip));
        line.push_str("  ");
        line.push_str(&palette.dim(&sha));
        line.push_str("  ");
        line.push_str(&palette.dim(&message));
    }
    let line_len = left_len + message_len;
    if right_len > 0 && line_len + 2 + right_len <= width {
        line.push_str(&" ".repeat(width - line_len - right_len));
        if entry.exists {
            line.push_str(&palette.meta(&right_plain));
        } else {
            line.push_str(&palette.dim(&right_plain));
        }
    }
    (line, selected)
}

fn reflog_body(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> Vec<(String, bool)> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(REFLOG_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<(String, bool)> = Vec::with_capacity(target);
    let (header, _, _) = reflog_header_layout(state, cols, palette);
    out.push((header, false));
    let (actions, _) = reflog_actions_layout(state, cols, palette);
    out.push((actions, false));
    let list_height = reflog_list_height(rows);
    let scroll = match &state.view {
        ViewState::Reflog { scroll, .. } => *scroll,
        _ => 0,
    };
    if state.reflog.entries.is_empty() {
        let message = if state.reflog.loading {
            palette.dim(&truncate_plain("Loading reflog…", width))
        } else if let Some(error) = &state.reflog.error {
            palette.notice(
                NoticeKind::Error,
                &truncate_plain(&format!("error: {}", sanitize_terminal_line(error)), width),
            )
        } else if let Some(reason) = &state.reflog.reason {
            palette.dim(&truncate_plain(&sanitize_terminal_line(reason), width))
        } else {
            palette.dim(&truncate_plain("No reflog entries", width))
        };
        out.push((message, false));
    } else {
        let footer = if list_height > 0 {
            reflog_error_footer_layout(state, cols, palette)
        } else {
            None
        };
        let list_rows = if footer.is_some() {
            list_height.saturating_sub(1)
        } else {
            list_height
        };
        for offset in 0..list_rows {
            if out.len() >= target {
                break;
            }
            let index = scroll + offset;
            if index < state.reflog.entries.len() {
                let (content, selected) = reflog_row_content(state, index, cols, palette);
                out.push((crate::viewer::clip_line(&content, width), selected));
            } else {
                out.push((String::new(), false));
            }
        }
        if let Some((content, _, _)) = footer
            && out.len() < target
        {
            out.push((crate::viewer::clip_line(&content, width), false));
        }
    }
    while out.len() < target {
        out.push((String::new(), false));
    }
    out.truncate(target);
    out
}

/// Render one full frame at `cols` x `rows`. The frame starts with a clear +
/// home cursor, then one row per line ending in `ESC[K`.
pub fn render_frame(state: &GitWorkspaceState, cols: usize, rows: usize, color: bool) -> String {
    render_frame_with_palette(state, cols, rows, Palette::from_enabled(color))
}

/// Render one full frame with an explicit palette (truecolor, ANSI-16, or
/// no color). Used by the pane with [`Palette::detect`] and by tests that
/// pin both color modes.
pub fn render_frame_with_palette(
    state: &GitWorkspaceState,
    cols: usize,
    rows: usize,
    palette: Palette,
) -> String {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let mut body: Vec<String> = Vec::with_capacity(rows);
    if body_rows >= 2 {
        // Top padding row; only the title row below it is a drag handle.
        body.push(finish_row("", cols));
    }
    body.push(finish_row(&title_content(state, cols, palette), cols));
    if body.len() < body_rows {
        let (banner, _) = banner_content(state, cols, palette);
        body.push(finish_row(&banner, cols));
    }
    if matches!(state.view, ViewState::Changes { .. }) {
        for content in changes_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::FileDiff { .. }) {
        for content in file_diff_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Compare { .. }) {
        for content in compare_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Graph { .. }) {
        for (content, selected) in graph_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            if selected {
                body.push(finish_selected_row(&content, cols, palette));
            } else {
                body.push(finish_row(&content, cols));
            }
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Reflog { .. }) {
        for (content, selected) in reflog_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            if selected {
                body.push(finish_selected_row(&content, cols, palette));
            } else {
                body.push(finish_row(&content, cols));
            }
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Commit { .. }) {
        for content in commit_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Blame { .. }) {
        for content in blame_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Stash { .. }) {
        for content in stash_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::SessionChanges { .. }) {
        for content in session_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::BranchCompare { .. }) {
        for content in branch_compare_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::History { .. }) {
        for content in history_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Blob { .. }) {
        for content in blob_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::Worktrees { .. }) {
        for (content, selected) in worktrees_body(state, cols, rows, palette) {
            if body.len() >= body_rows {
                break;
            }
            if selected {
                body.push(finish_selected_row(&content, cols, palette));
            } else {
                body.push(finish_row(&content, cols));
            }
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else {
        if body.len() < body_rows {
            body.push(finish_row(&context_content(state, cols, palette), cols));
        }
        if body.len() < body_rows {
            body.push(finish_row(&placeholder_content(state, cols, palette), cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    }
    if rows >= 2 {
        body.push(finish_row(&footer_content(state, cols, palette), cols));
    }
    body.truncate(rows);
    format!("{CLEAR}{}", body.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine, FileDiff, PatchRow, PatchView};
    use crate::git_workspace::state::{
        ChangesFilter, ChangesSide, ChangesState, DiffPreview, GitWorkspaceState, GraphFilter,
        Side, ViewState,
    };
    use rex_explorer_core::git::commit::{
        CommitDetail, CommitPage, GitCommit, SignatureStatus, SignatureValidity,
    };
    use rex_explorer_core::git::compare::CompareTarget;
    use rex_explorer_core::git::conflict::{ConflictEntry, ConflictKind, SideLabels};
    use rex_explorer_core::git::diff::{DiffPair, DiffSide};
    use rex_explorer_core::git::exec::CancelToken;
    use rex_explorer_core::git::graph::{GraphCell, GraphRow};
    use rex_explorer_core::git::in_progress::InProgressKind;
    use rex_explorer_core::git::patch::{
        LineRef, ModeChange, ParsedDiff, PatchSource, WholeFileReason,
    };
    use rex_explorer_core::git::refs::{GitRef, RefKind};
    use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext};
    use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus};
    use rex_explorer_core::git::write::AmendInfo;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn state_with(branch: &str) -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch(branch.to_string()),
            upstream: None,
        };
        GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, RepoPath::new("src/lib.rs").unwrap())),
                scroll: 0,
            },
        )
    }

    fn rows_of(frame: &str) -> Vec<&str> {
        frame
            .strip_prefix(CLEAR)
            .unwrap_or(frame)
            .split("\r\n")
            .collect()
    }

    #[test]
    fn footer_shows_a_sanitized_red_notice() {
        let mut state = state_with("main");
        state.notice = Some("cannot listen on control socket: \x1b[31mdenied\x1b[0m".to_string());
        let frame = render_frame(&state, 80, 6, true);
        let footer = *rows_of(&frame).last().unwrap();
        assert!(
            footer.contains("cannot listen on control socket"),
            "{footer:?}"
        );
        assert!(
            footer.contains("\x1b[31m"),
            "notice must be red: {footer:?}"
        );
        assert!(
            !footer.contains("\x1b[31mdenied\x1b[0m\x1b[0m"),
            "notice text must be sanitized"
        );
    }

    #[test]
    fn footer_shows_operation_result_and_active_notice() {
        let mut state = state_with("main");
        state.op.last_result = Some(super::super::ops::OperationResult {
            ok: false,
            message: "hook says no".into(),
        });
        let frame = render_frame(&state, 80, 6, true);
        let footer = *rows_of(&frame).last().unwrap();
        assert!(footer.contains("hook says no"), "{footer:?}");
        assert!(footer.contains("\x1b[31m"), "failure is red: {footer:?}");

        state.op.last_result = Some(super::super::ops::OperationResult {
            ok: true,
            message: "staged 1 file(s)".into(),
        });
        let frame = render_frame(&state, 80, 6, true);
        let footer = *rows_of(&frame).last().unwrap();
        assert!(footer.contains("staged 1 file(s)"), "{footer:?}");
        assert!(footer.contains("\x1b[32m"), "success is green: {footer:?}");

        state.op.dialog_open = true;
        let frame = render_frame(&state, 80, 6, true);
        let footer = *rows_of(&frame).last().unwrap();
        assert!(footer.contains("waiting for confirmation"), "{footer:?}");
    }

    #[test]
    fn every_row_ends_with_erase_to_end_of_line() {
        let state = state_with("main");
        let frame = render_frame(&state, 80, 8, true);
        let rows = rows_of(&frame);
        assert_eq!(rows.len(), 8);
        for row in rows {
            assert!(row.ends_with("\x1b[K"), "row missing ESC[K: {row:?}");
        }
    }

    #[test]
    fn width_tiers_hide_metadata_then_refs() {
        let state = state_with("feature/branch");
        let wide = render_frame(&state, 80, 6, false);
        let wide_title = rows_of(&wide)[1];
        assert!(
            wide_title.contains("myrepo"),
            "wide title shows repo: {wide_title:?}"
        );
        assert!(
            wide_title.contains("feature/branch"),
            "wide title shows branch: {wide_title:?}"
        );

        let medium = render_frame(&state, 60, 6, false);
        let medium_title = rows_of(&medium)[1];
        assert!(
            !medium_title.contains("myrepo"),
            "medium title hides metadata/repo: {medium_title:?}"
        );
        assert!(
            medium_title.contains("feature/branch"),
            "medium title keeps refs/branch: {medium_title:?}"
        );

        let narrow = render_frame(&state, 35, 6, false);
        let narrow_title = rows_of(&narrow)[1];
        assert!(
            !narrow_title.contains("myrepo"),
            "narrow title hides metadata: {narrow_title:?}"
        );
        assert!(
            !narrow_title.contains("feature/branch"),
            "narrow title hides refs: {narrow_title:?}"
        );
        assert!(
            narrow_title.contains("Changes"),
            "title stays: {narrow_title:?}"
        );
    }

    #[test]
    fn sanitizer_strips_escape_sequences_from_branch_names() {
        let state = state_with("feat\x1b[31mred");
        let frame = render_frame(&state, 100, 6, true);
        assert!(
            !frame.contains("feat\x1b[31mred"),
            "raw branch escape leaked: {frame:?}"
        );
        assert!(
            frame.contains("feat[31mred"),
            "sanitized branch should remain visible: {frame:?}"
        );
    }

    #[test]
    fn title_row_has_icon_title_and_window_controls() {
        let state = state_with("main");
        let frame = render_frame(&state, 80, 5, true);
        let title = rows_of(&frame)[1];
        assert!(title.contains(ICON), "icon: {title:?}");
        assert!(title.contains("Changes"), "title: {title:?}");
        assert!(title.contains("—   ⤢   ✕"), "controls: {title:?}");
    }

    #[test]
    fn title_control_hit_columns_match_the_rendered_glyphs() {
        let state = state_with("main");
        let cols = 80;
        let frame = render_frame(&state, cols, 6, false);
        let title = rows_of(&frame)[1];
        let chars: Vec<char> = title.chars().collect();
        let minimize = chars.iter().position(|c| *c == '—').unwrap();
        let maximize = chars.iter().position(|c| *c == '⤢').unwrap();
        let close = chars.iter().position(|c| *c == '✕').unwrap();
        assert_eq!(
            title_control_at(cols, minimize),
            Some(TitleControl::Minimize)
        );
        assert_eq!(
            title_control_at(cols, maximize),
            Some(TitleControl::Maximize)
        );
        assert_eq!(title_control_at(cols, close), Some(TitleControl::Close));
        assert_eq!(title_control_at(cols, 0), None);
        assert_eq!(title_control_at(cols, minimize + 1), None);
    }

    #[test]
    fn commit_view_names_target_and_loading_state() {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Detached(Oid::new(&"a".repeat(40)).unwrap()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Commit {
                id: Oid::new(&"b".repeat(40)).unwrap(),
                selected_file: None,
                scroll: 0,
            },
        );
        state.commit.loading = true;
        let frame = render_frame(&state, 100, 8, false);
        assert!(frame.contains("Commit Detail"), "{frame:?}");
        assert!(frame.contains("Loading commit…"), "{frame:?}");
        assert!(frame.contains("Back"), "{frame:?}");
        assert!(frame.contains("aaaaaaa"), "detached short sha: {frame:?}");
    }

    fn set_conflict(
        state: &mut GitWorkspaceState,
        path: &str,
        kind: ConflictKind,
        ours: &str,
        theirs: &str,
    ) {
        let code = match kind {
            ConflictKind::BothModified => *b"UU",
            ConflictKind::BothAdded => *b"AA",
            ConflictKind::DeletedByUs => *b"DU",
            ConflictKind::DeletedByThem => *b"UD",
            ConflictKind::AddedByUs => *b"AU",
            ConflictKind::AddedByThem => *b"UA",
            ConflictKind::BothDeleted => *b"DD",
        };
        let stages = [
            matches!(
                kind,
                ConflictKind::BothModified
                    | ConflictKind::DeletedByUs
                    | ConflictKind::DeletedByThem
            ),
            kind.has_ours(),
            kind.has_theirs(),
        ];
        state.changes.conflicts = vec![ConflictEntry {
            path: RepoPath::new(path).unwrap(),
            code,
            stages,
            kind,
            submodule: false,
        }];
        state.changes.side_labels = SideLabels {
            ours: ours.to_string(),
            theirs: theirs.to_string(),
        };
    }

    fn change(
        path: &str,
        old: Option<&str>,
        kind: ChangeKind,
        additions: Option<u32>,
        deletions: Option<u32>,
        binary: bool,
    ) -> FileChange {
        FileChange {
            path: RepoPath::new(path).unwrap(),
            old_path: old.map(|p| RepoPath::new(p).unwrap()),
            kind,
            additions,
            deletions,
            binary,
            submodule: false,
            submodule_commit_changed: false,
        }
    }

    fn changes_state() -> GitWorkspaceState {
        let mut state = state_with("main");
        state.changes = ChangesState {
            status: Some(GitStatus {
                staged: vec![
                    change("a.rs", None, ChangeKind::Modified, Some(2), Some(1), false),
                    change(
                        "new.txt",
                        Some("old.txt"),
                        ChangeKind::Renamed,
                        Some(1),
                        Some(0),
                        false,
                    ),
                ],
                unstaged: vec![
                    change("b.rs", None, ChangeKind::Modified, Some(3), Some(1), false),
                    change("img.png", None, ChangeKind::Modified, None, None, true),
                ],
                untracked: vec![RepoPath::new("untracked.txt").unwrap()],
                conflicted: vec![RepoPath::new("conflict.txt").unwrap()],
            }),
            head_oid: Some(Oid::new(&"a".repeat(40)).unwrap()),
            conflicts: Vec::new(),
            side_labels: Default::default(),
            submodules: Vec::new(),
            loading: false,
            error: None,
            preview: DiffPreview::default(),
            loaded_generation: None,
        };
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("b.rs").unwrap())),
            scroll: 0,
        };
        state
    }

    #[test]
    fn changes_view_groups_stats_renames_and_binary_rows() {
        let state = changes_state();
        let frame = render_frame(&state, 100, 32, true);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(plain.contains("main  6 files · +6 −2"), "{plain}");
        assert!(plain.contains("Staged 2"), "{plain}");
        assert!(plain.contains("Unstaged 2"), "{plain}");
        assert!(plain.contains("Untracked 1"), "{plain}");
        assert!(plain.contains("Conflicted 1"), "{plain}");
        assert!(plain.contains("M  a.rs  +2 −1"), "{plain}");
        assert!(plain.contains("R  old.txt → new.txt  +1 −0"), "{plain}");
        assert!(plain.contains("M  b.rs  +3 −1"), "{plain}");
        assert!(plain.contains("M  img.png  bin"), "{plain}");
        assert!(plain.contains("U  untracked.txt"), "{plain}");
        assert!(plain.contains("U  conflict.txt"), "{plain}");
        assert!(
            plain.contains("Stage · Unstage · Discard… · Commit… · Open diff"),
            "{plain}"
        );
        // Selected row is bold.
        let selected_row = rows_of(&frame)
            .into_iter()
            .find(|row| strip_ansi(row).contains("M  b.rs  +3 −1"))
            .unwrap();
        assert!(
            selected_row.contains("\x1b[1m"),
            "selected row bold: {selected_row:?}"
        );
    }

    #[test]
    fn changes_submodule_rows_show_marker_shas_and_preview_summary() {
        let mut state = changes_state();
        let recorded = Oid::new(&"c".repeat(40)).unwrap();
        let checked = Oid::new(&"d".repeat(40)).unwrap();
        let mut sub_change = change("libs/foo", None, ChangeKind::Modified, None, None, false);
        sub_change.submodule = true;
        sub_change.submodule_commit_changed = true;
        state
            .changes
            .status
            .as_mut()
            .unwrap()
            .unstaged
            .push(sub_change);
        state
            .changes
            .submodules
            .push(rex_explorer_core::git::submodule::SubmoduleEntry {
                path: "libs/foo".into(),
                name: "libs/foo".into(),
                url: None,
                recorded: recorded.clone(),
                checked_out: Some(checked.clone()),
                state: rex_explorer_core::git::submodule::SubmoduleState::Moved,
                dirty: false,
                not_checked: false,
                depth: 1,
            });
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("libs/foo").unwrap())),
            scroll: 0,
        };
        state.changes.preview = DiffPreview::default();
        let frame = render_frame(&state, 100, 40, false);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(
            plain.contains("M  libs/foo  submodule ccccccc → ddddddd"),
            "{plain}"
        );
        assert!(plain.contains("Open submodule"), "{plain}");
        assert!(plain.contains("Enter submodule"), "{plain}");
        assert!(plain.contains("Submodule · libs/foo"), "{plain}");
        assert!(plain.contains("recorded ccccccc"), "{plain}");
        assert!(plain.contains("checked out ddddddd"), "{plain}");
        assert!(
            plain.contains("Enter opens the submodule in this workspace"),
            "{plain}"
        );
        assert!(!plain.contains("+3 −1  submodule"), "{plain}");
    }

    #[test]
    fn changes_action_enablement_and_untracked_discard_hidden() {
        let mut state = changes_state();
        assert!(changes_action_enabled(&state, ChangesAction::Stage));
        assert!(!changes_action_enabled(&state, ChangesAction::Unstage));
        assert!(changes_action_enabled(&state, ChangesAction::Discard));
        assert!(changes_action_enabled(&state, ChangesAction::Commit));
        assert!(changes_action_enabled(&state, ChangesAction::OpenDiff));

        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Staged, RepoPath::new("a.rs").unwrap())),
            scroll: 0,
        };
        assert!(!changes_action_enabled(&state, ChangesAction::Stage));
        assert!(changes_action_enabled(&state, ChangesAction::Unstage));

        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("untracked.txt").unwrap())),
            scroll: 0,
        };
        assert!(!changes_action_enabled(&state, ChangesAction::Discard));
        let frame = render_frame(&state, 100, 24, false);
        assert!(
            !frame.contains("Discard…"),
            "Discard hidden for untracked: {frame}"
        );

        // Commit is disabled when nothing is staged.
        state.changes.status.as_mut().unwrap().staged.clear();
        assert!(!changes_action_enabled(&state, ChangesAction::Commit));
    }

    #[test]
    fn discard_is_only_available_on_unstaged_rows() {
        let mut state = changes_state();
        // MM: staged and unstaged modification of the same file.
        state.changes.status.as_mut().unwrap().unstaged.push(change(
            "a.rs",
            None,
            ChangeKind::Modified,
            Some(1),
            Some(0),
            false,
        ));

        // Staged side of an MM file: no discard action.
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Staged, RepoPath::new("a.rs").unwrap())),
            scroll: 0,
        };
        assert!(!changes_action_enabled(&state, ChangesAction::Discard));
        let frame = render_frame(&state, 100, 30, false);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(
            !plain.contains("Discard…"),
            "Discard hidden on staged MM row: {plain}"
        );

        // M staged-only row: no discard action.
        state
            .changes
            .status
            .as_mut()
            .unwrap()
            .unstaged
            .retain(|row| row.path != RepoPath::new("a.rs").unwrap());
        assert!(!changes_action_enabled(&state, ChangesAction::Discard));
        let frame = render_frame(&state, 100, 30, false);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(
            !plain.contains("Discard…"),
            "Discard hidden on staged-only row: {plain}"
        );

        // Unstaged row: discard is enabled and shown.
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("b.rs").unwrap())),
            scroll: 0,
        };
        assert!(changes_action_enabled(&state, ChangesAction::Discard));
        let frame = render_frame(&state, 100, 30, false);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(
            plain.contains("Discard…"),
            "Discard shown on unstaged row: {plain}"
        );

        // File Diff of a staged pair must not offer Discard either.
        let staged_pair = state.pair_for(ChangesSide::Staged);
        state.push_view(ViewState::FileDiff {
            pair: staged_pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        let frame = render_frame(&state, 100, 12, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(
            !actions.contains("Discard…"),
            "Discard hidden in staged File Diff: {actions:?}"
        );
    }

    #[test]
    fn changes_diff_pair_per_side() {
        let state = changes_state();
        let head = state.changes.head_oid.clone().unwrap();
        assert_eq!(
            state.pair_for(ChangesSide::Staged),
            DiffPair {
                old: DiffSide::Rev(head),
                new: DiffSide::Index
            }
        );
        assert_eq!(
            state.pair_for(ChangesSide::Unstaged),
            DiffPair {
                old: DiffSide::Index,
                new: DiffSide::WorkTree
            }
        );
        assert_eq!(
            state.pair_for(ChangesSide::Untracked),
            DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::WorkTree
            }
        );
        let mut unborn = state.clone();
        unborn.changes.head_oid = None;
        assert_eq!(
            unborn.pair_for(ChangesSide::Staged),
            DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::Index
            }
        );
    }

    #[test]
    fn changes_empty_loading_error_and_preview_states() {
        let mut state = state_with("main");
        state.changes.status = Some(GitStatus {
            staged: vec![],
            unstaged: vec![],
            untracked: vec![],
            conflicted: vec![],
        });
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 16, false);
        assert!(frame.contains("Working tree clean"), "{frame}");

        state.changes.status = None;
        state.changes.loading = true;
        let frame = render_frame(&state, 100, 16, false);
        assert!(frame.contains("Loading changes…"), "{frame}");

        let mut state = changes_state();
        state.changes.error = Some("status timed out".into());
        let frame = render_frame(&state, 100, 24, true);
        assert!(frame.contains("error: status timed out"), "{frame}");
        assert!(frame.contains("\x1b[31m"), "error is red");
        assert!(
            strip_ansi(&frame).contains("M  b.rs"),
            "last good data kept: {frame}"
        );

        state.changes.preview = DiffPreview {
            patch: None,
            file: Some(FileDiff {
                rel: "b.rs".into(),
                old_rel: None,
                lines: vec![
                    DiffLine {
                        kind: DiffKind::HunkHeader,
                        old_no: None,
                        new_no: None,
                        text: "@@ -1,1 +1,2 @@".into(),
                    },
                    DiffLine {
                        kind: DiffKind::Added,
                        old_no: None,
                        new_no: Some(2),
                        text: "let added = 1;".into(),
                    },
                ],
                additions: 1,
                deletions: 0,
            }),
            loading: false,
            error: None,
            side: Some(ChangesSide::Unstaged),
            path: Some(RepoPath::new("b.rs").unwrap()),
        };
        let frame = render_frame(&state, 100, 30, false);
        assert!(frame.contains("@@ -1,1 +1,2 @@"), "{frame}");
        assert!(frame.contains("let added = 1;"), "{frame}");
        assert!(frame.contains("Diff · b.rs"), "{frame}");

        state.changes.preview.loading = true;
        state.changes.preview.file = None;
        let frame = render_frame(&state, 100, 30, false);
        assert!(frame.contains("Loading diff…"), "{frame}");
    }

    #[test]
    fn changes_hit_testing_finds_rows_and_action_links() {
        let state = changes_state();
        let rows = 30;
        let cols = 100;
        // Row 6 is the first list row: "Staged 2" heading; row 7 is first file.
        assert_eq!(changes_row_at(&state, rows, 6), None);
        assert_eq!(
            changes_row_at(&state, rows, 7),
            Some((Side::Staged, RepoPath::new("a.rs").unwrap()))
        );
        let frame = render_frame(&state, cols, rows, false);
        let actions_row = rows_of(&frame)[CHANGES_ACTIONS_ROW];
        let plain = strip_ansi(actions_row);
        let stage_col = plain.find("Stage").unwrap();
        assert_eq!(
            changes_action_at(&state, cols, CHANGES_ACTIONS_ROW, stage_col),
            Some(ChangesAction::Stage)
        );
        let commit_col = plain.find("Commit…").unwrap();
        assert_eq!(
            changes_action_at(&state, cols, CHANGES_ACTIONS_ROW, commit_col),
            Some(ChangesAction::Commit)
        );
        assert_eq!(
            changes_action_at(&state, cols, CHANGES_ACTIONS_ROW, 0),
            None
        );
    }

    fn strip_ansi(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn file_diff_view_renders_scroll_actions_and_back() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("b.rs").unwrap(),
            scroll: 2,
        });
        state.file_diff.file = Some(FileDiff {
            rel: "b.rs".into(),
            old_rel: None,
            lines: vec![
                DiffLine {
                    kind: DiffKind::HunkHeader,
                    old_no: None,
                    new_no: None,
                    text: "@@ -1,2 +1,2 @@".into(),
                },
                DiffLine {
                    kind: DiffKind::Context,
                    old_no: Some(1),
                    new_no: Some(1),
                    text: "first line".into(),
                },
                DiffLine {
                    kind: DiffKind::Added,
                    old_no: None,
                    new_no: Some(2),
                    text: "added line".into(),
                },
            ],
            additions: 1,
            deletions: 0,
        });
        let frame = render_frame(&state, 100, 12, false);
        let rows = rows_of(&frame);
        assert!(rows[1].contains("File Diff"), "title: {:?}", rows[1]);
        assert!(
            rows[CHANGES_HEADER_ROW].contains("b.rs"),
            "{:?}",
            rows[CHANGES_HEADER_ROW]
        );
        assert!(
            rows[CHANGES_HEADER_ROW].contains("+1 −0"),
            "{:?}",
            rows[CHANGES_HEADER_ROW]
        );
        let actions = rows[CHANGES_ACTIONS_ROW];
        assert!(actions.contains("Stage"), "{actions:?}");
        assert!(actions.contains("Discard…"), "{actions:?}");
        assert!(actions.contains("Back"), "{actions:?}");
        assert!(!actions.contains("Commit…"), "{actions:?}");
        let body = rows[CHANGES_LIST_START..].join("\n");
        assert!(
            !body.contains("first line"),
            "scrolled past first line: {body}"
        );
        assert!(body.contains("added line"), "third line visible: {body}");

        // Back restores the Changes selection and scroll.
        let mut state = changes_state();
        if let ViewState::Changes { scroll, .. } = &mut state.view {
            *scroll = 2;
        }
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("b.rs").unwrap(),
            scroll: 0,
        });
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Changes { selected: Some((Side::Unstaged, path)), scroll: 2, .. }
                if path == &RepoPath::new("b.rs").unwrap()
        ));
    }

    fn graph_oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn graph_commit(c: char, parents: &[char], subject: &str, time: i64) -> GitCommit {
        GitCommit {
            id: graph_oid(c),
            parents: parents.iter().map(|p| graph_oid(*p)).collect(),
            author_name: "Ada".into(),
            author_email: Some("ada@example.com".into()),
            author_time: time,
            subject: subject.into(),
            body: None,
        }
    }

    fn graph_state(
        commits: Vec<GitCommit>,
        refs: Vec<GitRef>,
        head: Option<Oid>,
    ) -> GitWorkspaceState {
        let mut state = state_with("main");
        state.graph.apply_page(
            0,
            0,
            CommitPage {
                commits,
                refs,
                head: head.clone(),
                has_more: false,
                simplified: false,
            },
            false,
        );
        state.view = ViewState::Graph {
            selected: head,
            top: 0,
        };
        state.resolve_graph_selection();
        state
    }

    #[test]
    fn graph_view_renders_gap_columns_refs_metadata_and_detail_strip() {
        let id = graph_oid('a');
        let merge = graph_commit('a', &['b', 'c'], "merge subject", 1_704_067_200);
        let parent_commit = graph_commit('b', &[], "parent subject", 1_704_067_140);
        let refs = vec![
            GitRef {
                name: "HEAD".into(),
                kind: RefKind::Head,
                target: id.clone(),
            },
            GitRef {
                name: "main".into(),
                kind: RefKind::LocalBranch,
                target: id.clone(),
            },
            GitRef {
                name: "origin/main".into(),
                kind: RefKind::RemoteBranch,
                target: id.clone(),
            },
            GitRef {
                name: "v1.0".into(),
                kind: RefKind::Tag,
                target: id.clone(),
            },
        ];
        let mut state = graph_state(vec![merge, parent_commit], refs, Some(id.clone()));
        state.graph.rows = vec![GraphRow {
            cells: vec![
                GraphCell {
                    glyph: '├',
                    lane: 0,
                    right: Some(1),
                },
                GraphCell {
                    glyph: '┼',
                    lane: 1,
                    right: Some(2),
                },
                GraphCell {
                    glyph: '╮',
                    lane: 2,
                    right: None,
                },
            ],
            commit: Some(0),
        }];
        state.graph.max_cells = 3;
        state.graph.overflow = false;
        let frame = render_frame(&state, 80, 24, true);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(plain.contains("├─┼─╮"), "gap-column graph row: {plain}");
        let chip_row = rows_of(&frame)
            .into_iter()
            .find(|row| row.contains("merge subject"))
            .map(strip_ansi)
            .unwrap();
        assert!(
            chip_row.contains("v1.0 merge subject"),
            "refs chip and subject are separated: {chip_row:?}"
        );
        assert!(plain.contains("\u{f02b} v1.0"), "tag chip: {plain}");
        assert!(plain.contains("origin/main"), "remote chip: {plain}");
        assert!(frame.contains("\x1b[1;36m"), "HEAD branch bold cyan");
        assert!(frame.contains("\x1b[33m"), "tag yellow");
        assert!(frame.contains("aaaaaaa"), "short sha in metadata/detail");
        assert!(
            plain.contains("\u{f419}"),
            "merge detail strip glyph: {plain}"
        );
        assert!(plain.contains("parent subject"), "parent subject: {plain}");

        // Width tiers: metadata hidden below 64, refs hidden below 40.
        let wide = strip_ansi(&rows_of(&render_frame(&state, 80, 24, false)).join("\n"));
        assert!(wide.contains("aaaaaaa"), "wide shows short sha");
        let medium_frame = render_frame(&state, 60, 24, false);
        let medium = strip_ansi(&rows_of(&medium_frame).join("\n"));
        let medium_row = rows_of(&medium_frame)
            .into_iter()
            .find(|row| row.contains("merge subject"))
            .unwrap();
        assert!(
            !medium_row.contains("aaaaaaa"),
            "row metadata hidden at 60 cols: {medium_row:?}"
        );
        assert!(medium.contains("main"), "refs stay at 60 cols");
        let narrow = strip_ansi(&rows_of(&render_frame(&state, 35, 24, false)).join("\n"));
        assert!(!narrow.contains("main"), "refs hidden at 35 cols: {narrow}");
        assert!(narrow.contains("merge subject"), "subject stays");
    }

    #[test]
    fn graph_lane_cap_renders_ellipsis_and_limits_cells() {
        let commit = graph_commit('a', &[], "subject", 1_704_067_200);
        let mut state = graph_state(vec![commit], vec![], Some(graph_oid('a')));
        state.graph.rows = vec![GraphRow {
            cells: (0..12)
                .map(|lane| GraphCell {
                    glyph: '│',
                    lane,
                    right: None,
                })
                .collect(),
            commit: Some(0),
        }];
        state.graph.max_cells = 10;
        state.graph.overflow = true;
        let frame = render_frame(&state, 100, 20, false);
        let rows = rows_of(&frame);
        let graph_row = rows
            .iter()
            .find(|row| row.contains('│'))
            .expect("ellipsis row");
        assert_eq!(graph_row.matches('│').count(), 10, "{graph_row:?}");
        assert!(graph_row.contains('…'), "{graph_row:?}");
    }

    #[test]
    fn graph_selection_bolds_oid_after_refresh_prepends_commit() {
        let mut state = graph_state(
            vec![
                graph_commit('b', &['a'], "B subject", 1_704_067_200),
                graph_commit('a', &[], "A subject", 1_704_067_140),
            ],
            vec![],
            Some(graph_oid('b')),
        );
        if let ViewState::Graph { selected, .. } = &mut state.view {
            *selected = Some(graph_oid('a'));
        }
        state.graph.apply_page(
            1,
            0,
            CommitPage {
                commits: vec![
                    graph_commit('c', &['b'], "C subject", 1_704_067_260),
                    graph_commit('b', &['a'], "B subject", 1_704_067_200),
                    graph_commit('a', &[], "A subject", 1_704_067_140),
                ],
                refs: vec![],
                head: Some(graph_oid('c')),
                has_more: false,
                simplified: false,
            },
            false,
        );
        state.resolve_graph_selection();
        let frame = render_frame(&state, 80, 20, true);
        let row = rows_of(&frame)
            .into_iter()
            .find(|row| row.contains("A subject"))
            .unwrap();
        assert!(row.contains("\x1b[1m"), "selected A stays bold: {row:?}");
    }

    #[test]
    fn graph_footer_reports_loading_end_and_shallow_history() {
        let mut state = graph_state(
            vec![graph_commit('a', &[], "A", 1_704_067_200)],
            vec![],
            Some(graph_oid('a')),
        );
        state.graph.has_more = true;
        state.graph.loading_more = true;
        let frame = render_frame(&state, 80, 16, false);
        assert!(
            rows_of(&frame).last().unwrap().contains("loading more…"),
            "{frame}"
        );
        state.graph.loading_more = false;
        state.graph.has_more = false;
        let frame = render_frame(&state, 80, 16, false);
        assert!(
            rows_of(&frame).last().unwrap().contains("end of history"),
            "{frame}"
        );
        state.graph.shallow = true;
        let frame = render_frame(&state, 80, 16, false);
        assert!(
            rows_of(&frame).last().unwrap().contains("shallow history"),
            "{frame}"
        );
    }

    #[test]
    fn graph_filters_render_chips_hit_test_remove_and_filtered_header() {
        let mut state = graph_state(
            vec![
                graph_commit('b', &['a'], "B subject", 1_704_067_200),
                graph_commit('a', &[], "A subject", 1_704_067_140),
            ],
            vec![],
            Some(graph_oid('b')),
        );
        state.graph.filter = GraphFilter {
            author: Some("Ada".into()),
            paths: vec![RepoPath::new("src/lib.rs").unwrap()],
            pickaxe: Some("needle".into()),
            ..Default::default()
        };
        let cols = 100;
        let rows = 24;
        let frame = render_frame(&state, cols, rows, true);
        let frame_rows = rows_of(&frame);
        let title = strip_ansi(frame_rows[1]);
        assert!(
            title.contains("Commit Graph · filtered view"),
            "filtered header: {title}"
        );
        let chips = strip_ansi(frame_rows[GRAPH_FILTER_ROW]);
        assert!(chips.contains("author: Ada ✕"), "{chips}");
        assert!(chips.contains("path: src/lib.rs ✕"), "{chips}");
        assert!(chips.contains("contains: needle ✕"), "{chips}");
        assert!(chips.contains("Clear"), "{chips}");

        let x_cols: Vec<usize> = chips
            .char_indices()
            .filter(|(_, ch)| *ch == '✕')
            .map(|(byte, _)| chips[..byte].chars().count())
            .collect();
        assert_eq!(x_cols.len(), 3, "three remove links: {chips}");
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_FILTER_ROW, x_cols[0]),
            Some(GraphFilterAction::RemoveAuthor)
        );
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_FILTER_ROW, x_cols[1]),
            Some(GraphFilterAction::RemovePath(0))
        );
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_FILTER_ROW, x_cols[2]),
            Some(GraphFilterAction::RemovePickaxe)
        );
        let clear_col = chips[..chips.find("Clear").unwrap()].chars().count();
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_FILTER_ROW, clear_col),
            Some(GraphFilterAction::Clear)
        );
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_FILTER_ROW, 0),
            None
        );
        assert_eq!(
            graph_filter_action_at(&state, cols, GRAPH_ACTIONS_ROW, clear_col),
            None
        );
        assert!(strip_ansi(frame_rows[GRAPH_LIST_START]).contains("B subject"));
    }

    #[test]
    fn graph_filtered_search_shows_searching_and_clickable_cancel() {
        let mut state = graph_state(
            vec![graph_commit('a', &[], "A subject", 1_704_067_200)],
            vec![],
            None,
        );
        state.graph.filter = GraphFilter {
            author: Some("Ada".into()),
            ..Default::default()
        };
        state.graph.loading = true;
        state.graph.cancel = Some(CancelToken::new());
        let cols = 80;
        let rows = 16;
        let frame = render_frame(&state, cols, rows, false);
        let footer = rows_of(&frame).last().copied().unwrap();
        assert!(footer.contains("Searching…"), "{footer}");
        assert!(footer.contains("Cancel"), "{footer}");
        let cancel_col = footer[..footer.find("Cancel").unwrap()].chars().count();
        assert!(footer_cancel_at(&state, cols, rows, rows - 1, cancel_col));
        assert!(!footer_cancel_at(&state, cols, rows, rows - 1, 0));
    }

    #[test]
    fn graph_cancelled_search_shows_clickable_load_more() {
        let mut state = graph_state(
            vec![graph_commit('a', &[], "A subject", 1_704_067_200)],
            vec![],
            None,
        );
        state.graph.paused = true;
        state.graph.cancelled = true;
        let cols = 80;
        let rows = 16;
        let frame = render_frame(&state, cols, rows, false);
        let footer = rows_of(&frame).last().copied().unwrap();
        assert!(footer.contains("Search cancelled"), "{footer}");
        assert!(footer.contains("Load more"), "{footer}");
        let load_col = footer[..footer.find("Load more").unwrap()].chars().count();
        assert!(graph_load_more_at(&state, cols, rows, rows - 1, load_col));
        assert!(!graph_load_more_at(&state, cols, rows, rows - 1, 0));
        assert!(!footer_cancel_at(&state, cols, rows, rows - 1, load_col));
    }

    #[test]
    fn graph_hit_testing_finds_rows_and_actions() {
        let state = graph_state(
            vec![
                graph_commit('b', &['a'], "B subject", 1_704_067_200),
                graph_commit('a', &[], "A subject", 1_704_067_140),
            ],
            vec![],
            Some(graph_oid('b')),
        );
        let cols = 100;
        let rows = 24;
        let frame = render_frame(&state, cols, rows, false);
        let rows_of_frame = rows_of(&frame);
        let actions = strip_ansi(rows_of_frame[GRAPH_ACTIONS_ROW]);
        let open_col = actions.find("Open details").unwrap();
        assert_eq!(
            graph_action_at(&state, cols, GRAPH_ACTIONS_ROW, open_col),
            Some(GraphAction::OpenDetails)
        );
        let copy_col = actions.find("Copy SHA").unwrap();
        assert_eq!(
            graph_action_at(&state, cols, GRAPH_ACTIONS_ROW, copy_col),
            Some(GraphAction::CopySha)
        );
        assert_eq!(
            graph_row_at(&state, rows, GRAPH_LIST_START),
            Some(graph_oid('b'))
        );
        assert_eq!(
            graph_row_at(&state, rows, GRAPH_LIST_START + 1),
            Some(graph_oid('a'))
        );
    }

    #[test]
    fn signature_labels_map_validity_and_render_on_author_line() {
        let status = |validity, signer: Option<&str>| SignatureStatus {
            validity,
            signer: signer.map(str::to_string),
            key: None,
            fingerprint: None,
        };
        assert_eq!(
            signature_summary(&status(SignatureValidity::Good, Some("Alice"))),
            Some(("signature: Good (Alice)".into(), SignatureTone::Ok))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::Good, None)),
            Some(("signature: Good".into(), SignatureTone::Ok))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::Bad, None)),
            Some(("signature: Bad".into(), SignatureTone::Error))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::Unknown, None)),
            Some(("signature: unknown validity".into(), SignatureTone::Warn))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::Expired, None)),
            Some(("signature: expired".into(), SignatureTone::Warn))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::ExpiredKey, None)),
            Some(("signature: expired key".into(), SignatureTone::Warn))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::Revoked, None)),
            Some(("signature: revoked".into(), SignatureTone::Error))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::CannotCheck, None)),
            Some(("signature: unavailable".into(), SignatureTone::Muted))
        );
        assert_eq!(
            signature_summary(&status(SignatureValidity::None, None)),
            None
        );

        let mut state = commit_detail_state(
            graph_commit('c', &[], "signed commit", 1_704_067_200),
            vec![],
        );
        state.commit.signature.status = Some(status(SignatureValidity::Good, Some("Alice")));
        let frame = render_frame(&state, 100, 20, true);
        let rows = rows_of(&frame);
        let meta = strip_ansi(rows[COMMIT_META_ROW]);
        assert!(meta.contains("signature: Good (Alice)"), "{meta}");
        assert!(
            rows[COMMIT_META_ROW].contains("\x1b[32m"),
            "Good uses the ok colour: {:?}",
            rows[COMMIT_META_ROW]
        );

        state.commit.signature.status = Some(status(SignatureValidity::CannotCheck, None));
        let frame = render_frame(&state, 100, 20, true);
        let meta = strip_ansi(rows_of(&frame)[COMMIT_META_ROW]);
        assert!(meta.contains("signature: unavailable"), "{meta}");
    }

    fn commit_detail_state(commit: GitCommit, files: Vec<FileChange>) -> GitWorkspaceState {
        let id = commit.id.clone();
        let mut state = state_with("main");
        let refs = vec![GitRef {
            name: "main".into(),
            kind: RefKind::LocalBranch,
            target: id.clone(),
        }];
        state.commit.refs = refs.clone();
        state.view = ViewState::Commit {
            id,
            selected_file: None,
            scroll: 0,
        };
        state.apply_commit_detail(CommitDetail { commit, files }, refs, state.generation);
        state
    }

    #[test]
    fn commit_detail_renders_normal_commit_body_files_and_preview() {
        let mut commit = graph_commit('c', &['b'], "Fix parser crash", 1_704_067_200);
        commit.author_name = "Ada Lovelace".into();
        commit.author_email = Some("ada@example.com".into());
        commit.body = Some("body line one\n\x1b[31mbody escape\x1b[0m".into());
        let files = vec![change(
            "src/lib.rs",
            None,
            ChangeKind::Modified,
            Some(2),
            Some(1),
            false,
        )];
        let mut state = commit_detail_state(commit, files);
        state.commit.preview = DiffPreview {
            patch: None,
            file: Some(FileDiff {
                rel: "src/lib.rs".into(),
                old_rel: None,
                lines: vec![
                    DiffLine {
                        kind: DiffKind::HunkHeader,
                        old_no: None,
                        new_no: None,
                        text: "@@ -1,1 +1,2 @@".into(),
                    },
                    DiffLine {
                        kind: DiffKind::Added,
                        old_no: None,
                        new_no: Some(2),
                        text: "let added = 1;".into(),
                    },
                ],
                additions: 1,
                deletions: 0,
            }),
            loading: false,
            error: None,
            side: None,
            path: Some(RepoPath::new("src/lib.rs").unwrap()),
        };
        let frame = render_frame(&state, 100, 30, true);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(
            rows[COMMIT_SUBJECT_ROW].contains("\x1b[1m"),
            "subject is bold: {:?}",
            rows[COMMIT_SUBJECT_ROW]
        );
        assert!(plain.contains("Fix parser crash"), "{plain}");
        assert!(plain.contains("Ada Lovelace <ada@example.com>"), "{plain}");
        assert!(
            plain.contains("aaaaaaa") || plain.contains("ccccccc"),
            "{plain}"
        );
        assert!(plain.contains("M  src/lib.rs  +2 −1"), "{plain}");
        assert!(plain.contains("Diff · src/lib.rs"), "{plain}");
        assert!(plain.contains("let added = 1;"), "{plain}");
        assert!(plain.contains("body line one"), "{plain}");
        assert!(plain.contains("body escape"), "{plain}");
        assert!(
            !plain.contains("\x1b[31mbody escape"),
            "escape sequences in body must be sanitized"
        );
        let actions = strip_ansi(rows[COMMIT_ACTIONS_ROW]);
        assert!(actions.contains("Copy SHA"), "{actions:?}");
        assert!(actions.contains("Open diff"), "{actions:?}");
        assert!(actions.contains("Go to parent"), "{actions:?}");
        assert!(actions.contains("Back"), "{actions:?}");

        // Email is hidden below 80 columns.
        let narrow = strip_ansi(&rows_of(&render_frame(&state, 70, 30, false)).join("\n"));
        assert!(!narrow.contains("ada@example.com"), "{narrow}");
        assert!(narrow.contains("Ada Lovelace"), "{narrow}");
    }

    #[test]
    fn commit_detail_merge_note_parent_links_root_and_missing_states() {
        let merge = graph_commit('d', &['b', 'c'], "Merge feature", 1_704_067_200);
        let files = vec![change(
            "new.txt",
            Some("old.txt"),
            ChangeKind::Renamed,
            Some(1),
            Some(0),
            false,
        )];
        let mut state = commit_detail_state(merge, files);
        let (pair, path, _) = state.commit_diff_pair().expect("revision pair");
        state.push_view(ViewState::FileDiff {
            pair,
            path,
            scroll: 0,
        });
        let read_only_frame = render_frame(&state, 100, 16, false);
        let read_only_actions = strip_ansi(rows_of(&read_only_frame)[CHANGES_ACTIONS_ROW]);
        assert!(read_only_actions.contains("Back"), "{read_only_actions:?}");
        assert!(
            !read_only_actions.contains("Stage"),
            "{read_only_actions:?}"
        );
        assert!(
            !read_only_actions.contains("Discard"),
            "{read_only_actions:?}"
        );
        assert!(
            !read_only_actions.contains("Unstage"),
            "{read_only_actions:?}"
        );
        assert!(state.back());
        let frame = render_frame(&state, 100, 30, false);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(
            plain.contains("changes vs first parent"),
            "merge first-parent note: {plain}"
        );
        let actions = strip_ansi(rows[COMMIT_ACTIONS_ROW]);
        assert_eq!(actions.matches("Go to parent").count(), 2, "{actions:?}");
        assert!(plain.contains("R  old.txt → new.txt  +1 −0"), "{plain}");
        let parent0_col = actions.find("Go to parent bbbbbbb").unwrap();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_ACTIONS_ROW, parent0_col),
            Some(CommitAction::Parent(0))
        );
        let parent1_col = actions.find("Go to parent ccccccc").unwrap();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_ACTIONS_ROW, parent1_col),
            Some(CommitAction::Parent(1))
        );
        let diff_col = actions.find("Open diff").unwrap();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_ACTIONS_ROW, diff_col),
            Some(CommitAction::OpenDiff)
        );

        // Root commit has an empty old side.
        let root_commit = graph_commit('a', &[], "Root commit", 1_704_067_100);
        let root_state = commit_detail_state(root_commit, vec![]);
        let pair = root_state.commit_diff_pair();
        assert!(pair.is_none(), "no file selected in an empty commit");
        let plain = strip_ansi(&rows_of(&render_frame(&root_state, 100, 20, false)).join("\n"));
        assert!(plain.contains("No changed files"), "{plain}");

        // Missing commit: recoverable empty state with an enabled Back link.
        let mut missing = state_with("main");
        missing.view = ViewState::Commit {
            id: graph_oid('f'),
            selected_file: None,
            scroll: 0,
        };
        missing.commit.error = Some("bad object".into());
        let frame = render_frame(&missing, 100, 20, false);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(plain.contains("commit no longer reachable"), "{plain}");
        let actions = strip_ansi(rows[COMMIT_ACTIONS_ROW]);
        let char_col = |needle: &str| actions[..actions.find(needle).unwrap()].chars().count();
        let back_col = char_col("Back");
        assert_eq!(
            commit_action_at(&missing, 100, COMMIT_ACTIONS_ROW, back_col),
            Some(CommitAction::Back),
            "actions={actions:?} back_col={back_col}"
        );
        let diff_col = char_col("Open diff");
        assert_eq!(
            commit_action_at(&missing, 100, COMMIT_ACTIONS_ROW, diff_col),
            None,
            "Open diff is disabled without a commit"
        );
    }

    #[test]
    fn commit_detail_renders_binary_and_selected_file_hit_test() {
        let commit = graph_commit('d', &['b'], "Binary and text", 1_704_067_200);
        let files = vec![
            change("img.png", None, ChangeKind::Modified, None, None, true),
            change("a.rs", None, ChangeKind::Added, Some(1), Some(0), false),
        ];
        let mut state = commit_detail_state(commit, files);
        if let ViewState::Commit { selected_file, .. } = &mut state.view {
            *selected_file = Some(RepoPath::new("img.png").unwrap());
        }
        let frame = render_frame(&state, 100, 30, false);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(plain.contains("M  img.png  bin"), "{plain}");
        assert!(plain.contains("A  a.rs  +1 −0"), "{plain}");
        let second_row = rows
            .iter()
            .position(|row| row.contains("A  a.rs  +1 −0"))
            .expect("second file row");
        assert_eq!(
            commit_file_at(&state, 100, 30, second_row),
            Some(RepoPath::new("a.rs").unwrap())
        );
    }

    #[test]
    fn file_diff_actions_depend_on_work_tree_side() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Staged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        let frame = render_frame(&state, 100, 12, false);
        let actions = rows_of(&frame)[CHANGES_ACTIONS_ROW];
        assert!(actions.contains("Unstage"), "{actions:?}");
        assert!(actions.contains("Stage"), "{actions:?}");
        assert!(file_diff_action_enabled(&state, ChangesAction::Unstage));
        assert!(!file_diff_action_enabled(&state, ChangesAction::Stage));

        let untracked_pair = state.pair_for(ChangesSide::Untracked);
        state.view = ViewState::FileDiff {
            pair: untracked_pair,
            path: RepoPath::new("untracked.txt").unwrap(),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 12, false);
        let actions = rows_of(&frame)[CHANGES_ACTIONS_ROW];
        assert!(!actions.contains("Discard…"), "Discard hidden: {actions:?}");
        assert!(!actions.contains("Unstage"), "Unstage hidden: {actions:?}");
        assert!(file_diff_action_enabled(&state, ChangesAction::Stage));

        let cols = 100;
        let plain = strip_ansi(actions);
        let back_col = plain.find("Back").unwrap();
        assert_eq!(
            file_diff_action_at(&state, cols, CHANGES_ACTIONS_ROW, back_col),
            Some(ChangesAction::Back)
        );
    }

    #[test]
    fn conflicted_file_diff_offers_conflict_actions() {
        let mut state = changes_state();
        set_conflict(
            &mut state,
            "conflict.txt",
            ConflictKind::BothModified,
            "main",
            "feature/very-long-branch-name",
        );
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("conflict.txt").unwrap())),
            scroll: 0,
        };
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("conflict.txt").unwrap(),
            scroll: 0,
        });
        assert_eq!(
            state.file_diff_target(),
            Some((
                ChangesSide::Conflicted,
                RepoPath::new("conflict.txt").unwrap()
            ))
        );
        assert!(!file_diff_action_enabled(&state, ChangesAction::Stage));
        assert!(!file_diff_action_enabled(&state, ChangesAction::Unstage));
        assert!(!file_diff_action_enabled(&state, ChangesAction::Discard));
        assert!(file_diff_action_enabled(&state, ChangesAction::KeepOurs));
        assert!(file_diff_action_enabled(&state, ChangesAction::KeepTheirs));
        assert!(file_diff_action_enabled(
            &state,
            ChangesAction::MarkResolved
        ));
        assert!(file_diff_action_enabled(&state, ChangesAction::Back));
        let frame = render_frame(&state, 120, 12, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(!actions.contains("Unstage"), "{actions:?}");
        assert!(!actions.contains("Stage"), "{actions:?}");
        assert!(!actions.contains("Discard"), "{actions:?}");
        assert!(actions.contains("Keep main"), "{actions:?}");
        assert!(
            actions.contains("Keep feature/very…branch-name"),
            "{actions:?}"
        );
        assert!(actions.contains("Mark resolved"), "{actions:?}");
        assert!(actions.contains("Open in editor"), "{actions:?}");
        let editor_col = actions.find("Open in editor").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 120, CHANGES_ACTIONS_ROW, editor_col),
            Some(ChangesAction::OpenEditor)
        );
        let ours_col = actions.find("Keep main").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 120, CHANGES_ACTIONS_ROW, ours_col),
            Some(ChangesAction::KeepOurs)
        );
        let theirs_col = actions.find("Keep feature").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 120, CHANGES_ACTIONS_ROW, theirs_col),
            Some(ChangesAction::KeepTheirs)
        );
        let mark_col = actions.find("Mark resolved").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 120, CHANGES_ACTIONS_ROW, mark_col),
            Some(ChangesAction::MarkResolved)
        );
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(footer.contains("o keep ours"), "{footer:?}");
        assert!(footer.contains("O keep theirs"), "{footer:?}");
        assert!(footer.contains("a resolve"), "{footer:?}");
        assert!(footer.contains("e edit"), "{footer:?}");
        assert!(footer.contains("b back"), "{footer:?}");
        assert!(!footer.contains("s stage"), "{footer:?}");
        assert!(!footer.contains("d discard"), "{footer:?}");
    }

    #[test]
    fn conflicted_changes_row_offers_actions_by_kind() {
        let mut state = changes_state();
        set_conflict(
            &mut state,
            "conflict.txt",
            ConflictKind::BothModified,
            "main",
            "feature/x",
        );
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("conflict.txt").unwrap())),
            scroll: 0,
        };
        assert!(!changes_action_enabled(&state, ChangesAction::Stage));
        assert!(!changes_action_enabled(&state, ChangesAction::Discard));
        assert!(changes_action_enabled(&state, ChangesAction::KeepOurs));
        let frame = render_frame(&state, 100, 30, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(!actions.contains("Stage"), "{actions:?}");
        assert!(!actions.contains("Discard"), "{actions:?}");
        assert!(actions.contains("Keep main"), "{actions:?}");
        assert!(actions.contains("Keep feature/x"), "{actions:?}");
        assert!(actions.contains("Mark resolved"), "{actions:?}");
        let theirs_col = actions.find("Keep feature/x").unwrap();
        assert_eq!(
            changes_action_at(&state, 100, CHANGES_ACTIONS_ROW, theirs_col),
            Some(ChangesAction::KeepTheirs)
        );
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(!footer.contains("s stage"), "{footer:?}");
        assert!(footer.contains("o keep ours"), "{footer:?}");
        assert!(footer.contains("Enter diff"), "{footer:?}");

        // One side deleted: Keep file / Delete file instead of side labels.
        set_conflict(
            &mut state,
            "conflict.txt",
            ConflictKind::DeletedByThem,
            "main",
            "feature/x",
        );
        let frame = render_frame(&state, 100, 30, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(actions.contains("Keep file"), "{actions:?}");
        assert!(actions.contains("Delete file"), "{actions:?}");
        assert!(actions.contains("Open in editor"), "{actions:?}");
        assert!(!actions.contains("Keep main"), "{actions:?}");
        let keep_col = actions.find("Keep file").unwrap();
        assert_eq!(
            changes_action_at(&state, 100, CHANGES_ACTIONS_ROW, keep_col),
            Some(ChangesAction::KeepFile)
        );
        let delete_col = actions.find("Delete file").unwrap();
        assert_eq!(
            changes_action_at(&state, 100, CHANGES_ACTIONS_ROW, delete_col),
            Some(ChangesAction::DeleteFile)
        );
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(footer.contains("m menu"), "{footer:?}");

        // Both deleted: only Delete file.
        set_conflict(
            &mut state,
            "conflict.txt",
            ConflictKind::BothDeleted,
            "main",
            "feature/x",
        );
        let frame = render_frame(&state, 100, 30, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(actions.contains("Delete file"), "{actions:?}");
        assert!(!actions.contains("Keep file"), "{actions:?}");
        assert!(!actions.contains("Open in editor"), "{actions:?}");
    }

    #[test]
    fn conflicted_preview_highlights_marker_lines_in_warn_colour() {
        let mut state = changes_state();
        set_conflict(
            &mut state,
            "conflict.txt",
            ConflictKind::BothModified,
            "main",
            "feature/x",
        );
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("conflict.txt").unwrap())),
            scroll: 0,
        };
        let line = |text: &str, number: usize| DiffLine {
            kind: DiffKind::Added,
            old_no: None,
            new_no: Some(number),
            text: text.to_string(),
        };
        state.changes.preview = DiffPreview {
            file: Some(FileDiff {
                rel: "conflict.txt".to_string(),
                old_rel: None,
                lines: vec![
                    line("<<<<<<< HEAD", 1),
                    line("ours", 2),
                    line("=======", 3),
                    line("theirs", 4),
                    line(">>>>>>> feature/x", 5),
                ],
                additions: 5,
                deletions: 0,
            }),
            patch: Some(PatchView::placeholder(
                PatchSource::Unstaged,
                WholeFileReason::Conflicted,
            )),
            loading: false,
            error: None,
            side: Some(ChangesSide::Conflicted),
            path: Some(RepoPath::new("conflict.txt").unwrap()),
        };
        let palette = Palette::new(ColorDepth::TrueColor);
        let frame = render_frame_with_palette(&state, 120, 30, palette);
        assert!(
            frame.contains(&palette.warn("<<<<<<< HEAD")),
            "start marker should use the warn colour"
        );
        assert!(
            frame.contains(&palette.warn("=======")),
            "middle marker should use the warn colour"
        );
        assert!(
            frame.contains(&palette.warn(">>>>>>> feature/x")),
            "end marker should use the warn colour"
        );
        let plain = strip_ansi(&frame);
        assert!(plain.contains("<<<<<<< HEAD"), "{plain}");
        assert!(plain.contains(">>>>>>> feature/x"), "{plain}");
    }

    #[test]
    fn untracked_rows_hide_unstage_and_hints_follow_actions() {
        let mut state = changes_state();
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("untracked.txt").unwrap())),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 30, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(!actions.contains("Unstage"), "{actions:?}");
        assert!(actions.contains("Stage"), "{actions:?}");
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(!footer.contains("u unstage"), "{footer:?}");
        assert!(footer.contains("s stage"), "{footer:?}");

        let pair = state.pair_for(ChangesSide::Untracked);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("untracked.txt").unwrap(),
            scroll: 0,
        });
        let frame = render_frame(&state, 100, 12, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(!actions.contains("Unstage"), "{actions:?}");
        assert!(actions.contains("Stage"), "{actions:?}");
        assert!(!actions.contains("Discard"), "{actions:?}");
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(
            footer.contains("s stage · b back · r refresh · q close"),
            "{footer:?}"
        );
    }

    #[test]
    fn footer_hints_list_only_offered_actions() {
        let mut state = changes_state();
        let frame = render_frame(&state, 100, 24, false);
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(
            footer.contains("s stage · d discard · c commit · Enter diff · r refresh · q close"),
            "{footer:?}"
        );

        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Staged, RepoPath::new("a.rs").unwrap())),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 24, false);
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(
            footer.contains("u unstage · c commit · Enter diff"),
            "{footer:?}"
        );
        assert!(!footer.contains("s stage"), "{footer:?}");

        let pair = state.pair_for(ChangesSide::Staged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        let frame = render_frame(&state, 100, 12, false);
        let footer = strip_ansi(rows_of(&frame).last().unwrap());
        assert!(
            footer.contains("u unstage · b back · r refresh · q close"),
            "{footer:?}"
        );
        assert!(!footer.contains("s stage"), "{footer:?}");
    }

    #[test]
    fn file_diff_loading_row_names_the_new_path() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        state.file_diff.loading = true;
        state.file_diff.file = None;
        state.file_diff.pair = None;
        state.file_diff.path = None;
        let frame = render_frame(&state, 100, 12, false);
        let plain = strip_ansi(&rows_of(&frame).join("\n"));
        assert!(plain.contains("a.rs"), "{plain}");
        assert!(plain.contains("Loading diff…"), "{plain}");
        assert!(!plain.contains("old-content"), "{plain}");
    }

    fn has_sgr(text: &str) -> bool {
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\x1b' || chars.peek() != Some(&'[') {
                continue;
            }
            chars.next();
            let mut digits = false;
            for next in chars.by_ref() {
                if next.is_ascii_digit() || next == ';' {
                    digits = true;
                } else {
                    if next == 'm' && digits {
                        return true;
                    }
                    break;
                }
            }
        }
        false
    }

    fn assert_modes_share_plain_text(state: &GitWorkspaceState, cols: usize, rows: usize) {
        let truecolor =
            render_frame_with_palette(state, cols, rows, Palette::new(ColorDepth::TrueColor));
        let ansi16 = render_frame_with_palette(state, cols, rows, Palette::new(ColorDepth::Ansi16));
        let none = render_frame_with_palette(state, cols, rows, Palette::new(ColorDepth::None));
        assert_eq!(
            strip_ansi(&truecolor),
            strip_ansi(&ansi16),
            "color depth must not change visible text"
        );
        assert_eq!(
            strip_ansi(&truecolor),
            strip_ansi(&none),
            "no-color mode keeps the same visible text"
        );
        assert!(!has_sgr(&none), "no-color mode must emit no SGR: {none:?}");
        for frame in [&truecolor, &ansi16, &none] {
            for row in rows_of(frame) {
                assert!(row.ends_with("\x1b[K"), "row missing ESC[K: {row:?}");
            }
        }
    }

    fn graph_palette_state() -> GitWorkspaceState {
        let id = graph_oid('a');
        let commit = graph_commit('a', &['b'], "subject", 1_704_067_200);
        let parent_commit = graph_commit('b', &[], "parent subject", 1_704_067_140);
        let refs = vec![
            GitRef {
                name: "main".into(),
                kind: RefKind::LocalBranch,
                target: id.clone(),
            },
            GitRef {
                name: "origin/main".into(),
                kind: RefKind::RemoteBranch,
                target: id.clone(),
            },
            GitRef {
                name: "v1.0".into(),
                kind: RefKind::Tag,
                target: id.clone(),
            },
        ];
        let mut state = graph_state(vec![commit, parent_commit], refs, Some(id));
        state.graph.rows = vec![GraphRow {
            cells: vec![
                GraphCell {
                    glyph: '├',
                    lane: 0,
                    right: Some(1),
                },
                GraphCell {
                    glyph: '╮',
                    lane: 1,
                    right: None,
                },
            ],
            commit: Some(0),
        }];
        state.graph.max_cells = 2;
        state
    }

    #[test]
    fn graph_renders_truecolor_roles_in_both_depths() {
        let state = graph_palette_state();
        assert_modes_share_plain_text(&state, 80, 24);

        let truecolor =
            render_frame_with_palette(&state, 80, 24, Palette::new(ColorDepth::TrueColor));
        assert!(
            truecolor.contains("\x1b[38;2;73;156;255m├"),
            "{truecolor:?}"
        );
        assert!(
            truecolor.contains("\x1b[38;2;235;98;159m─"),
            "gap column follows its lane: {truecolor:?}"
        );
        assert!(
            truecolor.contains("\x1b[1;38;2;68;201;140m"),
            "HEAD branch is bold local green"
        );
        assert!(truecolor.contains("\x1b[38;2;171;125;255m"), "remote chip");
        assert!(truecolor.contains("\x1b[38;2;255;196;64m"), "tag chip");
        let author_lane = crate::git_palette::author_lane_index("Ada");
        let (r, g, b) = crate::git_palette::LANE_RGB[author_lane];
        assert!(
            truecolor.contains(&format!("\x1b[38;2;{r};{g};{b}mAda\x1b[0m")),
            "author hashed to lane color"
        );
        assert!(
            truecolor.contains("\x1b[38;2;120;170;255maaaaaaa\x1b[0m"),
            "short sha blue"
        );
        assert!(truecolor.contains("\x1b[38;2;128;136;150m"), "meta gray");
        assert!(
            truecolor.contains("\x1b[38;2;180;140;255m▎\x1b[0m "),
            "selected row bar"
        );

        let ansi16 = render_frame_with_palette(&state, 80, 24, Palette::new(ColorDepth::Ansi16));
        assert!(ansi16.contains("\x1b[36m├"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[35m─"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[1;36m"), "HEAD branch bold cyan");
        assert!(ansi16.contains("\x1b[33m"), "tag yellow");
        assert!(ansi16.contains("\x1b[35m▎\x1b[0m "), "selected bar magenta");
        assert!(ansi16.contains("\x1b[2maaaaaaa\x1b[0m"), "sha dim");
    }

    #[test]
    fn changes_renders_truecolor_kinds_stats_and_notices_in_both_depths() {
        let mut state = changes_state();
        assert_modes_share_plain_text(&state, 100, 32);

        let truecolor =
            render_frame_with_palette(&state, 100, 32, Palette::new(ColorDepth::TrueColor));
        assert!(
            truecolor.contains("\x1b[1;38;2;232;182;80mM\x1b[0m"),
            "modified kind amber bold"
        );
        assert!(
            truecolor.contains("\x1b[1;38;2;110;170;255mR\x1b[0m"),
            "renamed kind blue bold"
        );
        assert!(
            truecolor.contains("\x1b[1;38;2;240;98;98mU\x1b[0m"),
            "untracked/conflicted kind red bold"
        );
        assert!(
            truecolor.contains("\x1b[38;2;98;209;128m+2\x1b[0m"),
            "additions green"
        );
        assert!(
            truecolor.contains("\x1b[38;2;240;98;98m−1\x1b[0m"),
            "deletions red"
        );
        assert!(
            truecolor.contains("\x1b[1;38;2;68;201;140mmain\x1b[0m"),
            "header branch bold local green"
        );

        let ansi16 = render_frame_with_palette(&state, 100, 32, Palette::new(ColorDepth::Ansi16));
        assert!(ansi16.contains("\x1b[1;33mM\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[1;36mR\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[1;31mU\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[32m+2\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[31m−1\x1b[0m"), "{ansi16:?}");

        state.notice = Some("boom".into());
        let error = render_frame_with_palette(&state, 100, 32, Palette::new(ColorDepth::TrueColor));
        assert!(error.contains("\x1b[38;2;240;98;98mboom\x1b[0m"));
        state.notice = None;
        state.op.dialog_open = true;
        let waiting =
            render_frame_with_palette(&state, 100, 32, Palette::new(ColorDepth::TrueColor));
        assert!(waiting.contains("\x1b[38;2;232;182;80m"));
    }

    #[test]
    fn commit_detail_renders_truecolor_author_sha_files_and_stats() {
        let mut commit = graph_commit('c', &['b'], "Fix parser crash", 1_704_067_200);
        commit.author_name = "Ada".into();
        let files = vec![change(
            "src/lib.rs",
            None,
            ChangeKind::Modified,
            Some(2),
            Some(1),
            false,
        )];
        let state = commit_detail_state(commit, files);
        assert_modes_share_plain_text(&state, 100, 30);

        let truecolor =
            render_frame_with_palette(&state, 100, 30, Palette::new(ColorDepth::TrueColor));
        let author_lane = crate::git_palette::author_lane_index("Ada");
        let (r, g, b) = crate::git_palette::LANE_RGB[author_lane];
        assert!(
            truecolor.contains(&format!("\x1b[38;2;{r};{g};{b}mAda\x1b[0m")),
            "author color: {truecolor:?}"
        );
        assert!(
            truecolor.contains("\x1b[38;2;120;170;255mccccccc\x1b[0m"),
            "commit sha blue"
        );
        assert!(
            truecolor.contains("\x1b[1;38;2;232;182;80mM\x1b[0m"),
            "file kind amber"
        );
        assert!(truecolor.contains("\x1b[38;2;98;209;128m+2\x1b[0m"));
        assert!(truecolor.contains("\x1b[38;2;240;98;98m−1\x1b[0m"));

        let ansi16 = render_frame_with_palette(&state, 100, 30, Palette::new(ColorDepth::Ansi16));
        assert!(ansi16.contains("\x1b[2mAda\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[2mccccccc\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[1;33mM\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[32m+2\x1b[0m"), "{ansi16:?}");
        assert!(ansi16.contains("\x1b[31m−1\x1b[0m"), "{ansi16:?}");
    }

    fn worktree_row_fixture(
        name: &str,
        parent: &str,
        branch: Option<&str>,
        current: bool,
        dirty: u64,
    ) -> WorktreeRow {
        WorktreeRow {
            path: PathBuf::from("/tmp").join(parent).join(name),
            name: name.to_string(),
            parent: Some(parent.to_string()),
            head: Some("a".repeat(40)),
            branch: branch.map(str::to_string),
            detached: branch.is_none(),
            bare: false,
            locked: None,
            prunable: None,
            is_main: parent == "work" && name == "repo",
            is_current: current,
            dirty_count: dirty,
            ahead: Some(1),
            behind: Some(0),
            missing: false,
            summary_error: false,
            head_time: 10,
        }
    }

    #[test]
    fn worktree_summary_error_renders_meta_question_mark_and_disables_remove() {
        let mut state = state_with("main");
        let mut main = worktree_row_fixture("repo", "work", Some("main"), true, 0);
        main.is_main = true;
        let mut broken = worktree_row_fixture("broken", "work", Some("wip"), false, 0);
        broken.summary_error = true;
        broken.dirty_count = 0;
        state.worktrees.rows = vec![main, broken.clone()];
        state.worktrees.generation = Some(0);
        state.view = ViewState::Worktrees {
            selected: Some(broken.path.clone()),
            scroll: 0,
        };
        assert!(!worktree_removable(&broken));
        let frame = render_frame_with_palette(&state, 100, 12, Palette::new(ColorDepth::Ansi16));
        let plain = frame.replace(CLEAR, "");
        assert!(plain.contains("wip"), "{plain}");
        assert!(plain.contains("\x1b[2m  ?\x1b[0m"), "{plain:?}");
        assert!(!plain.contains("● 0"), "{plain}");
    }

    #[test]
    fn worktrees_view_lists_rows_actions_footer_and_header_link() {
        let mut state = state_with("main");
        let mut main = worktree_row_fixture("repo", "work", Some("main"), true, 0);
        main.is_main = true;
        let linked = worktree_row_fixture("feat", "work", Some("feature/x"), false, 0);
        let mut dirty = worktree_row_fixture("dirty", "work", Some("wip"), false, 2);
        dirty.ahead = Some(0);
        dirty.behind = Some(2);
        let mut prunable = worktree_row_fixture("gone", "work", Some("old"), false, 0);
        prunable.prunable = Some("missing".into());
        prunable.missing = true;
        state.worktrees.rows = vec![main.clone(), linked.clone(), dirty, prunable];
        state.worktrees.generation = Some(0);
        state.view = ViewState::Worktrees {
            selected: Some(linked.path.clone()),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 12, false);
        let rows = rows_of(&frame);
        assert!(rows[1].contains("Worktrees"), "title: {:?}", rows[1]);
        let actions = rows[WORKTREES_ACTIONS_ROW];
        for label in [
            "Switch",
            "Open in new tab",
            "New worktree…",
            "Remove…",
            "Prune",
        ] {
            assert!(actions.contains(label), "missing {label}: {actions:?}");
        }
        let plain = frame.replace(CLEAR, "");
        assert!(plain.contains("feature/x"), "{plain}");
        assert!(plain.contains("/tmp/work/feat"), "full path: {plain}");
        assert!(plain.contains("● 2"), "dirty count: {plain}");
        assert!(plain.contains("prunable"), "{plain}");
        assert!(plain.contains("↑0 ↓2"), "{plain}");
        // Selected linked row starts with the selection bar.
        let selected_row = rows.iter().find(|row| row.contains("feature/x")).unwrap();
        assert!(selected_row.starts_with("▎ "), "{selected_row:?}");
        // Footer hints are built from the enabled actions.
        let footer = rows[rows.len() - 1];
        assert!(footer.contains("Enter switch"), "{footer:?}");
        assert!(footer.contains("t new tab"), "{footer:?}");
        assert!(footer.contains("n new worktree"), "{footer:?}");
        assert!(footer.contains("p prune"), "{footer:?}");

        // Action hit spans follow the rendered labels (character columns).
        let char_col = |needle: &str| actions[..actions.find(needle).unwrap()].chars().count();
        let switch_col = char_col("Switch");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, switch_col),
            Some(WorktreesAction::Switch)
        );
        let open_col = char_col("Open in new tab");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, open_col),
            Some(WorktreesAction::OpenInNewTab)
        );
        let new_col = char_col("New worktree…");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, new_col),
            Some(WorktreesAction::NewWorktree)
        );
        let remove_col = char_col("Remove…");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, remove_col),
            Some(WorktreesAction::Remove)
        );
        let prune_col = char_col("Prune");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, prune_col),
            Some(WorktreesAction::Prune)
        );

        // Row hit testing returns the selected worktree path.
        assert_eq!(
            worktree_row_at(&state, 12, WORKTREES_LIST_START + 1),
            Some(linked.path.clone())
        );
        // Current/main row disables Switch and Remove.
        state.view = ViewState::Worktrees {
            selected: Some(main.path.clone()),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 12, false);
        let actions = rows_of(&frame)[WORKTREES_ACTIONS_ROW];
        let char_col = |needle: &str| actions[..actions.find(needle).unwrap()].chars().count();
        let switch_col = char_col("Switch");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, switch_col),
            None
        );
        let remove_col = char_col("Remove…");
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, remove_col),
            None
        );

        // The Changes header always shows a Worktrees link.
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        };
        state.changes = ChangesState {
            status: Some(GitStatus {
                staged: Vec::new(),
                unstaged: Vec::new(),
                untracked: Vec::new(),
                conflicted: Vec::new(),
            }),
            ..Default::default()
        };
        let frame = render_frame(&state, 100, 12, false);
        let header = rows_of(&frame)[CHANGES_HEADER_ROW];
        let link_col = header[..header.find("Worktrees").expect("header link")]
            .chars()
            .count();
        assert!(changes_worktrees_link_at(
            &state,
            100,
            CHANGES_HEADER_ROW,
            link_col
        ));
        assert!(!changes_worktrees_link_at(
            &state,
            100,
            CHANGES_HEADER_ROW,
            0
        ));
        state.worktrees.rows.truncate(1);
        assert!(
            changes_worktrees_link_at(&state, 100, CHANGES_HEADER_ROW, link_col),
            "single-worktree repository keeps the Worktrees link"
        );
    }

    #[test]
    fn commit_detail_secondary_actions_are_clickable_and_disabled_without_detail() {
        let commit = graph_commit('c', &['b'], "Commit subject", 1_704_067_200);
        let state = commit_detail_state(commit, vec![]);
        let frame = render_frame(&state, 100, 24, false);
        let rows = rows_of(&frame);
        let secondary = strip_ansi(rows[COMMIT_SECONDARY_ACTIONS_ROW]);
        for label in [
            "Compare with HEAD",
            "Compare with working tree",
            "Revert…",
            "Cherry-pick…",
            "Checkout…",
        ] {
            assert!(secondary.contains(label), "missing {label}: {secondary}");
        }
        let column = |label: &str| secondary[..secondary.find(label).unwrap()].chars().count();
        assert_eq!(
            commit_action_at(
                &state,
                100,
                COMMIT_SECONDARY_ACTIONS_ROW,
                column("Compare with HEAD")
            ),
            Some(CommitAction::CompareHead)
        );
        assert_eq!(
            commit_action_at(
                &state,
                100,
                COMMIT_SECONDARY_ACTIONS_ROW,
                column("Compare with working tree")
            ),
            Some(CommitAction::CompareTree)
        );
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_SECONDARY_ACTIONS_ROW, column("Revert…")),
            Some(CommitAction::Revert)
        );
        assert_eq!(
            commit_action_at(
                &state,
                100,
                COMMIT_SECONDARY_ACTIONS_ROW,
                column("Cherry-pick…")
            ),
            Some(CommitAction::CherryPick)
        );
        assert_eq!(
            commit_action_at(
                &state,
                100,
                COMMIT_SECONDARY_ACTIONS_ROW,
                column("Checkout…")
            ),
            Some(CommitAction::Checkout)
        );

        let mut missing = state_with("main");
        missing.view = ViewState::Commit {
            id: graph_oid('f'),
            selected_file: None,
            scroll: 0,
        };
        let missing_frame = render_frame(&missing, 100, 20, false);
        let missing_actions = strip_ansi(rows_of(&missing_frame)[COMMIT_SECONDARY_ACTIONS_ROW]);
        let missing_col = missing_actions[..missing_actions.find("Revert…").unwrap()]
            .chars()
            .count();
        assert_eq!(
            commit_action_at(&missing, 100, COMMIT_SECONDARY_ACTIONS_ROW, missing_col),
            None,
            "disabled without commit detail"
        );
    }

    #[test]
    fn commit_detail_reset_entry_hit_tests_and_disables_without_detail() {
        let state = commit_detail_state(
            graph_commit('c', &['b'], "Commit subject", 1_704_067_200),
            vec![],
        );
        let frame = render_frame(&state, 100, 24, false);
        let reset_row = strip_ansi(rows_of(&frame)[COMMIT_RESET_ACTION_ROW]);
        let label = "Reset current branch to here…";
        assert!(reset_row.contains(label), "{reset_row}");
        let col = reset_row[..reset_row.find(label).unwrap()].chars().count();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_RESET_ACTION_ROW, col),
            Some(CommitAction::Reset)
        );

        let mut missing = state_with("main");
        missing.view = ViewState::Commit {
            id: graph_oid('f'),
            selected_file: None,
            scroll: 0,
        };
        let frame = render_frame(&missing, 100, 20, false);
        let missing_row = strip_ansi(rows_of(&frame)[COMMIT_RESET_ACTION_ROW]);
        assert!(missing_row.contains(label), "{missing_row}");
        let col = missing_row[..missing_row.find(label).unwrap()]
            .chars()
            .count();
        assert_eq!(
            commit_action_at(&missing, 100, COMMIT_RESET_ACTION_ROW, col),
            None,
            "disabled without commit detail"
        );
    }

    #[test]
    fn compare_view_renders_header_files_preview_and_hits() {
        let mut state = changes_state();
        state.view = ViewState::Compare {
            commit: graph_oid('a'),
            target: CompareTarget::Head,
            selected: Some(RepoPath::new("src/lib.rs").unwrap()),
            scroll: 0,
        };
        state.compare.files = Some(vec![
            change(
                "src/lib.rs",
                None,
                ChangeKind::Modified,
                Some(2),
                Some(1),
                false,
            ),
            change("new.txt", None, ChangeKind::Added, Some(1), Some(0), false),
        ]);
        state.compare.pair = Some(DiffPair {
            old: DiffSide::Rev(graph_oid('a')),
            new: DiffSide::Rev(graph_oid('b')),
        });
        state.compare.preview = DiffPreview {
            patch: None,
            file: Some(FileDiff {
                rel: "src/lib.rs".into(),
                old_rel: None,
                lines: vec![DiffLine {
                    kind: DiffKind::Added,
                    old_no: None,
                    new_no: Some(1),
                    text: "let added = 1;".into(),
                }],
                additions: 1,
                deletions: 0,
            }),
            loading: false,
            error: None,
            side: None,
            path: Some(RepoPath::new("src/lib.rs").unwrap()),
        };
        let frame = render_frame(&state, 100, 24, false);
        let rows = rows_of(&frame);
        let plain = strip_ansi(&rows.join("\n"));
        assert!(plain.contains("aaaaaaa..HEAD"), "{plain}");
        assert!(plain.contains("2 files"), "{plain}");
        assert!(plain.contains("M  src/lib.rs  +2 −1"), "{plain}");
        assert!(plain.contains("A  new.txt  +1 −0"), "{plain}");
        assert!(plain.contains("Diff · src/lib.rs"), "{plain}");
        assert!(plain.contains("let added = 1;"), "{plain}");
        let actions = strip_ansi(rows[COMPARE_ACTIONS_ROW]);
        let open_col = actions.find("Open diff").unwrap();
        assert_eq!(
            compare_action_at(&state, 100, COMPARE_ACTIONS_ROW, open_col),
            Some(CompareAction::OpenDiff)
        );
        let back_col = actions.find("Back").unwrap();
        assert_eq!(
            compare_action_at(&state, 100, COMPARE_ACTIONS_ROW, back_col),
            Some(CompareAction::Back)
        );
        let first_file_row = rows
            .iter()
            .position(|row| row.contains("src/lib.rs"))
            .expect("first compare row");
        assert_eq!(
            compare_row_at(&state, 24, first_file_row),
            Some(RepoPath::new("src/lib.rs").unwrap())
        );
        let plain_len = plain.lines().count();
        assert_eq!(plain_len, 24);

        // Working tree target names the other range and empty state is clear.
        state.view = ViewState::Compare {
            commit: graph_oid('a'),
            target: CompareTarget::WorkTree,
            selected: None,
            scroll: 0,
        };
        state.compare.files = Some(vec![]);
        let empty = strip_ansi(&rows_of(&render_frame(&state, 100, 16, false)).join("\n"));
        assert!(empty.contains("aaaaaaa..working tree"), "{empty}");
        assert!(empty.contains("No changes"), "{empty}");
    }

    #[test]
    fn banner_shows_operation_conflicts_and_continue_enabled_only_without_conflicts() {
        let mut state = changes_state();
        assert!(
            strip_ansi(rows_of(&render_frame(&state, 100, 12, false))[BANNER_ROW])
                .trim()
                .is_empty()
        );
        assert_eq!(banner_action_at(&state, 100, BANNER_ROW, 2), None);

        state.in_progress = crate::git_workspace::state::InProgressState {
            kind: Some(InProgressKind::CherryPick),
            conflicts: Some(2),
            empty: false,
            generation: Some(1),
            loading: false,
        };
        let frame = render_frame(&state, 100, 12, false);
        let banner = strip_ansi(rows_of(&frame)[BANNER_ROW]);
        assert!(
            banner.contains("Cherry-pick in progress · 2 conflicts · Continue · Abort"),
            "{banner}"
        );
        let abort_col = banner.find("Abort").unwrap();
        assert_eq!(
            banner_action_at(&state, 100, BANNER_ROW, abort_col),
            Some(BannerAction::Abort)
        );
        let continue_col = banner.find("Continue").unwrap();
        assert_eq!(
            banner_action_at(&state, 100, BANNER_ROW, continue_col),
            None,
            "Continue is disabled while conflicts remain"
        );

        state.in_progress.conflicts = Some(0);
        let frame = render_frame(&state, 100, 12, false);
        let banner = strip_ansi(rows_of(&frame)[BANNER_ROW]);
        assert!(
            banner.contains("Cherry-pick in progress · 0 conflicts · Continue · Abort"),
            "{banner}"
        );
        let continue_col = banner.find("Continue").unwrap();
        assert_eq!(
            banner_action_at(&state, 100, BANNER_ROW, continue_col),
            Some(BannerAction::Continue),
            "Continue is enabled once conflicts are resolved"
        );
        assert_eq!(
            banner_action_at(&state, 100, BANNER_ROW, banner.find("Abort").unwrap()),
            Some(BannerAction::Abort)
        );

        state.in_progress.conflicts = Some(1);
        let banner = strip_ansi(rows_of(&render_frame(&state, 100, 12, false))[BANNER_ROW]);
        assert!(banner.contains("1 conflict ·"), "{banner}");
        assert!(!banner.contains("1 conflicts"), "{banner}");

        state.in_progress.kind = None;
        let banner = strip_ansi(rows_of(&render_frame(&state, 100, 12, false))[BANNER_ROW]);
        assert!(banner.trim().is_empty());
    }

    #[test]
    fn banner_manual_operations_offer_no_continue_or_abort() {
        let mut state = changes_state();
        for (kind, hint) in [
            (
                InProgressKind::Am,
                "am in progress · finish it in the terminal",
            ),
            (
                InProgressKind::Bisect,
                "bisect in progress · finish with git bisect reset in the terminal",
            ),
            (
                InProgressKind::StaleRebase,
                "rebase (stale state) in progress · run git rebase --abort or remove the stale state in the terminal",
            ),
        ] {
            state.in_progress = crate::git_workspace::state::InProgressState {
                kind: Some(kind),
                conflicts: Some(0),
                empty: false,
                generation: Some(1),
                loading: false,
            };
            let frame = render_frame(&state, 120, 12, false);
            let banner = strip_ansi(rows_of(&frame)[BANNER_ROW]);
            assert!(banner.contains(hint), "{banner}");
            assert!(!banner.contains("Continue"), "{banner}");
            assert!(!banner.contains("Abort"), "{banner}");
            assert_eq!(
                banner_action_at(&state, 120, BANNER_ROW, 2),
                None,
                "no clickable actions for {kind:?}"
            );
        }
    }

    #[test]
    fn banner_empty_operation_offers_skip_and_abort() {
        let mut state = changes_state();
        for (kind, text) in [
            (
                InProgressKind::CherryPick,
                "Cherry-pick is empty (already applied) · Skip · Abort",
            ),
            (InProgressKind::Revert, "Revert is empty · Skip · Abort"),
        ] {
            state.in_progress = crate::git_workspace::state::InProgressState {
                kind: Some(kind),
                conflicts: Some(0),
                empty: true,
                generation: Some(1),
                loading: false,
            };
            let frame = render_frame(&state, 120, 12, false);
            let banner = strip_ansi(rows_of(&frame)[BANNER_ROW]);
            assert!(banner.contains(text), "{banner}");
            assert!(!banner.contains("Continue"), "{banner}");
            let skip_col = banner.find("Skip").unwrap();
            assert_eq!(
                banner_action_at(&state, 120, BANNER_ROW, skip_col),
                Some(BannerAction::Skip)
            );
            let abort_col = banner.find("Abort").unwrap();
            assert_eq!(
                banner_action_at(&state, 120, BANNER_ROW, abort_col),
                Some(BannerAction::Abort)
            );
        }
    }

    #[test]
    fn graph_ref_chip_hit_testing_finds_local_branches_only() {
        let id = graph_oid('a');
        let commit = graph_commit('a', &[], "branch subject", 1_704_067_200);
        let refs = vec![
            GitRef {
                name: "HEAD".into(),
                kind: RefKind::Head,
                target: id.clone(),
            },
            GitRef {
                name: "main".into(),
                kind: RefKind::LocalBranch,
                target: id.clone(),
            },
            GitRef {
                name: "origin/main".into(),
                kind: RefKind::RemoteBranch,
                target: id.clone(),
            },
            GitRef {
                name: "v1.0".into(),
                kind: RefKind::Tag,
                target: id.clone(),
            },
        ];
        let state = graph_state(vec![commit], refs, Some(id));
        let frame = render_frame(&state, 100, 24, false);
        let rows = rows_of(&frame);
        let row_index = rows
            .iter()
            .position(|row| row.contains("branch subject"))
            .expect("graph row");
        let plain = strip_ansi(rows[row_index]);
        let local_col = plain[..plain.find("main").unwrap()].chars().count();
        let found = graph_ref_at(&state, 100, 24, row_index, local_col).expect("local chip hit");
        assert_eq!(found.name, "main");
        assert_eq!(found.kind, RefKind::LocalBranch);
        let remote_col = plain[..plain.find("origin/main").unwrap()].chars().count() + 1;
        assert!(
            graph_ref_at(&state, 100, 24, row_index, remote_col).is_none(),
            "remote chips are not checkout targets"
        );
        let tag_col = plain[..plain.find("v1.0").unwrap()].chars().count();
        assert!(
            graph_ref_at(&state, 100, 24, row_index, tag_col).is_none(),
            "tag chips are not branch checkout targets"
        );
        let tag = graph_tag_at(&state, 100, 24, row_index, tag_col).expect("tag chip hit");
        assert_eq!(tag.name, "v1.0");
        assert_eq!(tag.kind, RefKind::Tag);
        assert_eq!(
            graph_any_ref_at(&state, 100, 24, row_index, tag_col).map(|git_ref| git_ref.kind),
            Some(RefKind::Tag)
        );
        assert!(
            graph_tag_at(&state, 100, 24, row_index, local_col).is_none(),
            "local branch chips are not tag chips"
        );
    }

    #[test]
    fn commit_detail_tag_chip_hit_testing_finds_only_tags_on_refs_row() {
        let commit = graph_commit('e', &['b'], "Tagged commit", 1_704_067_200);
        let id = commit.id.clone();
        let mut state = commit_detail_state(commit.clone(), vec![]);
        let refs = vec![
            GitRef {
                name: "main".into(),
                kind: RefKind::LocalBranch,
                target: id.clone(),
            },
            GitRef {
                name: "v2.0".into(),
                kind: RefKind::Tag,
                target: id.clone(),
            },
        ];
        state.commit.refs = refs.clone();
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![],
            },
            refs,
            state.generation,
        );
        let frame = render_frame(&state, 100, 24, false);
        let rows = rows_of(&frame);
        let refs_row = strip_ansi(rows[COMMIT_REFS_ROW]).to_string();
        let tag_col = refs_row[..refs_row.find("v2.0").unwrap()].chars().count();
        let branch_col = refs_row[..refs_row.find("main").unwrap()].chars().count();
        let tag = commit_tag_at(&state, 100, COMMIT_REFS_ROW, tag_col).expect("tag chip hit");
        assert_eq!(tag.name, "v2.0");
        assert_eq!(tag.kind, RefKind::Tag);
        assert!(
            commit_tag_at(&state, 100, COMMIT_REFS_ROW, branch_col).is_none(),
            "branch chips are not tag chips"
        );
        assert!(
            commit_tag_at(&state, 100, COMMIT_ACTIONS_ROW, tag_col).is_none(),
            "only the refs row has tag chips"
        );
    }

    #[test]
    fn changes_and_graph_headers_expose_sync_links_and_footer_cancel() {
        let mut state = state_with("main");
        state.changes = ChangesState {
            status: Some(GitStatus {
                staged: Vec::new(),
                unstaged: Vec::new(),
                untracked: Vec::new(),
                conflicted: Vec::new(),
            }),
            ..Default::default()
        };
        let frame = render_frame(&state, 100, 12, false);
        let header = strip_ansi(rows_of(&frame)[CHANGES_HEADER_ROW]).to_string();
        for label in ["Fetch", "Pull", "Push", "Fetch all"] {
            assert!(header.contains(label), "missing {label}: {header}");
        }
        let col = |label: &str| header[..header.find(label).unwrap()].chars().count();
        assert_eq!(
            changes_sync_action_at(&state, 100, CHANGES_HEADER_ROW, col("Fetch")),
            Some(SyncAction::Fetch)
        );
        assert_eq!(
            changes_sync_action_at(&state, 100, CHANGES_HEADER_ROW, col("Pull")),
            Some(SyncAction::Pull)
        );
        assert_eq!(
            changes_sync_action_at(&state, 100, CHANGES_HEADER_ROW, col("Push")),
            Some(SyncAction::Push)
        );
        assert_eq!(
            changes_sync_action_at(&state, 100, CHANGES_HEADER_ROW, col("Fetch all")),
            Some(SyncAction::FetchAll)
        );

        // Footer progress notice shows Cancel while a cancellable job runs.
        state.op.running = true;
        state.op.running_notice = Some("fetching…");
        state.op.cancel = Some(rex_explorer_core::git::exec::CancelToken::new());
        let frame = render_frame(&state, 80, 12, false);
        let footer = strip_ansi(rows_of(&frame)[11]).to_string();
        assert!(footer.contains("fetching…"), "{footer}");
        assert!(footer.contains("Cancel"), "{footer}");
        let cancel_col = footer[..footer.find("Cancel").unwrap()].chars().count();
        assert!(footer_cancel_at(&state, 80, 12, 11, cancel_col));
        assert!(!footer_cancel_at(&state, 80, 12, 11, 0));
        assert!(crate::git_workspace::ops::cancel_running(&mut state));
        let frame = render_frame(&state, 80, 12, false);
        let footer = strip_ansi(rows_of(&frame)[11]).to_string();
        assert!(footer.contains("cancelling…"), "{footer}");
        assert!(!footer.contains("Cancel"), "{footer}");

        // Detached HEAD disables pull and push with a reason; fetch stays.
        state.op = crate::git_workspace::ops::OperationState::default();
        state.repo.head = Head::Detached(graph_oid('a'));
        assert_eq!(sync_disabled_reason(&state, SyncAction::Fetch), None);
        let pull_reason = sync_disabled_reason(&state, SyncAction::Pull).expect("disabled");
        assert!(pull_reason.contains("detached HEAD"), "{pull_reason}");
        assert!(sync_disabled_reason(&state, SyncAction::Push).is_some());
        let frame = render_frame(&state, 100, 12, false);
        let header = strip_ansi(rows_of(&frame)[CHANGES_HEADER_ROW]).to_string();
        let pull_col = header[..header.find("Pull").unwrap()].chars().count();
        assert_eq!(
            changes_sync_action_at(&state, 100, CHANGES_HEADER_ROW, pull_col),
            Some(SyncAction::Pull),
            "disabled link stays clickable to explain why"
        );

        // Graph actions row carries the same sync links.
        let graph = graph_state(
            vec![graph_commit('a', &[], "A", 1_704_067_200)],
            vec![],
            Some(graph_oid('a')),
        );
        let frame = render_frame(&graph, 100, 24, false);
        let actions = strip_ansi(rows_of(&frame)[GRAPH_ACTIONS_ROW]).to_string();
        for label in ["Open details", "Copy SHA", "Fetch", "Pull", "Push"] {
            assert!(actions.contains(label), "missing {label}: {actions}");
        }
        let fetch_col = actions[..actions.find("Fetch").unwrap()].chars().count();
        assert_eq!(
            graph_sync_action_at(&graph, 100, GRAPH_ACTIONS_ROW, fetch_col),
            Some(SyncAction::Fetch)
        );
        let copy_col = actions[..actions.find("Copy SHA").unwrap()].chars().count();
        assert_eq!(
            graph_action_at(&graph, 100, GRAPH_ACTIONS_ROW, copy_col),
            Some(GraphAction::CopySha)
        );
    }

    fn amend_info(head: Oid, pushed: bool, merge: bool, detached: bool) -> AmendInfo {
        AmendInfo {
            head,
            message: "init".into(),
            detached,
            merge,
            pushed,
            tag: None,
            staged: vec![],
            staged_fingerprint: "b".repeat(40),
        }
    }

    #[test]
    fn changes_amend_link_hidden_for_unborn_merge_in_progress_and_disabled_when_pushed() {
        let mut state = changes_state();
        state.amend = super::super::state::AmendState {
            generation: Some(state.generation),
            info: Some(amend_info(graph_oid('a'), false, false, false)),
        };
        assert!(state.amend_offered());
        assert!(state.amend_enabled());
        assert!(changes_action_enabled(&state, ChangesAction::Amend));
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(actions.contains("Amend…"), "{actions}");
        let amend_col = actions[..actions.find("Amend…").unwrap()].chars().count();
        assert_eq!(
            changes_action_at(&state, 100, CHANGES_ACTIONS_ROW, amend_col),
            Some(ChangesAction::Amend)
        );

        // Pushed: visible but disabled, with the reason in the hint line.
        state.amend.info = Some(amend_info(graph_oid('a'), true, false, false));
        assert!(state.amend_offered());
        assert!(!state.amend_enabled());
        assert!(!changes_action_enabled(&state, ChangesAction::Amend));
        assert_eq!(
            state.amend_disabled_reason().as_deref(),
            Some("already pushed — amending would require a force push")
        );
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(actions.contains("Amend…"), "disabled link shown: {actions}");
        let footer = strip_ansi(rows_of(&frame).last().unwrap()).to_string();
        assert!(
            footer.contains("already pushed — amending would require a force push"),
            "{footer}"
        );
        let amend_col = actions[..actions.find("Amend…").unwrap()].chars().count();
        assert_eq!(
            changes_action_at(&state, 100, CHANGES_ACTIONS_ROW, amend_col),
            None,
            "disabled amend is not clickable"
        );

        // Tagged HEAD is published too: visible, disabled with the tag reason.
        state.amend.info = Some(AmendInfo {
            tag: Some("v4".into()),
            ..amend_info(graph_oid('a'), true, false, false)
        });
        assert!(state.amend_offered());
        assert!(!state.amend_enabled());
        assert_eq!(
            state.amend_disabled_reason().as_deref(),
            Some("HEAD is tagged (v4) — amending would leave the tag on the old commit")
        );
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(actions.contains("Amend…"), "disabled link shown: {actions}");
        let footer = strip_ansi(rows_of(&frame).last().unwrap()).to_string();
        assert!(
            footer.contains("HEAD is tagged (v4) — amending would leave the tag on the old commit"),
            "{footer}"
        );

        // Merge HEAD: hidden.
        state.amend.info = Some(amend_info(graph_oid('a'), false, true, false));
        assert!(!state.amend_offered());
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(!actions.contains("Amend…"), "{actions}");

        // In-progress operation: hidden.
        state.amend.info = Some(amend_info(graph_oid('a'), false, false, false));
        state.in_progress.kind = Some(InProgressKind::CherryPick);
        assert!(!state.amend_offered());
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(!actions.contains("Amend…"), "{actions}");

        // Unborn HEAD (no amend info): hidden.
        state.in_progress.kind = None;
        state.amend.info = None;
        assert!(!state.amend_offered());
        let frame = render_frame(&state, 100, 32, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]).to_string();
        assert!(!actions.contains("Amend…"), "{actions}");
    }

    #[test]
    fn commit_detail_amend_only_for_head_and_disabled_when_pushed() {
        let head = graph_oid('c');
        let mut state = commit_detail_state(
            graph_commit('c', &['b'], "HEAD subject", 1_704_067_200),
            vec![],
        );
        state.amend = super::super::state::AmendState {
            generation: Some(state.generation),
            info: Some(amend_info(head.clone(), false, false, true)),
        };
        assert!(state.viewing_head_commit());
        let frame = render_frame(&state, 100, 24, false);
        let actions = strip_ansi(rows_of(&frame)[COMMIT_ACTIONS_ROW]).to_string();
        assert!(actions.contains("Amend…"), "{actions}");
        let amend_col = actions[..actions.find("Amend…").unwrap()].chars().count();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_ACTIONS_ROW, amend_col),
            Some(CommitAction::Amend)
        );
        // Non-head commit hides the link.
        let mut other = commit_detail_state(
            graph_commit('d', &['c'], "Other subject", 1_704_067_200),
            vec![],
        );
        other.amend = super::super::state::AmendState {
            generation: Some(other.generation),
            info: Some(amend_info(head.clone(), false, false, false)),
        };
        assert!(!other.viewing_head_commit());
        let frame = render_frame(&other, 100, 24, false);
        let actions = strip_ansi(rows_of(&frame)[COMMIT_ACTIONS_ROW]).to_string();
        assert!(!actions.contains("Amend…"), "{actions}");

        // Pushed HEAD: disabled with reason in the footer hint line.
        state.amend.info = Some(amend_info(head, true, false, false));
        let frame = render_frame(&state, 100, 24, false);
        let actions = strip_ansi(rows_of(&frame)[COMMIT_ACTIONS_ROW]).to_string();
        assert!(actions.contains("Amend…"), "{actions}");
        let amend_col = actions[..actions.find("Amend…").unwrap()].chars().count();
        assert_eq!(
            commit_action_at(&state, 100, COMMIT_ACTIONS_ROW, amend_col),
            None
        );
        let footer = strip_ansi(rows_of(&frame).last().unwrap()).to_string();
        assert!(
            footer.contains("already pushed — amending would require a force push"),
            "{footer}"
        );
    }

    fn patch_sample(source: PatchSource) -> (FileDiff, PatchView) {
        let file = FileDiff {
            rel: "b.rs".into(),
            old_rel: None,
            lines: vec![
                DiffLine {
                    kind: DiffKind::HunkHeader,
                    old_no: None,
                    new_no: None,
                    text: "@@ -1,4 +1,4 @@".into(),
                },
                DiffLine {
                    kind: DiffKind::Context,
                    old_no: Some(1),
                    new_no: Some(1),
                    text: "context".into(),
                },
                DiffLine {
                    kind: DiffKind::Removed,
                    old_no: Some(2),
                    new_no: None,
                    text: "old".into(),
                },
                DiffLine {
                    kind: DiffKind::Added,
                    old_no: None,
                    new_no: Some(2),
                    text: "new".into(),
                },
                DiffLine {
                    kind: DiffKind::Context,
                    old_no: Some(3),
                    new_no: Some(3),
                    text: "tail".into(),
                },
                DiffLine {
                    kind: DiffKind::HunkHeader,
                    old_no: None,
                    new_no: None,
                    text: "@@ -10,2 +10,2 @@".into(),
                },
                DiffLine {
                    kind: DiffKind::Removed,
                    old_no: Some(10),
                    new_no: None,
                    text: "gone".into(),
                },
                DiffLine {
                    kind: DiffKind::Added,
                    old_no: None,
                    new_no: Some(10),
                    text: "fresh".into(),
                },
            ],
            additions: 2,
            deletions: 2,
        };
        let rows = vec![
            PatchRow::Hunk { index: 0 },
            PatchRow::Other,
            PatchRow::Changed { hunk: 0, line: 0 },
            PatchRow::Changed { hunk: 0, line: 1 },
            PatchRow::Other,
            PatchRow::Hunk { index: 1 },
            PatchRow::Changed { hunk: 1, line: 0 },
            PatchRow::Changed { hunk: 1, line: 1 },
        ];
        let changed = vec![
            LineRef { hunk: 0, line: 0 },
            LineRef { hunk: 0, line: 1 },
            LineRef { hunk: 1, line: 0 },
            LineRef { hunk: 1, line: 1 },
        ];
        let patch = PatchView {
            source,
            hash: "hash".into(),
            whole_file: None,
            parsed: ParsedDiff::default(),
            rows,
            changed,
            selected: BTreeSet::new(),
            cursor: None,
            anchor: None,
            keep_hunk: None,
        };
        (file, patch)
    }

    #[test]
    fn file_diff_renders_hunk_links_markers_and_hit_tests() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("b.rs").unwrap(),
            scroll: 0,
        });
        let (file, mut patch) = patch_sample(PatchSource::Unstaged);
        patch.cursor = Some(LineRef { hunk: 0, line: 0 });
        patch.selected.insert(LineRef { hunk: 0, line: 1 });
        state.file_diff.file = Some(file);
        state.file_diff.patch = Some(patch);
        let frame = render_frame(&state, 100, 20, false);
        let rows = rows_of(&frame);
        let plain: Vec<String> = rows.iter().map(|row| strip_ansi(row)).collect();
        let hunk_row = plain
            .iter()
            .position(|row| row.contains("@@ -1,4 +1,4 @@"))
            .expect("hunk header row");
        assert_eq!(hunk_row, CHANGES_LIST_START);
        assert!(
            plain[hunk_row].contains("Stage hunk"),
            "{:?}",
            plain[hunk_row]
        );
        assert!(
            plain[hunk_row].contains("Discard hunk…"),
            "{:?}",
            plain[hunk_row]
        );
        assert!(
            rows[hunk_row + 2].contains('›'),
            "cursor gutter marker: {:?}",
            rows[hunk_row + 2]
        );
        assert!(
            rows[hunk_row + 3].contains('▎'),
            "selected gutter marker: {:?}",
            rows[hunk_row + 3]
        );
        let stage_col = plain[hunk_row].find("Stage hunk").unwrap();
        let discard_col = plain[hunk_row].find("Discard hunk…").unwrap();
        assert_eq!(
            file_diff_hunk_link_at(&state, 100, 20, hunk_row, stage_col),
            Some(HunkClick {
                hunk: 0,
                link: HunkLink::Stage
            })
        );
        assert_eq!(
            file_diff_hunk_link_at(&state, 100, 20, hunk_row, discard_col),
            Some(HunkClick {
                hunk: 0,
                link: HunkLink::Discard
            })
        );
        assert_eq!(file_diff_hunk_link_at(&state, 100, 20, hunk_row, 4), None);
        assert_eq!(
            file_diff_line_at(&state, 100, 20, hunk_row + 2, 10),
            Some(LineRef { hunk: 0, line: 0 })
        );
        assert_eq!(
            file_diff_line_at(&state, 100, 20, hunk_row + 3, 10),
            Some(LineRef { hunk: 0, line: 1 })
        );
        assert_eq!(file_diff_line_at(&state, 100, 20, hunk_row, 10), None);
        let hunk1_row = plain
            .iter()
            .position(|row| row.contains("@@ -10,2 +10,2 @@"))
            .expect("second hunk header");
        let stage1_col = plain[hunk1_row].find("Stage hunk").unwrap();
        assert_eq!(
            file_diff_hunk_link_at(&state, 100, 20, hunk1_row, stage1_col),
            Some(HunkClick {
                hunk: 1,
                link: HunkLink::Stage
            })
        );
        let footer = strip_ansi(rows.last().unwrap());
        assert!(footer.contains("↑↓ lines"), "{footer}");
        assert!(footer.contains("space select"), "{footer}");
        assert!(footer.contains("a hunk"), "{footer}");
        assert!(footer.contains("Esc clear"), "{footer}");
        assert!(footer.contains("s stage"), "{footer}");
    }

    #[test]
    fn staged_file_diff_offers_only_unstage_hunk() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Staged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        let (file, mut patch) = patch_sample(PatchSource::Staged);
        patch.cursor = Some(LineRef { hunk: 0, line: 0 });
        state.file_diff.file = Some(file);
        state.file_diff.patch = Some(patch);
        let frame = render_frame(&state, 100, 20, false);
        let rows = rows_of(&frame);
        let plain: Vec<String> = rows.iter().map(|row| strip_ansi(row)).collect();
        let hunk_row = plain
            .iter()
            .position(|row| row.contains("@@ -1,4 +1,4 @@"))
            .unwrap();
        assert!(
            plain[hunk_row].contains("Unstage hunk"),
            "{:?}",
            plain[hunk_row]
        );
        assert!(!plain[hunk_row].contains("Stage hunk"));
        assert!(!plain[hunk_row].contains("Discard hunk"));
        let unstage_col = plain[hunk_row].find("Unstage hunk").unwrap();
        assert_eq!(
            file_diff_hunk_link_at(&state, 100, 20, hunk_row, unstage_col),
            Some(HunkClick {
                hunk: 0,
                link: HunkLink::Unstage
            })
        );
        let footer = strip_ansi(rows.last().unwrap());
        assert!(footer.contains("space toggle"), "{footer}");
        assert!(!footer.contains("Esc clear"), "{footer}");
    }

    #[test]
    fn changes_preview_renders_and_hit_tests_hunk_links() {
        let mut state = changes_state();
        let (file, mut patch) = patch_sample(PatchSource::Unstaged);
        patch.cursor = Some(LineRef { hunk: 0, line: 0 });
        state.changes.preview = DiffPreview {
            file: Some(file),
            patch: Some(patch),
            loading: false,
            error: None,
            side: Some(ChangesSide::Unstaged),
            path: Some(RepoPath::new("b.rs").unwrap()),
        };
        let frame = render_frame(&state, 100, 40, false);
        let rows = rows_of(&frame);
        let plain: Vec<String> = rows.iter().map(|row| strip_ansi(row)).collect();
        let hunk_row = plain
            .iter()
            .position(|row| row.contains("@@ -1,4 +1,4 @@"))
            .expect("preview hunk header");
        assert!(hunk_row > CHANGES_LIST_START);
        assert!(
            plain[hunk_row].contains("Stage hunk"),
            "{:?}",
            plain[hunk_row]
        );
        assert!(plain[hunk_row].contains("Discard hunk…"));
        let stage_col = plain[hunk_row].find("Stage hunk").unwrap();
        assert_eq!(
            changes_preview_hunk_link_at(&state, 100, 40, hunk_row, stage_col),
            Some(HunkClick {
                hunk: 0,
                link: HunkLink::Stage
            })
        );
        let discard_col = plain[hunk_row].find("Discard hunk…").unwrap();
        assert_eq!(
            changes_preview_hunk_link_at(&state, 100, 40, hunk_row, discard_col),
            Some(HunkClick {
                hunk: 0,
                link: HunkLink::Discard
            })
        );
    }

    #[test]
    fn mode_change_actions_show_labels_and_hit_test() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("b.rs").unwrap(),
            scroll: 0,
        });
        let (file, mut patch) = patch_sample(PatchSource::Unstaged);
        patch.parsed.mode_change = Some(Box::new(ModeChange {
            old_mode: "100644".into(),
            new_mode: "100755".into(),
        }));
        state.file_diff.file = Some(file);
        state.file_diff.patch = Some(patch);
        let frame = render_frame(&state, 180, 20, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(
            actions.contains("Stage mode change (644 → 755)"),
            "{actions:?}"
        );
        assert!(actions.contains("Discard mode change…"), "{actions:?}");
        let stage_col = actions.find("Stage mode change (644 → 755)").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 180, CHANGES_ACTIONS_ROW, stage_col),
            Some(ChangesAction::StageMode)
        );
        let discard_col = actions.find("Discard mode change…").unwrap();
        assert_eq!(
            file_diff_action_at(&state, 180, CHANGES_ACTIONS_ROW, discard_col),
            Some(ChangesAction::DiscardMode)
        );

        let mut staged = changes_state();
        let pair = staged.pair_for(ChangesSide::Staged);
        staged.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        let (file, mut patch) = patch_sample(PatchSource::Staged);
        patch.parsed.mode_change = Some(Box::new(ModeChange {
            old_mode: "100644".into(),
            new_mode: "100755".into(),
        }));
        staged.file_diff.file = Some(file);
        staged.file_diff.patch = Some(patch);
        let frame = render_frame(&staged, 150, 20, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(actions.contains("Unstage mode change"), "{actions:?}");
        assert!(!actions.contains("Stage mode change"), "{actions:?}");
        assert!(!actions.contains("Discard mode change"), "{actions:?}");

        // The Changes action bar exposes the same mode actions from the preview.
        let mut preview = changes_state();
        let (file, mut patch) = patch_sample(PatchSource::Unstaged);
        patch.parsed.mode_change = Some(Box::new(ModeChange {
            old_mode: "100644".into(),
            new_mode: "100755".into(),
        }));
        preview.changes.preview = DiffPreview {
            file: Some(file),
            patch: Some(patch),
            loading: false,
            error: None,
            side: Some(ChangesSide::Unstaged),
            path: Some(RepoPath::new("b.rs").unwrap()),
        };
        let frame = render_frame(&preview, 180, 40, false);
        let actions = strip_ansi(rows_of(&frame)[CHANGES_ACTIONS_ROW]);
        assert!(
            actions.contains("Stage mode change (644 → 755)"),
            "{actions:?}"
        );
        assert!(actions.contains("Discard mode change…"), "{actions:?}");
        let stage_col = actions.find("Stage mode change (644 → 755)").unwrap();
        assert_eq!(
            changes_action_at(&preview, 180, CHANGES_ACTIONS_ROW, stage_col),
            Some(ChangesAction::StageMode)
        );
    }

    #[test]
    fn whole_file_only_patch_shows_reason_and_no_hunk_links() {
        let mut state = changes_state();
        let pair = state.pair_for(ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair,
            path: RepoPath::new("b.rs").unwrap(),
            scroll: 0,
        });
        state.file_diff.file = Some(FileDiff {
            rel: "b.rs".into(),
            old_rel: None,
            lines: vec![DiffLine {
                kind: DiffKind::Summary,
                old_no: None,
                new_no: None,
                text: WholeFileReason::Binary.message().into(),
            }],
            additions: 0,
            deletions: 0,
        });
        state.file_diff.patch = Some(PatchView::placeholder(
            PatchSource::Unstaged,
            WholeFileReason::Binary,
        ));
        let frame = render_frame(&state, 100, 20, false);
        let rows = rows_of(&frame);
        let actions = strip_ansi(rows[CHANGES_ACTIONS_ROW]);
        assert!(
            actions.contains("binary file — stage the whole file"),
            "{actions}"
        );
        assert!(!frame.contains("Stage hunk"));
        assert!(!frame.contains("Discard hunk"));
    }
}

#[cfg(test)]
mod history_view_tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine};
    use crate::git_workspace::state::{DiffPreview, HistoryState};
    use rex_explorer_core::git::commit::GitCommit;
    use rex_explorer_core::git::diff::LoadedBlob;
    use rex_explorer_core::git::history::FileHistoryEntry;
    use rex_explorer_core::git::repo::RepositoryContext;
    use std::path::PathBuf;

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn history_state() -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::History {
                path: RepoPath::new("src/lib.rs").unwrap(),
                selected: Some(oid('b')),
                scroll: 0,
            },
        );
        state.history = HistoryState {
            path: Some(RepoPath::new("src/lib.rs").unwrap()),
            entries: vec![
                FileHistoryEntry {
                    commit: GitCommit {
                        id: oid('b'),
                        parents: vec![oid('a')],
                        author_name: "Ada Lovelace".into(),
                        author_email: None,
                        author_time: 1_704_067_260,
                        subject: "rename lib".into(),
                        body: None,
                    },
                    path: RepoPath::new("src/lib.rs").unwrap(),
                    old_path: Some(RepoPath::new("src/old.rs").unwrap()),
                    kind: rex_explorer_core::git::status::ChangeKind::Renamed,
                },
                FileHistoryEntry {
                    commit: GitCommit {
                        id: oid('a'),
                        parents: vec![],
                        author_name: "Grace Hopper".into(),
                        author_email: None,
                        author_time: 1_704_067_200,
                        subject: "initial commit".into(),
                        body: None,
                    },
                    path: RepoPath::new("src/old.rs").unwrap(),
                    old_path: None,
                    kind: rex_explorer_core::git::status::ChangeKind::Added,
                },
            ],
            page: 1,
            has_more: false,
            loading: false,
            loading_more: false,
            error: None,
            generation: Some(1),
            preview: DiffPreview::default(),
        };
        state
    }

    fn plain(frame: &str) -> String {
        let mut out = String::new();
        let mut chars = frame.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    #[test]
    fn history_view_renders_rows_actions_and_width_tiers() {
        let state = history_state();
        for cols in [60usize, 100, 160] {
            let frame = render_frame(&state, cols, 18, false);
            for row in frame.strip_prefix(CLEAR).unwrap_or(&frame).split("\r\n") {
                assert!(row.ends_with("\x1b[K"), "row missing ESC[K: {row:?}");
            }
            let text = plain(&frame);
            assert!(text.contains("File History"), "{cols}: {text}");
            assert!(text.contains("src/lib.rs"), "{cols}: {text}");
            assert!(text.contains("2 commits"), "{cols}: {text}");
            assert!(text.contains("rename lib"), "{cols}: {text}");
            assert!(text.contains("Open commit"), "{cols}: {text}");
            assert!(
                text.contains("View file at this revision"),
                "{cols}: {text}"
            );
            assert!(text.contains("Back"), "{cols}: {text}");
            assert!(text.contains("bbbbbbb"), "{cols}: {text}");
        }
        let wide = plain(&render_frame(&state, 160, 18, false));
        assert!(wide.contains("Ada Lovelace"), "{wide}");
        assert!(wide.contains("src/old.rs → src/lib.rs"), "{wide}");
        let medium = plain(&render_frame(&state, 100, 18, false));
        assert!(medium.contains("Ada Lovelace"), "{medium}");
        assert!(medium.contains("src/old.rs → src/lib.rs"), "{medium}");
        let narrow = plain(&render_frame(&state, 60, 18, false));
        assert!(
            !narrow.contains("Ada Lovelace"),
            "narrow drops author/age: {narrow}"
        );
    }

    #[test]
    fn history_rows_and_actions_are_hit_testable() {
        let state = history_state();
        let cols = 100;
        let rows = 18;
        let frame = render_frame(&state, cols, rows, false);
        let lines: Vec<&str> = frame
            .strip_prefix(CLEAR)
            .unwrap_or(&frame)
            .split("\r\n")
            .collect();
        assert_eq!(
            history_row_at(&state, rows, HISTORY_LIST_START),
            Some(oid('b'))
        );
        assert_eq!(
            history_row_at(&state, rows, HISTORY_LIST_START + 1),
            Some(oid('a'))
        );
        let actions = plain(lines[HISTORY_ACTIONS_ROW]);
        let open_col = actions.find("Open commit").unwrap();
        assert_eq!(
            history_action_at(&state, cols, HISTORY_ACTIONS_ROW, open_col),
            Some(HistoryAction::OpenCommit)
        );
        let file_col = actions.find("View file at this revision").unwrap();
        assert_eq!(
            history_action_at(&state, cols, HISTORY_ACTIONS_ROW, file_col),
            Some(HistoryAction::ViewFile)
        );
        let back_col = actions.find("Back").unwrap();
        assert_eq!(
            history_action_at(&state, cols, HISTORY_ACTIONS_ROW, back_col),
            Some(HistoryAction::Back)
        );
    }

    #[test]
    fn history_preview_shows_selected_commit_diff() {
        let mut state = history_state();
        state.history.preview.file = Some(FileDiff {
            rel: "src/lib.rs".into(),
            old_rel: Some("src/old.rs".into()),
            lines: vec![DiffLine {
                kind: DiffKind::Added,
                old_no: None,
                new_no: Some(1),
                text: "pub fn renamed() {}".into(),
            }],
            additions: 1,
            deletions: 0,
        });
        let text = plain(&render_frame(&state, 100, 22, false));
        assert!(text.contains("Diff · src/lib.rs @ bbbbbbb"), "{text}");
        assert!(text.contains("pub fn renamed() {}"), "{text}");
    }

    fn blob_state(bytes: &[u8], truncated: bool) -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Blob {
                rev: oid('a'),
                path: RepoPath::new("src/lib.rs").unwrap(),
                scroll: 0,
            },
        );
        state.blob.rev = Some(oid('a'));
        state.blob.path = Some(RepoPath::new("src/lib.rs").unwrap());
        state.blob.data = Some(LoadedBlob {
            bytes: bytes.to_vec(),
            truncated,
        });
        state
    }

    #[test]
    fn blob_view_renders_capped_text_binary_and_truncation() {
        let state = blob_state(b"fn main() {}\n", false);
        let cols = 100;
        let rows = 12;
        let frame = render_frame(&state, cols, rows, false);
        let text = plain(&frame);
        assert!(text.contains("File"), "{text}");
        assert!(text.contains("src/lib.rs  @ aaaaaaa"), "{text}");
        assert!(text.contains("fn main() {}"), "{text}");
        assert!(text.contains("Back"), "{text}");
        assert!(blob_back_at(cols, BLOB_ACTIONS_ROW, 2));
        assert!(!blob_back_at(cols, BLOB_ACTIONS_ROW, 40));

        let truncated = plain(&render_frame(
            &blob_state(b"line\n", true),
            cols,
            rows,
            false,
        ));
        assert!(
            truncated.contains("file truncated at 64 KiB"),
            "{truncated}"
        );
        let binary = plain(&render_frame(
            &blob_state(b"a\0b\n", false),
            cols,
            rows,
            false,
        ));
        assert!(binary.contains("binary file — not shown"), "{binary}");
    }
}

#[cfg(test)]
mod branch_compare_view_tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine};
    use crate::git_workspace::state::{BranchCompareState, DiffPreview};
    use rex_explorer_core::git::commit::GitCommit;
    use rex_explorer_core::git::compare::BranchCompare;
    use rex_explorer_core::git::repo::RepositoryContext;
    use rex_explorer_core::git::status::ChangeKind;
    use std::path::PathBuf;

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn commit(c: char, subject: &str) -> GitCommit {
        GitCommit {
            id: oid(c),
            parents: vec![],
            author_name: "Ada Lovelace".into(),
            author_email: None,
            author_time: 1_704_067_200,
            subject: subject.into(),
            body: None,
        }
    }

    fn change(path: &str, kind: ChangeKind, additions: u32, deletions: u32) -> FileChange {
        FileChange {
            path: RepoPath::new(path).unwrap(),
            old_path: None,
            kind,
            additions: Some(additions),
            deletions: Some(deletions),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        }
    }

    fn compare_data(no_merge_base: bool) -> BranchCompare {
        BranchCompare {
            base: oid('a'),
            target: oid('b'),
            base_label: "main".into(),
            target_label: "feature".into(),
            ahead: 2,
            behind: 1,
            merge_base: if no_merge_base { None } else { Some(oid('c')) },
            merge_base_changes: if no_merge_base {
                None
            } else {
                Some(vec![change("main.txt", ChangeKind::Added, 1, 0)])
            },
            direct_changes: vec![
                change("feature.txt", ChangeKind::Deleted, 0, 2),
                change("main.txt", ChangeKind::Added, 1, 0),
            ],
            target_only: vec![commit('d', "feature work"), commit('e', "feature two")],
            base_only: vec![commit('f', "main work")],
            target_only_has_more: false,
            base_only_has_more: false,
        }
    }

    fn state_with(tab: CompareTab, no_merge_base: bool) -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::BranchCompare {
                base: "main".into(),
                target: "feature".into(),
                tab,
                selected_file: Some(RepoPath::new("main.txt").unwrap()),
                selected_commit: Some(oid('d')),
                scroll: 0,
            },
        );
        state.branch_compare = BranchCompareState {
            base: Some("main".into()),
            target: Some("feature".into()),
            page: 1,
            data: Some(compare_data(no_merge_base)),
            loading: false,
            loading_more: false,
            error: None,
            generation: Some(1),
            preview: DiffPreview::default(),
        };
        state
    }

    fn plain(frame: &str) -> String {
        let mut out = String::new();
        let mut chars = frame.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    #[test]
    fn branch_compare_renders_header_tabs_files_preview_and_width_tiers() {
        let mut state = state_with(CompareTab::MergeBase, false);
        state.branch_compare.preview.file = Some(FileDiff {
            rel: "main.txt".into(),
            old_rel: None,
            lines: vec![DiffLine {
                kind: DiffKind::Added,
                old_no: None,
                new_no: Some(1),
                text: "main line".into(),
            }],
            additions: 1,
            deletions: 0,
        });
        for cols in [60usize, 100, 160] {
            let frame = render_frame(&state, cols, 22, false);
            for row in frame.strip_prefix(CLEAR).unwrap_or(&frame).split("\r\n") {
                assert!(row.ends_with("\x1b[K"), "row missing ESC[K: {row:?}");
            }
            let text = plain(&frame);
            assert!(text.contains("Branch Compare"), "{cols}: {text}");
            assert!(text.contains("main ← feature"), "{cols}: {text}");
            assert!(text.contains("swap"), "{cols}: {text}");
            assert!(text.contains("↑2 ↓1"), "{cols}: {text}");
            assert!(text.contains("Changes (merge base)"), "{cols}: {text}");
            assert!(text.contains("Changes (direct)"), "{cols}: {text}");
            assert!(text.contains("Commits"), "{cols}: {text}");
            assert!(text.contains("Open diff"), "{cols}: {text}");
            assert!(text.contains("Back"), "{cols}: {text}");
            assert!(text.contains("main.txt"), "{cols}: {text}");
            assert!(text.contains("main line"), "{cols}: {text}");
        }
        let narrow = plain(&render_frame(&state, 60, 22, false));
        assert!(
            !narrow.contains("myrepo"),
            "narrow hides metadata: {narrow}"
        );
    }

    #[test]
    fn branch_compare_hit_tests_swap_tabs_actions_and_rows() {
        let state = state_with(CompareTab::MergeBase, false);
        let cols = 100;
        let rows = 22;
        let frame = render_frame(&state, cols, rows, false);
        let lines: Vec<&str> = frame
            .strip_prefix(CLEAR)
            .unwrap_or(&frame)
            .split("\r\n")
            .collect();
        let header = plain(lines[BRANCH_COMPARE_HEADER_ROW]);
        let swap_col = header[..header.find("swap").unwrap()].chars().count();
        assert!(branch_compare_swap_at(
            &state,
            cols,
            BRANCH_COMPARE_HEADER_ROW,
            swap_col
        ));
        let tabs = plain(lines[BRANCH_COMPARE_TABS_ROW]);
        let direct_col = tabs.find("Changes (direct)").unwrap();
        assert_eq!(
            branch_compare_tab_at(&state, cols, BRANCH_COMPARE_TABS_ROW, direct_col),
            Some(CompareTab::Direct)
        );
        let actions = plain(lines[BRANCH_COMPARE_ACTIONS_ROW]);
        let open_col = actions.find("Open diff").unwrap();
        assert_eq!(
            branch_compare_action_at(&state, cols, BRANCH_COMPARE_ACTIONS_ROW, open_col),
            Some(BranchCompareAction::OpenDiff)
        );
        let back_col = actions.find("Back").unwrap();
        assert_eq!(
            branch_compare_action_at(&state, cols, BRANCH_COMPARE_ACTIONS_ROW, back_col),
            Some(BranchCompareAction::Back)
        );
        assert_eq!(
            branch_compare_file_row_at(&state, rows, BRANCH_COMPARE_LIST_START),
            Some(RepoPath::new("main.txt").unwrap())
        );
    }

    #[test]
    fn branch_compare_commits_tab_lists_both_sides_and_hits_commits() {
        let state = state_with(CompareTab::Commits, false);
        let cols = 100;
        let rows = 22;
        let frame = render_frame(&state, cols, rows, false);
        let text = plain(&frame);
        assert!(text.contains("Only in feature · 2"), "{text}");
        assert!(text.contains("feature work"), "{text}");
        assert!(text.contains("Only in main · 1"), "{text}");
        assert!(text.contains("main work"), "{text}");
        assert!(text.contains("Open commit"), "{text}");
        assert_eq!(
            branch_compare_commit_row_at(&state, rows, BRANCH_COMPARE_LIST_START),
            None,
            "heading row is not a commit"
        );
        assert_eq!(
            branch_compare_commit_row_at(&state, rows, BRANCH_COMPARE_LIST_START + 1),
            Some(oid('d'))
        );
    }

    #[test]
    fn branch_compare_only_in_labels_are_sanitized() {
        let mut state = state_with(CompareTab::Commits, false);
        let data = state.branch_compare.data.as_mut().unwrap();
        data.base_label = "main@{\x1b[31m}".into();
        data.target_label = "feature\x1b[31mred".into();
        let labels: Vec<String> = branch_compare_commit_lines(data)
            .into_iter()
            .filter_map(|line| match line {
                BranchCommitLine::Heading(label) => Some(label),
                BranchCommitLine::Commit(_) => None,
            })
            .collect();
        assert!(
            labels
                .iter()
                .any(|label| label == "Only in feature[31mred · 2"),
            "target heading must be sanitized before truncation: {labels:?}"
        );
        assert!(
            labels
                .iter()
                .any(|label| label == "Only in main@{[31m} · 1"),
            "base heading must be sanitized before truncation: {labels:?}"
        );
        assert!(
            labels.iter().all(|label| !label.contains('\x1b')),
            "raw escape leaked into heading labels: {labels:?}"
        );
        let frame = render_frame(&state, 120, 22, false);
        let text = plain(&frame);
        assert!(text.contains("Only in feature[31mred"), "{text}");
        assert!(text.contains("Only in main@{[31m}"), "{text}");
    }

    #[test]
    fn branch_compare_without_merge_base_says_so_and_shows_direct() {
        let mut state = state_with(CompareTab::Direct, true);
        state.branch_compare.preview.file = None;
        let text = plain(&render_frame(&state, 100, 22, false));
        assert!(
            text.contains("no merge base — showing direct diff only"),
            "{text}"
        );
        assert!(text.contains("feature.txt"), "{text}");
        assert!(text.contains("main.txt"), "{text}");
    }
}

#[cfg(test)]
mod stash_view_tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine, FileDiff};
    use crate::git_workspace::state::{ChangesFilter, ChangesState, DiffPreview, StashState};
    use rex_explorer_core::git::repo::{Head, RepositoryContext};
    use rex_explorer_core::git::stash::{StashDetail, StashPart};
    use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus};
    use std::path::PathBuf;

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange {
            path: RepoPath::new(path).unwrap(),
            old_path: None,
            kind,
            additions: Some(1),
            deletions: Some(1),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        }
    }

    fn repo_ctx() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        }
    }

    fn stash_state() -> GitWorkspaceState {
        let detail = StashDetail {
            name: "stash@{0}".into(),
            index: 0,
            sha: oid('d'),
            message: "wip work".into(),
            subject: "On feature/x: wip work".into(),
            branch: Some("feature/x".into()),
            author_time: 1_704_067_200,
            base: oid('a'),
            index_commit: oid('b'),
            untracked_commit: Some(oid('e')),
            staged: vec![change("a.rs", ChangeKind::Modified)],
            unstaged: vec![change("b.rs", ChangeKind::Modified)],
            untracked: vec![change("new.rs", ChangeKind::Added)],
        };
        let mut state = GitWorkspaceState::with_view(
            repo_ctx(),
            ViewState::Stash {
                index: 0,
                sha: oid('d'),
                selected: None,
                scroll: 0,
            },
        );
        state.stash = StashState {
            index: Some(0),
            sha: Some(oid('d')),
            detail: Some(detail),
            loading: false,
            error: None,
            generation: Some(0),
            preview: DiffPreview {
                file: Some(FileDiff {
                    rel: "a.rs".into(),
                    old_rel: None,
                    lines: vec![
                        DiffLine {
                            kind: DiffKind::HunkHeader,
                            old_no: None,
                            new_no: None,
                            text: "@@ -1,1 +1,1 @@".into(),
                        },
                        DiffLine {
                            kind: DiffKind::Added,
                            old_no: None,
                            new_no: Some(1),
                            text: "let added = 1;".into(),
                        },
                    ],
                    additions: 1,
                    deletions: 0,
                }),
                patch: None,
                loading: false,
                error: None,
                side: None,
                path: Some(RepoPath::new("a.rs").unwrap()),
            },
        };
        state.resolve_stash_selection();
        state
    }

    fn rows_of(frame: &str) -> Vec<String> {
        frame
            .strip_prefix(CLEAR)
            .unwrap_or(frame)
            .split("\r\n")
            .map(|row| row.trim_end_matches("\x1b[K").to_string())
            .collect()
    }

    #[test]
    fn stash_detail_renders_metadata_parts_preview_and_hit_tests() {
        let state = stash_state();
        let frame = render_frame(&state, 100, 30, false);
        let plain = rows_of(&frame).join("\n");
        assert!(plain.contains("Stash Detail"), "{plain}");
        assert!(plain.contains("stash@{0}  wip work"), "{plain}");
        assert!(plain.contains("branch feature/x"), "{plain}");
        assert!(plain.contains("base aaaaaaa"), "{plain}");
        assert!(plain.contains("2024-01-01"), "{plain}");
        assert!(plain.contains("Staged (1)"), "{plain}");
        assert!(plain.contains("Unstaged (1)"), "{plain}");
        assert!(plain.contains("Untracked (1)"), "{plain}");
        assert!(plain.contains("a.rs"), "{plain}");
        assert!(plain.contains("b.rs"), "{plain}");
        assert!(plain.contains("new.rs"), "{plain}");
        assert!(plain.contains("Diff · a.rs (Staged)"), "{plain}");
        assert!(plain.contains("let added = 1;"), "{plain}");

        let actions = rows_of(&frame)[STASH_ACTIONS_ROW].clone();
        for label in ["Apply", "Pop", "Drop…", "Branch…", "Open diff", "Back"] {
            let byte = actions
                .find(label)
                .unwrap_or_else(|| panic!("missing {label}"));
            let col = actions[..byte].chars().count();
            assert!(
                stash_action_at(&state, 100, STASH_ACTIONS_ROW, col).is_some(),
                "hit test {label}"
            );
        }
        let rows = rows_of(&frame);
        let b_row = rows.iter().position(|row| row.contains("b.rs")).unwrap();
        assert_eq!(
            stash_file_at(&state, 100, 30, b_row),
            Some((StashPart::Unstaged, RepoPath::new("b.rs").unwrap()))
        );
        let new_row = rows.iter().position(|row| row.contains("new.rs")).unwrap();
        assert_eq!(
            stash_file_at(&state, 100, 30, new_row),
            Some((StashPart::Untracked, RepoPath::new("new.rs").unwrap()))
        );
        assert_eq!(stash_file_at(&state, 100, 30, STASH_ACTIONS_ROW), None);

        let (pair, path, _) = state.stash_diff_target().unwrap();
        assert_eq!(path, RepoPath::new("a.rs").unwrap());
        assert_eq!(
            pair,
            state
                .stash
                .detail
                .as_ref()
                .unwrap()
                .diff_pair(StashPart::Staged)
                .unwrap()
        );

        let mut moved = state.clone();
        assert!(moved.move_stash_file_selection(1));
        let (_, path, _) = moved.stash_diff_target().unwrap();
        assert_eq!(path, RepoPath::new("b.rs").unwrap());
        assert!(stash_selection_scroll(&moved, 100, 30).is_some());
    }

    #[test]
    fn changes_header_stash_link_is_hit_testable_and_disabled_when_clean() {
        let mut state = GitWorkspaceState::with_view(
            repo_ctx(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        );
        state.changes = ChangesState {
            status: Some(GitStatus {
                staged: vec![],
                unstaged: vec![change("a.rs", ChangeKind::Modified)],
                untracked: vec![],
                conflicted: vec![],
            }),
            ..Default::default()
        };
        let frame = render_frame(&state, 100, 20, false);
        let header = rows_of(&frame)[CHANGES_HEADER_ROW].clone();
        let byte = header.find("Stash…").expect("stash link");
        let col = header[..byte].chars().count();
        assert!(changes_stash_link_at(&state, 100, CHANGES_HEADER_ROW, col));
        assert!(!changes_stash_link_at(
            &state,
            100,
            CHANGES_HEADER_ROW,
            col.saturating_sub(1)
        ));

        state.changes.status = Some(GitStatus {
            staged: vec![],
            unstaged: vec![],
            untracked: vec![],
            conflicted: vec![],
        });
        let frame = render_frame(&state, 100, 20, false);
        let header = rows_of(&frame)[CHANGES_HEADER_ROW].clone();
        let byte = header
            .find("Stash…")
            .expect("disabled stash link still shown");
        let col = header[..byte].chars().count();
        assert!(!changes_stash_link_at(&state, 100, CHANGES_HEADER_ROW, col));
    }
}

#[cfg(test)]
mod blame_view_tests {
    use super::*;
    use crate::git_workspace::state::{BlameState, ChangesFilter, ChangesState};
    use rex_explorer_core::git::blame::{Blame, BlameLine, BlamePrevious};
    use rex_explorer_core::git::commit::{CommitDetail, CommitPage, GitCommit};
    use rex_explorer_core::git::diff::{DiffPair, DiffSide};
    use rex_explorer_core::git::repo::{Head, RepositoryContext, Upstream};
    use rex_explorer_core::git::status::GitStatus;
    use std::path::PathBuf;

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn line(
        commit: char,
        final_line: u32,
        author: &str,
        content: &str,
        previous: Option<BlamePrevious>,
        uncommitted: bool,
    ) -> BlameLine {
        BlameLine {
            commit: oid(commit),
            original_line: final_line,
            final_line,
            author: author.to_string(),
            author_time: 1_704_067_200,
            summary: "summary".into(),
            path: RepoPath::new("src/lib.rs").unwrap(),
            previous,
            uncommitted,
            content: content.to_string(),
        }
    }

    fn blame_state() -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let previous = BlamePrevious {
            commit: oid('b'),
            path: RepoPath::new("src/lib.rs").unwrap(),
        };
        let data = Blame {
            path: RepoPath::new("src/lib.rs").unwrap(),
            rev: None,
            lines: vec![
                line('a', 1, "Ada", "fn one() {}", None, false),
                line('a', 2, "Ada", "fn two() {}", None, false),
                line(
                    'b',
                    3,
                    "Grace",
                    "fn three() {}",
                    Some(previous.clone()),
                    false,
                ),
                line(
                    '0',
                    4,
                    "Not Committed Yet",
                    "let x = 1;",
                    Some(previous),
                    true,
                ),
            ],
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Blame {
                path: RepoPath::new("src/lib.rs").unwrap(),
                rev: None,
                selected_line: Some(3),
                scroll: 0,
            },
        );
        state.blame = BlameState {
            path: Some(RepoPath::new("src/lib.rs").unwrap()),
            rev: None,
            data: Some(data),
            loading: false,
            error: None,
            generation: Some(1),
        };
        state
    }

    fn plain(frame: &str) -> String {
        let mut out = String::new();
        let mut chars = frame.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    #[test]
    fn blame_view_renders_attribution_gutter_runs_and_width_tiers() {
        let state = blame_state();
        for cols in [60usize, 100, 160] {
            let frame = render_frame(&state, cols, 16, false);
            for row in frame.strip_prefix(CLEAR).unwrap_or(&frame).split("\r\n") {
                assert!(row.ends_with("\x1b[K"), "row missing ESC[K: {row:?}");
            }
            let text = plain(&frame);
            assert!(text.contains("Blame"), "{cols}: {text}");
            assert!(text.contains("src/lib.rs"), "{cols}: {text}");
            assert!(text.contains("(working tree)"), "{cols}: {text}");
            assert!(text.contains("4 lines"), "{cols}: {text}");
            assert!(text.contains("Open diff"), "{cols}: {text}");
            assert!(text.contains("Blame parent"), "{cols}: {text}");
            assert!(text.contains("Open commit"), "{cols}: {text}");
            assert!(text.contains("Back"), "{cols}: {text}");
            assert!(text.contains("fn one() {}"), "{cols}: {text}");
            assert!(text.contains("fn three() {}"), "{cols}: {text}");
            assert!(text.contains("Not committed"), "{cols}: {text}");
            assert_eq!(text.matches("aaaaaaa").count(), 1, "{cols}: {text}");
            assert_eq!(text.matches("bbbbbbb").count(), 1, "{cols}: {text}");
        }
        let wide = plain(&render_frame(&state, 160, 16, false));
        assert!(wide.contains("Ada"), "{wide}");
        assert!(wide.contains("Grace"), "{wide}");
        assert_eq!(wide.matches("Ada").count(), 1, "{wide}");
        let medium = plain(&render_frame(&state, 100, 16, false));
        assert!(medium.contains("Ada"), "{medium}");
        assert!(medium.contains("Grace"), "{medium}");
        let narrow = plain(&render_frame(&state, 60, 16, false));
        assert!(!narrow.contains("Ada"), "narrow drops author/age: {narrow}");
        assert!(
            !narrow.contains("Grace"),
            "narrow drops author/age: {narrow}"
        );
        assert!(
            narrow.contains("bbbbbbb"),
            "narrow keeps short sha: {narrow}"
        );
    }

    #[test]
    fn blame_gutter_and_actions_are_hit_testable() {
        let state = blame_state();
        let cols = 100;
        let rows = 16;
        let frame = render_frame(&state, cols, rows, false);
        let lines: Vec<&str> = frame
            .strip_prefix(CLEAR)
            .unwrap_or(&frame)
            .split("\r\n")
            .collect();
        assert_eq!(blame_row_line(&state, rows, BLAME_LIST_START), Some(1));
        assert_eq!(blame_row_line(&state, rows, BLAME_LIST_START + 3), Some(4));
        assert_eq!(
            blame_gutter_at(&state, cols, rows, BLAME_LIST_START, 3),
            Some(oid('a'))
        );
        assert_eq!(
            blame_gutter_at(&state, cols, rows, BLAME_LIST_START + 2, 3),
            Some(oid('b'))
        );
        assert_eq!(
            blame_gutter_at(&state, cols, rows, BLAME_LIST_START + 3, 3),
            None,
            "uncommitted line has no commit"
        );
        assert_eq!(
            blame_gutter_at(&state, cols, rows, BLAME_LIST_START, 60),
            None,
            "code area is not the gutter"
        );
        let actions = plain(lines[BLAME_ACTIONS_ROW]);
        let open_col = actions.find("Open diff").unwrap();
        assert_eq!(
            blame_action_at(&state, cols, BLAME_ACTIONS_ROW, open_col),
            Some(BlameAction::OpenDiff)
        );
        let parent_col = actions.find("Blame parent").unwrap();
        assert_eq!(
            blame_action_at(&state, cols, BLAME_ACTIONS_ROW, parent_col),
            Some(BlameAction::BlameParent)
        );
        let commit_col = actions.find("Open commit").unwrap();
        assert_eq!(
            blame_action_at(&state, cols, BLAME_ACTIONS_ROW, commit_col),
            Some(BlameAction::OpenCommit)
        );
        let back_col = actions.find("Back").unwrap();
        assert_eq!(
            blame_action_at(&state, cols, BLAME_ACTIONS_ROW, back_col),
            Some(BlameAction::Back)
        );
    }

    #[test]
    fn file_diff_commit_and_history_views_offer_blame_links() {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::FileDiff {
                pair: DiffPair {
                    old: DiffSide::Rev(oid('a')),
                    new: DiffSide::Rev(oid('b')),
                },
                path: RepoPath::new("src/lib.rs").unwrap(),
                scroll: 0,
            },
        );
        state.changes = ChangesState::default();
        let actions = file_diff_action_list(&state);
        assert!(
            actions.iter().any(|(action, label, enabled)| {
                *action == ChangesAction::Blame && label == "Blame" && *enabled
            }),
            "{actions:?}"
        );
        let history = history_action_list(&state);
        assert!(
            history
                .iter()
                .any(|(action, _, _)| *action == HistoryAction::Blame),
            "{history:?}"
        );
        let commit = commit_action_list(&state);
        assert!(
            commit
                .iter()
                .any(|(action, label, _)| *action == CommitAction::Blame && label == "Blame"),
            "{commit:?}"
        );
    }

    #[test]
    fn branch_management_links_render_and_hit_test() {
        fn repo_ctx() -> RepositoryContext {
            RepositoryContext {
                root: PathBuf::from("/tmp/myrepo"),
                git_dir: PathBuf::from("/tmp/myrepo/.git"),
                head: Head::Branch("main".into()),
                upstream: None,
            }
        }
        fn row(frame: &str, index: usize) -> String {
            plain(frame)
                .split("\r\n")
                .nth(index)
                .unwrap_or_default()
                .to_string()
        }
        fn commit(c: char, parents: &[char], subject: &str) -> GitCommit {
            GitCommit {
                id: oid(c),
                parents: parents.iter().map(|p| oid(*p)).collect(),
                author_name: "Ada".into(),
                author_email: Some("ada@example.com".into()),
                author_time: 1_704_067_200,
                subject: subject.into(),
                body: None,
            }
        }

        // Changes header offers Set upstream… only for a born current branch
        // without one.
        let mut state = GitWorkspaceState::with_view(
            repo_ctx(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        );
        state.changes = ChangesState {
            status: Some(GitStatus {
                staged: Vec::new(),
                unstaged: Vec::new(),
                untracked: Vec::new(),
                conflicted: Vec::new(),
            }),
            ..Default::default()
        };
        let frame = render_frame(&state, 100, 32, false);
        let header = row(&frame, CHANGES_HEADER_ROW);
        let label = "Set upstream…";
        let col = header[..header.find(label).unwrap()].chars().count();
        assert!(changes_set_upstream_link_at(
            &state,
            100,
            CHANGES_HEADER_ROW,
            col
        ));
        assert!(!changes_set_upstream_link_at(
            &state,
            100,
            CHANGES_HEADER_ROW,
            0
        ));
        state.repo.upstream = Some(Upstream {
            name: "origin/main".into(),
            ahead: 0,
            behind: 0,
        });
        let frame = render_frame(&state, 100, 32, false);
        assert!(
            !row(&frame, CHANGES_HEADER_ROW).contains(label),
            "upstream already configured"
        );
        state.repo.head = Head::Detached(oid('a'));
        let frame = render_frame(&state, 100, 32, false);
        assert!(
            !row(&frame, CHANGES_HEADER_ROW).contains(label),
            "detached HEAD has no branch to set upstream on"
        );

        // Commit Graph and Commit Detail expose New branch here….
        let mut graph = GitWorkspaceState::with_view(
            repo_ctx(),
            ViewState::Graph {
                selected: Some(oid('a')),
                top: 0,
            },
        );
        graph.graph.apply_page(
            0,
            0,
            CommitPage {
                commits: vec![commit('a', &[], "A")],
                refs: vec![],
                head: Some(oid('a')),
                has_more: false,
                simplified: false,
            },
            false,
        );
        graph.resolve_graph_selection();
        let frame = render_frame(&graph, 100, 24, false);
        let actions = row(&frame, GRAPH_ACTIONS_ROW);
        let col = actions[..actions.find("New branch here…").unwrap()]
            .chars()
            .count();
        assert_eq!(
            graph_action_at(&graph, 100, GRAPH_ACTIONS_ROW, col),
            Some(GraphAction::NewBranch)
        );
        let mut no_selection = graph;
        no_selection.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        let frame = render_frame(&no_selection, 100, 24, false);
        let actions = row(&frame, GRAPH_ACTIONS_ROW);
        let col = actions[..actions.find("New branch here…").unwrap()]
            .chars()
            .count();
        assert_eq!(
            graph_action_at(&no_selection, 100, GRAPH_ACTIONS_ROW, col),
            None,
            "disabled without a selected commit"
        );

        let mut detail = GitWorkspaceState::with_view(
            repo_ctx(),
            ViewState::Commit {
                id: oid('c'),
                selected_file: None,
                scroll: 0,
            },
        );
        detail.commit.detail = Some(CommitDetail {
            commit: commit('c', &['b'], "Commit subject"),
            files: vec![],
        });
        let frame = render_frame(&detail, 100, 24, false);
        let actions = row(&frame, COMMIT_ACTIONS_ROW);
        let col = actions[..actions.find("New branch here…").unwrap()]
            .chars()
            .count();
        assert_eq!(
            commit_action_at(&detail, 100, COMMIT_ACTIONS_ROW, col),
            Some(CommitAction::NewBranch)
        );
    }
}

#[cfg(test)]
mod agent_ui_tests {
    use super::*;
    use crate::git_workspace::ChangesFilter;
    use crate::git_workspace::state::{
        AgentUiState, CommitAgentLink, SessionChangesState, WorktreeAgentLink,
    };
    use rex_explorer_core::git::commit::{CommitDetail, CommitPage, GitCommit};
    use rex_explorer_core::git::diff::{DiffPair, DiffSide};
    use rex_explorer_core::git::graph::{GraphCell, GraphRow};
    use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
    use rex_explorer_core::git::status::{ChangeKind, FileChange};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::str::FromStr;

    fn oid(ch: char) -> Oid {
        Oid::from_str(&ch.to_string().repeat(40)).unwrap()
    }

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        }
    }

    fn state() -> GitWorkspaceState {
        GitWorkspaceState::with_view(
            repo(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        )
    }

    fn link(agent: &str, live: bool) -> CommitAgentLink {
        CommitAgentLink {
            block_id: Some("block:01a2a309".to_string()),
            agent: agent.to_string(),
            session_id: "eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string(),
            live,
            status: Some("working".to_string()),
            worktree_path: PathBuf::from("/tmp/myrepo"),
        }
    }

    fn commit(ch: char, subject: &str) -> GitCommit {
        GitCommit {
            id: oid(ch),
            parents: Vec::new(),
            author_name: "Ada".to_string(),
            author_email: None,
            author_time: 1_704_067_200,
            subject: subject.to_string(),
            body: None,
        }
    }

    fn rows(frame: &str) -> Vec<String> {
        frame
            .strip_prefix(CLEAR)
            .unwrap_or(frame)
            .split("\r\n")
            .map(|line| line.trim_end_matches("\x1b[K").to_string())
            .collect()
    }

    fn graph_state(agent: &str, live: bool) -> GitWorkspaceState {
        let mut state = state();
        let id = oid('a');
        state.graph.apply_page(
            0,
            0,
            CommitPage {
                commits: vec![commit('a', "subject one")],
                refs: Vec::new(),
                head: Some(id.clone()),
                has_more: false,
                simplified: false,
            },
            false,
        );
        state.graph.rows = vec![GraphRow {
            cells: vec![GraphCell {
                glyph: '●',
                lane: 0,
                right: None,
            }],
            commit: Some(0),
        }];
        state.graph.max_cells = 1;
        state.view = ViewState::Graph {
            selected: Some(id.clone()),
            top: 0,
        };
        state.agent = AgentUiState {
            repo_root: Some(state.repo.root.clone()),
            generation: Some(0),
            loaded_at: None,
            commits: HashMap::from([(id, link(agent, live))]),
            worktrees: HashMap::new(),
        };
        state
    }

    fn graph_row_containing(state: &GitWorkspaceState, cols: usize, needle: &str) -> String {
        let frame = render_frame(state, cols, 24, false);
        rows(&frame)
            .into_iter()
            .find(|line| line.contains(needle))
            .unwrap()
    }

    fn badge_plain(link: &CommitAgentLink) -> String {
        agent_badge_painted(link, 100, Palette::new(ColorDepth::None)).0
    }

    /// RGB of the SGR sequence immediately preceding `text` in `row`.
    fn sgr_rgb_before(row: &str, text: &str) -> (u8, u8, u8) {
        let index = row.find(text).unwrap();
        let before = &row[..index];
        let start = before.rfind("\x1b[").unwrap() + 2;
        let code = &before[start..before[start..].find('m').unwrap() + start];
        let rgb = code.rsplit("38;2;").next().unwrap();
        let mut parts = rgb.split(';').map(|part| part.parse::<u8>().unwrap());
        (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        )
    }

    #[test]
    fn badge_paint_has_brand_glyph_and_marks_closed_sessions() {
        assert_eq!(badge_plain(&link("claude", true)), "✻ claude eb9ebac9");
        assert_eq!(
            badge_plain(&link("claude", false)),
            "✻ claude eb9ebac9 (closed)"
        );
        assert_eq!(badge_plain(&link("omp", true)), "π omp eb9ebac9");
        assert_eq!(badge_plain(&link("omp", false)), "π omp eb9ebac9 (closed)");
        assert_eq!(
            badge_plain(&CommitAgentLink {
                agent: "omp\n\x1b[31m".to_string(),
                live: true,
                ..link("omp", true)
            }),
            "omp[31m eb9ebac9"
        );
    }

    #[test]
    fn badge_paint_without_a_mark_is_name_only() {
        assert_eq!(badge_plain(&link("codex", true)), "codex eb9ebac9");
        assert_eq!(
            badge_plain(&link("codex", false)),
            "codex eb9ebac9 (closed)"
        );
    }

    fn link_with_session(agent: &str, live: bool, session_id: &str) -> CommitAgentLink {
        CommitAgentLink {
            session_id: session_id.to_string(),
            ..link(agent, live)
        }
    }

    #[test]
    fn session_label_uses_shape_and_keeps_short_ids() {
        assert_eq!(
            session_label("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c"),
            "eb9ebac9"
        );
        assert_eq!(
            session_label("2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d"),
            "01a2a7ba"
        );
        assert_eq!(session_label("short"), "short");
        assert_eq!(session_label(""), "?");
        assert_eq!(session_label("   "), "?");
        assert_eq!(session_label("/tmp/sessions/abcdef0123456789"), "abcdef01");
        assert_eq!(session_label("a_b_01a2a7ba-d17d"), "01a2a7ba");
    }

    #[test]
    fn session_label_distinguishes_two_omp_sessions_from_different_days() {
        let first = session_label("2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d");
        let second = session_label("2026-12-25T09-30-00-000Z_01a2a7bb-2222-7432-b49c-7a0f2fb5c85d");
        assert_eq!(first, "01a2a7ba");
        assert_eq!(second, "01a2a7bb");
        assert_ne!(first, second);
    }

    #[test]
    fn badge_paint_shows_session_label_and_skips_empty_ids() {
        let session = "eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c";
        assert_eq!(
            badge_plain(&link_with_session("claude", true, session)),
            "✻ claude eb9ebac9"
        );
        assert_eq!(
            badge_plain(&link_with_session("claude", false, session)),
            "✻ claude eb9ebac9 (closed)"
        );
        let empty = link_with_session("claude", true, "");
        assert_eq!(badge_plain(&empty), "✻ claude");
        assert!(!badge_plain(&empty).contains("  "));
        assert!(!badge_plain(&empty).ends_with(' '));
        assert_eq!(
            badge_plain(&link_with_session("claude", false, "   ")),
            "✻ claude (closed)"
        );
    }

    #[test]
    fn graph_row_shows_agent_session_label() {
        let state = graph_state("claude", true);
        let row = graph_row_containing(&state, 100, "subject one");
        assert!(row.contains("✻ claude eb9ebac9"), "{row:?}");
    }

    #[test]
    fn graph_narrow_row_drops_session_label_before_agent_name() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 24, 10, false);
        for line in rows(&frame) {
            assert!(
                crate::render::visible_len(&line) <= 24,
                "row exceeds 24 cells: {line:?}"
            );
        }
        let frame = render_frame(&state, 22, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("claude"))
            .unwrap();
        assert!(
            crate::render::visible_len(&row) <= 22,
            "row exceeds 22 cells: {row:?}"
        );
        assert!(row.contains("claude"), "agent name survives: {row:?}");
        assert!(!row.contains("eb9ebac9"), "session label dropped: {row:?}");
    }

    #[test]
    fn graph_badge_hit_test_covers_only_painted_text_after_session_dropped() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 22, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("claude"))
            .unwrap();
        assert!(!row.contains("eb9ebac9"), "session label dropped: {row:?}");
        let name_col = row[..row.find("claude").unwrap()].chars().count();
        assert_eq!(
            graph_agent_at(&state, 22, 24, GRAPH_LIST_START, name_col).map(|l| l.session_id),
            Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string()),
            "leftmost painted badge column {name_col} in {row:?}"
        );
        let end_col = name_col + "claude".chars().count();
        assert_eq!(
            graph_agent_at(&state, 22, 24, GRAPH_LIST_START, end_col),
            None,
            "column {end_col} is right of the painted badge in {row:?}"
        );
    }

    #[test]
    fn graph_shows_agent_badge_only_when_attributed_and_hit_tests_it() {
        let mut state = state();
        let id = oid('a');
        state.graph.apply_page(
            0,
            0,
            CommitPage {
                commits: vec![commit('a', "subject one")],
                refs: Vec::new(),
                head: Some(id.clone()),
                has_more: false,
                simplified: false,
            },
            false,
        );
        state.graph.rows = vec![GraphRow {
            cells: vec![GraphCell {
                glyph: '●',
                lane: 0,
                right: None,
            }],
            commit: Some(0),
        }];
        state.graph.max_cells = 1;
        state.view = ViewState::Graph {
            selected: Some(id.clone()),
            top: 0,
        };
        let plain = render_frame(&state, 100, 24, false);
        assert!(
            !plain.contains("claude (closed)"),
            "unattributed has no badge"
        );
        assert!(!plain.contains("claude"), "unattributed has no badge");
        assert_eq!(graph_agent_at(&state, 100, 24, GRAPH_LIST_START, 0), None);

        state.agent = AgentUiState {
            repo_root: Some(state.repo.root.clone()),
            generation: Some(0),
            loaded_at: None,
            commits: HashMap::from([(id.clone(), link("claude", true))]),
            worktrees: HashMap::new(),
        };
        let frame = render_frame(&state, 100, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("subject one"))
            .unwrap();
        assert!(row.contains("claude"), "{row:?}");
        assert!(!row.contains("(closed)"), "{row:?}");
        let col = row[..row.find("claude").unwrap()].chars().count();
        assert_eq!(
            graph_agent_at(&state, 100, 24, GRAPH_LIST_START, col).map(|l| l.session_id),
            Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string())
        );

        state.agent.commits.insert(id, link("claude", false));
        let frame = render_frame(&state, 100, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("subject one"))
            .unwrap();
        assert!(row.contains("claude eb9ebac9 (closed)"), "{row:?}");
    }

    #[test]
    fn graph_badge_shows_glyph_and_hit_tests_both_glyph_and_name() {
        let state = graph_state("claude", true);
        let row = graph_row_containing(&state, 100, "subject one");
        assert!(row.contains("✻ claude"), "{row:?}");
        let glyph_col = row[..row.find('✻').unwrap()].chars().count();
        let name_col = row[..row.find("claude").unwrap()].chars().count();
        for col in [glyph_col, name_col] {
            assert_eq!(
                graph_agent_at(&state, 100, 24, GRAPH_LIST_START, col).map(|l| l.session_id),
                Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string()),
                "badge hit test at column {col}"
            );
        }
    }

    #[test]
    fn graph_badge_uses_brand_rgb_only_when_color_is_enabled() {
        let state = graph_state("claude", true);
        let frame = render_frame_with_palette(&state, 100, 24, Palette::new(ColorDepth::TrueColor));
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("subject one"))
            .unwrap();
        let mark = WindowLogo::ClaudeCode.mark().unwrap();
        let (r, g, b) = mark.rgb;
        let expected = format!("38;2;{r};{g};{b}");
        assert!(row.contains(&expected), "brand SGR {expected} in {row:?}");
        assert!(row.contains('✻'), "glyph in {row:?}");
        assert!(row.contains("claude"), "name in {row:?}");

        let plain = graph_row_containing(&state, 100, "subject one");
        assert!(
            !plain.contains('\x1b'),
            "ColorDepth::None emits no SGR: {plain:?}"
        );
    }

    #[test]
    fn graph_badge_name_uses_text_contrast_on_light_theme() {
        use crate::appearance::{TEXT_CONTRAST, Theme, contrast_ratio};

        let state = graph_state("claude", true);
        let palette = Palette::new(ColorDepth::TrueColor).with_theme(Theme::LIGHT_WHITE);
        let frame = render_frame_with_palette(&state, 100, 24, palette);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("claude"))
            .unwrap();
        let glyph_rgb = sgr_rgb_before(&row, "✻");
        let name_rgb = sgr_rgb_before(&row, "claude");
        assert_ne!(
            name_rgb, glyph_rgb,
            "name uses text contrast, glyph uses icon contrast: {row:?}"
        );
        assert!(
            contrast_ratio(name_rgb, (255, 255, 255)) >= TEXT_CONTRAST,
            "name {name_rgb:?} must reach {TEXT_CONTRAST}:1 on white: {row:?}"
        );
    }

    #[test]
    fn graph_badge_fits_twenty_four_columns() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 24, 10, false);
        for line in rows(&frame) {
            assert!(
                crate::render::visible_len(&line) <= 24,
                "row exceeds 24 cells: {line:?}"
            );
        }
    }

    #[test]
    fn graph_narrow_badge_is_clickable_from_its_leftmost_column() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 24, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("claude"))
            .unwrap();
        let leftmost = row.find('✻').unwrap_or_else(|| row.find("claude").unwrap());
        let col = row[..leftmost].chars().count();
        assert_eq!(
            graph_agent_at(&state, 24, 24, GRAPH_LIST_START, col).map(|l| l.session_id),
            Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string()),
            "leftmost badge column {col} in {row:?}"
        );
    }

    #[test]
    fn graph_badge_span_survives_dropped_glyph_and_ignores_subject() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 14, 24, false);
        let row = rows(&frame)
            .into_iter()
            .find(|line| line.contains("claude"))
            .unwrap();
        assert!(!row.contains('✻'), "glyph dropped at 14 cols: {row:?}");
        let name_col = row[..row.find("claude").unwrap()].chars().count();
        assert_eq!(
            graph_agent_at(&state, 14, 24, GRAPH_LIST_START, name_col).map(|l| l.session_id),
            Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string()),
            "badge span starts at column {name_col} in {row:?}"
        );
        let subject_col = row[..row.find('…').unwrap()].chars().count();
        assert_eq!(
            graph_agent_at(&state, 14, 24, GRAPH_LIST_START, subject_col),
            None,
            "subject column {subject_col} is outside the badge span in {row:?}"
        );
    }

    #[test]
    fn graph_badge_fits_sixty_columns_with_name_visible() {
        let state = graph_state("claude", true);
        let frame = render_frame(&state, 60, 24, false);
        let lines = rows(&frame);
        for line in &lines {
            assert!(
                crate::render::visible_len(line) <= 60,
                "row exceeds 60 cells: {line:?}"
            );
        }
        let row = lines
            .iter()
            .find(|line| line.contains("subject one"))
            .unwrap();
        assert!(row.contains("claude"), "agent name survives: {row:?}");
    }

    #[test]
    fn commit_detail_shows_agent_line_with_session_and_live_state() {
        let mut state = state();
        let id = oid('c');
        state.view = ViewState::Commit {
            id: id.clone(),
            selected_file: None,
            scroll: 0,
        };
        state.commit.detail = Some(CommitDetail {
            commit: commit('c', "Commit subject"),
            files: Vec::new(),
        });
        let plain = render_frame(&state, 100, 24, false);
        assert!(
            !plain.contains("Agent  "),
            "unattributed renders no agent line"
        );
        assert_eq!(commit_agent_at(&state, COMMIT_AGENT_ROW), None);

        state.agent = AgentUiState {
            repo_root: Some(state.repo.root.clone()),
            generation: Some(0),
            loaded_at: None,
            commits: HashMap::from([(id.clone(), link("claude", true))]),
            worktrees: HashMap::new(),
        };
        let frame = render_frame(&state, 100, 24, false);
        let row = rows(&frame)[COMMIT_AGENT_ROW].clone();
        assert!(row.contains("Agent  ✻ claude"), "{row:?}");
        assert!(row.contains("eb9ebac9"), "short session: {row:?}");
        assert!(row.contains("live"), "state word: {row:?}");
        let meta = rows(&frame)[COMMIT_META_ROW].clone();
        assert!(meta.contains('✻'), "{meta:?}");
        assert!(meta.contains("claude"), "{meta:?}");
        let frame = render_frame_with_palette(&state, 100, 24, Palette::new(ColorDepth::TrueColor));
        let meta = rows(&frame)[COMMIT_META_ROW].clone();
        let (r, g, b) = WindowLogo::ClaudeCode.mark().unwrap().rgb;
        assert!(
            meta.contains(&format!("38;2;{r};{g};{b}")),
            "meta badge uses brand colour: {meta:?}"
        );
        assert_eq!(
            commit_agent_at(&state, COMMIT_AGENT_ROW).map(|l| l.session_id),
            Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string())
        );

        state.agent.commits.insert(id, link("claude", false));
        let frame = render_frame(&state, 100, 24, false);
        let row = rows(&frame)[COMMIT_AGENT_ROW].clone();
        assert!(row.contains("closed"), "{row:?}");
        let meta = rows(&frame)[COMMIT_META_ROW].clone();
        assert!(meta.contains("claude"), "{meta:?}");
        assert!(meta.contains("(closed)"), "{meta:?}");
    }

    #[test]
    fn worktrees_row_shows_agent_status_and_opens_agent_session() {
        let mut state = state();
        let path = PathBuf::from("/tmp/myrepo");
        let row = WorktreeRow {
            path: path.clone(),
            name: "myrepo".to_string(),
            parent: Some("tmp".to_string()),
            head: Some("a".repeat(40)),
            branch: Some("main".to_string()),
            detached: false,
            bare: false,
            locked: None,
            prunable: None,
            is_main: true,
            is_current: true,
            dirty_count: 0,
            ahead: Some(0),
            behind: Some(0),
            missing: false,
            summary_error: false,
            head_time: 10,
        };
        state.worktrees.rows = vec![row];
        state.view = ViewState::Worktrees {
            selected: Some(path.clone()),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 16, false);
        assert!(!frame.contains("Open agent session…"));
        assert!(!frame.contains("claude · working"));

        state.agent.worktrees.insert(
            path,
            WorktreeAgentLink {
                block_id: "block:01a2".to_string(),
                agent: "claude".to_string(),
                session_id: Some("session-01a2".to_string()),
                status: Some("working".to_string()),
                worktree_path: PathBuf::from("/tmp/myrepo"),
            },
        );
        let frame = render_frame(&state, 100, 16, false);
        let lines = rows(&frame);
        let actions = &lines[WORKTREES_ACTIONS_ROW];
        assert!(actions.contains("Open agent session…"), "{actions:?}");
        let col = actions[..actions.find("Open agent session…").unwrap()]
            .chars()
            .count();
        assert_eq!(
            worktrees_action_at(&state, 100, WORKTREES_ACTIONS_ROW, col),
            Some(WorktreesAction::OpenAgentSession)
        );
        let row_line = lines
            .iter()
            .find(|line| line.contains("/tmp/myrepo"))
            .unwrap();
        assert!(row_line.contains("claude · working"), "{row_line:?}");
        assert!(row_line.find("claude").unwrap() < row_line.find("/tmp/myrepo").unwrap());
    }

    #[test]
    fn session_changes_renders_header_base_and_no_tracked_state() {
        let mut state = state();
        let base = oid('b');
        let change = FileChange {
            path: RepoPath::new("src/lib.rs").unwrap(),
            old_path: None,
            kind: ChangeKind::Modified,
            additions: Some(2),
            deletions: Some(1),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        };
        state.session = SessionChangesState {
            session_id: Some("eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string()),
            agent: Some("claude".to_string()),
            live: true,
            worktree_path: Some(PathBuf::from("/tmp/myrepo")),
            base: Some(base.clone()),
            from_first_commit: false,
            no_tracked: false,
            files: Some(vec![change.clone()]),
            pair: Some(DiffPair {
                old: DiffSide::Rev(base),
                new: DiffSide::WorkTree,
            }),
            loading: false,
            error: None,
            generation: Some(0),
            preview: crate::git_workspace::state::DiffPreview::default(),
        };
        state.view = ViewState::SessionChanges {
            session_id: "eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string(),
            agent: "claude".to_string(),
            live: true,
            base_oid: Some(oid('b')),
            worktree_path: PathBuf::from("/tmp/myrepo"),
            selected: Some(change.path.clone()),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 24, false);
        let lines = rows(&frame);
        assert!(
            lines[1].contains("Session Changes"),
            "title: {:?}",
            lines[1]
        );
        let header = &lines[SESSION_HEADER_ROW];
        assert!(
            header.contains("Session Changes · claude · eb9ebac9"),
            "{header:?}"
        );
        assert!(header.contains("bbbbbbb..HEAD"), "{header:?}");
        assert!(lines.iter().any(|line| line.contains("src/lib.rs")));
        let actions = &lines[SESSION_ACTIONS_ROW];
        assert!(actions.contains("Open diff"), "{actions:?}");
        assert!(actions.contains("Back"), "{actions:?}");
        assert_eq!(
            session_row_at(&state, 24, SESSION_LIST_START),
            Some(change.path.clone())
        );
        assert!(!actions.contains("Stage"), "{actions:?}");

        // No attributed commit yet: the header drops the range and the body
        // says there are no tracked commits.
        state.session.no_tracked = true;
        state.session.files = Some(Vec::new());
        state.session.pair = None;
        state.session.base = None;
        state.view = ViewState::SessionChanges {
            session_id: "eb9ebac9-8eda-4e3d-9b12-7c4e5f6a7b8c".to_string(),
            agent: "claude".to_string(),
            live: false,
            base_oid: None,
            worktree_path: PathBuf::from("/tmp/myrepo"),
            selected: None,
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 24, false);
        let plain = rows(&frame).join("\n");
        assert!(
            plain.contains("no tracked commits for this session"),
            "{plain}"
        );
        assert!(!plain.contains("..HEAD"), "{plain}");
    }

    #[test]
    fn first_commit_header_says_from_the_first_commit() {
        let mut state = state();
        let empty = oid('e');
        let change = FileChange {
            path: RepoPath::new("f.txt").unwrap(),
            old_path: None,
            kind: ChangeKind::Added,
            additions: Some(1),
            deletions: Some(0),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        };
        state.session = SessionChangesState {
            session_id: Some("session-root".to_string()),
            agent: Some("claude".to_string()),
            live: true,
            worktree_path: Some(PathBuf::from("/tmp/myrepo")),
            base: Some(empty.clone()),
            from_first_commit: true,
            no_tracked: false,
            files: Some(vec![change.clone()]),
            pair: Some(DiffPair {
                old: DiffSide::Rev(empty.clone()),
                new: DiffSide::WorkTree,
            }),
            loading: false,
            error: None,
            generation: Some(0),
            preview: crate::git_workspace::state::DiffPreview::default(),
        };
        state.view = ViewState::SessionChanges {
            session_id: "session-root".to_string(),
            agent: "claude".to_string(),
            live: true,
            base_oid: Some(empty),
            worktree_path: PathBuf::from("/tmp/myrepo"),
            selected: Some(change.path.clone()),
            scroll: 0,
        };
        let frame = render_frame(&state, 100, 24, false);
        let header = &rows(&frame)[SESSION_HEADER_ROW];
        assert!(header.contains("from the first commit"), "{header:?}");
        assert!(!header.contains("..HEAD"), "{header:?}");
        assert!(rows(&frame).iter().any(|line| line.contains("f.txt")));
    }
}

#[cfg(test)]
mod reflog_render_tests {
    use super::*;
    use crate::git_workspace::state::{ReflogState, ViewState};
    use rex_explorer_core::git::reflog::{ReflogAction as ChipAction, ReflogEntry};
    use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
    use std::path::PathBuf;

    fn entry(selector: &str, sha: char, action: ChipAction, exists: bool) -> ReflogEntry {
        ReflogEntry {
            sha: Oid::new(&sha.to_string().repeat(40)).unwrap(),
            selector: selector.to_string(),
            action,
            message: format!("{action:?}: moving to HEAD~1").to_lowercase(),
            subject: "lost work".to_string(),
            committed_at: 1_704_067_200,
            reflog_at: 1_704_067_200,
            reflog_tz: "+0000".to_string(),
            exists,
            present: exists,
        }
    }

    fn reflog_state(selected: Option<usize>) -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Reflog {
                ref_name: "HEAD".to_string(),
                selected,
                scroll: 0,
            },
        );
        state.reflog = ReflogState {
            ref_name: Some("HEAD".to_string()),
            entries: vec![
                entry("HEAD@{0}", 'a', ChipAction::Reset, true),
                entry("HEAD@{1}", 'b', ChipAction::Commit, false),
            ],
            has_more: false,
            loading: false,
            loading_more: false,
            error: None,
            reason: None,
            note: None,
            retry_load_more: false,
            pending_selection: None,
            generation: Some(0),
            newest: None,
            answered_pages: Default::default(),
        };
        state
    }

    fn rows(frame: &str) -> Vec<&str> {
        frame
            .strip_prefix(CLEAR)
            .unwrap_or(frame)
            .split("\r\n")
            .collect()
    }

    fn col_in(row: &str, needle: &str) -> usize {
        row[..row.find(needle).unwrap()].chars().count()
    }

    #[test]
    fn reflog_renders_selector_chip_sha_message_age_and_gone_rows() {
        let state = reflog_state(Some(0));
        let frame = render_frame(&state, 120, 24, false);
        let lines = rows(&frame);
        let header = lines[REFLOG_HEADER_ROW];
        assert!(header.contains("HEAD ▾"), "{header:?}");
        let actions = lines[REFLOG_ACTIONS_ROW];
        for label in [
            "Open commit",
            "Create branch here…",
            "Checkout",
            "Reset current branch to here…",
            "Copy SHA",
        ] {
            assert!(actions.contains(label), "{actions:?}");
        }
        let live = lines[REFLOG_LIST_START];
        assert!(live.contains("HEAD@{0}"), "{live:?}");
        assert!(live.contains("reset"), "{live:?}");
        assert!(live.contains("aaaaaaa"), "{live:?}");
        assert!(live.contains("reset: moving to head~1"), "{live:?}");
        let age = rel_time(chrono::Utc::now().timestamp(), 1_704_067_200);
        assert!(live.contains(&age), "{live:?} missing age {age:?}");
        let gone = lines[REFLOG_LIST_START + 1];
        assert!(gone.contains("HEAD@{1}"), "{gone:?}");
        assert!(gone.contains("commit"), "{gone:?}");
        assert!(gone.contains("bbbbbbb"), "{gone:?}");
        assert!(gone.contains("gone"), "{gone:?}");
    }

    #[test]
    fn reflog_hit_tests_header_actions_rows_and_gone_availability() {
        let mut state = reflog_state(Some(0));
        let lines = {
            let frame = render_frame(&state, 120, 24, false);
            rows(&frame)
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let cols = 120usize;
        let header = &lines[REFLOG_HEADER_ROW];
        assert!(reflog_ref_link_at(
            &state,
            cols,
            REFLOG_HEADER_ROW,
            col_in(header, "HEAD")
        ));
        assert!(!reflog_ref_link_at(
            &state,
            cols,
            REFLOG_ACTIONS_ROW,
            col_in(header, "HEAD")
        ));
        let actions = &lines[REFLOG_ACTIONS_ROW];
        assert_eq!(
            reflog_action_at(
                &state,
                cols,
                REFLOG_ACTIONS_ROW,
                col_in(actions, "Open commit")
            ),
            Some(ReflogAction::OpenCommit)
        );
        assert_eq!(
            reflog_action_at(
                &state,
                cols,
                REFLOG_ACTIONS_ROW,
                col_in(actions, "Copy SHA")
            ),
            Some(ReflogAction::CopySha)
        );
        assert_eq!(reflog_action_at(&state, cols, REFLOG_LIST_START, 0), None);

        assert_eq!(reflog_row_at(&state, 24, REFLOG_LIST_START), Some(0));
        assert_eq!(reflog_row_at(&state, 24, REFLOG_LIST_START + 1), Some(1));
        assert_eq!(reflog_row_at(&state, 24, REFLOG_LIST_START + 2), None);

        // A gone object disables every row action except Copy SHA.
        if let ViewState::Reflog { selected, .. } = &mut state.view {
            *selected = Some(1);
        }
        let list = reflog_action_list(&state);
        for (action, _, enabled) in &list {
            match action {
                ReflogAction::CopySha => assert!(*enabled),
                _ => assert!(!*enabled, "{action:?} must be disabled for a gone object"),
            }
        }
        assert_eq!(
            reflog_action_at(
                &state,
                cols,
                REFLOG_ACTIONS_ROW,
                col_in(actions, "Open commit")
            ),
            None
        );
        assert_eq!(
            reflog_action_at(
                &state,
                cols,
                REFLOG_ACTIONS_ROW,
                col_in(actions, "Copy SHA")
            ),
            Some(ReflogAction::CopySha)
        );

        // Scrolling maps visible rows to entry indexes.
        if let ViewState::Reflog { scroll, .. } = &mut state.view {
            *scroll = 1;
        }
        assert_eq!(reflog_row_at(&state, 24, REFLOG_LIST_START), Some(1));
        assert_eq!(reflog_row_at(&state, 24, REFLOG_LIST_START + 1), None);
    }

    #[test]
    fn reflog_non_commit_present_rows_are_dim_copy_only_and_labelled() {
        let mut state = reflog_state(Some(1));
        state.reflog.entries[1].present = true;
        let frame = render_frame(&state, 120, 24, false);
        let lines = rows(&frame);
        let row = lines[REFLOG_LIST_START + 1];
        assert!(row.contains("not a commit"), "{row:?}");
        assert!(!row.contains("gone"), "{row:?}");
        let list = reflog_action_list(&state);
        for (action, _, enabled) in &list {
            match action {
                ReflogAction::CopySha => assert!(*enabled),
                _ => assert!(!*enabled, "{action:?} must be disabled for a non-commit"),
            }
        }
    }

    #[test]
    fn reflog_load_more_error_renders_footer_with_retry() {
        let mut state = reflog_state(Some(0));
        state.reflog.error = Some("git failed".to_string());
        state.reflog.has_more = true;
        let cols = 120usize;
        let row_count = 24usize;
        let frame = render_frame(&state, cols, row_count, false);
        let lines = rows(&frame);
        let height = reflog_list_height(row_count);
        let footer_row = REFLOG_LIST_START + height - 1;
        let footer = lines[footer_row];
        assert!(footer.contains("error: git failed"), "{footer:?}");
        assert!(footer.contains("Retry"), "{footer:?}");
        let retry_col = col_in(footer, "Retry");
        assert!(reflog_retry_at(
            &state, cols, row_count, footer_row, retry_col
        ));
        assert!(!reflog_retry_at(
            &state,
            cols,
            row_count,
            footer_row,
            retry_col + "Retry".len()
        ));
        let first = lines[REFLOG_LIST_START];
        assert!(first.contains("HEAD@{0}"), "{first:?}");
        let second = lines[REFLOG_LIST_START + 1];
        assert!(second.contains("HEAD@{1}"), "{second:?}");

        state.retry_reflog_load_more();
        assert_eq!(state.reflog.error, None);
        assert!(state.reflog.retry_load_more);
        let frame = render_frame(&state, cols, row_count, false);
        assert!(!frame.contains("Retry"), "{frame}");
    }

    #[test]
    fn reflog_empty_reason_and_loading_states_render() {
        let mut state = reflog_state(None);
        state.reflog.entries.clear();
        state.reflog.loading = false;
        state.reflog.reason = Some("no reflog for HEAD".to_string());
        let frame = render_frame(&state, 100, 24, false);
        assert!(frame.contains("no reflog for HEAD"), "{frame}");

        state.reflog.reason = None;
        state.reflog.loading = true;
        let frame = render_frame(&state, 100, 24, false);
        assert!(frame.contains("Loading reflog…"), "{frame}");
    }
    #[test]
    fn graph_toolbar_exposes_the_reflog_link() {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        };
        let state = GitWorkspaceState::with_view(
            repo,
            ViewState::Graph {
                selected: None,
                top: 0,
            },
        );
        let frame = render_frame(&state, 140, 24, false);
        let actions = rows(&frame)[GRAPH_ACTIONS_ROW];
        assert!(actions.contains("Reflog"), "{actions:?}");
        assert_eq!(
            graph_action_at(&state, 140, GRAPH_ACTIONS_ROW, col_in(actions, "Reflog")),
            Some(GraphAction::Reflog)
        );
    }

    #[test]
    fn graph_toolbar_keeps_sync_links_visible_and_drops_reflog_first() {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        };
        let state = GitWorkspaceState::with_view(
            repo,
            ViewState::Graph {
                selected: None,
                top: 0,
            },
        );
        for content_cols in 87..=95 {
            let cols = content_cols + 4;
            let frame = render_frame(&state, cols, 24, false);
            let actions = rows(&frame)[GRAPH_ACTIONS_ROW];
            for label in ["Fetch", "Pull", "Push", "Fetch all"] {
                assert!(
                    actions.contains(label),
                    "content {content_cols}: missing {label:?} in {actions:?}"
                );
            }
            assert!(
                !actions.contains("Reflog"),
                "content {content_cols}: Reflog should drop first in {actions:?}"
            );
            let push_col = col_in(actions, "Push");
            assert_eq!(
                graph_sync_action_at(&state, cols, GRAPH_ACTIONS_ROW, push_col),
                Some(SyncAction::Push)
            );
            let fetch_all_col = col_in(actions, "Fetch all");
            assert_eq!(
                graph_sync_action_at(&state, cols, GRAPH_ACTIONS_ROW, fetch_all_col),
                Some(SyncAction::FetchAll)
            );
        }
        let cols = 96 + 4;
        let frame = render_frame(&state, cols, 24, false);
        let actions = rows(&frame)[GRAPH_ACTIONS_ROW];
        assert!(actions.contains("Reflog"), "{actions:?}");
        assert_eq!(
            graph_action_at(&state, cols, GRAPH_ACTIONS_ROW, col_in(actions, "Reflog")),
            Some(GraphAction::Reflog)
        );
    }
}
