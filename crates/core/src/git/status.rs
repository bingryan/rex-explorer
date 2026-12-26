//! `git status --porcelain=v2 --branch -z` parser plus line stats from
//! `diff --numstat -z` / `diff --cached --numstat -z`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::error::GitError;
use super::exec::GitCommand;
use super::repo::{RepoPath, RepositoryContext};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatus {
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub untracked: Vec<RepoPath>,
    pub conflicted: Vec<RepoPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: RepoPath,
    pub old_path: Option<RepoPath>,
    pub kind: ChangeKind,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub binary: bool,
    /// Whether the path is a gitlink (submodule) rather than a file.
    pub submodule: bool,
    /// Whether a submodule's recorded commit changed (porcelain-v2 `C`).
    pub submodule_commit_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "status",
        detail: detail.into(),
    }
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

pub(crate) fn repo_path_from_bytes(bytes: &[u8]) -> Result<RepoPath, GitError> {
    RepoPath::new(path_from_bytes(bytes))
}

/// Decode a Git C-style quoted path (`"..."`) to its raw bytes. Unquoted
/// input is returned unchanged.
pub fn unquote_c_path(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return bytes.to_vec();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        let byte = inner[i];
        if byte != b'\\' {
            out.push(byte);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&escaped) = inner.get(i) else {
            out.push(b'\\');
            break;
        };
        match escaped {
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'f' => {
                out.push(0x0c);
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'v' => {
                out.push(0x0b);
                i += 1;
            }
            b'0'..=b'7' => {
                let mut value = 0u32;
                let mut digits = 0;
                while digits < 3 {
                    match inner.get(i + digits) {
                        Some(&digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                if digits == 3 {
                    out.push((value & 0xff) as u8);
                    i += 3;
                } else {
                    out.push(b'\\');
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

fn repo_path(bytes: &[u8]) -> Result<RepoPath, GitError> {
    repo_path_from_bytes(bytes)
}

fn split_fields<const N: usize>(record: &[u8], sep: u8) -> Vec<&[u8]> {
    let mut out = Vec::with_capacity(N);
    let mut start = 0;
    for (idx, byte) in record.iter().enumerate() {
        if *byte == sep && out.len() + 1 < N {
            out.push(&record[start..idx]);
            start = idx + 1;
        }
    }
    out.push(&record[start..]);
    out
}

fn kind_for(code: u8) -> Result<Option<ChangeKind>, GitError> {
    Ok(match code {
        b'.' => None,
        b'A' => Some(ChangeKind::Added),
        b'M' => Some(ChangeKind::Modified),
        b'D' => Some(ChangeKind::Deleted),
        b'R' => Some(ChangeKind::Renamed),
        b'C' => Some(ChangeKind::Copied),
        b'T' => Some(ChangeKind::TypeChanged),
        other => {
            return Err(parse_error(format!(
                "unknown status code {:?}",
                other as char
            )));
        }
    })
}

fn plain_change(
    path: RepoPath,
    kind: ChangeKind,
    submodule: bool,
    submodule_commit_changed: bool,
) -> FileChange {
    FileChange {
        path,
        old_path: None,
        kind,
        additions: None,
        deletions: None,
        binary: false,
        submodule,
        submodule_commit_changed,
    }
}

/// Parse one unmerged (`u`) porcelain-v2 record into its path and XY code.
fn parse_unmerged_record(token: &[u8]) -> Result<(RepoPath, [u8; 2], bool), GitError> {
    let fields = split_fields::<11>(token, b' ');
    if fields.len() != 11 || fields[1].len() != 2 {
        return Err(parse_error("malformed unmerged status record"));
    }
    let submodule = fields[3..=6].contains(&b"160000".as_slice());
    Ok((
        repo_path(fields[10])?,
        [fields[1][0], fields[1][1]],
        submodule,
    ))
}

/// Paths, XY conflict codes, and gitlink flags from the `u` records of
/// porcelain v2 `-z` output (other record types are ignored).
pub(crate) fn parse_unmerged(raw: &[u8]) -> Result<Vec<(RepoPath, [u8; 2], bool)>, GitError> {
    let mut out = Vec::new();
    for token in raw.split(|b| *b == 0) {
        if token.starts_with(b"u ") {
            out.push(parse_unmerged_record(token)?);
        }
    }
    Ok(out)
}

/// Parse porcelain v2 `-z` output into the status model (stats absent).
pub fn parse_status(raw: &[u8]) -> Result<GitStatus, GitError> {
    let tokens: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    let mut status = GitStatus {
        staged: Vec::new(),
        unstaged: Vec::new(),
        untracked: Vec::new(),
        conflicted: Vec::new(),
    };
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        i += 1;
        if token.is_empty() || token.starts_with(b"# ") {
            continue;
        }
        match token[0] {
            b'1' => {
                let fields = split_fields::<9>(token, b' ');
                if fields.len() != 9 || fields[1].len() != 2 {
                    return Err(parse_error("malformed ordinary status record"));
                }
                let path = repo_path(fields[8])?;
                let submodule = fields[2].starts_with(b"S");
                let submodule_commit_changed = fields[2].starts_with(b"SC");
                let x = kind_for(fields[1][0])?;
                let y = kind_for(fields[1][1])?;
                if let Some(kind) = x {
                    status.staged.push(plain_change(
                        path.clone(),
                        kind,
                        submodule,
                        submodule_commit_changed,
                    ));
                }
                if let Some(kind) = y {
                    status.unstaged.push(plain_change(
                        path,
                        kind,
                        submodule,
                        submodule_commit_changed,
                    ));
                }
            }
            b'2' => {
                let fields = split_fields::<10>(token, b' ');
                if fields.len() != 10 || fields[1].len() != 2 {
                    return Err(parse_error("malformed rename status record"));
                }
                let old_bytes = tokens.get(i).copied().unwrap_or(&[]);
                i += 1;
                let path = repo_path(fields[9])?;
                let old_path = repo_path(old_bytes)?;
                let submodule = fields[2].starts_with(b"S");
                let submodule_commit_changed = fields[2].starts_with(b"SC");
                let x = kind_for(fields[1][0])?;
                let y = kind_for(fields[1][1])?;
                if let Some(kind) = x {
                    status.staged.push(FileChange {
                        path: path.clone(),
                        old_path: Some(old_path.clone()),
                        kind,
                        additions: None,
                        deletions: None,
                        binary: false,
                        submodule,
                        submodule_commit_changed,
                    });
                }
                if let Some(kind) = y {
                    let old_path = if matches!(kind, ChangeKind::Renamed | ChangeKind::Copied) {
                        Some(old_path)
                    } else {
                        None
                    };
                    status.unstaged.push(FileChange {
                        path,
                        old_path,
                        kind,
                        additions: None,
                        deletions: None,
                        binary: false,
                        submodule,
                        submodule_commit_changed,
                    });
                }
            }
            b'u' => {
                status.conflicted.push(parse_unmerged_record(token)?.0);
            }
            b'?' => {
                let path = token.strip_prefix(b"? ").unwrap_or(&token[1..]);
                status.untracked.push(repo_path(path)?);
            }
            b'!' => {}
            _ => return Err(parse_error("unknown status record type")),
        }
    }
    Ok(status)
}

pub(crate) struct Numstat {
    pub(crate) path: RepoPath,
    pub(crate) additions: Option<u32>,
    pub(crate) deletions: Option<u32>,
    pub(crate) binary: bool,
}

fn next_nul<'a>(raw: &'a [u8], cursor: &mut usize) -> &'a [u8] {
    if *cursor >= raw.len() {
        return &[];
    }
    let start = *cursor;
    let end = raw[start..]
        .iter()
        .position(|b| *b == 0)
        .map(|p| start + p)
        .unwrap_or(raw.len());
    *cursor = if end < raw.len() { end + 1 } else { raw.len() };
    &raw[start..end]
}

pub(crate) fn parse_numstat(raw: &[u8]) -> Result<Vec<Numstat>, GitError> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < raw.len() {
        let record = next_nul(raw, &mut cursor);
        if record.is_empty() {
            continue;
        }
        let fields = split_fields::<3>(record, b'\t');
        if fields.len() != 3 {
            return Err(GitError::Parse {
                what: "numstat",
                detail: "malformed numstat record".to_string(),
            });
        }
        let binary = fields[0] == b"-" && fields[1] == b"-";
        let (additions, deletions) = if binary {
            (None, None)
        } else {
            let additions = std::str::from_utf8(fields[0])
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| GitError::Parse {
                    what: "numstat",
                    detail: "invalid addition count".to_string(),
                })?;
            let deletions = std::str::from_utf8(fields[1])
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(|| GitError::Parse {
                    what: "numstat",
                    detail: "invalid deletion count".to_string(),
                })?;
            (Some(additions), Some(deletions))
        };
        let path_bytes = if fields[2].is_empty() {
            // Rename/copy: old path then new path as separate NUL fields.
            let _old = next_nul(raw, &mut cursor);
            next_nul(raw, &mut cursor)
        } else {
            fields[2]
        };
        out.push(Numstat {
            path: repo_path(path_bytes)?,
            additions,
            deletions,
            binary,
        });
    }
    Ok(out)
}

fn run_numstat(root: &Path, args: &[&str]) -> Result<Vec<Numstat>, GitError> {
    let out = GitCommand::read(root, args).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "numstat",
            detail: "diff output truncated".to_string(),
        });
    }
    parse_numstat(&out.stdout)
}

