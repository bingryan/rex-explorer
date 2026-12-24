//! File diffs for the viewer and the Git workspace.
//!
//! The line diff itself comes from `similar` (Patience + indent heuristic);
//! this module loads the two sides through `core::git` (bounded executor),
//! folds hunks when asked, and turns the change stream into displayable rows.
//! The legacy [`file_diff`] entry point keeps Tab2's working-tree-vs-HEAD
//! behavior unchanged.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use similar::{Algorithm, Change, ChangeTag, TextDiff};

use rex_explorer_core::git::GitError;
pub use rex_explorer_core::git::diff::{DiffPair, DiffSide};
use rex_explorer_core::git::diff::{load_side, load_side_with_timeout};
use rex_explorer_core::git::exec::GitCommand;
use rex_explorer_core::git::patch::{
    LineRef, LoadedPatch, ParsedDiff, PatchSource, WholeFileReason, load_pair_patch, load_patch,
};
use rex_explorer_core::git::repo::{Oid, RepoPath};

/// Wall-clock cap for one text diff; `similar` falls back to an approximate
/// edit script if a pathological file would otherwise take too long.
const DIFF_TIMEOUT: Duration = Duration::from_millis(250);

/// Tab2's Git probe cap (kept at the pre-Phase-1 800 ms budget so a slow
/// repository cannot stall the viewer longer than before).
const TAB2_GIT_TIMEOUT: Duration = Duration::from_millis(800);

/// What one row of the diff view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Added,
    Removed,
    /// A hunk header emitted when `context` hunk folding is active.
    HunkHeader,
    /// A non-text summary row (binary or over-limit file).
    Summary,
}

/// One display row in a file diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    /// 1-based old line number; absent on insertions and hunk headers.
    pub old_no: Option<usize>,
    /// 1-based new line number; absent on deletions and hunk headers.
    pub new_no: Option<usize>,
    pub text: String,
}

/// A complete file diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub rel: String,
    /// Original path when the diff is a rename (`old → new` header data).
    pub old_rel: Option<String>,
    pub lines: Vec<DiffLine>,
    pub additions: usize,
    pub deletions: usize,
}

impl FileDiff {
    /// Header label: `old → new` for renames, otherwise the path.
    pub fn header_path(&self) -> String {
        match &self.old_rel {
            Some(old) => format!("{old} → {}", self.rel),
            None => self.rel.clone(),
        }
    }
}

/// One row of a parsed work-tree patch, parallel to [`FileDiff::lines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchRow {
    Hunk { index: usize },
    Changed { hunk: usize, line: usize },
    Other,
}

/// Parsed git patch data attached to a work-tree diff view, plus the pane's
/// line selection state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchView {
    pub source: PatchSource,
    pub hash: String,
    pub whole_file: Option<WholeFileReason>,
    pub parsed: ParsedDiff,
    pub rows: Vec<PatchRow>,
    pub changed: Vec<LineRef>,
    pub selected: BTreeSet<LineRef>,
    pub cursor: Option<LineRef>,
    pub anchor: Option<LineRef>,
    pub keep_hunk: Option<usize>,
}

impl PatchView {
    fn new(
        source: PatchSource,
        hash: String,
        whole_file: Option<WholeFileReason>,
        parsed: ParsedDiff,
        rows: Vec<PatchRow>,
        changed: Vec<LineRef>,
    ) -> Self {
        Self {
            source,
            hash,
            whole_file,
            parsed,
            rows,
            changed,
            selected: BTreeSet::new(),
            cursor: None,
            anchor: None,
            keep_hunk: None,
        }
    }

    pub fn placeholder(source: PatchSource, reason: WholeFileReason) -> Self {
        Self::new(
            source,
            String::new(),
            Some(reason),
            ParsedDiff::default(),
            Vec::new(),
            Vec::new(),
        )
    }

    pub fn has_hunks(&self) -> bool {
        self.whole_file.is_none() && !self.changed.is_empty()
    }

    pub fn hunk_changed_lines(&self, hunk: usize) -> Vec<LineRef> {
        self.changed
            .iter()
            .copied()
            .filter(|line| line.hunk == hunk)
            .collect()
    }

    pub fn hunk_of_cursor(&self) -> Option<usize> {
        self.cursor.map(|line| line.hunk)
    }

    pub fn set_cursor_hunk(&mut self, hunk: usize) {
        let Some(max_hunk) = self.parsed.hunks.len().checked_sub(1) else {
            self.cursor = None;
            return;
        };
        for candidate in (0..=hunk.min(max_hunk)).rev() {
            if let Some(line) = self
                .changed
                .iter()
                .copied()
                .find(|line| line.hunk == candidate)
            {
                self.cursor = Some(line);
                return;
            }
        }
        self.cursor = self.changed.first().copied();
    }

    pub fn default_cursor(&mut self) {
        if self.cursor.is_none() {
            self.cursor = self.changed.first().copied();
        }
    }

    pub fn line_text(&self, line: LineRef) -> Option<(char, String)> {
        let hunk = self.parsed.hunks.get(line.hunk)?;
        let entry = hunk.lines.get(line.line)?;
        Some((entry.origin, entry.text_lossy()))
    }

    /// Row index in the matching `FileDiff::lines` for a changed line.
    pub fn row_for_line(&self, line: LineRef) -> Option<usize> {
        self.rows.iter().position(|row| {
            matches!(row, PatchRow::Changed { hunk, line: row_line }
                if *hunk == line.hunk && *row_line == line.line)
        })
    }

    /// Plain click toggles one changed line and makes it the anchor/cursor.
    pub fn toggle_line(&mut self, line: LineRef) -> bool {
        if !self.changed.contains(&line) {
            return false;
        }
        if !self.selected.remove(&line) {
            self.selected.insert(line);
        }
        self.cursor = Some(line);
        self.anchor = Some(line);
        true
    }

    /// Shift-click extends the selection from the anchor to `line`.
    pub fn extend_to(&mut self, line: LineRef) -> bool {
        if !self.changed.contains(&line) {
            return false;
        }
        let anchor = self.anchor.unwrap_or(line);
        let start = self.changed.iter().position(|item| *item == anchor);
        let end = self.changed.iter().position(|item| *item == line);
        if let (Some(start), Some(end)) = (start, end) {
            let (low, high) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for item in &self.changed[low..=high] {
                self.selected.insert(*item);
            }
        } else {
            self.selected.insert(line);
        }
        self.cursor = Some(line);
        self.anchor = Some(anchor);
        true
    }

