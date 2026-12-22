//! File history with rename/copy following (`git log --follow`).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use super::commit::{GitCommit, LOG_FIELDS, LOG_FORMAT, parse_record};
use super::compare::head_oid;
use super::diff::{DiffPair, DiffSide};
use super::error::GitError;
use super::exec::GitCommand;
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status::{ChangeKind, repo_path_from_bytes};

/// Commits per file-history page.
pub const FILE_HISTORY_PAGE_SIZE: usize = 200;

/// One commit that touched the followed path, with the path as it was in
/// that commit (renames and copies followed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryEntry {
    pub commit: GitCommit,
    /// Path of the file in this commit's tree.
    pub path: RepoPath,
    /// Previous path for renames/copies (`old_path -> path`).
    pub old_path: Option<RepoPath>,
    pub kind: ChangeKind,
}

impl FileHistoryEntry {
    /// Revision pair for this step: first parent (or empty for adds/root)
    /// against the commit. Renames need `old_path` as the old-side path.
    pub fn diff_pair(&self) -> DiffPair {
        let old = match self.kind {
            ChangeKind::Added => DiffSide::Empty,
            _ => self
                .commit
                .parents
                .first()
                .map(|parent| DiffSide::Rev(parent.clone()))
                .unwrap_or(DiffSide::Empty),
        };
        DiffPair {
            old,
            new: DiffSide::Rev(self.commit.id.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryPage {
    pub entries: Vec<FileHistoryEntry>,
    pub has_more: bool,
}

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "file history",
        detail: detail.into(),
    }
}

fn change_kind(code: u8) -> Result<ChangeKind, GitError> {
    match code {
        b'A' => Ok(ChangeKind::Added),
        b'M' => Ok(ChangeKind::Modified),
        b'D' => Ok(ChangeKind::Deleted),
        b'R' => Ok(ChangeKind::Renamed),
        b'C' => Ok(ChangeKind::Copied),
        b'T' => Ok(ChangeKind::TypeChanged),
        other => Err(parse_error(format!(
            "unknown name-status code {:?}",
            other as char
        ))),
    }
}

fn parse_history_output(raw: &[u8]) -> Result<Vec<FileHistoryEntry>, GitError> {
    let tokens: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
    let mut entries = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].is_empty() {
            i += 1;
            continue;
        }
        if i + LOG_FIELDS > tokens.len() {
            return Err(parse_error("truncated log record"));
        }
        let commit = parse_record(&tokens[i..i + LOG_FIELDS])?;
        i += LOG_FIELDS;
        while i < tokens.len() {
            let token = tokens[i];
            if token.is_empty() {
                i += 1;
                continue;
            }
            // With `-z` git prefixes each name-status record with a newline.
            if token[0] != b'\n' {
                break;
            }
            let status = &token[1..];
            let code = *status
                .first()
                .ok_or_else(|| parse_error("empty name-status record"))?;
            let kind = change_kind(code)?;
            i += 1;
            let (path_bytes, old_bytes) =
                if matches!(kind, ChangeKind::Renamed | ChangeKind::Copied) {
                    let old = *tokens
                        .get(i)
                        .ok_or_else(|| parse_error("missing old path for rename/copy"))?;
                    let new = *tokens
                        .get(i + 1)
                        .ok_or_else(|| parse_error("missing new path for rename/copy"))?;
                    i += 2;
                    (new, Some(old))
                } else {
                    let path = *tokens
                        .get(i)
                        .ok_or_else(|| parse_error("missing path in name-status record"))?;
                    i += 1;
                    (path, None)
                };
            entries.push(FileHistoryEntry {
                commit: commit.clone(),
                path: repo_path_from_bytes(path_bytes)?,
                old_path: old_bytes.map(repo_path_from_bytes).transpose()?,
                kind,
            });
        }
    }
    Ok(entries)
}