pub(crate) fn apply_stats(changes: &mut [FileChange], stats: &[Numstat]) {
    let map: HashMap<&Path, &Numstat> = stats
        .iter()
        .map(|stat| (stat.path.as_path(), stat))
        .collect();
    for change in changes {
        if let Some(stat) = map.get(change.path.as_path()) {
            change.additions = stat.additions;
            change.deletions = stat.deletions;
            change.binary = stat.binary;
        }
    }
}

/// Read the full working-tree status with line stats merged in.
pub fn status(ctx: &RepositoryContext) -> Result<GitStatus, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "status",
            detail: "status output truncated".to_string(),
        });
    }
    let mut status = parse_status(&out.stdout)?;
    if !status.unstaged.is_empty() {
        let stats = run_numstat(&ctx.root, &["diff", "--numstat", "-z"])?;
        apply_stats(&mut status.unstaged, &stats);
    }
    if !status.staged.is_empty() {
        let stats = run_numstat(&ctx.root, &["diff", "--cached", "--numstat", "-z"])?;
        apply_stats(&mut status.staged, &stats);
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquote_c_path_decodes_git_escapes() {
        assert_eq!(unquote_c_path(b"plain path"), b"plain path");
        assert_eq!(unquote_c_path(br#""-\303\274.txt""#), "-ü.txt".as_bytes());
        assert_eq!(unquote_c_path(br#""a\"b.txt""#), b"a\"b.txt");
        assert_eq!(unquote_c_path(br#""tab\tname""#), b"tab\tname");
        assert_eq!(unquote_c_path(br#""nl\ncr\rbell\a""#), b"nl\ncr\rbell\x07");
    }
}
