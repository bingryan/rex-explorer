//! Line attribution via `git blame --porcelain`.
//!
//! Chosen flags: `--porcelain` only. No `-M`/`-C`/`-w`: attribution is exact,
//! so lines moved within a file (or whitespace-only edits) belong to the
//! commit that moved/changed them. Options can be added later.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use super::diff::{DiffSide, MAX_DIFF_BYTES, load_side_with_timeout};
use super::error::GitError;
use super::exec::{CancelToken, GitCommand};
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status::{repo_path_from_bytes, unquote_c_path};

/// Hard time budget for one blame command.
pub const BLAME_TIMEOUT: Duration = Duration::from_secs(10);

/// The parent revision/path a blamed line came from (`previous` header).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlamePrevious {
    pub commit: Oid,
    pub path: RepoPath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameLine {
    /// Commit the line belongs to (all-zero oid for uncommitted lines).
    pub commit: Oid,
    pub original_line: u32,
    pub final_line: u32,
    pub author: String,
    pub author_time: i64,
    pub summary: String,
    /// Path of the file in `commit`.
    pub path: RepoPath,
    /// `previous <sha> <path>` for blame-parent navigation.
    pub previous: Option<BlamePrevious>,
    /// Working-tree line not committed yet (`0000...` commit).
    pub uncommitted: bool,
    /// The source line text (without the leading tab).
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blame {
    pub path: RepoPath,
    /// Revision blamed, or `None` for the working tree.
    pub rev: Option<Oid>,
    pub lines: Vec<BlameLine>,
}

#[derive(Debug, Clone)]
struct Meta {
    author: String,
    author_time: i64,
    summary: String,
    path: RepoPath,
    previous: Option<BlamePrevious>,
}

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "blame",
        detail: detail.into(),
    }
}

fn is_zero_oid(oid: &Oid) -> bool {
    oid.as_str().bytes().all(|byte| byte == b'0')
}

fn parse_previous(rest: &[u8], fallback_path: &RepoPath) -> Result<BlamePrevious, GitError> {
    // `<sha> <path>`; the path may contain spaces.
    let split = rest
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or_else(|| parse_error("malformed previous line"))?;
    let sha = String::from_utf8_lossy(&rest[..split]);
    let commit = Oid::new(&sha)?;
    let path_bytes = rest
        .get(split + 1..)
        .filter(|bytes| !bytes.is_empty())
        .ok_or_else(|| parse_error("missing previous path"))?;
    let path = if path_bytes.is_empty() {
        fallback_path.clone()
    } else {
        repo_path_from_bytes(&unquote_c_path(path_bytes))?
    };
    Ok(BlamePrevious { commit, path })
}

fn parse_porcelain(raw: &[u8], requested: &RepoPath) -> Result<Vec<BlameLine>, GitError> {
    let lines: Vec<&[u8]> = raw.split(|byte| *byte == b'\n').collect();
    let mut cache: HashMap<Oid, Meta> = HashMap::new();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.is_empty() {
            i += 1;
            continue;
        }
        if line[0] == b'\t' {
            i += 1;
            continue;
        }
        let text = String::from_utf8_lossy(line);
        let mut parts = text.split_whitespace();
        let Some(sha) = parts.next() else {
            i += 1;
            continue;
        };
        let Ok(commit) = Oid::new(sha) else {
            return Err(parse_error(format!("expected commit header, got {text:?}")));
        };
        let original_line = parts
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| parse_error("missing original line number"))?;
        let final_line = parts
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| parse_error("missing final line number"))?;
        let has_count = parts.next().is_some();
        i += 1;
        let mut author = None;
        let mut author_time = None;
        let mut summary = None;
        let mut path = None;
        let mut previous = None;
        while i < lines.len() && !lines[i].starts_with(b"\t") {
            let header = lines[i];
            if header.is_empty() {
                i += 1;
                continue;
            }
            if let Some(rest) = header.strip_prefix(b"author ") {
                author = Some(String::from_utf8_lossy(rest).into_owned());
            } else if let Some(rest) = header.strip_prefix(b"author-time ") {
                author_time = Some(
                    String::from_utf8_lossy(rest)
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| parse_error("invalid author-time"))?,
                );
            } else if let Some(rest) = header.strip_prefix(b"summary ") {
                summary = Some(String::from_utf8_lossy(rest).into_owned());
            } else if let Some(rest) = header.strip_prefix(b"previous ") {
                let fallback = path
                    .as_ref()
                    .or_else(|| cache.get(&commit).map(|meta| &meta.path))
                    .unwrap_or(requested);
                previous = Some(parse_previous(rest, fallback)?);
            } else if let Some(rest) = header.strip_prefix(b"filename ") {
                path = Some(repo_path_from_bytes(&unquote_c_path(rest))?);
            }
            i += 1;
        }
        let meta = if let Some(meta) = cache.get_mut(&commit) {
            if let Some(author) = author {
                meta.author = author;
            }
            if let Some(author_time) = author_time {
                meta.author_time = author_time;
            }
            if let Some(summary) = summary {
                meta.summary = summary;
            }
            if let Some(path) = path {
                meta.path = path;
            }
            if let Some(previous) = previous {
                meta.previous = Some(previous);
            }
            meta.clone()
        } else if author.is_none()
            && author_time.is_none()
            && summary.is_none()
            && path.is_none()
            && previous.is_none()
            && !has_count
        {
            return Err(parse_error("continuation line without commit header"));
        } else {
            let meta = Meta {
                author: author.unwrap_or_default(),
                author_time: author_time.unwrap_or_default(),
                summary: summary.unwrap_or_default(),
                path: path.unwrap_or_else(|| requested.clone()),
                previous,
            };
            cache.insert(commit.clone(), meta.clone());
            meta
        };
        let mut content = String::new();
        if i < lines.len() && lines[i].starts_with(b"\t") {
            let raw = &lines[i][1..];
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            content = String::from_utf8_lossy(raw).into_owned();
            i += 1;
        }
        out.push(BlameLine {
            uncommitted: is_zero_oid(&commit),
            commit,
            original_line,
            final_line,
            author: meta.author,
            author_time: meta.author_time,
            summary: meta.summary,
            path: meta.path,
            previous: meta.previous,
            content,
        });
    }
    Ok(out)
}