fn history_walk(
    ctx: &RepositoryContext,
    path: &RepoPath,
    start: &Oid,
    fetch: usize,
) -> Result<Vec<FileHistoryEntry>, GitError> {
    let args: Vec<OsString> = vec![
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("--follow"),
        OsString::from("--diff-merges=first-parent"),
        OsString::from("--name-status"),
        OsString::from("-M"),
        OsString::from("-z"),
        OsString::from(LOG_FORMAT),
        OsString::from("-n"),
        OsString::from(fetch.to_string()),
        OsString::from(start.as_str()),
        OsString::from("--"),
        path.as_path().as_os_str().to_os_string(),
    ];
    let out = GitCommand::read(&ctx.root, args).run()?;
    if out.truncated {
        return Err(parse_error("log output truncated"));
    }
    parse_history_output(&out.stdout)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryCacheKey {
    repo: PathBuf,
    start: Oid,
    path: RepoPath,
    generation: u64,
}

struct CachedHistoryWalk {
    key: HistoryCacheKey,
    entries: Vec<FileHistoryEntry>,
    /// The walk returned fewer entries than requested, so it reached the end
    /// of the file's history and can serve any later page without git.
    complete: bool,
}

static HISTORY_CACHE: LazyLock<Mutex<Option<CachedHistoryWalk>>> =
    LazyLock::new(|| Mutex::new(None));

fn page_from_walk(entries: &[FileHistoryEntry], page_start: usize) -> FileHistoryPage {
    let remaining = entries.len().saturating_sub(page_start);
    let has_more = remaining > FILE_HISTORY_PAGE_SIZE;
    let page_entries = if page_start < entries.len() {
        let end = entries
            .len()
            .min(page_start.saturating_add(FILE_HISTORY_PAGE_SIZE));
        entries[page_start..end].to_vec()
    } else {
        Vec::new()
    };
    FileHistoryPage {
        entries: page_entries,
        has_more,
    }
}

/// One page (0-based) of the history of `path`, following renames/copies.
///
/// `--follow` rewrites the pathspec while walking history, so `--skip` cannot
/// page it: skipped commits are never diffed and a rename crossing a page
/// boundary loses its path switch. Each page instead runs the same walk from
/// the same start with `-n (page + 1) * 200 + 1` and drops the first
/// `page * 200` entries, keeping merge branches and rename paths intact.
pub fn file_history(
    ctx: &RepositoryContext,
    path: &RepoPath,
    page: usize,
) -> Result<FileHistoryPage, GitError> {
    file_history_with_generation(ctx, path, page, 0)
}

/// Like [`file_history`], with a caller generation in the walk cache key so a
/// repository refresh never serves a walk from an older state.
pub fn file_history_with_generation(
    ctx: &RepositoryContext,
    path: &RepoPath,
    page: usize,
    generation: u64,
) -> Result<FileHistoryPage, GitError> {
    let Some(start) = head_oid(ctx)? else {
        return Ok(FileHistoryPage {
            entries: Vec::new(),
            has_more: false,
        });
    };
    let page_start = page.saturating_mul(FILE_HISTORY_PAGE_SIZE);
    let fetch = page_start
        .saturating_add(FILE_HISTORY_PAGE_SIZE)
        .saturating_add(1);
    let key = HistoryCacheKey {
        repo: ctx.root.clone(),
        start,
        path: path.clone(),
        generation,
    };
    {
        let guard = HISTORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(walk) = guard.as_ref().filter(|walk| walk.key == key)
            && (walk.complete || walk.entries.len() >= fetch)
        {
            return Ok(page_from_walk(&walk.entries, page_start));
        }
    }
    let entries = history_walk(ctx, path, &key.start, fetch)?;
    let complete = entries.len() < fetch;
    let page = page_from_walk(&entries, page_start);
    let mut guard = HISTORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(CachedHistoryWalk {
        key,
        entries,
        complete,
    });
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rename_chain_entries_from_nul_stream() {
        let raw = concat!(
            "1111111111111111111111111111111111111111\0",
            "2222222222222222222222222222222222222222\0",
            "Alice\0a@e\0",
            "1704067200\0\0",
            "rename b to c\0",
            "\nR100\0b\0c\0",
            "2222222222222222222222222222222222222222\0",
            "3333333333333333333333333333333333333333\0",
            "Alice\0a@e\0",
            "1704067140\0\0",
            "rename a to b\0",
            "\nR100\0a\0b\0",
        );
        let entries = parse_history_output(raw.as_bytes()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, RepoPath::new("c").unwrap());
        assert_eq!(entries[0].old_path, Some(RepoPath::new("b").unwrap()));
        assert_eq!(entries[0].kind, ChangeKind::Renamed);
        assert_eq!(entries[1].path, RepoPath::new("b").unwrap());
        assert_eq!(entries[1].old_path, Some(RepoPath::new("a").unwrap()));
    }
}
