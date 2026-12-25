//! The content-area viewer pane: clicking a file in the sidebar tree opens it
//! here, in a pane split above the terminal — the same shape frex's Viewer
//! pane uses — instead of squeezing the file into the ~40-column sidebar.
//!
//! The pane is a plain terminal output area (no alt-screen). A line-numbered
//! viewport of the file is printed; the mouse wheel scrolls it through every
//! line, and plain `q` or Esc closes the live pane. A small Unix socket named
//! after the viewer's own block lets the panel hand it
//! another file, which clears the screen, resets the scroll to line 1, and
//! paints the new one.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, ThemeSet};
use syntect::parsing::{SyntaxDefinition, SyntaxReference, SyntaxSet};

use crate::appearance::{Rgb, Theme};
use crate::diff::{DiffKind, DiffLine, FileDiff, file_diff};
use crate::panel::{ShownFile, read_shown_file};

/// The block label the panel looks for to reuse an already-open viewer.
pub const VIEWER_LABEL: &str = "rex-explorer viewer";

/// The socket path for a viewer block. `/tmp` keeps it short enough for
/// `sun_path`; the block id only has `:` and `-`, which both stay legal, but
/// everything outside `[A-Za-z0-9_-]` is folded to `_` anyway so a stray
/// character can never escape the directory.
pub fn socket_path(block_id: &str) -> PathBuf {
    let safe: String = block_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // `/tmp`, not `std::env::temp_dir()`: on macOS the per-user temp dir is
    // under `/var/folders/...` and can push the path past `sun_path`'s 104
    // bytes. `/tmp` is short and the sticky bit keeps other users out of the
    // socket's way.
    PathBuf::from("/tmp").join(format!("rex-explorer-viewer-{safe}.sock"))
}

/// One message from the panel to the viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewRequest {
    pub path: PathBuf,
    pub root: Option<PathBuf>,
    /// Ask for the working-tree vs HEAD diff when the file has one; the
    /// viewer falls back to the normal file view when it does not.
    pub diff: bool,
}

impl ViewRequest {
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "path": self.path.display().to_string(),
            "root": self.root.as_ref().map(|r| r.display().to_string()),
            "diff": self.diff,
        })
        .to_string()
    }

    pub fn from_json(line: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        let path = value
            .get("path")
            .and_then(|p| p.as_str())
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)?;
        let root = value
            .get("root")
            .and_then(|r| r.as_str())
            .filter(|r| !r.trim().is_empty())
            .map(PathBuf::from);
        let diff = value.get("diff").and_then(|d| d.as_bool()).unwrap_or(false);
        Some(Self { path, root, diff })
    }
}

/// The file as the viewer should show it, from an absolute path and an
/// optional root to print it relative to.
pub fn shown_for(path: &Path, root: Option<&Path>) -> ShownFile {
    if let Some(root) = root
        && let Ok(rel) = path.strip_prefix(root)
    {
        return read_shown_file(root, &rel.to_string_lossy());
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("/"));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    read_shown_file(parent, &name)
}

/// The escape sequence that clears the pane and moves home before a repaint.
const CLEAR: &str = "\x1b[2J\x1b[H";

/// Diff foreground colours (dark-tuned; adapted at render time in Light).
const DIFF_ADD_RGB: Rgb = (126, 231, 135);
const DIFF_REMOVE_RGB: Rgb = (248, 113, 113);
/// Dark row tints.
const DIFF_ADD_BG_DARK: Rgb = (24, 58, 35);
const DIFF_REMOVE_BG_DARK: Rgb = (66, 30, 35);
/// Light row tints: pale, never darkened.
const DIFF_ADD_BG_LIGHT: Rgb = (230, 255, 236);
const DIFF_REMOVE_BG_LIGHT: Rgb = (255, 235, 235);

fn syntect_theme_name(theme: Theme) -> &'static str {
    if theme.is_light() {
        "InspiredGitHub"
    } else {
        "base16-ocean.dark"
    }
}

fn highlighter<'a>(defaults: &'a HighlightDefaults, rel: &str, theme: Theme) -> HighlightLines<'a> {
    let syntect_theme = defaults
        .themes
        .themes
        .get(syntect_theme_name(theme))
        .or_else(|| defaults.themes.themes.values().next())
        .expect("syntect ships default themes");
    HighlightLines::new(syntax_for(&defaults.syntaxes, rel), syntect_theme)
}

fn diff_tint(kind: DiffKind, theme: Theme) -> Option<Rgb> {
    match kind {
        DiffKind::Added => Some(if theme.is_light() {
            DIFF_ADD_BG_LIGHT
        } else {
            DIFF_ADD_BG_DARK
        }),
        DiffKind::Removed => Some(if theme.is_light() {
            DIFF_REMOVE_BG_LIGHT
        } else {
            DIFF_REMOVE_BG_DARK
        }),
        DiffKind::Context | DiffKind::HunkHeader | DiffKind::Summary => None,
    }
}

fn diff_fg(kind: DiffKind, theme: Theme) -> Option<Rgb> {
    match kind {
        DiffKind::Added => Some(theme.text_rgb(DIFF_ADD_RGB)),
        DiffKind::Removed => Some(theme.text_rgb(DIFF_REMOVE_RGB)),
        DiffKind::Context | DiffKind::HunkHeader | DiffKind::Summary => None,
    }
}

#[cfg(test)]
pub(crate) fn all_diff_fg_rgbs() -> Vec<Rgb> {
    vec![DIFF_ADD_RGB, DIFF_REMOVE_RGB]
}

/// syntect's bundled Sublime syntaxes and themes, loaded once per process:
/// constructing the SyntaxSet is the expensive part, so it is shared by every
/// file the viewer paints.
struct HighlightDefaults {
    syntaxes: SyntaxSet,
    themes: ThemeSet,
}

fn highlight_defaults() -> &'static HighlightDefaults {
    static DEFAULTS: OnceLock<HighlightDefaults> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        // syntect's bundled set has no TOML grammar (so Cargo.toml and
        // Cargo.lock came out uncoloured); add a small one for the syntax
        // this repository is full of.
        let mut builder = SyntaxSet::load_defaults_nonewlines().into_builder();
        if let Ok(toml) = SyntaxDefinition::load_from_str(
            include_str!("syntaxes/TOML.sublime-syntax"),
            false,
            None,
        ) {
            builder.add(toml);
        }
        HighlightDefaults {
            syntaxes: builder.build(),
            themes: ThemeSet::load_defaults(),
        }
    })
}

/// Pick the Sublime syntax for a relative path: file name first (Makefile,
/// Dockerfile), then extension, else plain text.
fn syntax_for<'a>(syntaxes: &'a SyntaxSet, rel: &str) -> &'a SyntaxReference {
    let path = Path::new(rel);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    syntaxes
        .find_syntax_by_extension(name)
        .or_else(|| syntaxes.find_syntax_by_extension(extension))
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text())
}

/// One line of syntax-highlighted terminal text, or `None` when syntect has
/// nothing to say (the caller then writes the plain line).
fn highlighted_line(
    highlighter: &mut HighlightLines<'_>,
    syntaxes: &SyntaxSet,
    line: &str,
) -> Option<String> {
    highlighted_line_with_bg(highlighter, syntaxes, line, None)
}

