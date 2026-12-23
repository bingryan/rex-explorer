//! Hunk and line patch building and application for work-tree pairs.
//!
//! Patches come from git itself (`git diff --no-color --no-ext-diff -U3`),
//! not from `similar`: the File Diff view displays the exact hunks git
//! produced, and every stage/unstage/discard action rebuilds a minimal
//! patch for the selected lines and applies it through `git apply` on stdin.
//! Nothing is ever written to a temporary file in the repository.

use std::ffi::OsString;
use std::path::Component;
use std::path::Path;

use super::diff::{DiffPair, DiffSide, reject_symlink_parents};
use super::error::GitError;
use super::exec::{GitCommand, classify};
use super::repo::{RepoPath, RepositoryContext};
use super::status;

/// User-visible error when the diff changed between render and action.
pub const STALE_MESSAGE: &str = "file changed, refresh and try again";

/// Cap for `git diff` text output. This is not the whole-file side cap:
/// hunks carry only changed lines plus context, so a large file usually
/// produces a small patch. Output is stopped at the cap and the trailing,
/// partial hunk is dropped, so a view beyond the cap is still safe to show.
pub const MAX_PATCH_BYTES: usize = 4 * 1024 * 1024;

/// The empty tree of a SHA-1 repository. Rex does not support other object
/// formats (`GitError::UnsupportedObjectFormat`), so this is the only one.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Which work-tree diff a patch comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchSource {
    /// Index vs working tree (`git diff -- <path>`).
    Unstaged,
    /// HEAD vs index (`git diff --cached -- <path>`).
    Staged,
}

/// The index/work-tree operation a patch applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchOp {
    Stage,
    Unstage,
    Discard,
}

/// Why a file supports only whole-file actions, never hunk/line actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WholeFileReason {
    Binary,
    ModeOnly,
    RenameOrCopy,
    Submodule,
    Conflicted,
    Untracked,
    Large,
    NoTextHunks,
}

impl WholeFileReason {
    /// Short user-facing reason shown next to the whole-file action.
    pub fn message(self) -> &'static str {
        match self {
            WholeFileReason::Binary => "binary file — stage the whole file",
            WholeFileReason::ModeOnly => "mode change only — stage the whole file",
            WholeFileReason::RenameOrCopy => "rename/copy — stage the whole file",
            WholeFileReason::Submodule => "submodule — stage the whole file",
            WholeFileReason::Conflicted => "conflicted file — resolve it and stage the whole file",
            WholeFileReason::Untracked => "untracked file — stage the whole file",
            WholeFileReason::Large => "diff larger than 4 MiB — stage the whole file",
            WholeFileReason::NoTextHunks => "no text hunks — stage the whole file",
        }
    }
}

/// One selectable changed line: indices into [`ParsedDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineRef {
    pub hunk: usize,
    pub line: usize,
}

/// One body line of a hunk. `content` keeps the raw bytes after the origin
/// character (including a trailing `\r` for CRLF files) so the rebuilt patch
/// is byte-identical for untouched lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkLine {
    pub origin: char,
    pub content: Vec<u8>,
    /// A `\ No newline at end of file` marker followed this line.
    pub no_newline: bool,
}

impl HunkLine {
    pub fn is_change(&self) -> bool {
        matches!(self.origin, '+' | '-')
    }

    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.content).into_owned()
    }
}

/// One unified-diff hunk with its exact display header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<HunkLine>,
}

/// A mode change carried by a diff header (`old mode` / `new mode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeChange {
    pub old_mode: String,
    pub new_mode: String,
}

impl ModeChange {
    /// Mode without the `100` regular-file prefix, for labels.
    pub fn old_short(&self) -> &str {
        self.old_mode.strip_prefix("100").unwrap_or(&self.old_mode)
    }

    pub fn new_short(&self) -> &str {
        self.new_mode.strip_prefix("100").unwrap_or(&self.new_mode)
    }
}

/// Parsed output of one `git diff` for a single path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedDiff {
    /// Exact bytes before the first hunk (the patch header).
    pub header: Vec<u8>,
    pub hunks: Vec<Hunk>,
    pub whole_file: Option<WholeFileReason>,
    /// `old mode` / `new mode` lines from the header, if any.
    pub mode_change: Option<Box<ModeChange>>,
}

/// Result of loading a work-tree diff for display and patch actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPatch {
    pub parsed: ParsedDiff,
    /// FNV-1a hash of the exact `git diff` output.
    pub hash: String,
    /// The command hit the [`MAX_PATCH_BYTES`] cap; only whole-file actions
    /// are allowed.
    pub truncated: bool,
}

/// Stable FNV-1a hash of exact diff bytes.
pub fn diff_hash(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "git diff",
        detail: detail.into(),
    }
}

fn split_lines(raw: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (index, byte) in raw.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(&raw[start..index]);
            start = index + 1;
        }
    }
    if start < raw.len() {
        lines.push(&raw[start..]);
    }
    lines
}

fn parse_range(raw: &[u8]) -> Result<(u32, u32), GitError> {
    let mut parts = raw.splitn(2, |byte| *byte == b',');
    let start = parts.next().unwrap_or(&[]);
    let count = parts.next();
    let parse = |bytes: &[u8]| -> Result<u32, GitError> {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse::<u32>().ok())
            .ok_or_else(|| parse_error("invalid hunk range"))
    };
    let start = parse(start)?;
    let count = match count {
        Some(bytes) => parse(bytes)?,
        None => 1,
    };
    Ok((start, count))
}

