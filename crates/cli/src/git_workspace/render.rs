//! Pure frame renderer for the Git workspace pane.
//!
//! Rules (design §10.4): default fg/bg, ANSI 16 colors only, bold for the view
//! title, dim for metadata/hints, two-column side padding, one blank row
//! between regions, every row ends with `ESC[K`. Dynamic text passes through
//! [`sanitize_terminal_line`] before any styling is added.

use crate::render::sanitize_terminal_line;

use super::state::GitWorkspaceState;

pub const ICON: char = '\u{e702}';
const LEFT_PAD: &str = "  ";
const RIGHT_PAD: &str = "  ";
pub const TITLE_CONTROLS: &str = "—   ⤢   ✕";
const FOOTER_HINT: &str = "b back · r refresh · q close";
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
    dim(color, &truncate_plain(FOOTER_HINT, width))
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
    if body.len() < body_rows {
        body.push(finish_row(&context_content(state, cols, color), cols));
    }
    if body.len() < body_rows {
        body.push(finish_row(&placeholder_content(state, cols, color), cols));
    }
    while body.len() < body_rows {
        body.push(finish_row("", cols));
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
    use crate::git_workspace::state::{ChangesFilter, GitWorkspaceState, Side, ViewState};
    use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext};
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
}