/// Syntax-highlight one line, optionally painting every token on a custom
/// background (used to tint added/removed diff rows while keeping the code's
/// syntax colours).
fn highlighted_line_with_bg(
    highlighter: &mut HighlightLines<'_>,
    syntaxes: &SyntaxSet,
    line: &str,
    background: Option<(u8, u8, u8)>,
) -> Option<String> {
    let ranges = highlighter.highlight_line(line, syntaxes).ok()?;
    let mut out = String::new();
    for (style, text) in ranges {
        if text.is_empty() {
            continue;
        }
        let mut params = Vec::new();
        if let Some((r, g, b)) = background {
            params.push(format!("48;2;{r};{g};{b}"));
        }
        params.push(format!(
            "38;2;{};{};{}",
            style.foreground.r, style.foreground.g, style.foreground.b
        ));
        if style.font_style.contains(FontStyle::BOLD) {
            params.push("1".to_string());
        }
        if style.font_style.contains(FontStyle::ITALIC) {
            params.push("3".to_string());
        }
        if style.font_style.contains(FontStyle::UNDERLINE) {
            params.push("4".to_string());
        }
        out.push_str("\x1b[");
        out.push_str(&params.join(";"));
        out.push('m');
        out.push_str(text);
        out.push_str("\x1b[0m");
    }
    Some(out)
}

/// Optional per-row decoration for workspace diff views: a one-cell gutter
/// marker (selection/cursor), a painted suffix (hunk links), or a replaced
/// body (conflict-marker highlighting).
#[derive(Debug, Clone, Default)]
pub(crate) struct DiffRowMark {
    pub gutter: Option<String>,
    pub suffix: Option<String>,
    pub body: Option<String>,
}

/// Paint plain source lines `offset..offset+limit` with syntax highlighting
/// for `rel`. Earlier lines are still fed to syntect so multiline state stays
/// right; with `color == false` the lines are returned unchanged.
pub(crate) fn highlight_lines(
    rel: &str,
    lines: &[String],
    offset: usize,
    limit: usize,
    color: bool,
    theme: Theme,
) -> Vec<String> {
    let end = offset.saturating_add(limit).min(lines.len());
    let defaults = color.then(highlight_defaults);
    let mut highlighter = defaults.map(|d| highlighter(d, rel, theme));
    let mut out = Vec::new();
    for (index, line) in lines.iter().take(end).enumerate() {
        let painted = match (defaults, highlighter.as_mut()) {
            (Some(defaults), Some(highlighter)) => {
                highlighted_line(highlighter, &defaults.syntaxes, line)
            }
            _ => None,
        };
        if index < offset {
            continue;
        }
        out.push(painted.unwrap_or_else(|| line.clone()));
    }
    out
}

/// Paint a viewport of diff rows with the viewer's syntax highlighting and
/// added/removed tints. Returns the rows for `offset..offset+limit`; earlier
/// lines are still fed to syntect so multiline state stays right.
pub(crate) fn paint_diff_rows(
    rel: &str,
    lines: &[DiffLine],
    offset: usize,
    limit: usize,
    color: bool,
    theme: Theme,
) -> Vec<String> {
    paint_diff_rows_inner(rel, lines, offset, limit, color, None, theme)
}

/// Like [`paint_diff_rows`], reserving one gutter cell per row and applying
/// optional per-row marks (used by the Git workspace for line selection and
/// hunk links).
pub(crate) fn paint_diff_rows_marked(
    rel: &str,
    lines: &[DiffLine],
    offset: usize,
    limit: usize,
    color: bool,
    marks: &[DiffRowMark],
    theme: Theme,
) -> Vec<String> {
    paint_diff_rows_inner(rel, lines, offset, limit, color, Some(marks), theme)
}

fn paint_diff_rows_inner(
    rel: &str,
    lines: &[DiffLine],
    offset: usize,
    limit: usize,
    color: bool,
    marks: Option<&[DiffRowMark]>,
    theme: Theme,
) -> Vec<String> {
    let end = offset.saturating_add(limit).min(lines.len());
    let defaults = color.then(highlight_defaults);
    let mut highlighter = defaults.map(|d| highlighter(d, rel, theme));
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let mut out = Vec::new();
    for (index, line) in lines.iter().take(end).enumerate() {
        let tint = diff_tint(line.kind, theme);
        let painted = match (defaults, highlighter.as_mut()) {
            (Some(defaults), Some(highlighter)) => {
                highlighted_line_with_bg(highlighter, &defaults.syntaxes, &line.text, tint)
            }
            _ => None,
        };
        if index < offset {
            continue;
        }
        let number = match line.kind {
            DiffKind::Removed => None,
            _ => line.new_no,
        };
        let number = number.map(|n| n.to_string()).unwrap_or_default();
        let sign = match line.kind {
            DiffKind::Added => '+',
            DiffKind::Removed => '-',
            _ => ' ',
        };
        let painted_sign = if color {
            match diff_fg(line.kind, theme) {
                Some((r, g, b)) if line.kind == DiffKind::Added => {
                    format!("\x1b[38;2;{r};{g};{b}m+\x1b[0m")
                }
                Some((r, g, b)) if line.kind == DiffKind::Removed => {
                    format!("\x1b[38;2;{r};{g};{b}m-\x1b[0m")
                }
                _ => " ".to_string(),
            }
        } else {
            sign.to_string()
        };
        let body = match marks
            .and_then(|marks| marks.get(index))
            .and_then(|mark| mark.body.as_deref())
        {
            Some(body) => body.to_string(),
            None => match painted {
                Some(painted) => painted,
                None if color => match diff_fg(line.kind, theme) {
                    Some((r, g, b)) => format!("\x1b[38;2;{r};{g};{b}m{}\x1b[0m", line.text),
                    None => line.text.clone(),
                },
                None => line.text.clone(),
            },
        };
        if let Some(marks) = marks {
            let mark = marks.get(index);
            let gutter = mark.and_then(|mark| mark.gutter.as_deref()).unwrap_or(" ");
            let suffix = mark.and_then(|mark| mark.suffix.as_deref()).unwrap_or("");
            out.push(format!(
                "{gutter}{} {} {}{suffix}",
                dim(&format!("{number:>4}")),
                painted_sign,
                body
            ));
        } else {
            out.push(format!(
                "{} {} {}",
                dim(&format!("{number:>4}")),
                painted_sign,
                body
            ));
        }
    }
    out
}

/// Lines one mouse-wheel notch moves the viewport.
pub const SCROLL_STEP: usize = 3;

/// How often the viewer stats the open file for changes. A stat is cheap;
/// 120 ms keeps a saved file refreshing promptly without busy-looping.
const WATCH_POLL: std::time::Duration = std::time::Duration::from_millis(120);

/// After a change is noticed, wait this long for the file to settle before
/// re-reading it. Matches Neovim's autoread debounce: an editor writing and
/// renaming its temp file produces several stamps in quick succession, and
/// only the final quiet one should be read.
const RELOAD_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(100);