fn parse_hunk_header(line: &[u8]) -> Result<(u32, u32, u32, u32), GitError> {
    let rest = line
        .strip_prefix(b"@@ -")
        .ok_or_else(|| parse_error("malformed hunk header"))?;
    let space = rest
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or_else(|| parse_error("hunk header missing new range"))?;
    let (old, after_old) = rest.split_at(space);
    let new_part = after_old
        .strip_prefix(b" +")
        .ok_or_else(|| parse_error("hunk header missing new range marker"))?;
    let end = new_part
        .windows(3)
        .position(|window| window == b" @@")
        .ok_or_else(|| parse_error("hunk header missing closing marker"))?;
    let (old_start, old_count) = parse_range(old)?;
    let (new_start, new_count) = parse_range(&new_part[..end])?;
    Ok((old_start, old_count, new_start, new_count))
}

fn header_reason(header_lines: &[&[u8]]) -> WholeFileReasonFlags {
    let mut flags = WholeFileReasonFlags::default();
    for line in header_lines {
        if line.starts_with(b"Binary files ") || *line == b"GIT binary patch" {
            flags.binary = true;
        }
        if line.starts_with(b"old mode ") || line.starts_with(b"new mode ") {
            flags.mode = true;
        }
        if line.starts_with(b"rename from ")
            || line.starts_with(b"rename to ")
            || line.starts_with(b"copy from ")
            || line.starts_with(b"copy to ")
            || line.starts_with(b"similarity index ")
            || line.starts_with(b"dissimilarity index ")
        {
            flags.rename_or_copy = true;
        }
        if line.starts_with(b"diff --cc ") || line.starts_with(b"diff --combined ") {
            flags.conflicted = true;
        }
        if line.starts_with(b"index ")
            && line
                .split(|byte| *byte == b' ')
                .any(|token| token == b"160000")
        {
            flags.submodule = true;
        }
    }
    flags
}

#[derive(Default)]
struct WholeFileReasonFlags {
    binary: bool,
    mode: bool,
    rename_or_copy: bool,
    submodule: bool,
    conflicted: bool,
}

/// Parse a single-file `git diff` output into exact headers and hunks.
pub fn parse_diff(raw: &[u8]) -> Result<ParsedDiff, GitError> {
    let lines = split_lines(raw);
    let mut index = 0usize;
    let mut header = Vec::new();
    let mut header_lines: Vec<&[u8]> = Vec::new();
    let mut combined = false;
    while index < lines.len() {
        let line = lines[index];
        if line.starts_with(b"@@") {
            break;
        }
        if line.starts_with(b"@@@") {
            combined = true;
            break;
        }
        header.extend_from_slice(line);
        header.push(b'\n');
        header_lines.push(line);
        index += 1;
    }
    let mut flags = header_reason(&header_lines);
    if combined {
        flags.conflicted = true;
    }
    let mut old_mode: Option<String> = None;
    let mut new_mode: Option<String> = None;
    for line in &header_lines {
        if let Some(rest) = line.strip_prefix(b"old mode ") {
            old_mode = Some(String::from_utf8_lossy(rest).trim().to_string());
        } else if let Some(rest) = line.strip_prefix(b"new mode ") {
            new_mode = Some(String::from_utf8_lossy(rest).trim().to_string());
        }
    }
    let mode_change = match (old_mode, new_mode) {
        (Some(old_mode), Some(new_mode)) => Some(Box::new(ModeChange { old_mode, new_mode })),
        _ => None,
    };
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut submodule = flags.submodule;
    while index < lines.len() {
        let line = lines[index];
        if line.starts_with(b"diff --git ") || line.starts_with(b"diff --cc ") {
            // A single-path diff should produce one file; stop defensively.
            break;
        }
        if line.starts_with(b"@@@") {
            flags.conflicted = true;
            index += 1;
            continue;
        }
        if !line.starts_with(b"@@ ") {
            // Trailing metadata or blank lines after the last hunk.
            index += 1;
            continue;
        }
        let (old_start, old_count, new_start, new_count) = parse_hunk_header(line)?;
        let header_text = String::from_utf8_lossy(line).into_owned();
        index += 1;
        let mut hunk_lines: Vec<HunkLine> = Vec::new();
        while index < lines.len() {
            let body = lines[index];
            if body.starts_with(b"@@ ") || body.starts_with(b"diff --git ") {
                break;
            }
            if let Some(marker) = body.strip_prefix(b"\\") {
                let _ = marker;
                if let Some(last) = hunk_lines.last_mut() {
                    last.no_newline = true;
                }
                index += 1;
                continue;
            }
            let (origin, content) = if body.is_empty() {
                // A blank context line when `diff.suppressBlankEmpty` strips
                // its leading space.
                (b' ', Vec::new())
            } else {
                let origin = body[0];
                if !matches!(origin, b' ' | b'+' | b'-') {
                    break;
                }
                (origin, body[1..].to_vec())
            };
            if content.starts_with(b"Subproject commit ") {
                submodule = true;
            }
            hunk_lines.push(HunkLine {
                origin: origin as char,
                content,
                no_newline: false,
            });
            index += 1;
        }
        hunks.push(Hunk {
            header: header_text,
            old_start,
            old_count,
            new_start,
            new_count,
            lines: hunk_lines,
        });
    }
    let whole_file = if flags.conflicted {
        Some(WholeFileReason::Conflicted)
    } else if flags.binary {
        Some(WholeFileReason::Binary)
    } else if submodule {
        Some(WholeFileReason::Submodule)
    } else if flags.rename_or_copy {
        Some(WholeFileReason::RenameOrCopy)
    } else if hunks.is_empty() {
        if flags.mode {
            Some(WholeFileReason::ModeOnly)
        } else if !header.is_empty() {
            Some(WholeFileReason::NoTextHunks)
        } else {
            None
        }
    } else {
        None
    };
    Ok(ParsedDiff {
        header,
        hunks,
        whole_file,
        mode_change,
    })
}

