//! Read-only "working tree vs HEAD" diffs for the file viewer.
//!
//! The line diff itself comes from `similar` (Patience + indent heuristic);
//! this module only finds the Git repository, reads the HEAD blob and the
//! current file, and turns the change stream into displayable rows. Every
//! Git probe is bounded and non-interactive; anything that cannot be read
//! degrades to `None` so the viewer falls back to the normal file view.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use similar::{Algorithm, ChangeTag, TextDiff};

use crate::panel::MAX_FILE_BYTES;

/// Hard upper bound for one Git probe.
const GIT_TIMEOUT: Duration = Duration::from_millis(800);
/// Wall-clock cap for one text diff; `similar` falls back to an approximate
/// edit script if a pathological file would otherwise take too long.
const DIFF_TIMEOUT: Duration = Duration::from_millis(250);

/// What one row of the diff view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Added,
    Removed,
}

/// One display row in a file diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    /// 1-based old (HEAD) line number; absent on insertions and hunk headers.
    pub old_no: Option<usize>,
    /// 1-based new (working tree) line number; absent on deletions and hunk
    /// headers.
    pub new_no: Option<usize>,
    pub text: String,
}

/// A complete file diff against HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub rel: String,
    pub lines: Vec<DiffLine>,
    pub additions: usize,
    pub deletions: usize,
}

fn git_bin() -> String {
    std::env::var(rex_explorer_core::git::GIT_BIN_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "git".to_string())
}

/// Run a read-only git command in `cwd` with a hard timeout. Stdout is drained
/// on a worker thread so a large blob cannot deadlock on a full pipe.
fn git_output(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut child = std::process::Command::new(git_bin())
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.read_to_end(&mut buf).map(|_| buf)
    });
    let deadline = Instant::now() + GIT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return None,
        }
    }
    reader.join().ok()?.ok()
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

/// Build the diff rows for `old` (HEAD) and `new` (working tree). Returns
/// `None` when the texts are identical or produce no visible changes.
pub fn diff_text(rel: &str, old: &str, new: &str) -> Option<FileDiff> {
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
    // Emit every line of the file with changes inline; unchanged regions
    // are kept rather than folded into context-limited hunks.
    for change in diff.iter_all_changes() {
        let kind = match change.tag() {
            ChangeTag::Equal => DiffKind::Context,
            ChangeTag::Insert => {
                additions += 1;
                DiffKind::Added
            }
            ChangeTag::Delete => {
                deletions += 1;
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
    if additions == 0 && deletions == 0 {
        return None;
    }
    Some(FileDiff {
        rel: rel.to_string(),
        lines,
        additions,
        deletions,
    })
}

/// Diff the file at `path` against its HEAD blob. Returns `None` when the
/// file is unchanged, outside a Git repository, binary/non-UTF-8, or when a
/// Git probe fails. An untracked file (no HEAD blob) is compared against an
/// empty baseline, so it appears as all additions.
pub fn file_diff(path: &Path) -> Option<FileDiff> {
    let parent = path.parent()?;
    let name = path.file_name()?.to_str()?;
    // Git must see the file's directory to resolve the repository and the
    // path relative to its top level, including when the workspace root is
    // a subdirectory of the repo.
    git_output(parent, &["rev-parse", "--show-toplevel"])?;
    let prefix = git_output(parent, &["rev-parse", "--show-prefix"])
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    let rel = format!("{}{}", prefix.trim_end_matches(['\r', '\n']), name);
    let old = git_output(parent, &["show", &format!("HEAD:{rel}")]).unwrap_or_default();
    let new = std::fs::read(path).ok()?;
    if old == new {
        return None;
    }
    if looks_binary(&old) || looks_binary(&new) {
        return None;
    }
    let cap = MAX_FILE_BYTES as usize;
    let old_slice = &old[..old.len().min(cap)];
    let new_slice = &new[..new.len().min(cap)];
    let old_text = String::from_utf8_lossy(old_slice);
    let new_text = String::from_utf8_lossy(new_slice);
    diff_text(&rel, &old_text, &new_text)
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
}