/// What identifies one version of a file on disk: size, mtime and (on Unix)
/// inode. An atomic save renames a new inode over the path, so mtime alone
/// can miss a same-second replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            inode: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// The file the viewer is showing plus the watch state that keeps it fresh
/// without disturbing the person's scroll position.
struct WatchedFile {
    request: ViewRequest,
    shown: ShownFile,
    /// Working-tree vs HEAD diff, when the open file has one and the request
    /// asked for it.
    diff: Option<FileDiff>,
    /// Whether the diff is the active view; clicking the same file again
    /// toggles back to the file source.
    show_diff: bool,
    offset: usize,
    /// The stamp the current `shown` content was read from; `None` when the
    /// path did not exist (the error view).
    stamp: Option<FileStamp>,
    /// A changed stamp seen once and when it was first observed. A reload
    /// only runs after the same stamp survives [`RELOAD_DEBOUNCE`].
    pending: Option<(Option<FileStamp>, std::time::Instant)>,
}

impl WatchedFile {
    fn open(request: ViewRequest) -> Self {
        let shown = shown_for(&request.path, request.root.as_deref());
        let diff = if request.diff {
            file_diff(&request.path)
        } else {
            None
        };
        let show_diff = diff.is_some();
        let stamp = file_stamp(&request.path);
        Self {
            request,
            shown,
            diff,
            show_diff,
            offset: 0,
            stamp,
            pending: None,
        }
    }

    fn switch(&mut self, request: ViewRequest) {
        // Clicking the same file again, when it has a diff, toggles between
        // the diff and the source. Any other request opens fresh.
        let same_file = request.path == self.request.path && request.root == self.request.root;
        let wants_diff = request.diff && self.request.diff;
        if same_file && wants_diff {
            let diff = file_diff(&request.path);
            self.show_diff = match (&diff, self.show_diff) {
                (Some(_), true) => false,
                (Some(_), false) => true,
                (None, _) => false,
            };
            self.diff = diff;
            self.request = request;
            self.offset = 0;
            return;
        }
        *self = Self::open(request);
    }

    fn active_lines(&self) -> usize {
        if self.show_diff {
            self.diff.as_ref().map(|d| d.lines.len()).unwrap_or(0)
        } else {
            self.shown.lines.len()
        }
    }

    /// Do not reload during the first couple of frames of a request: the
    /// caller paints immediately, and polling starts on the watch tick.
    fn poll(&mut self, now: std::time::Instant, rows: Option<usize>) -> bool {
        let observed = file_stamp(&self.request.path);
        if observed == self.stamp {
            self.pending = None;
            return false;
        }
        match self.pending {
            Some((seen, since)) if seen == observed => {
                if now.saturating_duration_since(since) < RELOAD_DEBOUNCE {
                    return false;
                }
            }
            _ => {
                self.pending = Some((observed, now));
                return false;
            }
        }
        let next = shown_for(&self.request.path, self.request.root.as_deref());
        let next_diff = if self.request.diff {
            file_diff(&self.request.path)
        } else {
            None
        };
        if next_diff.is_none() {
            self.show_diff = false;
        }
        self.diff = next_diff;
        // Keep the person where they were reading; a shorter file clamps the
        // offset into the new viewport rather than leaving a blank pane.
        let total = if self.show_diff {
            self.diff.as_ref().map(|d| d.lines.len()).unwrap_or(0)
        } else {
            next.lines.len()
        };
        self.offset = self.offset.min(max_offset(rows, total));
        self.shown = next;
        self.stamp = observed;
        self.pending = None;
        true
    }

    fn scroll(&mut self, rows: Option<usize>, scroll: crate::mouse::Scroll) -> bool {
        let next = scroll_offset(self.offset, rows, self.active_lines(), scroll);
        if next == self.offset {
            false
        } else {
            self.offset = next;
            true
        }
    }

    fn clamp(&mut self, rows: Option<usize>) -> bool {
        let next = self.offset.min(max_offset(rows, self.active_lines()));
        if next == self.offset {
            false
        } else {
            self.offset = next;
            true
        }
    }
}

/// Lines the viewport shows for a pane of `rows` terminal rows: header,
/// blank line, and the footer row take three.
fn visible_lines(rows: Option<usize>, total: usize) -> usize {
    rows.map(|r| r.saturating_sub(3).max(1))
        .unwrap_or(total.max(1))
}

/// The largest scroll offset that still fills the viewport (never past the
/// last line).
fn max_offset(rows: Option<usize>, total: usize) -> usize {
    total.saturating_sub(visible_lines(rows, total))
}

/// Move `offset` by one wheel notch, clamped to `[0, max_offset]`.
pub fn scroll_offset(
    offset: usize,
    rows: Option<usize>,
    total: usize,
    scroll: crate::mouse::Scroll,
) -> usize {
    let max = max_offset(rows, total);
    let next = match scroll {
        crate::mouse::Scroll::Up => offset.saturating_sub(SCROLL_STEP),
        crate::mouse::Scroll::Down => offset.saturating_add(SCROLL_STEP),
    };
    next.min(max)
}

/// Paint one file into terminal text at scroll offset 0. Pure, so it can
/// be tested without a tty; `color` turns the dim gutter, error line, and
/// syntax highlighting (syntect, truecolor) on.
pub fn render_file(shown: &ShownFile, color: bool, rows: Option<usize>) -> String {
    render_file_at(shown, color, rows, 0)
}

/// Paint one file into terminal text with the viewport starting at line
/// `offset` (0-based). With `rows` (the pane's height, from the tty) only
/// the viewport's lines are painted and a footer reports lines above/below
/// and the visible range, so every line is reachable by scrolling. Without
/// `rows` (piped output) every line is written and `offset` is ignored.
pub fn render_file_at(
    shown: &ShownFile,
    color: bool,
    rows: Option<usize>,
    offset: usize,
) -> String {
    render_view(shown, color, rows, None, offset, false)
}

/// Like [`render_file_at`], clipped to a pane `cols` wide when known.
/// A terminal wraps anything past the right margin, and a wrapped line adds
/// a physical row that pushes the header into scrollback on the next
/// repaint; the live viewer passes the tty width so every frame is exactly
/// `rows` rows high.
fn render_view(
    shown: &ShownFile,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    offset: usize,
    quit_hint: bool,
) -> String {
    render_view_with_theme(
        shown,
        color,
        rows,
        cols,
        offset,
        quit_hint,
        crate::appearance::theme_from_env().unwrap_or(Theme::DARK),
    )
}