/// Run the exact diff command for `source` and parse it. Output over
/// [`MAX_PATCH_BYTES`] comes back truncated with the hunks that fit; hunk
/// actions check that flag and fall back to whole-file actions, because a
/// re-run would return the same clipped output.
pub fn load_patch(
    root: &Path,
    source: PatchSource,
    path: &RepoPath,
) -> Result<LoadedPatch, GitError> {
    let mut args: Vec<OsString> = patch_diff_args();
    if source == PatchSource::Staged {
        args.push(OsString::from("--cached"));
    }
    args.push(OsString::from("--"));
    args.push(path.as_path().as_os_str().to_os_string());
    run_diff(root, args, false)
}

/// Run one `git diff` and parse it under the [`MAX_PATCH_BYTES`] cap.
///
/// `allow_dirty_exit` accepts exit code 1, which `--no-index` uses to report
/// "differences found". A capped run is killed and cut back to its last
/// complete hunk, so nothing half-parsed reaches the parser.
fn run_diff(
    root: &Path,
    args: Vec<OsString>,
    allow_dirty_exit: bool,
) -> Result<LoadedPatch, GitError> {
    let (code, out, stderr) = GitCommand::new(root)
        .args(args)
        .max_stdout(MAX_PATCH_BYTES)
        .kill_on_cap(true)
        .run_unchecked()?;
    let accepted = matches!(code, Some(0)) || (allow_dirty_exit && code == Some(1));
    if !out.truncated && !accepted {
        return Err(classify(root, code, &stderr));
    }
    let truncated = out.truncated;
    let hash = diff_hash(&out.stdout);
    let bytes = if truncated {
        complete_hunks(out.stdout)
    } else {
        out.stdout
    };
    let mut parsed = parse_diff(&bytes)?;
    if truncated && parsed.hunks.last().is_some_and(|hunk| !hunk_complete(hunk)) {
        parsed.hunks.pop();
    }
    if truncated && parsed.hunks.is_empty() {
        // Every hunk was clipped away: say the diff itself is too large, not
        // that the file has no text changes.
        parsed.whole_file = Some(WholeFileReason::Large);
    }
    Ok(LoadedPatch {
        parsed,
        hash,
        truncated,
    })
}

/// Whether every body line a hunk header promises actually arrived.
fn hunk_complete(hunk: &Hunk) -> bool {
    let old = hunk
        .lines
        .iter()
        .filter(|line| matches!(line.origin, ' ' | '-'))
        .count();
    let new = hunk
        .lines
        .iter()
        .filter(|line| matches!(line.origin, ' ' | '+'))
        .count();
    old == hunk.old_count as usize && new == hunk.new_count as usize
}

/// The configuration every diff command in this module runs with: hunk
/// context, stable prefixes, and no external diff or text conversion.
fn patch_diff_args() -> Vec<OsString> {
    [
        "-c",
        "diff.suppressBlankEmpty=false",
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U3",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

/// Load a diff for any [`DiffPair`] through `git diff` itself instead of
/// comparing two whole-file sides. This is how a file too large for the
/// 64 KiB side cap still gets a real diff: only changed lines plus three
/// lines of context come back, so the output is small even when both sides
/// are megabytes.
///
/// Revisions are diffed as trees with `--no-renames`, so an added or removed
/// path reports its own file rather than a rename pair the caller never
/// asked about. Output over [`MAX_PATCH_BYTES`] is cut back to the last
/// complete hunk and reported as `truncated`.
///
/// A work-tree pair with a rename cannot be diffed as two trees (the new path
/// is not in the index), so the old side is named as a blob `<rev>:<old>` and
/// compared with the new path on disk. That form fails when the old path is
/// absent from the revision, which surfaces as a git error.
pub fn load_pair_patch(
    root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
) -> Result<LoadedPatch, GitError> {
    let renamed = old_path.filter(|old| *old != path);
    let old_side = renamed.unwrap_or(path);
    let mut args = patch_diff_args();
    let unsupported = || parse_error("unsupported diff pair");
    let old_rev = || rev_old_name(&pair.old).ok_or_else(unsupported);
    let push_paths = |args: &mut Vec<OsString>| {
        args.push(OsString::from("--"));
        if renamed.is_some() {
            args.push(old_side.as_path().as_os_str().to_os_string());
        }
        args.push(path.as_path().as_os_str().to_os_string());
    };
    match &pair.new {
        DiffSide::Index => {
            args.push(OsString::from("--cached"));
            if renamed.is_none() {
                args.push(OsString::from("--no-renames"));
            }
            args.push(OsString::from(old_rev()?));
            push_paths(&mut args);
        }
        DiffSide::WorkTree => match &pair.old {
            DiffSide::Index => push_paths(&mut args),
            DiffSide::Empty => {
                // An untracked file has no tree entry to name, so `--no-index`
                // against /dev/null is the only way to let git write the diff.
                args = patch_diff_args();
                args.push(OsString::from("--no-index"));
                args.push(OsString::from("--"));
                args.push(OsString::from("/dev/null"));
                args.push(path.as_path().as_os_str().to_os_string());
            }
            DiffSide::Rev(_) if renamed.is_some() => {
                // The new path is not in the index, so two-tree syntax cannot
                // name it. A blob on the old side can: `<rev>:<old path>`.
                args.push(OsString::from(format!(
                    "{}:{}",
                    old_rev()?,
                    old_side.as_path().display()
                )));
                args.push(OsString::from("--"));
                args.push(path.as_path().as_os_str().to_os_string());
            }
            DiffSide::Rev(_) => {
                args.push(OsString::from(old_rev()?));
                push_paths(&mut args);
            }
            DiffSide::WorkTree => return Err(parse_error("unsupported diff pair")),
        },
        DiffSide::Rev(new) => {
            if renamed.is_none() {
                args.push(OsString::from("--no-renames"));
            }
            args.push(OsString::from(old_rev()?));
            args.push(OsString::from(new.as_str()));
            push_paths(&mut args);
        }
        DiffSide::Empty => return Err(parse_error("unsupported diff pair")),
    }
    run_diff(root, args, true)
}

/// Revision name for the old side of a pair. `Index` and `WorkTree` are
/// named by the command's own flags, not as revisions.
fn rev_old_name(side: &DiffSide) -> Option<&str> {
    match side {
        DiffSide::Empty => Some(EMPTY_TREE),
        DiffSide::Rev(oid) => Some(oid.as_str()),
        DiffSide::Index | DiffSide::WorkTree => None,
    }
}

/// Cut truncated diff output back to its last complete line, so a cap that
/// landed mid-hunk cannot feed the parser half a hunk.
fn complete_hunks(bytes: Vec<u8>) -> Vec<u8> {
    match bytes.iter().rposition(|byte| *byte == b'\n') {
        Some(end) => bytes[..=end].to_vec(),
        None => Vec::new(),
    }
}

/// Direction a built patch is applied in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchDirection {
    Forward,
    Reverse,
}

struct BuiltHunk {
    old_start: u32,
    new_start: u32,
    old_lines: Vec<Vec<u8>>,
    new_lines: Vec<Vec<u8>>,
}

struct BuiltPatch {
    bytes: Vec<u8>,
    hunks: Vec<BuiltHunk>,
    max_context: usize,
}

#[derive(Debug, Clone)]
struct PatchBodyLine {
    origin: char,
    content: Vec<u8>,
    old_newline: Option<bool>,
    new_newline: Option<bool>,
}

fn side_line_bytes(content: &[u8], newline: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + usize::from(newline));
    out.extend_from_slice(content);
    if newline {
        out.push(b'\n');
    }
    out
}