    /// Move the cursor over changed lines (in file order).
    pub fn move_cursor(&mut self, delta: isize) -> bool {
        if self.changed.is_empty() {
            return false;
        }
        let current = self
            .cursor
            .and_then(|cursor| self.changed.iter().position(|line| *line == cursor));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(self.changed.len() - 1),
            Some(index) => index,
            None if delta < 0 => self.changed.len() - 1,
            None => 0,
        };
        let line = self.changed[next];
        if self.cursor == Some(line) {
            return false;
        }
        self.cursor = Some(line);
        true
    }

    /// `a` selects every changed line of the cursor's hunk.
    pub fn select_hunk_at_cursor(&mut self) -> bool {
        let Some(hunk) = self
            .cursor
            .map(|line| line.hunk)
            .or_else(|| self.changed.first().map(|line| line.hunk))
        else {
            return false;
        };
        let lines = self.hunk_changed_lines(hunk);
        if lines.is_empty() {
            return false;
        }
        self.selected = lines.iter().copied().collect();
        self.anchor = lines.first().copied();
        if self.cursor.is_none() {
            self.cursor = lines.first().copied();
        }
        true
    }

    pub fn clear_selection(&mut self) -> bool {
        let had = !self.selected.is_empty() || self.anchor.is_some();
        self.selected.clear();
        self.anchor = None;
        had
    }

    /// Selection for an action: selected lines if any, else every changed
    /// line of the hunk under the cursor.
    pub fn selection_or_hunk(&self) -> Option<(usize, Vec<LineRef>)> {
        if !self.selected.is_empty() {
            let hunk = self
                .cursor
                .map(|line| line.hunk)
                .or_else(|| self.selected.iter().next().map(|line| line.hunk))
                .unwrap_or(0);
            return Some((hunk, self.selected.iter().copied().collect()));
        }
        let hunk = self
            .cursor
            .map(|line| line.hunk)
            .or_else(|| self.changed.first().map(|line| line.hunk))?;
        let lines = self.hunk_changed_lines(hunk);
        (!lines.is_empty()).then_some((hunk, lines))
    }
}

/// Result of loading one diff for the workspace preview or File Diff view.
#[derive(Debug, Clone, Default)]
pub struct DiffLoad {
    pub file: Option<FileDiff>,
    pub patch: Option<PatchView>,
}

fn sanitize_diff_bytes(bytes: &[u8]) -> String {
    sanitize_line(&String::from_utf8_lossy(bytes))
}

fn build_patch_diff(
    source: PatchSource,
    loaded: LoadedPatch,
    rel: &str,
    old_rel: Option<String>,
) -> (Option<FileDiff>, PatchView) {
    let hash = loaded.hash;
    let truncated = loaded.truncated;
    let mut parsed = loaded.parsed;
    if old_rel.is_some() {
        parsed.whole_file = Some(WholeFileReason::RenameOrCopy);
    }
    let whole_file = parsed.whole_file;
    if let Some(reason) = whole_file {
        let file = summary_diff(rel.to_string(), old_rel, reason.message());
        let patch = PatchView::new(source, hash, Some(reason), parsed, Vec::new(), Vec::new());
        return (Some(file), patch);
    }
    let HunkRows {
        mut lines,
        mut rows,
        changed,
        additions,
        deletions,
    } = hunk_rows(&parsed);
    if truncated {
        // Output stopped at the patch cap. The hunks that arrived are real,
        // so show them, but a line action would re-read the same clipped
        // output: keep the selection inert and say why.
        lines.push(summary_row(WholeFileReason::Large.message()));
        rows.push(PatchRow::Other);
    }
    let note = truncated.then_some(WholeFileReason::Large);
    let patch = PatchView::new(source, hash, note, parsed, rows, changed);
    if lines.is_empty() {
        return (None, patch);
    }
    let file = FileDiff {
        rel: rel.to_string(),
        old_rel,
        lines,
        additions,
        deletions,
    };
    (Some(file), patch)
}

fn summary_row(text: &str) -> DiffLine {
    DiffLine {
        kind: DiffKind::Summary,
        old_no: None,
        new_no: None,
        text: text.to_string(),
    }
}

/// Display rows built from parsed git hunks. Shared by the patch view and by
/// read-only revision views, which have no action state.
struct HunkRows {
    lines: Vec<DiffLine>,
    rows: Vec<PatchRow>,
    changed: Vec<LineRef>,
    additions: usize,
    deletions: usize,
}

fn hunk_rows(parsed: &ParsedDiff) -> HunkRows {
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let mut changed = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for (hunk_index, hunk) in parsed.hunks.iter().enumerate() {
        lines.push(DiffLine {
            kind: DiffKind::HunkHeader,
            old_no: None,
            new_no: None,
            text: sanitize_line(&hunk.header),
        });
        rows.push(PatchRow::Hunk { index: hunk_index });
        let mut old_no = hunk.old_start as usize;
        let mut new_no = hunk.new_start as usize;
        for (line_index, line) in hunk.lines.iter().enumerate() {
            let text = sanitize_diff_bytes(&line.content);
            let (diff_line, row) = match line.origin {
                '+' => {
                    additions += 1;
                    changed.push(LineRef {
                        hunk: hunk_index,
                        line: line_index,
                    });
                    let number = new_no;
                    new_no += 1;
                    (
                        DiffLine {
                            kind: DiffKind::Added,
                            old_no: None,
                            new_no: Some(number),
                            text,
                        },
                        PatchRow::Changed {
                            hunk: hunk_index,
                            line: line_index,
                        },
                    )
                }
                '-' => {
                    deletions += 1;
                    changed.push(LineRef {
                        hunk: hunk_index,
                        line: line_index,
                    });
                    let number = old_no;
                    old_no += 1;
                    (
                        DiffLine {
                            kind: DiffKind::Removed,
                            old_no: Some(number),
                            new_no: None,
                            text,
                        },
                        PatchRow::Changed {
                            hunk: hunk_index,
                            line: line_index,
                        },
                    )
                }
                ' ' => {
                    let old = old_no;
                    old_no += 1;
                    let new = new_no;
                    new_no += 1;
                    (
                        DiffLine {
                            kind: DiffKind::Context,
                            old_no: Some(old),
                            new_no: Some(new),
                            text,
                        },
                        PatchRow::Other,
                    )
                }
                _ => (
                    DiffLine {
                        kind: DiffKind::Context,
                        old_no: None,
                        new_no: None,
                        text,
                    },
                    PatchRow::Other,
                ),
            };
            lines.push(diff_line);
            rows.push(row);
            if line.no_newline {
                lines.push(DiffLine {
                    kind: DiffKind::Context,
                    old_no: None,
                    new_no: None,
                    text: "\\ No newline at end of file".to_string(),
                });
                rows.push(PatchRow::Other);
            }
        }
    }
    HunkRows {
        lines,
        rows,
        changed,
        additions,
        deletions,
    }
}

