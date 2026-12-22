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

use super::diff::MAX_DIFF_BYTES;
use super::error::GitError;
use super::exec::GitCommand;
use super::repo::{RepoPath, RepositoryContext};
use super::status;

/// User-visible error when the diff changed between render and action.
pub const STALE_MESSAGE: &str = "file changed, refresh and try again";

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
            WholeFileReason::Large => "diff larger than 64 KiB — stage the whole file",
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

/// Parsed output of one `git diff` for a single path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedDiff {
    /// Exact bytes before the first hunk (the patch header).
    pub header: Vec<u8>,
    pub hunks: Vec<Hunk>,
    pub whole_file: Option<WholeFileReason>,
}

/// Result of loading a work-tree diff for display and patch actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPatch {
    pub parsed: ParsedDiff,
    /// FNV-1a hash of the exact `git diff` output.
    pub hash: String,
    /// The command hit the 64 KiB cap; only whole-file actions are allowed.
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
            let Some(&origin) = body.first() else {
                index += 1;
                continue;
            };
            if !matches!(origin, b' ' | b'+' | b'-') {
                break;
            }
            let content = body[1..].to_vec();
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
    })
}

/// Run the exact diff command for `source` and parse it. Outputs larger than
/// the 64 KiB diff cap are reported as whole-file-only without parsing.
pub fn load_patch(
    root: &Path,
    source: PatchSource,
    path: &RepoPath,
) -> Result<LoadedPatch, GitError> {
    let mut args: Vec<OsString> = vec![
        OsString::from("diff"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("-U3"),
    ];
    if source == PatchSource::Staged {
        args.push(OsString::from("--cached"));
    }
    args.push(OsString::from("--"));
    args.push(path.as_path().as_os_str().to_os_string());
    let out = GitCommand::new(root)
        .args(args)
        .max_stdout(MAX_DIFF_BYTES)
        .run()?;
    let hash = diff_hash(&out.stdout);
    if out.truncated {
        return Ok(LoadedPatch {
            parsed: ParsedDiff {
                whole_file: Some(WholeFileReason::Large),
                ..ParsedDiff::default()
            },
            hash,
            truncated: true,
        });
    }
    let parsed = parse_diff(&out.stdout)?;
    Ok(LoadedPatch {
        parsed,
        hash,
        truncated: false,
    })
}

fn will_emit_new_after(lines: &[HunkLine], index: usize, selected: &[bool]) -> bool {
    for (offset, line) in lines.iter().enumerate().skip(index + 1) {
        match line.origin {
            ' ' => return true,
            '+' if selected[offset] => return true,
            '-' if !selected[offset] => return true,
            _ => {}
        }
    }
    false
}

fn push_content_line(out: &mut Vec<u8>, origin: u8, content: &[u8], no_newline: bool) {
    out.push(origin);
    out.extend_from_slice(content);
    out.push(b'\n');
    if no_newline {
        out.extend_from_slice(b"\\ No newline at end of file\n");
    }
}

/// Build a minimal unified patch selecting the given lines from `parsed`.
///
/// Unselected `+` lines are dropped and unselected `-` lines become context
/// (the `git add -p` edit rule). Headers are recounted and hunk starts are
/// adjusted for omitted earlier changes.
pub fn build_patch(parsed: &ParsedDiff, selected: &[LineRef]) -> Result<Vec<u8>, GitError> {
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
    let mut out = parsed.header.clone();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut emitted_hunks = 0usize;
    let mut delta_before: i64 = 0;
    for (hunk_index, hunk) in parsed.hunks.iter().enumerate() {
        if !chosen[hunk_index].iter().any(|chosen| *chosen) {
            continue;
        }
        let mut body: Vec<u8> = Vec::new();
        let mut old_count: u32 = 0;
        let mut new_count: u32 = 0;
        let mut change_seen = false;
        for (line_index, line) in hunk.lines.iter().enumerate() {
            let is_selected = chosen[hunk_index][line_index];
            match line.origin {
                ' ' => {
                    push_content_line(&mut body, b' ', &line.content, line.no_newline);
                    old_count += 1;
                    new_count += 1;
                }
                '+' => {
                    if is_selected {
                        push_content_line(&mut body, b'+', &line.content, line.no_newline);
                        new_count += 1;
                        change_seen = true;
                    }
                }
                '-' => {
                    if is_selected {
                        push_content_line(&mut body, b'-', &line.content, line.no_newline);
                        old_count += 1;
                        change_seen = true;
                    } else if line.no_newline
                        && will_emit_new_after(&hunk.lines, line_index, &chosen[hunk_index])
                    {
                        // The line stays in the new file, but a following new
                        // line means it must gain a newline there.
                        push_content_line(&mut body, b'-', &line.content, true);
                        push_content_line(&mut body, b'+', &line.content, false);
                        old_count += 1;
                        new_count += 1;
                        change_seen = true;
                    } else {
                        push_content_line(&mut body, b' ', &line.content, line.no_newline);
                        old_count += 1;
                        new_count += 1;
                    }
                }
                _ => {}
            }
        }
        if !change_seen {
            continue;
        }
        let old_start = hunk.old_start;
        let new_start: i64 = if old_count == 0 {
            i64::from(old_start) + delta_before + 1
        } else if new_count == 0 {
            i64::from(old_start) + delta_before - 1
        } else {
            i64::from(old_start) + delta_before
        };
        let new_start = u32::try_from(new_start.max(0))
            .map_err(|_| parse_error("adjusted hunk start out of range"))?;
        let header = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n");
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&body);
        emitted_hunks += 1;
        delta_before += i64::from(new_count) - i64::from(old_count);
    }
    if emitted_hunks == 0 {
        return Err(failed("no lines selected"));
    }
    Ok(out)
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

/// Apply a hunk/line selection under the caller's repository lock.
///
/// Re-runs the diff, aborts when its hash differs from `expected_hash`, builds
/// the minimal patch, runs `git apply --check` first, and only then applies
/// it. Patch bytes go to stdin; no temporary file touches the repository.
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
    let patch = build_patch(&current.parsed, selected)?;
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
        .run()
        .map(|_| ())
}