fn push_content_line(out: &mut Vec<u8>, origin: char, content: &[u8], no_newline: bool) {
    out.push(origin as u8);
    out.extend_from_slice(content);
    out.push(b'\n');
    if no_newline {
        out.extend_from_slice(b"\\ No newline at end of file\n");
    }
}

fn adjusted_start(
    source_start: u32,
    source_count: u32,
    target_count: u32,
    delta_before: i64,
) -> Result<u32, GitError> {
    let value = if source_count == 0 {
        i64::from(source_start) + delta_before + 1
    } else if target_count == 0 {
        i64::from(source_start) + delta_before - 1
    } else {
        i64::from(source_start) + delta_before
    };
    u32::try_from(value.max(0)).map_err(|_| parse_error("adjusted hunk start out of range"))
}

fn build_hunk_body(hunk: &Hunk, chosen: &[bool], direction: PatchDirection) -> Vec<PatchBodyLine> {
    let mut body = Vec::new();
    for (line_index, line) in hunk.lines.iter().enumerate() {
        let selected = chosen[line_index];
        let newline = !line.no_newline;
        match line.origin {
            ' ' => body.push(PatchBodyLine {
                origin: ' ',
                content: line.content.clone(),
                old_newline: Some(newline),
                new_newline: Some(newline),
            }),
            '+' => match (direction, selected) {
                (_, true) => body.push(PatchBodyLine {
                    origin: '+',
                    content: line.content.clone(),
                    old_newline: None,
                    new_newline: Some(newline),
                }),
                (PatchDirection::Forward, false) => {}
                (PatchDirection::Reverse, false) => body.push(PatchBodyLine {
                    origin: ' ',
                    content: line.content.clone(),
                    old_newline: Some(newline),
                    new_newline: Some(newline),
                }),
            },
            '-' => match (direction, selected) {
                (_, true) => body.push(PatchBodyLine {
                    origin: '-',
                    content: line.content.clone(),
                    old_newline: Some(newline),
                    new_newline: None,
                }),
                (PatchDirection::Forward, false) => body.push(PatchBodyLine {
                    origin: ' ',
                    content: line.content.clone(),
                    old_newline: Some(newline),
                    new_newline: Some(newline),
                }),
                (PatchDirection::Reverse, false) => {}
            },
            _ => {}
        }
    }
    let last_old = body.iter().rposition(|line| line.old_newline.is_some());
    let last_new = body.iter().rposition(|line| line.new_newline.is_some());
    for (index, line) in body.iter_mut().enumerate() {
        if line.old_newline.is_some() && Some(index) != last_old {
            line.old_newline = Some(true);
        }
        if line.new_newline.is_some() && Some(index) != last_new {
            line.new_newline = Some(true);
        }
    }
    let mut out = Vec::new();
    for line in body {
        match (line.old_newline, line.new_newline) {
            (Some(old), Some(new)) if old == new => out.push(PatchBodyLine {
                origin: ' ',
                content: line.content,
                old_newline: Some(old),
                new_newline: Some(new),
            }),
            (Some(old), Some(new)) => {
                out.push(PatchBodyLine {
                    origin: '-',
                    content: line.content.clone(),
                    old_newline: Some(old),
                    new_newline: None,
                });
                out.push(PatchBodyLine {
                    origin: '+',
                    content: line.content,
                    old_newline: None,
                    new_newline: Some(new),
                });
            }
            (Some(old), None) => out.push(PatchBodyLine {
                origin: '-',
                content: line.content,
                old_newline: Some(old),
                new_newline: None,
            }),
            (None, Some(new)) => out.push(PatchBodyLine {
                origin: '+',
                content: line.content,
                old_newline: None,
                new_newline: Some(new),
            }),
            (None, None) => {}
        }
    }
    out
}

