//! File history with rename/copy following (`git log --follow`).

use std::ffi::OsString;

use super::commit::{GitCommit, LOG_FIELDS, LOG_FORMAT, parse_record};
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

fn history_segment(
    ctx: &RepositoryContext,
    path: &RepoPath,
    from_parent: Option<&Oid>,
    fetch: usize,
) -> Result<Vec<FileHistoryEntry>, GitError> {
    let mut args: Vec<OsString> = vec![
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
    ];
    if let Some(parent) = from_parent {
        args.push(OsString::from(parent.as_str()));
    }
    args.push(OsString::from("--"));
    args.push(path.as_path().as_os_str().to_os_string());
    let out = GitCommand::read(&ctx.root, args).run()?;
    if out.truncated {
        return Err(parse_error("log output truncated"));
    }
    parse_history_output(&out.stdout)
}

/// One page (0-based) of the history of `path`, following renames/copies.
///
/// `--follow` rewrites the pathspec while walking history, so `--skip` cannot
/// page it: skipped commits are never diffed and a rename crossing a page
/// boundary loses its path switch. Pages after the first are therefore built
/// by continuing from the last entry of the previous page (`<last>^` with the
/// path that entry had before its change).
pub fn file_history(
    ctx: &RepositoryContext,
    path: &RepoPath,
    page: usize,
) -> Result<FileHistoryPage, GitError> {
    let fetch = FILE_HISTORY_PAGE_SIZE.saturating_add(1);
    let mut current_path = path.clone();
    let mut from_parent: Option<Oid> = None;
    for current_page in 0..=page {
        let mut entries = history_segment(ctx, &current_path, from_parent.as_ref(), fetch)?;
        let has_more = entries.len() > FILE_HISTORY_PAGE_SIZE;
        entries.truncate(FILE_HISTORY_PAGE_SIZE);
        if current_page == page {
            return Ok(FileHistoryPage { entries, has_more });
        }
        if !has_more {
            return Ok(FileHistoryPage {
                entries: Vec::new(),
                has_more: false,
            });
        }
        let Some(last) = entries.last() else {
            return Ok(FileHistoryPage {
                entries: Vec::new(),
                has_more: false,
            });
        };
        let Some(parent) = last.commit.parents.first().cloned() else {
            return Ok(FileHistoryPage {
                entries: Vec::new(),
                has_more: false,
            });
        };
        current_path = if matches!(last.kind, ChangeKind::Renamed | ChangeKind::Copied) {
            last.old_path.clone().unwrap_or_else(|| last.path.clone())
        } else {
            last.path.clone()
        };
        from_parent = Some(parent);
    }
    unreachable!("the page loop returns on the requested page")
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
