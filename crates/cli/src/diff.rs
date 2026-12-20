//! File diffs for the viewer and the Git workspace.
//!
//! The line diff itself comes from `similar` (Patience + indent heuristic);
//! this module loads the two sides through `core::git` (bounded executor),
//! folds hunks when asked, and turns the change stream into displayable rows.
//! The legacy [`file_diff`] entry point keeps Tab2's working-tree-vs-HEAD
//! behavior unchanged.

use std::path::{Path, PathBuf};
use std::time::Duration;

use similar::{Algorithm, Change, ChangeTag, TextDiff};

use rex_explorer_core::git::GitError;
pub use rex_explorer_core::git::diff::{DiffPair, DiffSide};
use rex_explorer_core::git::diff::{load_side, load_side_with_timeout};
use rex_explorer_core::git::exec::GitCommand;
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
/// two sides are identical. Binary and over-limit files return a single
/// summary row. `old_path` carries the previous path for renames.
pub fn diff_pair(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<Option<FileDiff>, GitError> {
    let old_side_path = old_path.unwrap_or(path);
    let old = load_side(root, &pair.old, old_side_path)?;
    let new = load_side(root, &pair.new, path)?;
    let rel = path.display_lossy();
    let old_rel = old_path
        .filter(|old| *old != path)
        .map(|old| old.display_lossy());
    if looks_binary(&old.bytes) || looks_binary(&new.bytes) {
        return Ok(Some(summary_diff(rel, old_rel, "binary file")));
    }
    if old.truncated || new.truncated {
        return Ok(Some(summary_diff(
            rel,
            old_rel,
            "file larger than 64 KiB — not shown",
        )));
    }
    if old.bytes == new.bytes {
        return Ok(None);
    }
    let old_text = String::from_utf8_lossy(&old.bytes);
    let new_text = String::from_utf8_lossy(&new.bytes);
    let mut diff = diff_text_with_context(&rel, &old_text, &new_text, context);
    if let Some(diff) = diff.as_mut() {
        diff.old_rel = old_rel;
    }
    Ok(diff)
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
}