/// Drop `old mode` / `new mode` lines so a hunk patch never applies the mode
/// change alongside the selected text (matching `git add -p`'s split).
fn header_without_mode_lines(header: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header.len());
    for line in split_lines(header) {
        if line.starts_with(b"old mode ") || line.starts_with(b"new mode ") {
            continue;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

fn build_patch_internal(
    parsed: &ParsedDiff,
    selected: &[LineRef],
    direction: PatchDirection,
) -> Result<BuiltPatch, GitError> {
    if let Some(reason) = parsed.whole_file {
        return Err(failed(reason.message()));
    }
    if parsed.header.is_empty() || parsed.hunks.is_empty() {
        return Err(failed("no diff to apply"));
    }
    let mut chosen: Vec<Vec<bool>> = parsed
        .hunks
        .iter()
        .map(|hunk| vec![false; hunk.lines.len()])
        .collect();
    for line_ref in selected {
        let Some(hunk) = parsed.hunks.get(line_ref.hunk) else {
            return Err(parse_error("line selection hunk out of range"));
        };
        let Some(line) = hunk.lines.get(line_ref.line) else {
            return Err(parse_error("line selection line out of range"));
        };
        if !line.is_change() {
            return Err(parse_error("selection must be an added or removed line"));
        }
        chosen[line_ref.hunk][line_ref.line] = true;
    }
    let mut out = header_without_mode_lines(&parsed.header);
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut built_hunks = Vec::new();
    let mut delta_before: i64 = 0;
    let mut max_context = 0usize;
    for (hunk_index, hunk) in parsed.hunks.iter().enumerate() {
        if !chosen[hunk_index].iter().any(|chosen| *chosen) {
            continue;
        }
        let body = build_hunk_body(hunk, &chosen[hunk_index], direction);
        if !body.iter().any(|line| matches!(line.origin, '+' | '-')) {
            continue;
        }
        let mut old_lines = Vec::new();
        let mut new_lines = Vec::new();
        let mut context_count = 0usize;
        let mut body_bytes = Vec::new();
        for line in &body {
            let no_newline = match line.origin {
                ' ' => line.old_newline == Some(false),
                '-' => line.old_newline == Some(false),
                '+' => line.new_newline == Some(false),
                _ => false,
            };
            push_content_line(&mut body_bytes, line.origin, &line.content, no_newline);
            match line.origin {
                ' ' => {
                    old_lines.push(side_line_bytes(
                        &line.content,
                        line.old_newline.unwrap_or(true),
                    ));
                    new_lines.push(side_line_bytes(
                        &line.content,
                        line.new_newline.unwrap_or(true),
                    ));
                    context_count += 1;
                }
                '-' => old_lines.push(side_line_bytes(
                    &line.content,
                    line.old_newline.unwrap_or(true),
                )),
                '+' => new_lines.push(side_line_bytes(
                    &line.content,
                    line.new_newline.unwrap_or(true),
                )),
                _ => {}
            }
        }
        let old_count = u32::try_from(old_lines.len())
            .map_err(|_| parse_error("hunk line count out of range"))?;
        let new_count = u32::try_from(new_lines.len())
            .map_err(|_| parse_error("hunk line count out of range"))?;
        let (old_start, new_start) = match direction {
            PatchDirection::Forward => {
                let old_start = hunk.old_start;
                let new_start = adjusted_start(old_start, old_count, new_count, delta_before)?;
                delta_before += i64::from(new_count) - i64::from(old_count);
                (old_start, new_start)
            }
            PatchDirection::Reverse => {
                let new_start = hunk.new_start;
                let old_start = adjusted_start(new_start, new_count, old_count, delta_before)?;
                delta_before += i64::from(old_count) - i64::from(new_count);
                (old_start, new_start)
            }
        };
        let header = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n");
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&body_bytes);
        max_context = max_context.max(context_count);
        built_hunks.push(BuiltHunk {
            old_start,
            new_start,
            old_lines,
            new_lines,
        });
    }
    if built_hunks.is_empty() {
        return Err(failed("no lines selected"));
    }
    Ok(BuiltPatch {
        bytes: out,
        hunks: built_hunks,
        max_context,
    })
}

/// Build a minimal unified patch selecting the given lines from `parsed`.
///
/// Forward patches (stage) use the `git add -p` edit rule: unselected `+`
/// lines are dropped and unselected `-` lines become context. Reverse patches
/// (unstage/discard, applied with `--reverse`) use the opposite rule:
/// unselected `+` lines become context and unselected `-` lines are dropped.
/// Headers are recounted and hunk starts are adjusted for omitted earlier
/// changes.
pub fn build_patch(
    parsed: &ParsedDiff,
    selected: &[LineRef],
    direction: PatchDirection,
) -> Result<Vec<u8>, GitError> {
    Ok(build_patch_internal(parsed, selected, direction)?.bytes)
}

fn validate_path(ctx: &RepositoryContext, path: &RepoPath) -> Result<OsString, GitError> {
    let checked = RepoPath::new(path.as_path())?;
    let relative = checked.as_path();
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(GitError::Parse {
            what: "repo path",
            detail: format!("path escapes the repository: {}", path.display_lossy()),
        });
    }
    if !ctx.root.join(relative).starts_with(&ctx.root) {
        return Err(GitError::Parse {
            what: "repo path",
            detail: format!("path escapes the repository: {}", path.display_lossy()),
        });
    }
    Ok(relative.as_os_str().to_os_string())
}

#[derive(Debug, Clone)]
struct IndexEntry {
    mode: String,
    oid: String,
}

enum Preimage {
    Index {
        entry: Option<IndexEntry>,
        bytes: Vec<u8>,
    },
    Worktree {
        existed: bool,
        bytes: Vec<u8>,
        permissions: Option<std::fs::Permissions>,
    },
}