fn blob_size(
    ctx: &RepositoryContext,
    path: &RepoPath,
    rev: Option<&Oid>,
    timeout: Duration,
) -> Result<u64, GitError> {
    let Some(rev) = rev else {
        let full = ctx.root.join(path.as_path());
        return match std::fs::symlink_metadata(&full) {
            Ok(meta) => Ok(meta.len()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
            Err(error) => Err(GitError::Io(error)),
        };
    };
    let mut spec = OsString::from(rev.as_str());
    spec.push(":");
    spec.push(path.as_path().as_os_str());
    let out = GitCommand::new(&ctx.root)
        .arg("cat-file")
        .arg("-s")
        .arg(spec)
        .timeout(timeout)
        .run()?;
    if out.truncated {
        return Err(parse_error("blob size output truncated"));
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| parse_error("invalid blob size"))
}

/// Blame `path` at `rev` (or the working tree when `None`) with the default
/// 10 s budget and no cancellation.
pub fn blame(
    ctx: &RepositoryContext,
    path: &RepoPath,
    rev: Option<&Oid>,
) -> Result<Blame, GitError> {
    blame_with_timeout(ctx, path, rev, BLAME_TIMEOUT, None)
}

/// Blame with an explicit timeout and optional cancellation token.
pub fn blame_with_timeout(
    ctx: &RepositoryContext,
    path: &RepoPath,
    rev: Option<&Oid>,
    timeout: Duration,
    cancel: Option<CancelToken>,
) -> Result<Blame, GitError> {
    let size = blob_size(ctx, path, rev, timeout)?;
    if size > MAX_DIFF_BYTES as u64 {
        return Err(GitError::TooLarge {
            path: PathBuf::from(path.as_path()),
            size,
            limit: MAX_DIFF_BYTES,
        });
    }
    let side = match rev {
        Some(rev) => DiffSide::Rev(rev.clone()),
        None => DiffSide::WorkTree,
    };
    let blob = load_side_with_timeout(&ctx.root, &side, path, timeout)?;
    if blob.truncated {
        return Err(GitError::TooLarge {
            path: PathBuf::from(path.as_path()),
            size: (blob.bytes.len() + 1) as u64,
            limit: MAX_DIFF_BYTES,
        });
    }
    if blob.bytes.iter().take(8192).any(|byte| *byte == 0) {
        return Err(GitError::Binary {
            path: PathBuf::from(path.as_path()),
        });
    }
    let mut args: Vec<OsString> = vec![OsString::from("blame"), OsString::from("--porcelain")];
    if let Some(rev) = rev {
        args.push(OsString::from(rev.as_str()));
    }
    args.push(OsString::from("--"));
    args.push(path.as_path().as_os_str().to_os_string());
    let mut command = GitCommand::new(&ctx.root).args(args).timeout(timeout);
    if let Some(token) = cancel {
        command = command.cancel_token(token);
    }
    let out = command.run()?;
    if out.truncated {
        return Err(parse_error("blame output truncated"));
    }
    let lines = parse_porcelain(&out.stdout, path)?;
    Ok(Blame {
        path: path.clone(),
        rev: rev.cloned(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_groups_continuations_and_previous() {
        let raw = concat!(
            "1111111111111111111111111111111111111111 1 1 2\n",
            "author Alice\n",
            "author-time 100\n",
            "summary first\n",
            "boundary\n",
            "filename a.txt\n",
            "\tone\n",
            "1111111111111111111111111111111111111111 2 2\n",
            "\ttwo\n",
            "2222222222222222222222222222222222222222 3 3 1\n",
            "author Bob\n",
            "author-time 200\n",
            "summary second\n",
            "previous 1111111111111111111111111111111111111111 a.txt\n",
            "filename a.txt\n",
            "\tthree\n",
        );
        let path = RepoPath::new("a.txt").unwrap();
        let lines = parse_porcelain(raw.as_bytes(), &path).unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].author, "Alice");
        assert_eq!(lines[0].original_line, 1);
        assert_eq!(lines[0].final_line, 1);
        assert_eq!(lines[0].content, "one");
        assert!(lines[0].previous.is_none());
        assert!(!lines[0].uncommitted);
        assert_eq!(lines[1].original_line, 2);
        assert_eq!(lines[1].author, "Alice");
        assert_eq!(lines[2].author, "Bob");
        assert_eq!(lines[2].summary, "second");
        let previous = lines[2].previous.as_ref().unwrap();
        assert_eq!(
            previous.commit.as_str(),
            "1111111111111111111111111111111111111111"
        );
        assert_eq!(previous.path, path);
    }

    #[test]
    fn parses_uncommitted_zero_commit() {
        let raw = concat!(
            "0000000000000000000000000000000000000000 1 1 1\n",
            "author Not Committed Yet\n",
            "author-time 300\n",
            "summary Version of a.txt from a.txt\n",
            "previous 1111111111111111111111111111111111111111 a.txt\n",
            "filename a.txt\n",
            "\tnew line\n",
        );
        let path = RepoPath::new("a.txt").unwrap();
        let lines = parse_porcelain(raw.as_bytes(), &path).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].uncommitted);
        assert_eq!(lines[0].content, "new line");
        assert!(lines[0].previous.is_some());
    }
}
