//! Git worktree listing and per-worktree summaries.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use std::ffi::OsString;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepositoryContext};
use super::status::parse_status;

/// How `add_worktree` chooses the new worktree's checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewWorktree {
    NewBranch(String),
    ExistingBranch(String),
    Detached(Oid),
}

/// One worktree record from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<Oid>,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub is_main: bool,
    pub is_current: bool,
}

/// Per-worktree dirty count and upstream divergence. `missing` is true when
/// the worktree directory no longer exists on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeSummary {
    pub dirty_count: u64,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub missing: bool,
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

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "worktrees",
        detail: detail.into(),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => a == b,
    }
}

/// Parse `git worktree list --porcelain -z` output. Fields are NUL-separated;
/// an empty field terminates one worktree record.
pub fn parse_worktree_list(
    raw: &[u8],
    current_root: Option<&Path>,
) -> Result<Vec<Worktree>, GitError> {
    let mut worktrees = Vec::new();
    let fields = raw.split(|byte| *byte == 0);
    let mut path: Option<PathBuf> = None;
    let mut head: Option<Oid> = None;
    let mut branch: Option<String> = None;
    let mut detached = false;
    let mut bare = false;
    let mut locked: Option<String> = None;
    let mut prunable: Option<String> = None;
    let mut is_main = false;

    let finish = |worktrees: &mut Vec<Worktree>,
                  path: &mut Option<PathBuf>,
                  head: &mut Option<Oid>,
                  branch: &mut Option<String>,
                  detached: &mut bool,
                  bare: &mut bool,
                  locked: &mut Option<String>,
                  prunable: &mut Option<String>,
                  is_main: &mut bool| {
        if let Some(record_path) = path.take() {
            let current = current_root.is_some_and(|root| same_path(root, &record_path));
            worktrees.push(Worktree {
                path: record_path,
                head: head.take(),
                branch: branch.take(),
                detached: std::mem::take(detached),
                bare: std::mem::take(bare),
                locked: locked.take(),
                prunable: prunable.take(),
                is_main: std::mem::replace(is_main, false),
                is_current: current,
            });
        }
    };

    for field in fields {
        if field.is_empty() {
            finish(
                &mut worktrees,
                &mut path,
                &mut head,
                &mut branch,
                &mut detached,
                &mut bare,
                &mut locked,
                &mut prunable,
                &mut is_main,
            );
            continue;
        }
        let key_end = field
            .iter()
            .position(|byte| *byte == b' ')
            .unwrap_or(field.len());
        let key = &field[..key_end];
        let rest_bytes = if key_end < field.len() {
            &field[key_end + 1..]
        } else {
            &[][..]
        };
        let rest = String::from_utf8_lossy(rest_bytes);
        match key {
            b"worktree" => {
                if path.is_some() {
                    finish(
                        &mut worktrees,
                        &mut path,
                        &mut head,
                        &mut branch,
                        &mut detached,
                        &mut bare,
                        &mut locked,
                        &mut prunable,
                        &mut is_main,
                    );
                }
                path = Some(path_from_bytes(rest_bytes));
                is_main = worktrees.is_empty();
            }
            b"HEAD" => {
                head = Some(Oid::new(rest.as_ref())?);
            }
            b"branch" => {
                let name = rest.strip_prefix("refs/heads/").unwrap_or(rest.as_ref());
                branch = Some(name.to_string());
                detached = false;
            }
            b"detached" => {
                detached = true;
                branch = None;
            }
            b"bare" => bare = true,
            b"locked" => locked = Some(rest.to_string()),
            b"prunable" => prunable = Some(rest.to_string()),
            _ => {}
        }
    }
    finish(
        &mut worktrees,
        &mut path,
        &mut head,
        &mut branch,
        &mut detached,
        &mut bare,
        &mut locked,
        &mut prunable,
        &mut is_main,
    );
    if worktrees
        .iter()
        .any(|worktree| worktree.path.as_os_str().is_empty())
    {
        return Err(parse_error("empty worktree path"));
    }
    Ok(worktrees)
}

/// List all worktrees of the repository `ctx` points at.
pub fn list_worktrees(ctx: &RepositoryContext) -> Result<Vec<Worktree>, GitError> {
    let out = GitCommand::read(&ctx.root, ["worktree", "list", "--porcelain", "-z"]).run()?;
    if out.truncated {
        return Err(parse_error("worktree list output truncated"));
    }
    parse_worktree_list(&out.stdout, Some(&ctx.root))
}

/// Dirty count and upstream divergence for one worktree, computed with a
/// single `git status --porcelain=v2 --branch -z` run inside that worktree.
/// A missing directory yields `missing: true` and never stops a list.
pub fn worktree_summary(path: &Path) -> WorktreeSummary {
    if !path.is_dir() {
        return WorktreeSummary {
            missing: true,
            ..Default::default()
        };
    }
    let out = match GitCommand::read(
        path,
        [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )
    .run()
    {
        Ok(out) if !out.truncated => out,
        _ => return WorktreeSummary::default(),
    };
    let status = match parse_status(&out.stdout) {
        Ok(status) => status,
        Err(_) => return WorktreeSummary::default(),
    };
    let mut ahead = None;
    let mut behind = None;
    for token in out.stdout.split(|byte| *byte == 0) {
        if let Some(rest) = token.strip_prefix(b"# branch.ab ") {
            let text = String::from_utf8_lossy(rest);
            let mut parts = text.split_whitespace();
            let a = parts
                .next()
                .and_then(|value| value.strip_prefix('+'))
                .and_then(|value| value.parse::<u32>().ok());
            let b = parts
                .next()
                .and_then(|value| value.strip_prefix('-'))
                .and_then(|value| value.parse::<u32>().ok());
            ahead = a;
            behind = b;
        }
    }
    WorktreeSummary {
        dirty_count: (status.staged.len()
            + status.unstaged.len()
            + status.untracked.len()
            + status.conflicted.len()) as u64,
        ahead,
        behind,
        missing: false,
    }
}