impl Preimage {
    fn bytes(&self) -> &[u8] {
        match self {
            Preimage::Index { bytes, .. } | Preimage::Worktree { bytes, .. } => bytes,
        }
    }
}

fn mode_is_executable(mode: &str) -> bool {
    mode == "100755"
}

#[cfg(unix)]
fn permissions_executable(permissions: &std::fs::Permissions) -> bool {
    use std::os::unix::fs::PermissionsExt;
    permissions.mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn permissions_executable(_permissions: &std::fs::Permissions) -> bool {
    false
}

fn worktree_executable(root: &Path, path: &RepoPath) -> Result<Option<bool>, GitError> {
    let full = root.join(path.as_path());
    match std::fs::symlink_metadata(&full) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
        Ok(meta) if meta.is_file() => Ok(Some(permissions_executable(&meta.permissions()))),
        Ok(_) => Ok(Some(false)),
    }
}

#[cfg(unix)]
fn set_worktree_executable(root: &Path, path: &RepoPath, executable: bool) -> Result<(), GitError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    reject_symlink_parents(root, path)?;
    let full = root.join(path.as_path());
    // O_NOFOLLOW closes the swap race between the path check and the chmod:
    // a file swapped for a symlink fails to open instead of being followed.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&full)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(failed("only regular files support mode changes"));
    }
    let mut permissions = metadata.permissions();
    let mode = permissions.mode() & 0o7777;
    let updated = if executable {
        mode | ((mode & 0o444) >> 2)
    } else {
        mode & !0o111
    };
    permissions.set_mode(updated);
    file.set_permissions(permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_worktree_executable(
    _root: &Path,
    _path: &RepoPath,
    _executable: bool,
) -> Result<(), GitError> {
    Err(failed("mode changes are not supported on this platform"))
}

fn read_blob(root: &Path, oid: &str) -> Result<Vec<u8>, GitError> {
    let out = GitCommand::new(root)
        .args(["cat-file", "blob", oid])
        .run()?;
    if out.truncated {
        return Err(failed("file too large for hunk actions"));
    }
    Ok(out.stdout)
}

fn read_index_state(
    root: &Path,
    path: &RepoPath,
) -> Result<(Option<IndexEntry>, Vec<u8>), GitError> {
    let out = GitCommand::new(root)
        .args(["ls-files", "--stage", "-z", "--"])
        .arg(path.as_path())
        .run()?;
    let mut entry = None;
    for record in out.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split_whitespace();
        let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if stage == "0" {
            entry = Some(IndexEntry {
                mode: mode.to_string(),
                oid: oid.to_string(),
            });
            break;
        }
    }
    let content = match &entry {
        Some(entry) => read_blob(root, &entry.oid)?,
        None => Vec::new(),
    };
    Ok((entry, content))
}

fn read_worktree_state(
    root: &Path,
    path: &RepoPath,
) -> Result<(bool, Vec<u8>, Option<std::fs::Permissions>), GitError> {
    let full = root.join(path.as_path());
    match std::fs::symlink_metadata(&full) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((false, Vec::new(), None)),
        Err(err) => Err(err.into()),
        Ok(meta) if meta.is_file() => {
            let permissions = Some(meta.permissions());
            Ok((true, std::fs::read(&full)?, permissions))
        }
        Ok(_) => Err(failed("only regular files support hunk actions")),
    }
}

fn current_worktree_bytes(root: &Path, path: &RepoPath) -> Result<Vec<u8>, GitError> {
    let full = root.join(path.as_path());
    match std::fs::symlink_metadata(&full) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
        Ok(meta) if meta.is_file() => Ok(std::fs::read(&full)?),
        Ok(_) => Ok(Vec::new()),
    }
}

fn split_content_lines(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(bytes[start..=index].to_vec());
            start = index + 1;
        }
    }
    if start < bytes.len() {
        lines.push(bytes[start..].to_vec());
    }
    lines
}

fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\r' && index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
            index += 1;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn apply_built_preview(
    built: &BuiltPatch,
    preimage: &[u8],
    direction: PatchDirection,
) -> Option<Vec<u8>> {
    let mut lines = split_content_lines(preimage);
    let mut delta: i64 = 0;
    for hunk in &built.hunks {
        let (start, source_lines, target_lines) = match direction {
            PatchDirection::Forward => (&hunk.old_start, &hunk.old_lines, &hunk.new_lines),
            PatchDirection::Reverse => (&hunk.new_start, &hunk.new_lines, &hunk.old_lines),
        };
        let source_count = source_lines.len() as i64;
        let index = if source_count == 0 {
            i64::from(*start) + delta
        } else {
            i64::from(*start) - 1 + delta
        };
        if index < 0 {
            return None;
        }
        let index = index as usize;
        let end = index.checked_add(source_lines.len())?;
        if end > lines.len() || lines[index..end] != source_lines[..] {
            return None;
        }
        lines.splice(index..end, target_lines.iter().cloned());
        delta += target_lines.len() as i64 - source_lines.len() as i64;
    }
    Some(lines.into_iter().flatten().collect())
}

fn restore_index(root: &Path, path: &RepoPath, entry: Option<&IndexEntry>) -> Result<(), GitError> {
    let path_arg = path.as_path().as_os_str().to_os_string();
    let args: Vec<OsString> = match entry {
        Some(entry) => vec![
            OsString::from("update-index"),
            OsString::from("--cacheinfo"),
            OsString::from(&entry.mode),
            OsString::from(&entry.oid),
            path_arg,
        ],
        None => vec![
            OsString::from("update-index"),
            OsString::from("--force-remove"),
            OsString::from("--"),
            path_arg,
        ],
    };
    GitCommand::write(root, args).run().map(|_| ())
}