fn render_view_with_theme(
    shown: &ShownFile,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    offset: usize,
    quit_hint: bool,
    theme: Theme,
) -> String {
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let mut footer_parts: Vec<String> = Vec::new();
    if let Some(error) = &shown.error {
        if color {
            lines.push(format!("\x1b[1m{}\x1b[0m", shown.rel));
            lines.push(format!("\x1b[33m{error}\x1b[0m"));
        } else {
            lines.push(shown.rel.clone());
            lines.push(error.clone());
        }
    } else {
        let title = if color {
            format!("\x1b[1m{}\x1b[0m", shown.rel)
        } else {
            shown.rel.clone()
        };
        let count = shown.lines.len();
        let noun = if count == 1 { "line" } else { "lines" };
        lines.push(format!("{title}  {}", dim(&format!("{count} {noun}"))));
        lines.push(String::new());
        // Header, blank line, and the footer when one is needed take three rows.
        let visible = visible_lines(rows, count);
        let offset = offset.min(max_offset(rows, count));
        let end = (offset + visible).min(count);
        let defaults = color.then(highlight_defaults);
        let mut highlighter = defaults.map(|d| highlighter(d, &shown.rel, theme));
        // Feed syntect every line up to the viewport's end so multiline state
        // (strings, comments) on the first visible line stays right, but only
        // print the lines inside the viewport.
        for (index, line) in shown.lines.iter().take(end).enumerate() {
            let painted = match (defaults, highlighter.as_mut()) {
                (Some(defaults), Some(highlighter)) => {
                    highlighted_line(highlighter, &defaults.syntaxes, line)
                }
                _ => None,
            };
            if index < offset {
                continue;
            }
            let gutter = format!("{:>4} ", index + 1);
            let body = match painted {
                Some(painted) => painted,
                None => line.clone(),
            };
            lines.push(format!("{}{}", dim(&gutter), body));
        }
        if rows.is_some() && (offset > 0 || end < count) {
            let above = offset;
            let below = count.saturating_sub(end);
            if above > 0 {
                footer_parts.push(format!("↑ {above} above"));
            }
            if below > 0 {
                footer_parts.push(format!("↓ {below} below"));
            }
            footer_parts.push(format!("lines {}-{} of {count}", offset + 1, end));
            if below > 0 {
                footer_parts.push("wheel ↓ to scroll".to_string());
            }
        }
        if shown.lines.is_empty() {
            lines.push(dim("(empty file)"));
        }
    }
    if quit_hint {
        footer_parts.push("q or esc to close".to_string());
    }
    if !footer_parts.is_empty() {
        lines.push(dim(&footer_parts.join(" · ")));
    }
    finish_frame(&lines, rows, cols)
}

/// Turn logical frame rows into the exact terminal frame: clear, clip to the
/// pane width, and end without a trailing newline on live frames.
fn finish_frame(lines: &[String], rows: Option<usize>, cols: Option<usize>) -> String {
    let max_cols = cols.map(|c| c.saturating_sub(1).max(1));
    let mut out = String::from(CLEAR);
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        match max_cols {
            Some(width) => out.push_str(&clip_line(line, width)),
            None => out.push_str(line),
        }
    }
    if rows.is_none() {
        out.push('\n');
    }
    // With `rows`, the frame ends on its last line: a trailing newline after
    // exactly `rows` lines scrolls the pane by one and duplicates the header
    // in scrollback.
    out
}

/// Paint the working-tree diff view: an old/new line-number gutter, `+`/`-`
/// markers, and green/red truecolor rows. Read-only, same viewport and wheel
/// scrolling as the file view.
#[cfg(test)]
fn render_diff_view(
    diff: &FileDiff,
    title_rel: &str,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    offset: usize,
    quit_hint: bool,
) -> String {
    render_diff_view_with_theme(
        diff,
        title_rel,
        color,
        rows,
        cols,
        offset,
        quit_hint,
        crate::appearance::theme_from_env().unwrap_or(Theme::DARK),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_diff_view_with_theme(
    diff: &FileDiff,
    title_rel: &str,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    offset: usize,
    quit_hint: bool,
    theme: Theme,
) -> String {
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let title = if color {
        format!("\x1b[1m{title_rel}\x1b[0m")
    } else {
        title_rel.to_string()
    };
    let summary = format!("diff vs HEAD · +{} -{}", diff.additions, diff.deletions);
    lines.push(format!("{title}  {}", dim(&summary)));
    lines.push(String::new());
    let count = diff.lines.len();
    let visible = visible_lines(rows, count);
    let offset = offset.min(max_offset(rows, count));
    let end = (offset + visible).min(count);
    let defaults = color.then(highlight_defaults);
    let mut highlighter = defaults.map(|d| highlighter(d, title_rel, theme));
    // Feed syntect every line up to the viewport's end so multiline state
    // (strings, comments) on the first visible line stays right, but only
    // print the lines inside the viewport.
    for (index, line) in diff.lines.iter().take(end).enumerate() {
        let tint = diff_tint(line.kind, theme);
        let painted = match (defaults, highlighter.as_mut()) {
            (Some(defaults), Some(highlighter)) => {
                highlighted_line_with_bg(highlighter, &defaults.syntaxes, &line.text, tint)
            }
            _ => None,
        };
        if index < offset {
            continue;
        }
        // Single line-number column: context and additions use the new
        // file's line number; removed lines have no new number and keep the
        // column blank.
        let number = match line.kind {
            DiffKind::Removed => None,
            _ => line.new_no,
        };
        let number = number.map(|n| n.to_string()).unwrap_or_default();
        let sign = match line.kind {
            DiffKind::Added => '+',
            DiffKind::Removed => '-',
            _ => ' ',
        };
        let painted_sign = if color {
            match diff_fg(line.kind, theme) {
                Some((r, g, b)) if line.kind == DiffKind::Added => {
                    format!("\x1b[38;2;{r};{g};{b}m+\x1b[0m")
                }
                Some((r, g, b)) if line.kind == DiffKind::Removed => {
                    format!("\x1b[38;2;{r};{g};{b}m-\x1b[0m")
                }
                _ => " ".to_string(),
            }
        } else {
            sign.to_string()
        };
        let body = match painted {
            Some(painted) => painted,
            None if color => match diff_fg(line.kind, theme) {
                Some((r, g, b)) => format!("\x1b[38;2;{r};{g};{b}m{}\x1b[0m", line.text),
                None => line.text.clone(),
            },
            None => line.text.clone(),
        };
        lines.push(format!(
            "{} {} {}",
            dim(&format!("{number:>4}")),
            painted_sign,
            body
        ));
    }
    let mut footer_parts = Vec::new();
    if rows.is_some() && (offset > 0 || end < count) {
        let above = offset;
        let below = count.saturating_sub(end);
        if above > 0 {
            footer_parts.push(format!("↑ {above} above"));
        }
        if below > 0 {
            footer_parts.push(format!("↓ {below} below"));
        }
        footer_parts.push(format!("lines {}-{} of {count}", offset + 1, end));
        if below > 0 {
            footer_parts.push("wheel ↓ to scroll".to_string());
        }
    }
    if quit_hint {
        footer_parts.push("q or esc to close".to_string());
    }
    if !footer_parts.is_empty() {
        lines.push(dim(&footer_parts.join(" · ")));
    }
    finish_frame(&lines, rows, cols)
}

/// Visible columns of a line, skipping SGR/CSI escapes and counting tabs to
/// the next 8-column stop the way the terminal does.
fn visible_columns(line: &str) -> usize {
    let mut col = 0usize;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if c2.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\t' {
            col += 8 - (col % 8);
        } else {
            col += 1;
        }
    }
    col
}

/// Clip one rendered line to `max_cols` visible cells, keeping ANSI escapes
/// intact and ending with an ellipsis + reset when it had to cut.
pub(crate) fn clip_line(line: &str, max_cols: usize) -> String {
    if max_cols == 0 || visible_columns(line) <= max_cols {
        return line.to_string();
    }
    let budget = max_cols.saturating_sub(1);
    let mut out = String::new();
    let mut col = 0usize;
    let mut saw_ansi = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            out.push(c);
            if chars.peek() == Some(&'[') {
                out.push(chars.next().unwrap());
                for c2 in chars.by_ref() {
                    out.push(c2);
                    if c2.is_ascii_alphabetic() {
                        break;
                    }
                }
                saw_ansi = true;
            }
            continue;
        }
        if col >= budget {
            break;
        }
        if c == '\t' {
            let spaces = 8 - (col % 8);
            let take = spaces.min(budget - col);
            for _ in 0..take {
                out.push(' ');
            }
            col += take;
            if take < spaces {
                break;
            }
        } else {
            out.push(c);
            col += 1;
        }
    }
    out.push('…');
    if saw_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