/// Load a tracked work-tree diff from git and build both the display rows and
/// the parsed patch data used by hunk/line actions.
pub fn load_patch_diff(
    root: &Path,
    source: PatchSource,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
) -> Result<DiffLoad, GitError> {
    let loaded = load_patch(root, source, path)?;
    let old_rel = old_path
        .filter(|old| *old != path)
        .map(|old| old.display_lossy());
    let (file, patch) = build_patch_diff(source, loaded, &path.display_lossy(), old_rel);
    Ok(DiffLoad {
        file,
        patch: Some(patch),
    })
}

/// Load a non-git-patch work-tree pair (untracked or conflicted) through the
/// similar-based renderer and attach a whole-file-only reason placeholder.
pub fn load_placeholder_diff(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
    source: PatchSource,
    reason: WholeFileReason,
) -> Result<DiffLoad, GitError> {
    let file = pair_file_diff(root, pair, path, old_path, context)?;
    Ok(DiffLoad {
        file,
        patch: Some(PatchView::placeholder(source, reason)),
    })
}

/// Load a read-only revision pair (no patch actions).
pub fn load_revision_diff(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<DiffLoad, GitError> {
    let file = pair_file_diff(root, pair, path, old_path, context)?;
    Ok(DiffLoad { file, patch: None })
}

/// Rows for a pair: whole-file via `similar`, unless a side hit the 64 KiB
/// read cap. A file too large to load whole still gets a real diff, because
/// `git diff` returns only the changed lines plus three lines of context.
fn pair_file_diff(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<Option<FileDiff>, GitError> {
    let loaded = diff_pair_sides(root, pair, path, old_path, context)?;
    if !loaded.truncated {
        return Ok(loaded.file);
    }
    // A pair git cannot name (for example a rename whose old path is gone)
    // must not turn the whole view into an error: fall back to the summary.
    let loaded = match load_pair_patch(root, pair, path, old_path) {
        Ok(patch) => Some(patch),
        Err(err) => {
            tracing::warn!(
                error = %err,
                path = %path.display_lossy(),
                pair = ?pair,
                "pair diff unavailable; showing a summary row"
            );
            None
        }
    };
    let diff = loaded.and_then(|patch| read_only_file_diff(patch, path, old_path));
    Ok(Some(diff.unwrap_or_else(|| {
        summary_diff(
            path.display_lossy(),
            old_path
                .filter(|old| *old != path)
                .map(|old| old.display_lossy()),
            OVERSIZE_SUMMARY,
        )
    })))
}

const OVERSIZE_SUMMARY: &str = "file larger than 64 KiB — not shown";

/// Rows for a read-only view built from parsed git hunks. Real hunks win over
/// a whole-file header flag: a rename or mode change that also edits text
/// still shows its lines. Without any hunk, one summary row explains why, and
/// no output at all means the sides are identical.
fn read_only_file_diff(
    loaded: LoadedPatch,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
) -> Option<FileDiff> {
    let LoadedPatch {
        parsed, truncated, ..
    } = loaded;
    let rel = path.display_lossy();
    let old_rel = old_path
        .filter(|old| *old != path)
        .map(|old| old.display_lossy());
    let mut rows = hunk_rows(&parsed);
    if truncated {
        rows.lines.push(summary_row(READ_ONLY_TRUNCATED));
    }
    if rows.lines.is_empty() {
        let reason = parsed.whole_file?;
        return Some(summary_diff(rel, old_rel, read_only_summary(reason)));
    }
    Some(FileDiff {
        rel,
        old_rel,
        lines: rows.lines,
        additions: rows.additions,
        deletions: rows.deletions,
    })
}

const READ_ONLY_TRUNCATED: &str = "diff larger than 4 MiB — earlier hunks only";

/// Reason text for views without staging actions.
fn read_only_summary(reason: WholeFileReason) -> &'static str {
    match reason {
        WholeFileReason::Binary => "binary file",
        WholeFileReason::Large => READ_ONLY_TRUNCATED,
        WholeFileReason::ModeOnly => "mode change only",
        WholeFileReason::RenameOrCopy => "rename/copy — no content change",
        WholeFileReason::Submodule => "submodule",
        WholeFileReason::Conflicted => "conflicted file",
        WholeFileReason::Untracked => "untracked file",
        WholeFileReason::NoTextHunks => "no text changes",
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|b| *b == 0)
}

/// Keep one textual row safe for the terminal, matching the file viewer's
/// tab/control-character treatment.
fn sanitize_line(raw: &str) -> String {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn emit_change(
    lines: &mut Vec<DiffLine>,
    additions: &mut usize,
    deletions: &mut usize,
    change: Change<&str>,
) {
    let kind = match change.tag() {
        ChangeTag::Equal => DiffKind::Context,
        ChangeTag::Insert => {
            *additions += 1;
            DiffKind::Added
        }
        ChangeTag::Delete => {
            *deletions += 1;
            DiffKind::Removed
        }
    };
    lines.push(DiffLine {
        kind,
        old_no: change.old_index().map(|i| i + 1),
        new_no: change.new_index().map(|i| i + 1),
        text: sanitize_line(change.value()),
    });
}

/// Build the diff rows for `old` and `new` with optional hunk folding.
/// `context: None` keeps the whole file inline (Tab2 behavior); `Some(n)`
/// emits unified-diff hunks with `n` lines of context.
pub fn diff_text_with_context(
    rel: &str,
    old: &str,
    new: &str,
    context: Option<usize>,
) -> Option<FileDiff> {
    if old == new {
        return None;
    }
    let mut config = TextDiff::configure();
    config
        .algorithm(Algorithm::Patience)
        .indent_heuristic(true)
        .timeout(DIFF_TIMEOUT);
    let diff = config.diff_lines(old, new);

    let mut lines = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;
    match context {
        None => {
            for change in diff.iter_all_changes() {
                emit_change(&mut lines, &mut additions, &mut deletions, change);
            }
        }
        Some(context) => {
            for group in diff.grouped_ops(context) {
                let Some(first) = group.first() else {
                    continue;
                };
                let last = group.last().expect("non-empty group");
                let old_count = last.old_range().end - first.old_range().start;
                let new_count = last.new_range().end - first.new_range().start;
                let old_start = if old_count == 0 {
                    first.old_range().start
                } else {
                    first.old_range().start + 1
                };
                let new_start = if new_count == 0 {
                    first.new_range().start
                } else {
                    first.new_range().start + 1
                };
                lines.push(DiffLine {
                    kind: DiffKind::HunkHeader,
                    old_no: None,
                    new_no: None,
                    text: format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"),
                });
                for op in &group {
                    for change in diff.iter_changes(op) {
                        emit_change(&mut lines, &mut additions, &mut deletions, change);
                    }
                }
            }
        }
    }
    if additions == 0 && deletions == 0 {
        return None;
    }
    Some(FileDiff {
        rel: rel.to_string(),
        old_rel: None,
        lines,
        additions,
        deletions,
    })
}

/// Build the whole-file diff rows for `old` and `new` (no hunk folding).
pub fn diff_text(rel: &str, old: &str, new: &str) -> Option<FileDiff> {
    diff_text_with_context(rel, old, new, None)
}

fn summary_diff(rel: String, old_rel: Option<String>, text: &str) -> FileDiff {
    FileDiff {
        rel,
        old_rel,
        lines: vec![DiffLine {
            kind: DiffKind::Summary,
            old_no: None,
            new_no: None,
            text: text.to_string(),
        }],
        additions: 0,
        deletions: 0,
    }
}

/// Diff one file between a [`DiffPair`]'s sides. Returns `Ok(None)` when the
/// two sides are identical. Binary files return a single summary row. A side
/// over the 64 KiB read cap is diffed with `git diff` instead (see
/// [`pair_file_diff`]). `old_path` carries the previous path for renames.
pub fn diff_pair(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<Option<FileDiff>, GitError> {
    pair_file_diff(root, pair, path, old_path, context)
}

struct SideDiff {
    file: Option<FileDiff>,
    /// At least one side hit the 64 KiB read cap, so the whole-file compare
    /// could not decide whether the sides differ.
    truncated: bool,
}

fn diff_pair_sides(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<SideDiff, GitError> {
    let old_side_path = old_path.unwrap_or(path);
    let old = load_side(root, &pair.old, old_side_path)?;
    let new = load_side(root, &pair.new, path)?;
    let rel = path.display_lossy();
    let old_rel = old_path
        .filter(|old| *old != path)
        .map(|old| old.display_lossy());
    if looks_binary(&old.bytes) || looks_binary(&new.bytes) {
        return Ok(SideDiff {
            file: Some(summary_diff(rel, old_rel, "binary file")),
            truncated: false,
        });
    }
    if old.truncated || new.truncated {
        return Ok(SideDiff {
            file: None,
            truncated: true,
        });
    }
    if old.bytes == new.bytes {
        return Ok(SideDiff {
            file: None,
            truncated: false,
        });
    }
    let old_text = String::from_utf8_lossy(&old.bytes);
    let new_text = String::from_utf8_lossy(&new.bytes);
    let mut diff = diff_text_with_context(&rel, &old_text, &new_text, context);
    if let Some(diff) = diff.as_mut() {
        diff.old_rel = old_rel;
    }
    Ok(SideDiff {
        file: diff,
        truncated: false,
    })
}

/// Legacy Tab2 entry point: diff the file at `path` against its HEAD blob
/// using `DiffPair { Rev(HEAD), WorkTree }` and whole-file rows. Returns
/// `None` when unchanged, outside a Git repository, binary/non-UTF-8, missing
/// on disk, or when a Git probe fails.
pub fn file_diff(path: &Path) -> Option<FileDiff> {
    let parent = path.parent()?;
    let name = path.file_name()?.to_str()?;
    let top = GitCommand::read(parent, ["rev-parse", "--show-toplevel"])
        .timeout(TAB2_GIT_TIMEOUT)
        .run()
        .ok()?;
    let root = PathBuf::from(String::from_utf8(top.stdout).ok()?.trim());
    let prefix = GitCommand::read(parent, ["rev-parse", "--show-prefix"])
        .timeout(TAB2_GIT_TIMEOUT)
        .run()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .unwrap_or_default();
    let rel_str = format!("{}{}", prefix.trim_end_matches(['\r', '\n']), name);
    let rel = RepoPath::new(&rel_str).ok()?;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let head = GitCommand::read(&root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TAB2_GIT_TIMEOUT)
        .run()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| Oid::new(text.trim()).ok());
    let pair = DiffPair {
        old: head.map(DiffSide::Rev).unwrap_or(DiffSide::Empty),
        new: DiffSide::WorkTree,
    };
    let old = load_side_with_timeout(&root, &pair.old, &rel, TAB2_GIT_TIMEOUT)
        .map(|blob| blob.bytes)
        .unwrap_or_default();
    let new = load_side_with_timeout(&root, &pair.new, &rel, TAB2_GIT_TIMEOUT)
        .ok()?
        .bytes;
    if old == new {
        return None;
    }
    if looks_binary(&old) || looks_binary(&new) {
        return None;
    }
    let old_text = String::from_utf8_lossy(&old);
    let new_text = String::from_utf8_lossy(&new);
    diff_text_with_context(&rel_str, &old_text, &new_text, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_text_marks_context_added_and_removed_with_line_numbers() {
        let old = "one\ntwo\nthree\n";
        let new = "one\nTWO\nthree\nfour\n";
        let diff = diff_text("a.txt", old, new).expect("diff");
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 1);
        let removed = diff
            .lines
            .iter()
            .find(|line| line.kind == DiffKind::Removed)
            .unwrap();
        assert_eq!(removed.old_no, Some(2));
        assert_eq!(removed.new_no, None);
        assert_eq!(removed.text, "two");
        let added: Vec<_> = diff
            .lines
            .iter()
            .filter(|line| line.kind == DiffKind::Added)
            .collect();
        assert_eq!(added.len(), 2);
        assert_eq!(added[0].new_no, Some(2));
        assert_eq!(added[0].text, "TWO");
        assert_eq!(added[1].new_no, Some(4));
        assert_eq!(added[1].text, "four");
        assert!(diff_text("a.txt", "same\n", "same\n").is_none());
    }

    #[test]
    fn diff_text_keeps_unchanged_regions_inline_instead_of_folding() {
        let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let mut new_lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        new_lines[14] = "line 15 changed".to_string();
        let new = format!("{}\n", new_lines.join("\n"));
        let diff = diff_text("big.txt", &old, &new).expect("diff");
        // 30 unchanged/replaced lines plus one added replacement line.
        assert_eq!(diff.lines.len(), 31);
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 1);
        for line in 1..=30 {
            if line == 15 {
                continue;
            }
            assert!(
                diff.lines
                    .iter()
                    .any(|row| row.text == format!("line {line}")),
                "unchanged line {line} should stay in the diff"
            );
        }
    }

    #[test]
    fn hunk_folding_emits_context_three_hunks() {
        let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let mut new_lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        new_lines[14] = "line 15 changed".to_string();
        let new = format!("{}\n", new_lines.join("\n"));
        let diff = diff_text_with_context("big.txt", &old, &new, Some(3)).expect("diff");
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        assert_eq!(diff.lines[0].kind, DiffKind::HunkHeader);
        assert_eq!(diff.lines[0].text, "@@ -12,7 +12,7 @@");
        assert!(
            !diff.lines.iter().any(|line| line.text == "line 1"),
            "far context must be folded away"
        );
        let context_lines = diff
            .lines
            .iter()
            .filter(|line| line.kind == DiffKind::Context)
            .count();
        assert_eq!(context_lines, 6, "3 lines of context on each side");
    }

    #[test]
    fn tab2_file_diff_pins_whole_file_rows() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        std::fs::write(root.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        std::fs::write(root.join("notes.txt"), "one\nTWO\nthree\nfour\n").unwrap();
        let diff = file_diff(&root.join("notes.txt")).expect("diff");
        assert_eq!(diff.rel, "notes.txt");
        assert_eq!(diff.old_rel, None);
        assert_eq!((diff.additions, diff.deletions), (2, 1));
        let rows: Vec<(DiffKind, Option<usize>, Option<usize>, &str)> = diff
            .lines
            .iter()
            .map(|line| (line.kind, line.old_no, line.new_no, line.text.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (DiffKind::Context, Some(1), Some(1), "one"),
                (DiffKind::Removed, Some(2), None, "two"),
                (DiffKind::Added, None, Some(2), "TWO"),
                (DiffKind::Context, Some(3), Some(3), "three"),
                (DiffKind::Added, None, Some(4), "four"),
            ]
        );
    }

    fn git_ok() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git must run");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    #[test]
    fn file_diff_reads_head_and_working_tree() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        assert!(file_diff(&root.join("notes.txt")).is_none());
        std::fs::write(root.join("notes.txt"), "one\nTWO\nthree\n").unwrap();
        let diff = file_diff(&root.join("notes.txt")).expect("modified diff");
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 1);
        assert!(diff.rel.ends_with("notes.txt"));
        // A subdirectory path resolves relative to the repo root as well.
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/u.txt"), "u\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "sub"]);
        std::fs::write(root.join("sub/u.txt"), "u\nv\n").unwrap();
        let sub = file_diff(&root.join("sub/u.txt")).expect("sub diff");
        assert_eq!(sub.additions, 1);
        // Untracked file compares against an empty baseline.
        std::fs::write(root.join("new.txt"), "hello\n").unwrap();
        let untracked = file_diff(&root.join("new.txt")).expect("untracked diff");
        assert_eq!(untracked.additions, 1);
    }

    #[test]
    fn pair_diff_supports_every_side_and_summaries() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        let head = Oid::new(
            String::from_utf8(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
            .trim(),
        )
        .unwrap();
        let path = RepoPath::new("a.txt").unwrap();

        // Working tree vs index (unstaged).
        std::fs::write(root.join("a.txt"), "one\nTWO\n").unwrap();
        let unstaged = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Index,
                new: DiffSide::WorkTree,
            },
            &path,
            None,
            Some(3),
        )
        .unwrap()
        .expect("unstaged diff");
        assert_eq!((unstaged.additions, unstaged.deletions), (1, 1));

        // Index vs HEAD (staged).
        run_git(root, &["add", "a.txt"]);
        let staged = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Rev(head.clone()),
                new: DiffSide::Index,
            },
            &path,
            None,
            None,
        )
        .unwrap()
        .expect("staged diff");
        assert_eq!((staged.additions, staged.deletions), (1, 1));

        // Commit vs empty (root commit content as additions).
        let root_diff = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::Rev(head.clone()),
            },
            &path,
            None,
            None,
        )
        .unwrap()
        .expect("empty vs rev");
        assert_eq!((root_diff.additions, root_diff.deletions), (2, 0));

        // Identical sides -> None.
        assert!(
            diff_pair(
                root,
                &DiffPair {
                    old: DiffSide::Rev(head.clone()),
                    new: DiffSide::Rev(head.clone()),
                },
                &path,
                None,
                None,
            )
            .unwrap()
            .is_none()
        );

        // Binary -> summary row.
        std::fs::write(root.join("bin.dat"), b"\x00\x01\x02").unwrap();
        let bin_path = RepoPath::new("bin.dat").unwrap();
        let binary = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Index,
                new: DiffSide::WorkTree,
            },
            &bin_path,
            None,
            None,
        )
        .unwrap()
        .expect("binary summary");
        assert_eq!(binary.lines.len(), 1);
        assert_eq!(binary.lines[0].kind, DiffKind::Summary);
        assert_eq!(binary.lines[0].text, "binary file");

        // Oversize (>64 KiB) -> summary row.
        let big: String = (0..70_000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.join("big.txt"), &big).unwrap();
        let big_path = RepoPath::new("big.txt").unwrap();
        let oversize = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Index,
                new: DiffSide::WorkTree,
            },
            &big_path,
            None,
            None,
        )
        .unwrap()
        .expect("oversize summary");
        assert_eq!(oversize.lines.len(), 1);
        assert_eq!(oversize.lines[0].kind, DiffKind::Summary);
        assert_eq!(
            oversize.lines[0].text,
            "file larger than 64 KiB — not shown"
        );
    }

    #[test]
    fn pair_diff_rename_header_data() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        std::fs::write(root.join("old.txt"), "one\ntwo\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        run_git(root, &["mv", "old.txt", "new.txt"]);
        std::fs::write(root.join("new.txt"), "one\ntwo\nthree\n").unwrap();
        run_git(root, &["add", "new.txt"]);
        let head = Oid::new(
            String::from_utf8(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
            .trim(),
        )
        .unwrap();
        let old_path = RepoPath::new("old.txt").unwrap();
        let new_path = RepoPath::new("new.txt").unwrap();
        let diff = diff_pair(
            root,
            &DiffPair {
                old: DiffSide::Rev(head),
                new: DiffSide::Index,
            },
            &new_path,
            Some(&old_path),
            None,
        )
        .unwrap()
        .expect("rename diff");
        assert_eq!(diff.old_rel.as_deref(), Some("old.txt"));
        assert_eq!(diff.rel, "new.txt");
        assert_eq!(diff.header_path(), "old.txt → new.txt");
        assert_eq!((diff.additions, diff.deletions), (1, 0));
    }

    #[test]
    fn load_patch_diff_renders_git_hunks_for_work_tree_pairs() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        run_git(root, &["config", "core.autocrlf", "false"]);
        let base: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.join("f.txt"), &base).unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        let changed: String = (1..=30)
            .map(|n| match n {
                2 => "line 2 changed\n".to_string(),
                15 => "line 15 changed\n".to_string(),
                28 => "line 28 changed\n".to_string(),
                _ => format!("line {n}\n"),
            })
            .collect();
        std::fs::write(root.join("f.txt"), &changed).unwrap();
        let path = RepoPath::new("f.txt").unwrap();
        let loaded =
            load_patch_diff(root, PatchSource::Unstaged, &path, None).expect("work-tree diff");
        let file = loaded.file.expect("file diff");
        assert_eq!(file.rel, "f.txt");
        assert_eq!(file.old_rel, None);
        assert_eq!((file.additions, file.deletions), (3, 3));
        let headers: Vec<&str> = file
            .lines
            .iter()
            .filter(|line| line.kind == DiffKind::HunkHeader)
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(headers.len(), 3, "three hunks from git diff");
        let raw = std::process::Command::new("git")
            .current_dir(root)
            .args(["diff", "--no-color", "--no-ext-diff", "-U3", "--", "f.txt"])
            .output()
            .unwrap();
        let raw_text = String::from_utf8_lossy(&raw.stdout);
        let git_headers: Vec<&str> = raw_text
            .lines()
            .filter(|line| line.starts_with("@@ "))
            .collect();
        assert_eq!(headers, git_headers, "exact git hunk headers");
        assert_eq!(file.lines[0].kind, DiffKind::HunkHeader);
        assert_eq!(file.lines[1].kind, DiffKind::Context);
        assert_eq!(file.lines[1].new_no, Some(1));

        let patch = loaded.patch.expect("patch data");
        assert_eq!(patch.source, PatchSource::Unstaged);
        assert!(!patch.hash.is_empty());
        assert!(patch.has_hunks());
        assert_eq!(patch.rows.len(), file.lines.len());
        assert_eq!(patch.changed.len(), 6);
        let hunk_rows = patch
            .rows
            .iter()
            .filter(|row| matches!(row, PatchRow::Hunk { .. }))
            .count();
        assert_eq!(hunk_rows, 3);
        let changed_rows = patch
            .rows
            .iter()
            .filter(|row| matches!(row, PatchRow::Changed { .. }))
            .count();
        assert_eq!(changed_rows, 6);
        for line in &patch.changed {
            let (origin, text) = patch.line_text(*line).expect("changed line text");
            assert!(matches!(origin, '+' | '-'), "{origin}");
            if origin == '+' {
                assert!(text.contains("changed"), "{text}");
            } else {
                assert!(text.starts_with("line "), "{text}");
            }
        }

        // Staged side renders from `git diff --cached` and keeps its own
        // patch source.
        run_git(root, &["add", "f.txt"]);
        let staged = load_patch_diff(root, PatchSource::Staged, &path, None).expect("staged diff");
        let staged_file = staged.file.expect("staged file diff");
        assert_eq!((staged_file.additions, staged_file.deletions), (3, 3));
        let staged_patch = staged.patch.expect("staged patch");
        assert_eq!(staged_patch.source, PatchSource::Staged);
        assert!(staged_patch.has_hunks());
        assert_eq!(
            staged_file
                .lines
                .iter()
                .filter(|line| line.kind == DiffKind::HunkHeader)
                .count(),
            3,
            "staged diff keeps the same three hunks"
        );
    }

    #[test]
    fn load_patch_diff_reports_whole_file_reasons_and_placeholders() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        std::fs::write(root.join("bin.dat"), b"a\0b").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "init"]);
        std::fs::write(root.join("bin.dat"), b"a\0c").unwrap();
        let bin_path = RepoPath::new("bin.dat").unwrap();
        let binary = load_patch_diff(root, PatchSource::Unstaged, &bin_path, None).unwrap();
        let file = binary.file.expect("binary summary");
        assert_eq!(file.lines.len(), 1);
        assert_eq!(file.lines[0].kind, DiffKind::Summary);
        assert_eq!(file.lines[0].text, "binary file — stage the whole file");
        let patch = binary.patch.expect("binary patch placeholder");
        assert_eq!(patch.whole_file, Some(WholeFileReason::Binary));
        assert!(!patch.has_hunks());

        // Untracked and conflicted pairs keep the similar renderer and carry
        // a whole-file reason placeholder.
        std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
        let u_path = RepoPath::new("u.txt").unwrap();
        let pair = DiffPair {
            old: DiffSide::Empty,
            new: DiffSide::WorkTree,
        };
        let untracked = load_placeholder_diff(
            root,
            &pair,
            &u_path,
            None,
            Some(3),
            PatchSource::Unstaged,
            WholeFileReason::Untracked,
        )
        .unwrap();
        assert!(untracked.file.is_some());
        let patch = untracked.patch.unwrap();
        assert_eq!(patch.whole_file, Some(WholeFileReason::Untracked));
        assert!(!patch.has_hunks());

        // Mode-only change.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(root.join("script.sh"), "#!/bin/sh\n").unwrap();
            run_git(root, &["add", "script.sh"]);
            run_git(root, &["commit", "-m", "script"]);
            let mode = std::fs::metadata(root.join("script.sh"))
                .unwrap()
                .permissions()
                .mode();
            std::fs::set_permissions(
                root.join("script.sh"),
                std::fs::Permissions::from_mode(mode | 0o111),
            )
            .unwrap();
            let mode_path = RepoPath::new("script.sh").unwrap();
            let mode_diff = load_patch_diff(root, PatchSource::Unstaged, &mode_path, None).unwrap();
            assert_eq!(
                mode_diff.patch.unwrap().whole_file,
                Some(WholeFileReason::ModeOnly)
            );
            assert_eq!(
                mode_diff.file.unwrap().lines[0].text,
                "mode change only — stage the whole file"
            );
        }
    }

    #[test]
    fn patch_view_selection_toggle_extend_cursor_and_hunk() {
        use rex_explorer_core::git::patch::{LoadedPatch, parse_diff};
        let raw = b"diff --git a/f.txt b/f.txt\nindex 1111111..2222222 100644\n--- a/f.txt\n+++ b/f.txt\n@@ -1,4 +1,4 @@\n a\n-b\n+B\n-c\n+C\n@@ -10,2 +10,2 @@\n-x\n+X\n y\n";
        let parsed = parse_diff(raw).unwrap();
        let loaded = LoadedPatch {
            parsed,
            hash: "hash".into(),
            truncated: false,
        };
        let (file, mut patch) = build_patch_diff(PatchSource::Unstaged, loaded, "f.txt", None);
        let file = file.expect("file diff");
        assert_eq!(file.lines.len(), 10);
        assert_eq!(
            patch.rows,
            vec![
                PatchRow::Hunk { index: 0 },
                PatchRow::Other,
                PatchRow::Changed { hunk: 0, line: 1 },
                PatchRow::Changed { hunk: 0, line: 2 },
                PatchRow::Changed { hunk: 0, line: 3 },
                PatchRow::Changed { hunk: 0, line: 4 },
                PatchRow::Hunk { index: 1 },
                PatchRow::Changed { hunk: 1, line: 0 },
                PatchRow::Changed { hunk: 1, line: 1 },
                PatchRow::Other,
            ]
        );
        assert_eq!(patch.changed.len(), 6);
        patch.default_cursor();
        let first = LineRef { hunk: 0, line: 1 };
        assert_eq!(patch.cursor, Some(first));
        assert!(patch.toggle_line(first));
        assert!(patch.selected.contains(&first));
        assert_eq!(patch.anchor, Some(first));
        assert!(patch.toggle_line(first));
        assert!(patch.selected.is_empty());

        assert!(patch.toggle_line(first));
        let fourth = LineRef { hunk: 0, line: 4 };
        assert!(patch.extend_to(fourth));
        assert_eq!(patch.selected.len(), 4, "range extends through hunk 0");
        assert!(patch.selected.contains(&fourth));
        assert!(patch.move_cursor(1));
        assert_eq!(patch.cursor, Some(LineRef { hunk: 1, line: 0 }));
        assert!(patch.select_hunk_at_cursor());
        assert_eq!(
            patch.selected,
            [LineRef { hunk: 1, line: 0 }, LineRef { hunk: 1, line: 1 }]
                .into_iter()
                .collect()
        );
        assert_eq!(
            patch.selection_or_hunk(),
            Some((
                1,
                vec![LineRef { hunk: 1, line: 0 }, LineRef { hunk: 1, line: 1 }]
            ))
        );
        assert!(patch.clear_selection());
        assert!(!patch.clear_selection());
        assert_eq!(
            patch.selection_or_hunk(),
            Some((
                1,
                vec![LineRef { hunk: 1, line: 0 }, LineRef { hunk: 1, line: 1 }]
            )),
            "no selection falls back to the hunk under the cursor"
        );
        patch.set_cursor_hunk(0);
        assert_eq!(patch.cursor, Some(LineRef { hunk: 0, line: 1 }));
    }
}

