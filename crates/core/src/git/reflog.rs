//! Read-only reflog pages for `HEAD` and local branches.
//!
//! Reflog entries are read from Git's on-disk reflog files (resolved through
//! `git rev-parse --git-path`, so linked worktrees work) rather than
//! `git log -g`: `git log -g` silently skips entries whose object has been
//! pruned, while the view must show them as gone so the SHA can still be
//! copied. Commit subjects and commit timestamps for entries whose objects
//! still exist are resolved with one `git log --no-walk --stdin` query, and
//! object presence is checked with one `git cat-file --batch-check` query.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::repo::{Oid, RepositoryContext};

/// Which reflog action a `%gs` message starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflogAction {
    Checkout,
    Commit,
    Reset,
    Rebase,
    Merge,
    Pull,
    CherryPick,
    Amend,
    Other,
}

impl ReflogAction {
    /// Parse the action verb from the start of a reflog message.
    pub fn parse(message: &str) -> Self {
        let prefix = message
            .split(':')
            .next()
            .unwrap_or(message)
            .trim()
            .to_ascii_lowercase();
        if prefix.starts_with("commit (amend)") {
            ReflogAction::Amend
        } else if prefix.starts_with("commit") {
            ReflogAction::Commit
        } else if prefix.starts_with("checkout") {
            ReflogAction::Checkout
        } else if prefix.starts_with("reset") {
            ReflogAction::Reset
        } else if prefix.starts_with("rebase") {
            ReflogAction::Rebase
        } else if prefix.starts_with("merge") {
            ReflogAction::Merge
        } else if prefix.starts_with("pull") {
            ReflogAction::Pull
        } else if prefix.starts_with("cherry-pick") {
            ReflogAction::CherryPick
        } else {
            ReflogAction::Other
        }
    }

    /// Short lowercase label for chips and notices.
    pub fn label(self) -> &'static str {
        match self {
            ReflogAction::Checkout => "checkout",
            ReflogAction::Commit => "commit",
            ReflogAction::Reset => "reset",
            ReflogAction::Rebase => "rebase",
            ReflogAction::Merge => "merge",
            ReflogAction::Pull => "pull",
            ReflogAction::CherryPick => "cherry-pick",
            ReflogAction::Amend => "amend",
            ReflogAction::Other => "other",
        }
    }
}

/// One reflog entry in newest-first order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    pub sha: Oid,
    /// Short reflog selector, e.g. `HEAD@{3}` or `main@{0}`.
    pub selector: String,
    pub action: ReflogAction,
    /// Full reflog message (`%gs` equivalent).
    pub message: String,
    /// Subject of the commit the entry points at (`%s` equivalent); empty
    /// when the object is gone or is not a commit.
    pub subject: String,
    /// Commit timestamp (`%ct` equivalent); `0` when the object is gone or is
    /// not a commit.
    pub committed_at: i64,
    /// Whether the object named by `sha` is a commit still present in the
    /// object store. Non-commit objects and missing objects are both false.
    pub exists: bool,
    /// Whether any object named by `sha` is still present in the object store
    /// (true for non-commit objects such as trees, blobs, and tags).
    pub present: bool,
}

/// Object presence and kind for a reflog SHA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectKind {
    Missing,
    Commit,
    Other,
}

/// One page of reflog entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogPage {
    pub entries: Vec<ReflogEntry>,
    pub has_more: bool,
    /// Set when the ref has no reflog (unborn HEAD, reflogs disabled, or a
    /// branch that was never logged). The page is empty in that case.
    pub reason: Option<String>,
    /// Optional note shown in the Reflog view header.
    pub note: Option<String>,
}

/// How the repository stores refs and reflogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefStorage {
    Files,
    Reftable,
}

const REFTABLE_NOTE: &str = "pruned entries are not shown (reftable)";
const REFTABLE_FORMAT: &str = "%H%x00%gd%x00%gs%x00%s%x00%ct%x1e";

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Validate an allowed reflog ref: `HEAD` or `refs/heads/<branch>`, never
/// `refs/stash`.
fn validate_ref_name(ctx: &RepositoryContext, ref_name: &str) -> Result<(), GitError> {
    if ref_name == "refs/stash" {
        return Err(failed("refs/stash is not available in the reflog view"));
    }
    if ref_name == "HEAD" {
        return Ok(());
    }
    let Some(branch) = ref_name.strip_prefix("refs/heads/") else {
        return Err(failed(format!(
            "unsupported reflog ref (expected HEAD or refs/heads/<branch>): {ref_name}"
        )));
    };
    if branch.is_empty() || branch.starts_with('-') || branch.contains("@{") {
        return Err(failed(format!("invalid ref name: {ref_name}")));
    }
    let full_ref = format!("refs/heads/{branch}");
    match GitCommand::read(&ctx.root, ["check-ref-format", full_ref.as_str()])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(_) => Ok(()),
        Err(GitError::Failed { .. }) => Err(failed(format!("invalid ref name: {ref_name}"))),
        Err(err) => Err(err),
    }
}