/// The pane's (rows, columns) from the tty, when stdout is one.
pub(crate) fn terminal_size() -> Option<(usize, usize)> {
    // SAFETY: ioctl fills the winsize struct; zeroed first in case the
    // kernel leaves a field untouched.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_row > 0
    {
        Some((ws.ws_row as usize, (ws.ws_col as usize).max(1)))
    } else {
        None
    }
}

/// The pane's row count from the tty, when stdout is one.
fn terminal_rows() -> Option<usize> {
    terminal_size().map(|(rows, _)| rows)
}

/// Keep typed keys from echoing over the painted file. Echo only — input is
/// never read, and Ctrl-C still reaches the process as SIGINT.
struct EchoOff {
    original: Option<libc::termios>,
}

impl EchoOff {
    fn enable() -> Option<Self> {
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: tcgetattr writes into the struct and reads only stdin.
        let rc = unsafe { libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        let original = unsafe { termios.assume_init() };
        let mut quiet = original;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: tcsetattr reads the struct; TCSANOW does not wait.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) } != 0 {
            return None;
        }
        Some(Self {
            original: Some(original),
        })
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some(original) = self.original.take() {
            // SAFETY: restores the attributes captured at enable().
            let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original) };
        }
    }
}

fn paint(request: &ViewRequest) {
    let watched = WatchedFile::open(request.clone());
    let theme = crate::appearance::configured_choice().initial_theme();
    paint_watched(&watched, false, theme);
}

fn paint_watched(watched: &WatchedFile, quit_hint: bool, theme: Theme) {
    // SAFETY: isatty only asks about the fd.
    let color = unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    let sync = crate::render::synchronized_output(color);
    let size = terminal_size();
    let rows = size.map(|(rows, _)| rows);
    let cols = size.map(|(_, cols)| cols);
    let frame = render_watched_with_theme(watched, color, rows, cols, quit_hint, theme);
    let mut out = std::io::stdout();
    let _ = crate::render::begin_synchronized(&mut out, sync);
    let _ = out.write_all(frame.as_bytes());
    let _ = crate::render::end_synchronized(&mut out, sync);
}

#[cfg(test)]
fn render_watched(
    watched: &WatchedFile,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    quit_hint: bool,
) -> String {
    render_watched_with_theme(
        watched,
        color,
        rows,
        cols,
        quit_hint,
        crate::appearance::theme_from_env().unwrap_or(Theme::DARK),
    )
}

fn render_watched_with_theme(
    watched: &WatchedFile,
    color: bool,
    rows: Option<usize>,
    cols: Option<usize>,
    quit_hint: bool,
    theme: Theme,
) -> String {
    if watched.show_diff
        && let Some(diff) = &watched.diff
    {
        return render_diff_view_with_theme(
            diff,
            &watched.shown.rel,
            color,
            rows,
            cols,
            watched.offset,
            quit_hint,
            theme,
        );
    }
    render_view_with_theme(
        &watched.shown,
        color,
        rows,
        cols,
        watched.offset,
        quit_hint,
        theme,
    )
}