fn restore_worktree(
    root: &Path,
    path: &RepoPath,
    existed: bool,
    bytes: &[u8],
    permissions: Option<&std::fs::Permissions>,
) -> Result<(), GitError> {
    let full = root.join(path.as_path());
    if existed {
        std::fs::write(&full, bytes)?;
        if let Some(permissions) = permissions {
            std::fs::set_permissions(&full, permissions.clone())?;
        }
    } else {
        match std::fs::remove_file(&full) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn check_status_for_action(
    ctx: &RepositoryContext,
    path: &RepoPath,
    op: PatchOp,
) -> Result<(), GitError> {
    let current_status = status::status(ctx)?;
    if current_status.conflicted.iter().any(|item| item == path) {
        return Err(failed(WholeFileReason::Conflicted.message()));
    }
    if op != PatchOp::Unstage && current_status.untracked.iter().any(|item| item == path) {
        return Err(failed(WholeFileReason::Untracked.message()));
    }
    if current_status
        .staged
        .iter()
        .chain(current_status.unstaged.iter())
        .any(|change| {
            change.path == *path
                && matches!(
                    change.kind,
                    super::status::ChangeKind::Renamed | super::status::ChangeKind::Copied
                )
        })
    {
        return Err(failed(WholeFileReason::RenameOrCopy.message()));
    }
    Ok(())
}

/// Apply a hunk/line selection under the caller's repository lock.
///
/// Re-runs the diff, aborts when its hash differs from `expected_hash`, builds
/// the minimal patch, runs `git apply --check` first, applies it, and verifies
/// the resulting blob against the in-memory expectation from the selection.
/// On mismatch the saved pre-image is restored. Patch bytes go to stdin; no
/// temporary file touches the repository.
pub fn apply_selection(
    ctx: &RepositoryContext,
    path: &RepoPath,
    op: PatchOp,
    selected: &[LineRef],
    expected_hash: &str,
) -> Result<(), GitError> {
    let _ = validate_path(ctx, path)?;
    if selected.is_empty() {
        return Err(failed("no lines selected"));
    }
    check_status_for_action(ctx, path, op)?;
    let source = match op {
        PatchOp::Stage | PatchOp::Discard => PatchSource::Unstaged,
        PatchOp::Unstage => PatchSource::Staged,
    };
    let current = load_patch(&ctx.root, source, path)?;
    if current.truncated {
        return Err(failed(WholeFileReason::Large.message()));
    }
    if current.hash != expected_hash {
        return Err(failed(STALE_MESSAGE));
    }
    if let Some(reason) = current.parsed.whole_file {
        return Err(failed(reason.message()));
    }
    let direction = match op {
        PatchOp::Stage => PatchDirection::Forward,
        PatchOp::Unstage | PatchOp::Discard => PatchDirection::Reverse,
    };
    let built = build_patch_internal(&current.parsed, selected, direction)?;
    let preimage = match op {
        PatchOp::Stage | PatchOp::Unstage => {
            let (entry, bytes) = read_index_state(&ctx.root, path)?;
            Preimage::Index { entry, bytes }
        }
        PatchOp::Discard => {
            let (existed, bytes, permissions) = read_worktree_state(&ctx.root, path)?;
            Preimage::Worktree {
                existed,
                bytes,
                permissions,
            }
        }
    };
    let patch = built.bytes.clone();
    let mut base: Vec<OsString> = vec![OsString::from("apply")];
    match op {
        PatchOp::Stage => base.push(OsString::from("--cached")),
        PatchOp::Unstage => {
            base.push(OsString::from("--cached"));
            base.push(OsString::from("--reverse"));
        }
        PatchOp::Discard => base.push(OsString::from("--reverse")),
    }
    base.push(OsString::from("--recount"));
    base.push(OsString::from("--no-unidiff-zero"));
    base.push(OsString::from("--whitespace=nowarn"));
    base.push(OsString::from("-C"));
    base.push(OsString::from(built.max_context.to_string()));
    let mut check_args = base.clone();
    check_args.push(OsString::from("--check"));
    check_args.push(OsString::from("-"));
    GitCommand::write(&ctx.root, check_args)
        .stdin(patch.clone())
        .run()?;
    let mut apply_args = base;
    apply_args.push(OsString::from("-"));
    GitCommand::write(&ctx.root, apply_args)
        .stdin(patch)
        .run()?;

    let expected = match op {
        PatchOp::Stage | PatchOp::Unstage => {
            apply_built_preview(&built, preimage.bytes(), direction)
        }
        PatchOp::Discard => apply_built_preview(&built, preimage.bytes(), direction)
            .or_else(|| apply_built_preview(&built, &normalize_crlf(preimage.bytes()), direction)),
    };
    let verified = match op {
        PatchOp::Stage | PatchOp::Unstage => {
            let (entry, actual) = read_index_state(&ctx.root, path)?;
            let content_ok = expected.as_deref() == Some(actual.as_slice());
            let expected_mode = match &preimage {
                Preimage::Index { entry, .. } => entry.as_ref().map(|entry| entry.mode.as_str()),
                Preimage::Worktree { .. } => None,
            };
            let actual_mode = entry.as_ref().map(|entry| entry.mode.as_str());
            content_ok && expected_mode == actual_mode
        }
        PatchOp::Discard => {
            let actual = current_worktree_bytes(&ctx.root, path)?;
            let content_ok = match expected.as_deref() {
                Some(exp) if actual == exp => true,
                Some(exp) => {
                    let normalized_worktree =
                        preimage.bytes().windows(2).any(|window| window == b"\r\n")
                            && !exp.contains(&b'\r');
                    normalized_worktree && normalize_crlf(&actual) == normalize_crlf(exp)
                }
                None => false,
            };
            let expected_executable = match &preimage {
                Preimage::Worktree {
                    existed: true,
                    permissions: Some(permissions),
                    ..
                } => Some(permissions_executable(permissions)),
                _ => None,
            };
            let actual_executable = worktree_executable(&ctx.root, path)?;
            content_ok && actual_executable == expected_executable
        }
    };
    if !verified {
        match &preimage {
            Preimage::Index { entry, .. } => restore_index(&ctx.root, path, entry.as_ref())?,
            Preimage::Worktree {
                existed,
                bytes,
                permissions,
            } => restore_worktree(&ctx.root, path, *existed, bytes, permissions.as_ref())?,
        }
        return Err(failed(
            "git apply produced unexpected content; restored the previous state",
        ));
    }
    Ok(())
}

/// Apply only the mode part of a diff, leaving text and blob content alone.
///
/// Stage/unstage run `git update-index --chmod=±x`; discard sets the
/// work-tree executable bit from the index entry mode. The index mode and the
/// work-tree executable bit are verified after the change, and the saved
/// pre-image (content, mode, permissions) is restored on mismatch.
pub fn apply_mode_change(
    ctx: &RepositoryContext,
    path: &RepoPath,
    op: PatchOp,
    expected_hash: &str,
) -> Result<(), GitError> {
    let _ = validate_path(ctx, path)?;
    check_status_for_action(ctx, path, op)?;
    let source = match op {
        PatchOp::Stage | PatchOp::Discard => PatchSource::Unstaged,
        PatchOp::Unstage => PatchSource::Staged,
    };
    let current = load_patch(&ctx.root, source, path)?;
    if current.truncated {
        return Err(failed(WholeFileReason::Large.message()));
    }
    if current.hash != expected_hash {
        return Err(failed(STALE_MESSAGE));
    }
    if let Some(reason) = current.parsed.whole_file
        && reason != WholeFileReason::ModeOnly
    {
        return Err(failed(reason.message()));
    }
    let Some(mode_change) = current.parsed.mode_change else {
        return Err(failed("no mode change to apply"));
    };
    match op {
        PatchOp::Stage | PatchOp::Unstage => {
            let (entry, bytes) = read_index_state(&ctx.root, path)?;
            let Some(entry) = entry else {
                return Err(failed("no index entry for mode change"));
            };
            let target_mode = match op {
                PatchOp::Stage => mode_change.new_mode.clone(),
                PatchOp::Unstage => mode_change.old_mode.clone(),
                _ => unreachable!("handled by outer match"),
            };
            let chmod = if mode_is_executable(&target_mode) {
                "--chmod=+x"
            } else {
                "--chmod=-x"
            };
            // `--cacheinfo` pins the existing blob so `--chmod` only changes
            // the mode; a bare path would also update the content from the
            // work tree.
            GitCommand::write(
                &ctx.root,
                [
                    OsString::from("update-index"),
                    OsString::from(chmod),
                    OsString::from("--cacheinfo"),
                    OsString::from(&target_mode),
                    OsString::from(&entry.oid),
                    path.as_path().as_os_str().to_os_string(),
                ],
            )
            .run()?;
            let (after_entry, after_bytes) = read_index_state(&ctx.root, path)?;
            let content_ok = after_bytes == bytes;
            let mode_ok = after_entry
                .as_ref()
                .is_some_and(|entry| entry.mode == target_mode);
            if !(content_ok && mode_ok) {
                restore_index(&ctx.root, path, Some(&entry))?;
                return Err(failed(
                    "mode change produced unexpected state; restored the previous state",
                ));
            }
            Ok(())
        }
        PatchOp::Discard => {
            let (entry, _) = read_index_state(&ctx.root, path)?;
            let Some(entry) = entry else {
                return Err(failed("no index entry for mode change"));
            };
            let (existed, bytes, permissions) = read_worktree_state(&ctx.root, path)?;
            let executable = mode_is_executable(&entry.mode);
            set_worktree_executable(&ctx.root, path, executable)?;
            let actual_bytes = current_worktree_bytes(&ctx.root, path)?;
            let actual_executable = worktree_executable(&ctx.root, path)?;
            let content_ok = actual_bytes == bytes;
            let mode_ok = actual_executable == Some(executable);
            if !(content_ok && mode_ok) {
                restore_worktree(&ctx.root, path, existed, &bytes, permissions.as_ref())?;
                return Err(failed(
                    "mode change produced unexpected state; restored the previous state",
                ));
            }
            Ok(())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn set_worktree_executable_changes_a_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let file = root.join("script.sh");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let path = RepoPath::new("script.sh").unwrap();

        set_worktree_executable(root, &path, true).unwrap();
        assert_eq!(mode_of(&file), 0o755);
        set_worktree_executable(root, &path, false).unwrap();
        assert_eq!(mode_of(&file), 0o644);
    }

    #[test]
    fn set_worktree_executable_refuses_a_symlink_target() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let target = root.join("target.sh");
        std::fs::write(&target, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = root.join("link.sh");
        symlink("target.sh", &link).unwrap();
        let path = RepoPath::new("link.sh").unwrap();

        let _err = set_worktree_executable(root, &path, true).expect_err("symlink must be refused");
        assert_eq!(mode_of(&target), 0o644, "symlink target must be untouched");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink itself must remain"
        );
    }

    #[test]
    fn set_worktree_executable_refuses_a_symlinked_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("script.sh");
        std::fs::write(&target, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&outside, root.join("dir")).unwrap();
        let path = RepoPath::new("dir/script.sh").unwrap();

        let err = set_worktree_executable(&root, &path, true)
            .expect_err("symlinked parent must be refused");
        assert!(matches!(err, GitError::Parse { .. }), "{err:?}");
        assert_eq!(
            mode_of(&target),
            0o644,
            "target outside repo must be untouched"
        );
    }
}