#[cfg(test)]
mod over_cap_tests {
    use super::*;

    fn git_ok() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_git(root: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
            .current_dir(root)
            .args(args)
            .output()
            .expect("git must run");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    fn rev(root: &Path, name: &str) -> Oid {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args(["rev-parse", name])
            .output()
            .unwrap();
        Oid::new(String::from_utf8_lossy(&out.stdout).trim()).unwrap()
    }

    fn numbered(count: usize) -> String {
        (1..=count).map(|n| format!("line {n}\n")).collect()
    }

    const CHANGED: &str = "line 6000";

    fn has_line(file: &FileDiff, kind: DiffKind, text: &str) -> bool {
        file.lines
            .iter()
            .any(|line| line.kind == kind && line.text == text)
    }

    #[test]
    fn revision_diff_shows_hunks_for_a_file_over_the_read_cap() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        let base = numbered(12_000);
        std::fs::write(root.join("big.txt"), &base).unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "base"]);
        let first = rev(root, "HEAD");
        std::fs::write(
            root.join("big.txt"),
            base.replace(CHANGED, "line 6000 edited"),
        )
        .unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "edit"]);
        let second = rev(root, "HEAD");
        let path = RepoPath::new("big.txt").unwrap();

        let load = load_revision_diff(
            root,
            &DiffPair {
                old: DiffSide::Rev(first),
                new: DiffSide::Rev(second),
            },
            &path,
            None,
            None,
        )
        .unwrap();
        let file = load.file.expect("a real diff, not a summary");
        let text: Vec<_> = file.lines.iter().map(|line| line.text.as_str()).collect();
        assert!(has_line(&file, DiffKind::Removed, "line 6000"), "{text:?}");
        assert!(
            has_line(&file, DiffKind::Added, "line 6000 edited"),
            "{text:?}"
        );
        assert!(
            !text.iter().any(|line| line.contains("not shown")),
            "{text:?}"
        );
        assert!(load.patch.is_none(), "revision views carry no patch state");
    }

    #[test]
    fn over_cap_work_tree_file_keeps_hunk_actions_when_they_fit() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        let base = numbered(12_000);
        std::fs::write(root.join("big.txt"), &base).unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "base"]);
        std::fs::write(
            root.join("big.txt"),
            base.replace(CHANGED, "line 6000 edited"),
        )
        .unwrap();
        let path = RepoPath::new("big.txt").unwrap();

        let load = load_patch_diff(root, PatchSource::Unstaged, &path, None).unwrap();
        let file = load.file.expect("diff rows");
        let text: Vec<_> = file.lines.iter().map(|line| line.text.as_str()).collect();
        assert!(has_line(&file, DiffKind::Removed, "line 6000"), "{text:?}");
        assert!(
            has_line(&file, DiffKind::Added, "line 6000 edited"),
            "{text:?}"
        );
        let patch = load.patch.expect("patch view");
        assert_eq!(
            patch.whole_file, None,
            "a diff that fits stays line-actionable"
        );
        assert!(patch.has_hunks());
    }

    #[test]
    fn over_cap_pair_git_cannot_name_falls_back_to_a_summary_row() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        run_git(root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
        let head = rev(root, "HEAD");
        std::fs::write(root.join("moved.txt"), numbered(12_000)).unwrap();
        let path = RepoPath::new("moved.txt").unwrap();
        let old_path = RepoPath::new("gone.txt").unwrap();

        // The old path never existed in HEAD, so the blob form git needs for
        // an over-cap rename fails. The view must still render one row.
        let load = load_revision_diff(
            root,
            &DiffPair {
                old: DiffSide::Rev(head),
                new: DiffSide::WorkTree,
            },
            &path,
            Some(&old_path),
            None,
        )
        .unwrap();
        let file = load.file.expect("summary row, not an error");
        assert_eq!(file.lines.len(), 1);
        assert_eq!(file.lines[0].kind, DiffKind::Summary);
        assert_eq!(file.lines[0].text, OVERSIZE_SUMMARY);
        assert_eq!(file.old_rel.as_deref(), Some("gone.txt"));
    }

    #[test]
    fn untracked_over_cap_file_still_shows_its_content() {
        if !git_ok() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git(root, &["init"]);
        run_git(root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
        let base = numbered(12_000);
        std::fs::write(root.join("loose.txt"), &base).unwrap();
        let path = RepoPath::new("loose.txt").unwrap();
        let load = load_placeholder_diff(
            root,
            &DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::WorkTree,
            },
            &path,
            None,
            Some(3),
            PatchSource::Unstaged,
            WholeFileReason::Untracked,
        )
        .unwrap();
        let file = load.file.expect("rows for an untracked file");
        assert_eq!(file.additions, 12_000);
        assert_eq!(file.deletions, 0);
        assert!(
            file.lines.iter().any(|line| line.text == "line 6000"),
            "content beyond the whole-file cap still renders"
        );
        let patch = load.patch.unwrap();
        assert_eq!(patch.whole_file, Some(WholeFileReason::Untracked));
        assert!(!patch.has_hunks());
    }
}