/// Entry point for `rex-explorer view <PATH> --root <ROOT> [--diff]`.
///
/// With `REX_BLOCK` set (always true under `rex run`) it binds the socket,
/// paints the first file, handles mouse-wheel scrolling and `q`/Esc quit, and
/// serves further requests until closed. Without it (a person running the
/// command by hand) it prints the file and exits.
pub fn run(path: &Path, root: Option<&Path>, diff: bool) -> anyhow::Result<()> {
    let request = ViewRequest {
        path: path.to_path_buf(),
        root: root.map(Path::to_path_buf),
        diff,
    };
    let Some(block) = std::env::var("REX_BLOCK")
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
    else {
        paint(&request);
        return Ok(());
    };
    // Mouse reporting + cbreak so wheel reports reach the reader immediately;
    // fall back to echo-only when stdin is not a tty.
    let mouse = crate::mouse::MouseMode::enable().ok();
    let interactive = mouse.is_some();
    let _echo_off = mouse.is_none().then(EchoOff::enable).flatten();
    let scroll_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (input_tx, input_rx) = std::sync::mpsc::channel::<crate::mouse::ViewerInput>();
    let choice = crate::appearance::configured_choice();
    let mut appearance_probe = crate::appearance::AppearanceProbe::new(choice);
    if interactive {
        crate::mouse::spawn_viewer_reader(
            scroll_stop.clone(),
            input_tx,
            appearance_probe.pending_flag(),
        );
    }
    let mut theme = appearance_probe.theme();
    if interactive && appearance_probe.begin_query(std::time::Instant::now()) {
        let mut query_out = std::io::stdout();
        let _ = query_out.write_all(crate::appearance::QUERY_BACKGROUND);
        let _ = query_out.flush();
    }
    let sock = socket_path(&block);
    let _ = std::fs::remove_file(&sock);
    let listener = std::os::unix::net::UnixListener::bind(&sock)
        .map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", sock.display()))?;
    listener.set_nonblocking(true)?;
    // Rex sizes the new pane just after the process starts; repaint on
    // SIGWINCH so a first frame drawn at the old size is replaced by one
    // clipped to the real pane instead of leaving a partial page.
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGWINCH, on_resize as *const () as libc::sighandler_t);
    }
    // Wait briefly for Rex to apply the pane's real size before the first
    // paint; a frame drawn at the pre-layout size would be clipped and left
    // in the scrollback once the resized repaint arrives.
    std::thread::sleep(std::time::Duration::from_millis(150));
    RESIZED.swap(false, std::sync::atomic::Ordering::Relaxed);
    let mut watched = WatchedFile::open(request);
    let mut last_stat = std::time::Instant::now();
    paint_watched(&watched, interactive, theme);
    'serve: loop {
        if RESIZED.swap(false, std::sync::atomic::Ordering::Relaxed) {
            watched.clamp(terminal_rows());
            paint_watched(&watched, interactive, theme);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let reader = BufReader::new(match stream.try_clone() {
                    Ok(copy) => copy,
                    Err(_) => continue,
                });
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if let Some(next) = ViewRequest::from_json(&line) {
                        watched.switch(next);
                        last_stat = std::time::Instant::now();
                        paint_watched(&watched, interactive, theme);
                    }
                    if stream.write_all(b"ok\n").is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                // SIGWINCH can interrupt accept(); the resize itself is
                // handled at the top of the loop, so keep serving.
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if interactive {
                    // Wake immediately for a wheel notch or quit key;
                    // otherwise poll again after a short pause so a socket
                    // request is not delayed.
                    match crate::appearance::recv_with_timeout(
                        &input_rx,
                        std::time::Duration::from_millis(50),
                        &mut appearance_probe,
                    ) {
                        Ok(crate::mouse::ViewerInput::Quit) => break 'serve,
                        Ok(crate::mouse::ViewerInput::Scroll(first)) => {
                            let rows = terminal_rows();
                            let mut moved = watched.scroll(rows, first);
                            let mut appearance_changed = false;
                            loop {
                                match input_rx.try_recv() {
                                    Ok(crate::mouse::ViewerInput::Scroll(more)) => {
                                        moved |= watched.scroll(rows, more);
                                    }
                                    Ok(crate::mouse::ViewerInput::Quit) => break 'serve,
                                    Ok(crate::mouse::ViewerInput::Background(rgb)) => {
                                        appearance_changed |= appearance_probe
                                            .on_background(rgb, std::time::Instant::now());
                                    }
                                    Ok(crate::mouse::ViewerInput::Focus(true)) => {
                                        if appearance_probe.begin_query(std::time::Instant::now()) {
                                            let mut query_out = std::io::stdout();
                                            let _ = query_out
                                                .write_all(crate::appearance::QUERY_BACKGROUND);
                                            let _ = query_out.flush();
                                        }
                                    }
                                    Ok(crate::mouse::ViewerInput::Focus(false)) => {}
                                    Err(_) => break,
                                }
                            }
                            theme = appearance_probe.theme();
                            if moved || appearance_changed {
                                paint_watched(&watched, interactive, theme);
                            }
                        }
                        Ok(crate::mouse::ViewerInput::Background(rgb)) => {
                            let changed =
                                appearance_probe.on_background(rgb, std::time::Instant::now());
                            theme = appearance_probe.theme();
                            if changed {
                                paint_watched(&watched, interactive, theme);
                            }
                        }
                        Ok(crate::mouse::ViewerInput::Focus(true)) => {
                            if appearance_probe.begin_query(std::time::Instant::now()) {
                                let mut query_out = std::io::stdout();
                                let _ = query_out.write_all(crate::appearance::QUERY_BACKGROUND);
                                let _ = query_out.flush();
                            }
                        }
                        Ok(crate::mouse::ViewerInput::Focus(false)) => {}
                        Err(_) => {}
                    }
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            Err(_) => break,
        }
        // A saved file shows up on its own while the viewer stays open.
        // Stat on a slower cadence than the socket/scroll poll and only
        // paint after the settled change is re-read.
        if last_stat.elapsed() >= WATCH_POLL {
            last_stat = std::time::Instant::now();
            if watched.poll(std::time::Instant::now(), terminal_rows()) {
                paint_watched(&watched, interactive, theme);
            }
        }
    }
    let _ = scroll_stop.swap(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

static RESIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_resize(_: libc::c_int) {
    RESIZED.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_through_json() {
        let req = ViewRequest {
            path: PathBuf::from("/tmp/a/Cargo.toml"),
            root: Some(PathBuf::from("/tmp/a")),
            diff: true,
        };
        let back = ViewRequest::from_json(&req.to_json()).unwrap();
        assert_eq!(back, req);
        assert!(ViewRequest::from_json("{}").is_none());
        assert!(ViewRequest::from_json("not json").is_none());
    }

    #[test]
    fn socket_path_stays_under_tmp_and_is_safe() {
        let p = socket_path("block:01a27c59-1e64-7785-8e1f-0125407dcf48");
        assert!(p.starts_with("/tmp"));
        assert!(
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        );
        assert!(p.to_string_lossy().len() < 100);
    }

    #[test]
    fn render_file_numbers_lines_and_marks_errors() {
        let shown = ShownFile {
            rel: "src/lib.rs".to_string(),
            lines: vec!["fn main() {".to_string(), "}".to_string()],
            error: None,
        };
        let text = render_file(&shown, false, None);
        assert!(text.starts_with(CLEAR));
        assert!(text.contains("src/lib.rs"));
        assert!(text.contains("2 lines"));
        assert!(text.contains("   1 fn main() {"));
        assert!(text.contains("   2 }"));
        let error = ShownFile {
            rel: "gone.txt".to_string(),
            lines: Vec::new(),
            error: Some("No such file".to_string()),
        };
        let text = render_file(&error, false, None);
        assert!(text.contains("gone.txt"));
        assert!(text.contains("No such file"));
    }

    fn strip_ansi(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn color_paints_code_with_truecolor_and_keeps_the_text() {
        let shown = ShownFile {
            rel: "src/main.rs".to_string(),
            lines: vec!["fn main() {".to_string(), "    let x = \"hi\";".to_string()],
            error: None,
        };
        let plain = render_file(&shown, false, None);
        let colored = render_file(&shown, true, None);
        assert!(colored.contains("\x1b[38;2;"), "{}", colored);
        assert_eq!(strip_ansi(&colored), strip_ansi(&plain));
        assert!(strip_ansi(&colored).contains("   1 fn main() {"));
    }

    #[test]
    fn bundled_toml_syntax_colors_cargo_files() {
        let shown = ShownFile {
            rel: "Cargo.toml".to_string(),
            lines: vec![
                "[package]".to_string(),
                "name = \"rex-explorer\"".to_string(),
                "edition = 2021 # comment".to_string(),
            ],
            error: None,
        };
        let colored = render_file(&shown, true, None);
        let colors: std::collections::HashSet<&str> = colored
            .match_indices("\x1b[38;2;")
            .map(|(i, _)| {
                let rest = &colored[i + 7..];
                &rest[..rest.find('m').unwrap_or(0)]
            })
            .collect();
        assert!(
            colors.len() >= 3,
            "expected several colours, got {colors:?}"
        );
        assert_eq!(
            strip_ansi(&colored),
            strip_ansi(&render_file(&shown, false, None))
        );
    }

    #[test]
    fn an_unknown_extension_falls_back_to_plain_text() {
        let shown = ShownFile {
            rel: "notes.weirdext".to_string(),
            lines: vec!["hello world".to_string()],
            error: None,
        };
        let colored = render_file(&shown, true, None);
        assert_eq!(
            strip_ansi(&colored),
            strip_ansi(&render_file(&shown, false, None))
        );
    }

    #[test]
    fn a_long_file_opens_at_line_one_and_reports_the_viewport() {
        let shown = ShownFile {
            rel: "big.txt".to_string(),
            lines: (1..=20).map(|n| format!("line {n}")).collect(),
            error: None,
        };
        let text = render_file(&shown, false, Some(8));
        assert!(text.contains("   1 line 1"));
        assert!(text.contains("   5 line 5"));
        assert!(!text.contains("line 6"));
        assert!(
            text.contains("↓ 15 below · lines 1-5 of 20 · wheel ↓ to scroll"),
            "{text}"
        );
    }

    #[test]
    fn wheel_scroll_reaches_every_line_and_keeps_line_numbers() {
        let shown = ShownFile {
            rel: "big.txt".to_string(),
            lines: (1..=20).map(|n| format!("line {n}")).collect(),
            error: None,
        };
        // 8 rows -> 5 visible lines; 3 lines per wheel notch.
        assert_eq!(scroll_offset(5, Some(8), 20, crate::mouse::Scroll::Down), 8);
        assert_eq!(
            scroll_offset(15, Some(8), 20, crate::mouse::Scroll::Down),
            15,
            "clamped at the last full screen"
        );
        assert_eq!(scroll_offset(15, Some(8), 20, crate::mouse::Scroll::Up), 12);
        assert_eq!(scroll_offset(0, Some(8), 20, crate::mouse::Scroll::Up), 0);
        let middle = render_file_at(&shown, false, Some(8), 8);
        assert!(middle.contains("   9 line 9"), "{middle}");
        assert!(middle.contains("  13 line 13"), "{middle}");
        assert!(!middle.contains("line 8\n"));
        assert!(
            middle.contains("↑ 8 above · ↓ 7 below · lines 9-13 of 20 · wheel ↓ to scroll"),
            "{middle}"
        );
        let bottom = render_file_at(&shown, false, Some(8), 15);
        assert!(bottom.contains("  16 line 16"), "{bottom}");
        assert!(bottom.contains("  20 line 20"), "{bottom}");
        assert!(
            bottom.contains("↑ 15 above · lines 16-20 of 20"),
            "{bottom}"
        );
        // Every line is reachable across the scroll range.
        for first in (0..=15).step_by(SCROLL_STEP) {
            let text = render_file_at(&shown, false, Some(8), first);
            for line in first + 1..=first + 5 {
                assert!(
                    text.contains(&format!("line {line}\n")),
                    "line {line} missing at offset {first}"
                );
            }
        }
    }

    #[test]
    fn a_live_frame_has_no_trailing_newline_so_it_does_not_scroll() {
        let shown = ShownFile {
            rel: "big.txt".to_string(),
            lines: (1..=20).map(|n| format!("line {n}")).collect(),
            error: None,
        };
        let live = render_file_at(&shown, false, Some(8), 0);
        assert!(!live.ends_with('\n'), "trailing newline scrolls the pane");
        assert!(live.ends_with("wheel ↓ to scroll"), "{live}");
        let piped = render_file(&shown, false, None);
        assert!(piped.ends_with('\n'), "piped output stays newline-ended");
    }

    #[test]
    fn long_lines_are_clipped_to_the_pane_width_so_the_frame_never_wraps() {
        let shown = ShownFile {
            rel: "long.txt".to_string(),
            lines: vec!["a".repeat(200), format!("\t{}", "b".repeat(200))],
            error: None,
        };
        let frame = render_view(&shown, false, Some(8), Some(30), 0, false);
        for line in frame.lines() {
            assert!(
                visible_columns(line) <= 29,
                "line wider than pane: {:?}",
                line
            );
        }
        let first = frame.lines().nth(2).unwrap();
        assert!(first.ends_with('…'), "{first}");
        // Colored output keeps its escapes and still closes the highlight.
        let colored = render_view(&shown, true, Some(8), Some(30), 0, false);
        let painted = colored.lines().nth(2).unwrap();
        assert!(painted.contains('\u{1b}'), "{painted}");
        assert!(visible_columns(painted) <= 29);
        assert!(painted.ends_with("\x1b[0m"), "{painted}");
    }

    #[test]
    fn a_live_frame_appends_the_quit_hint_to_its_footer() {
        let shown = ShownFile {
            rel: "big.txt".to_string(),
            lines: (1..=20).map(|n| format!("line {n}")).collect(),
            error: None,
        };
        let hinted = render_view(&shown, false, Some(8), None, 0, true);
        assert!(
            strip_ansi(&hinted)
                .contains("↓ 15 below · lines 1-5 of 20 · wheel ↓ to scroll · q or esc to close"),
            "{hinted}"
        );
        let short = ShownFile {
            rel: "short.txt".to_string(),
            lines: vec!["one".to_string(), "two".to_string()],
            error: None,
        };
        let short_hinted = render_view(&short, false, Some(8), None, 0, true);
        assert!(
            strip_ansi(&short_hinted).ends_with("q or esc to close"),
            "{short_hinted}"
        );
        assert!(
            !render_file(&short, false, Some(8)).contains("q or esc to close"),
            "piped/non-interactive render must not carry the hint"
        );
        assert!(
            !render_file(&shown, false, None).contains("q or esc to close"),
            "one-shot output must not carry the hint"
        );
        let diff = crate::diff::diff_text("a.txt", "one\n", "one\ntwo\n").expect("diff expected");
        let diff_hinted = render_diff_view(&diff, "a.txt", false, Some(8), Some(40), 0, true);
        assert!(
            strip_ansi(&diff_hinted).contains("q or esc to close"),
            "{diff_hinted}"
        );
    }

    #[test]
    fn a_short_file_fills_the_viewport_without_scrolling() {
        let shown = ShownFile {
            rel: "short.txt".to_string(),
            lines: (1..=3).map(|n| format!("line {n}")).collect(),
            error: None,
        };
        assert_eq!(scroll_offset(0, Some(8), 3, crate::mouse::Scroll::Down), 0);
        let text = render_file_at(&shown, false, Some(8), 99);
        assert!(text.contains("line 3"));
        assert!(!text.contains("above"), "{text}");
        assert!(!text.contains("below"), "{text}");
    }

    #[test]
    fn an_empty_file_says_so() {
        let shown = ShownFile {
            rel: "empty.txt".to_string(),
            lines: Vec::new(),
            error: None,
        };
        assert!(render_file(&shown, false, None).contains("(empty file)"));
    }

    #[test]
    fn an_open_file_reloads_after_its_change_settles_and_keeps_scroll() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let content: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &content).unwrap();
        let mut watched = WatchedFile::open(ViewRequest {
            path: path.clone(),
            root: Some(dir.path().to_path_buf()),
            diff: false,
        });
        assert_eq!(watched.shown.lines.len(), 20);
        assert!(watched.scroll(Some(8), crate::mouse::Scroll::Down));
        let offset = watched.offset;
        assert_eq!(offset, 3);

        std::fs::write(&path, format!("{content}line 21\n")).unwrap();
        let t0 = std::time::Instant::now();
        assert!(!watched.poll(t0, Some(8)), "first sight starts debounce");
        assert!(
            !watched.poll(t0 + std::time::Duration::from_millis(50), Some(8)),
            "change has not settled yet"
        );
        assert_eq!(watched.offset, offset);
        assert!(
            watched.poll(
                t0 + RELOAD_DEBOUNCE + std::time::Duration::from_millis(1),
                Some(8)
            ),
            "settled change reloads"
        );
        assert_eq!(watched.shown.lines.len(), 21);
        assert_eq!(watched.offset, offset, "scroll position survives a reload");
    }

    #[test]
    fn diff_view_renders_full_file_inline_colors_and_clips_live_frames() {
        let diff = crate::diff::diff_text("a.txt", "one\ntwo\n", "one\nTWO\nthree\n")
            .expect("diff expected");
        let shown = ShownFile {
            rel: "a.txt".to_string(),
            lines: vec!["one".to_string(), "TWO".to_string(), "three".to_string()],
            error: None,
        };
        let watched = WatchedFile {
            request: ViewRequest {
                path: PathBuf::from("/tmp/a.txt"),
                root: None,
                diff: true,
            },
            shown,
            diff: Some(diff),
            show_diff: true,
            offset: 0,
            stamp: None,
            pending: None,
        };
        let plain = render_watched(&watched, false, None, None, false);
        assert!(plain.contains("a.txt"), "{plain}");
        assert!(plain.contains("diff vs HEAD · +2 -1"), "{plain}");
        assert!(
            !plain.contains("@@"),
            "diff should not fold into hunks: {plain}"
        );
        assert!(plain.contains("   1   one"), "{plain}");
        assert!(plain.contains("     - two"), "{plain}");
        assert!(plain.contains("   2 + TWO"), "{plain}");
        assert!(plain.contains("   3 + three"), "{plain}");
        let colored = render_watched(&watched, true, None, None, false);
        assert!(colored.contains("\x1b[38;2;248;113;113m"), "{colored}");
        assert!(colored.contains("\x1b[38;2;126;231;135m"), "{colored}");
        assert!(colored.contains("48;2;66;30;35"), "{colored}");
        assert!(colored.contains("48;2;24;58;35"), "{colored}");
        assert_eq!(strip_ansi(&colored), strip_ansi(&plain));
        let live = render_watched(&watched, true, Some(6), Some(24), false);
        for line in live.lines() {
            assert!(
                visible_columns(line) <= 23,
                "line wider than pane: {line:?}"
            );
        }
        let live_plain = render_watched(&watched, false, Some(6), Some(24), false);
        for line in live_plain.lines() {
            assert!(
                visible_columns(line) <= 23,
                "line wider than pane: {line:?}"
            );
        }
    }

    #[test]
    fn diff_view_keeps_rust_syntax_colours_on_changed_and_context_lines() {
        let diff = crate::diff::diff_text(
            "src/main.rs",
            "fn main() {\n    let old = 1;\n}\n",
            "fn main() {\n    let new = 2;\n}\n",
        )
        .expect("diff expected");
        let shown = ShownFile {
            rel: "src/main.rs".to_string(),
            lines: vec!["fn main() {".to_string()],
            error: None,
        };
        let watched = WatchedFile {
            request: ViewRequest {
                path: PathBuf::from("/tmp/src/main.rs"),
                root: None,
                diff: true,
            },
            shown,
            diff: Some(diff),
            show_diff: true,
            offset: 0,
            stamp: None,
            pending: None,
        };
        let colored = render_watched(&watched, true, None, None, false);
        // Syntax colours from syntect, not just flat green/red text.
        assert!(colored.contains("48;2;66;30;35"), "{colored}");
        assert!(colored.contains("48;2;24;58;35"), "{colored}");
        let colors: std::collections::HashSet<&str> = colored
            .match_indices("38;2;")
            .map(|(i, _)| {
                let rest = &colored[i + 5..];
                &rest[..rest.find('m').unwrap_or(0)]
            })
            .collect();
        assert!(
            colors.len() > 3,
            "expected several syntax colours, got {colors:?}\n{colored}"
        );
        // The `fn` keyword and identifiers should carry differing colours.
        let fn_line = colored
            .lines()
            .find(|line| line.contains("fn"))
            .expect("fn line");
        assert!(fn_line.contains("\x1b[2m"), "{fn_line}");
        assert_eq!(
            strip_ansi(&colored),
            strip_ansi(&render_watched(&watched, false, None, None, false))
        );
    }

    fn run_git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
            .current_dir(dir)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn clicking_a_modified_file_toggles_between_diff_and_source() {
        if !std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        assert!(run_git(dir.path(), &["init"]));
        assert!(run_git(dir.path(), &["add", "."]));
        assert!(run_git(dir.path(), &["commit", "-m", "init"]));
        std::fs::write(&path, "one\nTWO\nthree\n").unwrap();
        let request = ViewRequest {
            path: path.clone(),
            root: Some(dir.path().to_path_buf()),
            diff: true,
        };
        let mut watched = WatchedFile::open(request.clone());
        assert!(watched.show_diff);
        let diff_text = render_watched(&watched, false, None, None, false);
        assert!(diff_text.contains("diff vs HEAD · +2 -1"), "{diff_text}");
        watched.switch(request.clone());
        assert!(!watched.show_diff, "second click shows source");
        let source_text = render_watched(&watched, false, None, None, false);
        assert!(source_text.contains("TWO"), "{source_text}");
        assert!(!source_text.contains("diff vs HEAD"), "{source_text}");
        watched.switch(request);
        assert!(watched.show_diff, "third click returns to diff");
        assert!(run_git(dir.path(), &["add", "."]));
        assert!(run_git(dir.path(), &["commit", "-m", "update"]));
        let unchanged = WatchedFile::open(ViewRequest {
            path,
            root: Some(dir.path().to_path_buf()),
            diff: true,
        });
        assert!(!unchanged.show_diff);
        assert!(unchanged.diff.is_none());
    }

    #[test]
    fn a_change_that_keeps_moving_resets_the_debounce() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "one\n").unwrap();
        let mut watched = WatchedFile::open(ViewRequest {
            path: path.clone(),
            root: Some(dir.path().to_path_buf()),
            diff: false,
        });
        std::fs::write(&path, "two\n").unwrap();
        let t0 = std::time::Instant::now();
        assert!(!watched.poll(t0, None));
        std::fs::write(&path, "three\n").unwrap();
        assert!(!watched.poll(t0 + std::time::Duration::from_millis(50), None));
        assert!(!watched.poll(t0 + std::time::Duration::from_millis(120), None));
        assert!(watched.poll(t0 + std::time::Duration::from_millis(260), None));
        assert_eq!(watched.shown.lines, vec!["three".to_string()]);
    }

    #[test]
    fn a_shorter_file_clamps_the_scroll_offset_after_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let content: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, content).unwrap();
        let mut watched = WatchedFile::open(ViewRequest {
            path: path.clone(),
            root: Some(dir.path().to_path_buf()),
            diff: false,
        });
        while watched.scroll(Some(8), crate::mouse::Scroll::Down) {}
        assert_eq!(watched.offset, 15);
        std::fs::write(&path, "short\n").unwrap();
        let t0 = std::time::Instant::now();
        assert!(!watched.poll(t0, Some(8)));
        assert!(watched.poll(
            t0 + RELOAD_DEBOUNCE + std::time::Duration::from_millis(1),
            Some(8)
        ));
        assert_eq!(watched.shown.lines, vec!["short".to_string()]);
        assert_eq!(watched.offset, 0);
    }
    #[test]
    fn light_diff_uses_pale_tints_and_a_light_syntax_theme() {
        let diff = crate::diff::diff_text(
            "src/main.rs",
            "fn main() {\n    let old = 1;\n}\n",
            "fn main() {\n    let new = 2;\n}\n",
        )
        .expect("diff expected");
        let dark = render_diff_view_with_theme(
            &diff,
            "src/main.rs",
            true,
            None,
            None,
            0,
            false,
            Theme::DARK,
        );
        let light = render_diff_view_with_theme(
            &diff,
            "src/main.rs",
            true,
            None,
            None,
            0,
            false,
            Theme::LIGHT_WHITE,
        );
        assert!(dark.contains("48;2;66;30;35"), "{dark}");
        assert!(dark.contains("48;2;24;58;35"), "{dark}");
        assert!(light.contains("48;2;255;235;235"), "{light}");
        assert!(light.contains("48;2;230;255;236"), "{light}");
        assert!(!light.contains("48;2;66;30;35"), "{light}");
        assert!(!light.contains("48;2;24;58;35"), "{light}");
        assert!(
            !light.contains("38;2;248;113;113"),
            "diff red must be adapted for text contrast: {light}"
        );
        fn colors(text: &str) -> std::collections::HashSet<&str> {
            text.match_indices("38;2;")
                .map(|(i, _)| {
                    let rest = &text[i + 5..];
                    &rest[..rest.find('m').unwrap_or(0)]
                })
                .collect()
        }
        assert_ne!(
            colors(&dark),
            colors(&light),
            "light uses InspiredGitHub instead of base16-ocean.dark"
        );
    }
}
