//! Reset the current branch (or detached HEAD) to a commit.
//!
//! Preview reads HEAD, the target commit, working-tree counts, and commit
//! reachability without writing. [`reset`] re-checks HEAD under the caller's
//! repository lock, resolves the target to a commit, and runs
//! `git reset --soft|--mixed|--hard <target-sha>` with the full resolved SHA
//! after the options. It never passes `--force` or `--merge`/`--keep`, and
//! never runs `git clean`.

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::in_progress;
use super::repo::{Oid, RepositoryContext};
use super::status;

/// Which reset mode to use. `Soft` moves HEAD only; `Mixed` also resets the
/// index; `Hard` also resets the working tree. Untracked files are never
/// cleaned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

impl ResetMode {
    /// Git option passed to `git reset` (always a full long option).
    pub fn flag(self) -> &'static str {
        match self {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        }
    }

    /// Lowercase mode name used in notices and picker ids.
    pub fn label(self) -> &'static str {
        match self {
            ResetMode::Soft => "soft",
            ResetMode::Mixed => "mixed",
            ResetMode::Hard => "hard",
        }
    }
}

/// Read-only preview of moving HEAD to `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetPreview {
    pub head: Oid,
    pub target: Oid,
    pub staged_files: usize,
    pub unstaged_files: usize,
    pub untracked_files: usize,
    /// Commits reachable from HEAD but not from `target` (`target..HEAD`).
    pub commits_leaving: usize,
    /// Commits reachable from `target` but not from HEAD (`HEAD..target`).
    pub commits_gained: usize,
    /// Whether `target` is an ancestor of (or equal to) HEAD.
    pub target_reachable_from_head: bool,
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn parse_oid_output(what: &'static str, out: &super::exec::GitOutput) -> Result<Oid, GitError> {
    if out.truncated {
        return Err(GitError::Parse {
            what,
            detail: format!("{what} output truncated"),
        });
    }
    Oid::new(&String::from_utf8_lossy(&out.stdout))
}

fn resolve_head(ctx: &RepositoryContext) -> Result<Option<Oid>, GitError> {
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", "HEAD"])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => parse_oid_output("head", &out).map(Some),
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn resolve_commit(ctx: &RepositoryContext, oid: &Oid) -> Result<Oid, GitError> {
    let expression = format!("{oid}^{{commit}}");
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", &expression])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => parse_oid_output("reset target", &out),
        Some(1) | Some(128) => Err(failed(format!(
            "target does not resolve to a commit: {oid}"
        ))),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn rev_list_count(ctx: &RepositoryContext, range: &str) -> Result<usize, GitError> {
    let out = GitCommand::read(&ctx.root, ["rev-list", "--count", range])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "rev-list count",
            detail: "rev-list --count output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse::<usize>().map_err(|_| GitError::Parse {
        what: "rev-list count",
        detail: format!("invalid rev-list count: {text:?}"),
    })
}

fn is_ancestor(
    ctx: &RepositoryContext,
    ancestor: &Oid,
    descendant: &Oid,
) -> Result<bool, GitError> {
    let (code, _, stderr) = GitCommand::read(
        &ctx.root,
        [
            "merge-base",
            "--is-ancestor",
            ancestor.as_str(),
            descendant.as_str(),
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run_unchecked()?;
    match code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Read fresh facts for resetting HEAD to `target`.
pub fn reset_preview(ctx: &RepositoryContext, target: &Oid) -> Result<ResetPreview, GitError> {
    let head = resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    let target = resolve_commit(ctx, target)?;
    let current = status::status(ctx)?;
    let commits_leaving = rev_list_count(ctx, &format!("{}..{}", target.as_str(), head.as_str()))?;
    let commits_gained = rev_list_count(ctx, &format!("{}..{}", head.as_str(), target.as_str()))?;
    let target_reachable_from_head = is_ancestor(ctx, &target, &head)?;
    Ok(ResetPreview {
        head,
        target,
        staged_files: current.staged.len(),
        unstaged_files: current.unstaged.len(),
        untracked_files: current.untracked.len(),
        commits_leaving,
        commits_gained,
        target_reachable_from_head,
    })
}

/// Reset HEAD to `target` in `mode`. Refuses while an operation is in
/// progress, when HEAD is unborn, when HEAD is no longer `expected_head`,
/// or when `target` does not resolve to a commit. Returns the previous HEAD.
pub fn reset(
    ctx: &RepositoryContext,
    mode: ResetMode,
    target: &Oid,
    expected_head: &Oid,
) -> Result<Oid, GitError> {
    in_progress::refuse_in_progress(ctx, "reset")?;
    let current =
        resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    if &current != expected_head {
        return Err(failed("HEAD changed, confirm again"));
    }
    let target = resolve_commit(ctx, target)?;
    GitCommand::write(&ctx.root, ["reset", mode.flag(), target.as_str()]).run()?;
    Ok(current)
}