#[cfg(test)]
mod truncated_patch_tests {
    use super::*;
    use rex_explorer_core::git::patch::parse_diff;

    fn loaded(raw: &[u8], truncated: bool) -> LoadedPatch {
        LoadedPatch {
            parsed: parse_diff(raw).unwrap(),
            hash: "hash".into(),
            truncated,
        }
    }

    const TWO_HUNKS: &[u8] = b"diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n a\n-b\n+B\n@@ -10,2 +10,2 @@\n-x\n+X\n y\n";

    #[test]
    fn truncated_patch_keeps_hunks_shows_a_note_and_disables_line_actions() {
        let (file, patch) = build_patch_diff(
            PatchSource::Unstaged,
            loaded(TWO_HUNKS, true),
            "f.txt",
            None,
        );
        let file = file.expect("rows");
        assert_eq!(file.additions, 2);
        assert_eq!(file.deletions, 2);
        assert_eq!(file.lines.len(), patch.rows.len(), "rows stay 1:1");
        assert_eq!(file.lines.last().unwrap().kind, DiffKind::Summary);
        assert_eq!(
            file.lines.last().unwrap().text,
            WholeFileReason::Large.message()
        );
        assert_eq!(patch.whole_file, Some(WholeFileReason::Large));
        assert!(!patch.has_hunks(), "line actions must be disabled");
    }

    #[test]
    fn truncated_revision_view_appends_the_truncation_note() {
        let path = RepoPath::new("f.txt").unwrap();
        let file = read_only_file_diff(loaded(TWO_HUNKS, true), &path, None).expect("rows");
        assert_eq!(file.lines.last().unwrap().kind, DiffKind::Summary);
        assert!(file.lines.last().unwrap().text.contains("4 MiB"));
        assert!(
            file.lines.iter().any(|line| line.text == "B"),
            "hunks that arrived still render"
        );
    }

    #[test]
    fn truncated_output_without_hunks_reports_the_cap_not_a_missing_diff() {
        let raw = b"diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n";
        let mut patch = loaded(raw, true);
        patch.parsed.whole_file = Some(WholeFileReason::Large);
        let path = RepoPath::new("f.txt").unwrap();
        let file = read_only_file_diff(patch, &path, None).expect("summary");
        assert_eq!(file.lines.len(), 1);
        assert!(file.lines[0].text.contains("4 MiB"), "{:?}", file.lines[0]);
    }
}