/// Detect the repository's ref storage format (`files` or `reftable`).
fn ref_storage(ctx: &RepositoryContext) -> Result<RefStorage, GitError> {
    let probe = GitCommand::read(&ctx.root, ["rev-parse", "--show-ref-format"])
        .timeout(TIMEOUT_PROBE)
        .run();
    let format = match probe {
        Ok(out) if !out.truncated => {
            let text = String::from_utf8_lossy(&out.stdout)
                .trim()
                .to_ascii_lowercase();
            (!text.is_empty()).then_some(text)
        }
        Ok(_) => None,
        Err(GitError::Failed { .. }) => None,
        Err(err) => return Err(err),
    };
    let format = match format {
        Some(format) => format,
        None => {
            let config = GitCommand::read(&ctx.root, ["config", "--get", "extensions.refStorage"])
                .timeout(TIMEOUT_PROBE)
                .run();
            match config {
                Ok(out) if !out.truncated => String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase(),
                Ok(_) => String::new(),
                Err(GitError::Failed { .. }) => String::new(),
                Err(err) => return Err(err),
            }
        }
    };
    if format == "reftable" {
        Ok(RefStorage::Reftable)
    } else {
        Ok(RefStorage::Files)
    }
}

fn is_missing_reflog_error(error: &GitError) -> bool {
    let GitError::Failed { stderr, .. } = error else {
        return false;
    };
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains("unknown revision")
        || stderr.contains("ambiguous argument")
        || stderr.contains("does not have any commits")
        || stderr.contains("log for")
}

fn no_reflog_reason(short_ref: &str) -> String {
    format!("no reflog for {short_ref} (a new repository or core.logAllRefUpdates=false)")
}

/// Read one reftable reflog page through `git reflog show`.
fn read_reftable_entries(
    ctx: &RepositoryContext,
    ref_name: &str,
    skip: usize,
    limit: usize,
) -> Result<(Vec<ReflogEntry>, bool), GitError> {
    let format_arg = format!("--format={REFTABLE_FORMAT}");
    let skip_arg = format!("--skip={skip}");
    let max_arg = format!("--max-count={}", limit.saturating_add(1));
    let out = GitCommand::read(
        &ctx.root,
        ["reflog", "show", &format_arg, &skip_arg, &max_arg, ref_name],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "reftable reflog",
            detail: "git reflog show output truncated".to_string(),
        });
    }
    let mut entries = Vec::new();
    for chunk in out.stdout.split(|b| *b == 0x1e) {
        let chunk = trim_newlines(chunk);
        if chunk.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = chunk.split(|b| *b == 0).collect();
        if fields.len() != 5 {
            return Err(GitError::Parse {
                what: "reftable reflog",
                detail: format!(
                    "expected 5 NUL-separated fields in reftable reflog, got {}",
                    fields.len()
                ),
            });
        }
        let raw_sha = String::from_utf8_lossy(fields[0]);
        let Ok(sha) = Oid::new(&raw_sha) else {
            return Err(GitError::Parse {
                what: "reftable reflog",
                detail: format!("invalid oid in reftable reflog: {raw_sha:?}"),
            });
        };
        let selector = String::from_utf8_lossy(fields[1]).into_owned();
        let message = String::from_utf8_lossy(fields[2]).into_owned();
        let subject = String::from_utf8_lossy(fields[3]).into_owned();
        let raw_time = String::from_utf8_lossy(fields[4]);
        let committed_at = raw_time
            .trim()
            .parse::<i64>()
            .map_err(|_| GitError::Parse {
                what: "reftable reflog",
                detail: format!("invalid commit time: {raw_time:?}"),
            })?;
        entries.push(ReflogEntry {
            sha,
            selector,
            action: ReflogAction::parse(&message),
            message,
            subject,
            committed_at,
            exists: true,
            present: true,
        });
    }
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    Ok((entries, has_more))
}

/// Resolve the absolute path of the on-disk reflog file for `ref_name`.
fn reflog_path(ctx: &RepositoryContext, ref_name: &str) -> Result<PathBuf, GitError> {
    let log_path = format!("logs/{ref_name}");
    let out = GitCommand::read(
        &ctx.root,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            &log_path,
        ],
    )
    .timeout(TIMEOUT_PROBE)
    .run()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return Err(GitError::Parse {
            what: "reflog path",
            detail: "git rev-parse --git-path returned an empty path".to_string(),
        });
    }
    Ok(PathBuf::from(path))
}

