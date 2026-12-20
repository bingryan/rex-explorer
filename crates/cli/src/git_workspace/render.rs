//! Pure frame renderer for the Git workspace pane.
//!
//! Rules (design §10.4): default fg/bg, ANSI 16 colors only, bold for the view
//! title, dim for metadata/hints, two-column side padding, one blank row
//! between regions, every row ends with `ESC[K`. Dynamic text passes through
//! [`sanitize_terminal_line`] before any styling is added.

use rex_explorer_core::git::repo::RepoPath;

use crate::render::sanitize_terminal_line;

use super::state::{ChangeRow, ChangesDisplayRow, ChangesSide, GitWorkspaceState, Side, ViewState};

pub const ICON: char = '\u{e702}';
const LEFT_PAD: &str = "  ";
const RIGHT_PAD: &str = "  ";
pub const TITLE_CONTROLS: &str = "—   ⤢   ✕";
const FOOTER_HINT: &str = "b back · r refresh · q close";
const CHANGES_FOOTER_HINT: &str =
    "s stage · u unstage · d discard · c commit · Enter diff · r refresh · q close";
const FILE_DIFF_FOOTER_HINT: &str =
    "s stage · u unstage · d discard · b back · r refresh · q close";
/// Fixed rows of the Changes view (0-based terminal rows).
pub const CHANGES_HEADER_ROW: usize = 3;
pub const CHANGES_ACTIONS_ROW: usize = 4;
pub const CHANGES_ERROR_ROW: usize = 5;
pub const CHANGES_LIST_START: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesAction {
    Stage,
    Unstage,
    Discard,
    Commit,
    OpenDiff,
    Back,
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

fn bold(color: bool, text: &str) -> String {
    if color {
        format!("\x1b[1m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn dim(color: bool, text: &str) -> String {
    if color {
        format!("\x1b[2m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn cyan(color: bool, text: &str) -> String {
    if color {
        format!("\x1b[36m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn red(color: bool, text: &str) -> String {
    if color {
        format!("\x1b[31m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn green(color: bool, text: &str) -> String {
    if color {
        format!("\x1b[32m{text}\x1b[0m")
    } else {
        text.to_string()
    }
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

fn title_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    let controls_len = chars_len(TITLE_CONTROLS);
    if width <= controls_len + 1 {
        return truncate_plain(TITLE_CONTROLS, width);
    }
    let max_left = width - controls_len - 1;

    let title = state.view.title();
    let repo = sanitize_terminal_line(&state.repo_name());
    let branch = sanitize_terminal_line(&state.branch_label());

    // Icon + two spaces + title are mandatory; repo and branch follow only
    // when the width tier allows them and they fit.
    let mut left_styled = String::new();
    let mut left_len = 0usize;
    let icon = ICON.to_string();
    left_styled.push_str(&cyan(color, &icon));
    left_len += 1;
    left_styled.push_str("  ");
    left_len += 2;
    let title_budget = max_left.saturating_sub(left_len);
    let title_text = truncate_plain(title, title_budget);
    left_styled.push_str(&bold(color, &title_text));
    left_len += chars_len(&title_text);

    let mut add_optional = |text: &str, styled_dim: bool| {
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
        if styled_dim {
            left_styled.push_str(&dim(color, &fitted));
        } else {
            left_styled.push_str(&fitted);
        }
        left_len += chars_len(&fitted);
    };
    if shows_metadata_column(cols) {
        add_optional(&repo, true);
    }
    if shows_refs(cols) {
        add_optional(&branch, false);
    }

    let pad = width.saturating_sub(left_len + controls_len);
    format!("{left_styled}{}{TITLE_CONTROLS}", " ".repeat(pad))
}

fn context_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    let root = sanitize_terminal_line(&state.repo.root.display().to_string());
    let branch = sanitize_terminal_line(&state.branch_label());
    let plain = truncate_plain(&format!("repo: {root}   branch: {branch}"), width);
    dim(color, &plain)
}

fn placeholder_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    let target = sanitize_terminal_line(&state.view.placeholder_target());
    let title = state.view.title();
    let plain = truncate_plain(&format!("{title} — {target} (placeholder)"), width);
    dim(color, &plain)
}

fn footer_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    if let Some(notice) = &state.notice {
        let text = sanitize_terminal_line(notice);
        return red(color, &truncate_plain(&text, width));
    }
    if let Some(active) = state.op.active_notice() {
        return cyan(color, &truncate_plain(active, width));
    }
    if let Some(result) = &state.op.last_result {
        let text = sanitize_terminal_line(&result.message);
        let text = truncate_plain(&text, width);
        return if result.ok {
            green(color, &text)
        } else {
            red(color, &text)
        };
    }
    let hint = match state.view {
        ViewState::Changes { .. } => CHANGES_FOOTER_HINT,
        ViewState::FileDiff { .. } => FILE_DIFF_FOOTER_HINT,
        _ => FOOTER_HINT,
    };
    dim(color, &truncate_plain(hint, width))
}

fn plural_files(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn changes_header_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    let branch = sanitize_terminal_line(&state.branch_label());
    let (count, additions, deletions) = state.changes_summary();
    let plain = format!(
        "{branch}  {} · +{additions} −{deletions}",
        plural_files(count)
    );
    bold(color, &truncate_plain(&plain, width))
}

/// Whether a Changes action is enabled for the current selection/state.
pub fn changes_action_enabled(state: &GitWorkspaceState, action: ChangesAction) -> bool {
    let selected = state.selected_change();
    match action {
        ChangesAction::Stage => selected
            .as_ref()
            .is_some_and(|row| row.side != ChangesSide::Staged),
        ChangesAction::Unstage => selected
            .as_ref()
            .is_some_and(|row| row.side == ChangesSide::Staged),
        ChangesAction::Discard => selected
            .as_ref()
            .is_some_and(|row| row.side == ChangesSide::Unstaged),
        ChangesAction::Commit => state
            .changes
            .status
            .as_ref()
            .is_some_and(|status| !status.staged.is_empty()),
        ChangesAction::OpenDiff => selected.is_some(),
        ChangesAction::Back => matches!(state.view, ViewState::FileDiff { .. }),
    }
}

fn changes_action_list(state: &GitWorkspaceState) -> Vec<(ChangesAction, &'static str, bool)> {
    let selected = state.selected_change();
    let mut list = vec![
        (
            ChangesAction::Stage,
            "Stage",
            changes_action_enabled(state, ChangesAction::Stage),
        ),
        (
            ChangesAction::Unstage,
            "Unstage",
            changes_action_enabled(state, ChangesAction::Unstage),
        ),
    ];
    // Discard is only meaningful on the unstaged side; hidden elsewhere.
    if selected
        .as_ref()
        .is_some_and(|row| row.side == ChangesSide::Unstaged)
    {
        list.push((
            ChangesAction::Discard,
            "Discard…",
            changes_action_enabled(state, ChangesAction::Discard),
        ));
    }
    list.push((
        ChangesAction::Commit,
        "Commit…",
        changes_action_enabled(state, ChangesAction::Commit),
    ));
    list.push((
        ChangesAction::OpenDiff,
        "Open diff",
        changes_action_enabled(state, ChangesAction::OpenDiff),
    ));
    list
}

fn changes_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    color: bool,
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
                content.push_str(&cyan(color, label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&dim(color, label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&dim(color, " · "));
            col += 3;
        }
    }
    (content, spans)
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
    let (_, spans) = changes_actions_layout(state, cols, false);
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

fn changes_row_content(
    row: &ChangesDisplayRow,
    selected: Option<&ChangeRow>,
    color: bool,
) -> String {
    match row {
        ChangesDisplayRow::Group { side, count } => {
            dim(color, &format!("{} {count}", side.label()))
        }
        ChangesDisplayRow::File(file) => {
            let mut text = format!("{}  {}", file.kind.letter(), file.display_path());
            let stats = file.stats_label();
            if !stats.is_empty() {
                text.push_str("  ");
                text.push_str(&stats);
            }
            let text = sanitize_terminal_line(&text);
            if selected == Some(file) {
                bold(color, &text)
            } else {
                text
            }
        }
    }
}

fn changes_preview_heading(
    state: &GitWorkspaceState,
    selected: Option<&ChangeRow>,
    color: bool,
) -> String {
    let Some(selected) = selected else {
        return String::new();
    };
    let mut text = format!("Diff · {}", selected.display_path());
    if let Some(diff) = &state.changes.preview.file {
        text.push_str(&format!(" · +{} −{}", diff.additions, diff.deletions));
    }
    dim(color, &sanitize_terminal_line(&text))
}

fn changes_preview_rows(
    state: &GitWorkspaceState,
    width: usize,
    max_rows: usize,
    color: bool,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if state.selected_change().is_none() {
        return vec![dim(
            color,
            &truncate_plain("Select a file to preview its diff", width),
        )];
    }
    let preview = &state.changes.preview;
    if preview.loading {
        return vec![dim(color, &truncate_plain("Loading diff…", width))];
    }
    if let Some(error) = &preview.error {
        let text = sanitize_terminal_line(error);
        return vec![red(color, &truncate_plain(&text, width))];
    }
    match &preview.file {
        Some(diff) => {
            crate::viewer::paint_diff_rows(&diff.header_path(), &diff.lines, 0, max_rows, color)
                .into_iter()
                .map(|line| crate::viewer::clip_line(&line, width))
                .collect()
        }
        None => vec![dim(color, &truncate_plain("No diff to show", width))],
    }
}

fn changes_body(state: &GitWorkspaceState, cols: usize, rows: usize, color: bool) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    // Row 3: header.
    out.push(changes_header_content(state, cols, color));
    // Row 4: action links.
    let (actions, _) = changes_actions_layout(state, cols, color);
    out.push(actions);
    // Row 5: red error notice (last good data stays rendered below).
    let error_row = state
        .changes
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            red(color, &truncate_plain(&format!("error: {text}"), width))
        })
        .unwrap_or_default();
    out.push(error_row);

    let list_height = changes_list_height(rows);
    let display = state.changes_display_rows();
    if state.changes.status.is_none() {
        let message = if state.changes.loading {
            dim(color, &truncate_plain("Loading changes…", width))
        } else if state.changes.error.is_some() {
            String::new()
        } else {
            dim(color, &truncate_plain("Loading changes…", width))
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
            out.push(dim(color, &truncate_plain("Working tree clean", width)));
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
            .map(|row| changes_row_content(row, selected.as_ref(), color))
            .unwrap_or_default();
        out.push(content);
    }
    // Blank row + preview heading.
    if out.len() < target {
        out.push(String::new());
    }
    if out.len() < target {
        out.push(changes_preview_heading(state, selected.as_ref(), color));
    }
    let max_preview = target.saturating_sub(out.len());
    if max_preview > 0 {
        let lines = changes_preview_rows(state, width, max_preview, color);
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

fn file_diff_action_list(state: &GitWorkspaceState) -> Vec<(ChangesAction, &'static str, bool)> {
    let target = state.file_diff_target();
    let mut list = Vec::new();
    if let Some((side, _)) = &target {
        list.push((ChangesAction::Stage, "Stage", *side != ChangesSide::Staged));
        list.push((
            ChangesAction::Unstage,
            "Unstage",
            *side == ChangesSide::Staged,
        ));
        if *side == ChangesSide::Unstaged {
            list.push((ChangesAction::Discard, "Discard…", true));
        }
    }
    list.push((ChangesAction::Back, "Back", true));
    list
}

fn file_diff_actions_layout(
    state: &GitWorkspaceState,
    cols: usize,
    color: bool,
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
            if *action == ChangesAction::Stage || *action == ChangesAction::Back {
                content.push_str(&cyan(color, label));
            } else {
                content.push_str(label);
            }
        } else {
            content.push_str(&dim(color, label));
        }
        col += len;
        if index + 1 < total {
            content.push_str(&dim(color, " · "));
            col += 3;
        }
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
    let (_, spans) = file_diff_actions_layout(state, cols, false);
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

fn file_diff_header_content(state: &GitWorkspaceState, cols: usize, color: bool) -> String {
    let width = content_width(cols);
    let path = match &state.file_diff.file {
        Some(file) => file.header_path(),
        None => match &state.view {
            ViewState::FileDiff { path, .. } => path.display_lossy(),
            _ => String::new(),
        },
    };
    let path = sanitize_terminal_line(&path);
    let mut plain = path;
    if let Some(file) = &state.file_diff.file {
        plain.push_str(&format!("  +{} −{}", file.additions, file.deletions));
    }
    bold(color, &truncate_plain(&plain, width))
}

fn file_diff_body(state: &GitWorkspaceState, cols: usize, rows: usize, color: bool) -> Vec<String> {
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let target = body_rows.saturating_sub(CHANGES_HEADER_ROW);
    if target == 0 {
        return Vec::new();
    }
    let width = content_width(cols);
    let mut out: Vec<String> = Vec::with_capacity(target);
    out.push(file_diff_header_content(state, cols, color));
    let (actions, _) = file_diff_actions_layout(state, cols, color);
    out.push(actions);
    let error_row = state
        .file_diff
        .error
        .as_ref()
        .map(|error| {
            let text = sanitize_terminal_line(error);
            red(color, &truncate_plain(&format!("error: {text}"), width))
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
            out.push(dim(color, &truncate_plain("Loading diff…", width)));
        } else if let Some(error) = &state.file_diff.error
            && state.file_diff.file.is_none()
        {
            let text = sanitize_terminal_line(error);
            out.push(red(color, &truncate_plain(&text, width)));
        } else if let Some(file) = &state.file_diff.file {
            let painted = crate::viewer::paint_diff_rows(
                &file.header_path(),
                &file.lines,
                scroll,
                max_lines,
                color,
            );
            for line in painted {
                out.push(crate::viewer::clip_line(&line, width));
            }
        } else {
            out.push(dim(color, &truncate_plain("No diff to show", width)));
        }
    }
    while out.len() < target {
        out.push(String::new());
    }
    out.truncate(target);
    out
}

/// Render one full frame at `cols` x `rows`. The frame starts with a clear +
/// home, separates rows with `\r\n`, and every row ends with `ESC[K`.
pub fn render_frame(state: &GitWorkspaceState, cols: usize, rows: usize, color: bool) -> String {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let body_rows = if rows >= 2 { rows - 1 } else { rows };
    let mut body: Vec<String> = Vec::with_capacity(rows);
    if body_rows >= 2 {
        // Top padding row; together with the title row below it, this is the
        // drag handle for the floating layer.
        body.push(finish_row("", cols));
    }
    body.push(finish_row(&title_content(state, cols, color), cols));
    if body.len() < body_rows {
        body.push(finish_row("", cols));
    }
    if matches!(state.view, ViewState::Changes { .. }) {
        for content in changes_body(state, cols, rows, color) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else if matches!(state.view, ViewState::FileDiff { .. }) {
        for content in file_diff_body(state, cols, rows, color) {
            if body.len() >= body_rows {
                break;
            }
            body.push(finish_row(&content, cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    } else {
        if body.len() < body_rows {
            body.push(finish_row(&context_content(state, cols, color), cols));
        }
        if body.len() < body_rows {
            body.push(finish_row(&placeholder_content(state, cols, color), cols));
        }
        while body.len() < body_rows {
            body.push(finish_row("", cols));
        }
    }
    if rows >= 2 {
        body.push(finish_row(&footer_content(state, cols, color), cols));
    }
    body.truncate(rows);
    format!("{CLEAR}{}", body.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine, FileDiff};
    use crate::git_workspace::state::{
        ChangesFilter, ChangesSide, ChangesState, DiffPreview, GitWorkspaceState, Side, ViewState,
    };
    use rex_explorer_core::git::diff::{DiffPair, DiffSide};
    use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext};
    use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus};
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
    fn placeholder_names_view_and_target() {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Detached(Oid::new(&"a".repeat(40)).unwrap()),
            upstream: None,
        };
        let state = GitWorkspaceState::with_view(
            repo,
            ViewState::Commit {
                id: Oid::new(&"b".repeat(40)).unwrap(),
                selected_file: None,
                scroll: 0,
            },
        );
        let frame = render_frame(&state, 100, 8, false);
        assert!(frame.contains("Commit Detail — "), "{frame:?}");
        assert!(frame.contains(&"b".repeat(40)), "{frame:?}");
        assert!(frame.contains("(placeholder)"), "{frame:?}");
        assert!(frame.contains("aaaaaaa"), "detached short sha: {frame:?}");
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
            loading: false,
            error: None,
            preview: DiffPreview::default(),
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
            .find(|row| row.contains("M  b.rs  +3 −1"))
            .unwrap();
        assert!(
            selected_row.contains("\x1b[1m"),
            "selected row bold: {selected_row:?}"
        );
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
        assert!(frame.contains("M  b.rs"), "last good data kept: {frame}");

        state.changes.preview = DiffPreview {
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
        assert!(file_diff_action_enabled(&state, ChangesAction::Stage));

        let cols = 100;
        let plain = strip_ansi(actions);
        let back_col = plain.find("Back").unwrap();
        assert_eq!(
            file_diff_action_at(&state, cols, CHANGES_ACTIONS_ROW, back_col),
            Some(ChangesAction::Back)
        );
    }
}