/// Parse one reflog file line into `(new_sha, message)`.
fn parse_reflog_line(line: &str) -> Option<(Oid, String)> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() {
        return None;
    }
    let (header, message) = match line.split_once('\t') {
        Some((header, message)) => (header, message.to_string()),
        None => (line, String::new()),
    };
    let new_sha = header.split_whitespace().nth(1)?;
    let sha = Oid::new(new_sha).ok()?;
    Some((sha, message))
}

/// Read the selected newest-first window of the reflog file without loading
/// the whole file: keep only the last `skip + limit` entries.
// TODO: read huge reflogs backward instead of scanning forward; reflogs are
// small today and the window cap keeps memory bounded.
fn read_reflog_window(
    path: &PathBuf,
    skip: usize,
    limit: usize,
) -> Result<(VecDeque<(Oid, String)>, usize), GitError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok((VecDeque::new(), 0));
        }
        Err(err) => return Err(GitError::Io(err)),
    };
    let mut reader = BufReader::new(file);
    let window = skip.saturating_add(limit);
    let mut kept: VecDeque<(Oid, String)> = VecDeque::with_capacity(window.min(1024));
    let mut total = 0usize;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let Some(entry) = parse_reflog_line(&line) else {
            continue;
        };
        total += 1;
        kept.push_back(entry);
        while kept.len() > window {
            kept.pop_front();
        }
    }
    Ok((kept, total))
}

/// Object presence and type for a batch of shas.
fn check_objects(
    ctx: &RepositoryContext,
    shas: &[Oid],
) -> Result<HashMap<Oid, ObjectKind>, GitError> {
    if shas.is_empty() {
        return Ok(HashMap::new());
    }
    let mut input = String::new();
    for sha in shas {
        input.push_str(sha.as_str());
        input.push('\n');
    }
    let out = GitCommand::read(&ctx.root, ["cat-file", "--batch-check"])
        .stdin(input)
        .timeout(TIMEOUT_QUERY)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "reflog objects",
            detail: "cat-file --batch-check output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(raw_sha) = parts.next() else {
            continue;
        };
        let Some(kind) = parts.next() else {
            continue;
        };
        let Ok(sha) = Oid::new(raw_sha) else {
            continue;
        };
        let kind = match kind {
            "missing" => ObjectKind::Missing,
            "commit" => ObjectKind::Commit,
            _ => ObjectKind::Other,
        };
        found.insert(sha, kind);
    }
    Ok(found)
}

/// Resolve subject and commit timestamp for existing commit objects.
fn commit_metadata(
    ctx: &RepositoryContext,
    shas: &[Oid],
) -> Result<HashMap<Oid, (String, i64)>, GitError> {
    let mut unique: Vec<&Oid> = Vec::new();
    for sha in shas {
        if !unique.contains(&sha) {
            unique.push(sha);
        }
    }
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let mut input = String::new();
    for sha in &unique {
        input.push_str(sha.as_str());
        input.push('\n');
    }
    let out = GitCommand::read(
        &ctx.root,
        [
            "log",
            "--no-walk=unsorted",
            "--stdin",
            "--no-show-signature",
            "--format=%H%x00%s%x00%ct%x1e",
        ],
    )
    .stdin(input)
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "reflog metadata",
            detail: "git log output truncated".to_string(),
        });
    }
    let mut metadata = HashMap::new();
    for chunk in out.stdout.split(|b| *b == 0x1e) {
        let chunk = trim_newlines(chunk);
        if chunk.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = chunk.split(|b| *b == 0).collect();
        if fields.len() != 3 {
            return Err(GitError::Parse {
                what: "reflog metadata",
                detail: format!(
                    "expected 3 NUL-separated fields in reflog metadata, got {}",
                    fields.len()
                ),
            });
        }
        let raw_sha = String::from_utf8_lossy(fields[0]);
        let Ok(sha) = Oid::new(&raw_sha) else {
            return Err(GitError::Parse {
                what: "reflog metadata",
                detail: format!("invalid oid in reflog metadata: {raw_sha:?}"),
            });
        };
        let subject = String::from_utf8_lossy(fields[1]).into_owned();
        let raw_time = String::from_utf8_lossy(fields[2]);
        let committed_at = raw_time
            .trim()
            .parse::<i64>()
            .map_err(|_| GitError::Parse {
                what: "reflog metadata",
                detail: format!("invalid commit time: {raw_time:?}"),
            })?;
        metadata.insert(sha, (subject, committed_at));
    }
    Ok(metadata)
}

fn trim_newlines(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes
        .strip_prefix(b"\n")
        .or_else(|| bytes.strip_prefix(b"\r"))
    {
        bytes = rest;
    }
    while let Some(rest) = bytes
        .strip_suffix(b"\n")
        .or_else(|| bytes.strip_suffix(b"\r"))
    {
        bytes = rest;
    }
    bytes
}

/// Load one page of reflog entries for `ref_name`, newest first.
///
/// `skip` counts entries from the newest (`@{0}`); `limit` bounds the page.
/// A missing reflog file returns an empty page with `reason` set instead of
/// an error.
pub fn reflog_page(
    ctx: &RepositoryContext,
    ref_name: &str,
    skip: usize,
    limit: usize,
) -> Result<ReflogPage, GitError> {
    validate_ref_name(ctx, ref_name)?;
    let short_ref = if ref_name == "HEAD" {
        "HEAD"
    } else {
        ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name)
    };
    if ref_storage(ctx)? == RefStorage::Reftable {
        let (entries, has_more) = match read_reftable_entries(ctx, ref_name, skip, limit) {
            Ok(value) => value,
            Err(error) if skip == 0 && is_missing_reflog_error(&error) => {
                return Ok(ReflogPage {
                    entries: Vec::new(),
                    has_more: false,
                    reason: Some(no_reflog_reason(short_ref)),
                    note: Some(REFTABLE_NOTE.to_string()),
                });
            }
            Err(error) => return Err(error),
        };
        if skip == 0 && entries.is_empty() && !has_more {
            return Ok(ReflogPage {
                entries: Vec::new(),
                has_more: false,
                reason: Some(no_reflog_reason(short_ref)),
                note: Some(REFTABLE_NOTE.to_string()),
            });
        }
        return Ok(ReflogPage {
            entries,
            has_more,
            reason: None,
            note: Some(REFTABLE_NOTE.to_string()),
        });
    }
    let path = reflog_path(ctx, ref_name)?;
    let (kept, total) = read_reflog_window(&path, skip, limit)?;
    if total == 0 {
        return Ok(ReflogPage {
            entries: Vec::new(),
            has_more: false,
            reason: Some(no_reflog_reason(short_ref)),
            note: None,
        });
    }
    let has_more = total > skip.saturating_add(limit);
    let selected: Vec<(Oid, String)> = kept.iter().rev().skip(skip).take(limit).cloned().collect();
    let shas: Vec<Oid> = selected.iter().map(|(sha, _)| sha.clone()).collect();
    let kinds = check_objects(ctx, &shas)?;
    let live_commits: Vec<Oid> = shas
        .iter()
        .filter(|sha| kinds.get(*sha) == Some(&ObjectKind::Commit))
        .cloned()
        .collect();
    let metadata = commit_metadata(ctx, &live_commits)?;

    let entries = selected
        .into_iter()
        .enumerate()
        .map(|(offset, (sha, message))| {
            let kind = kinds.get(&sha).copied().unwrap_or(ObjectKind::Missing);
            let present = kind != ObjectKind::Missing;
            let exists = kind == ObjectKind::Commit;
            let (subject, committed_at) = metadata
                .get(&sha)
                .cloned()
                .unwrap_or_else(|| (String::new(), 0));
            ReflogEntry {
                action: ReflogAction::parse(&message),
                selector: format!("{short_ref}@{{{}}}", skip + offset),
                sha,
                message,
                subject,
                committed_at,
                exists,
                present,
            }
        })
        .collect();

    Ok(ReflogPage {
        entries,
        has_more,
        reason: None,
        note: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_parses_verb_prefixes() {
        assert_eq!(
            ReflogAction::parse("commit (initial): x"),
            ReflogAction::Commit
        );
        assert_eq!(
            ReflogAction::parse("commit (amend): x"),
            ReflogAction::Amend
        );
        assert_eq!(
            ReflogAction::parse("checkout: moving from a to b"),
            ReflogAction::Checkout
        );
        assert_eq!(
            ReflogAction::parse("reset: moving to HEAD~1"),
            ReflogAction::Reset
        );
        assert_eq!(
            ReflogAction::parse("rebase (finish): returning to refs/heads/x"),
            ReflogAction::Rebase
        );
        assert_eq!(
            ReflogAction::parse("merge feature: Fast-forward"),
            ReflogAction::Merge
        );
        assert_eq!(
            ReflogAction::parse("pull: Fast-forward"),
            ReflogAction::Pull
        );
        assert_eq!(
            ReflogAction::parse("cherry-pick: x"),
            ReflogAction::CherryPick
        );
        assert_eq!(ReflogAction::parse("clone: from x"), ReflogAction::Other);
        assert_eq!(ReflogAction::parse(""), ReflogAction::Other);
    }

    #[test]
    fn parse_line_handles_tabs_in_message() {
        let line = "0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 T <t@e> 1 +0000\tcommit: a\tb 日本\n";
        let (sha, message) = parse_reflog_line(line).unwrap();
        assert_eq!(sha.as_str(), "1111111111111111111111111111111111111111");
        assert_eq!(message, "commit: a\tb 日本");
    }
}
