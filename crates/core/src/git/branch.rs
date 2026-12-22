//! Local branch management: create, rename, delete, upstream tracking,
//! merge into the current branch, and non-interactive rebase.
//!
//! Every write runs through the bounded [`GitCommand`] executor with
//! [`GitAccess::Write`]; branch names are validated with
//! `git check-ref-format --branch`, and every destructive delete path is
//! guarded by [`delete_branch_info`] + [`DeleteBranchExpectation`] so a
//! stale dialog can never delete a branch whose tip moved.

use std::ffi::OsString;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::in_progress;
use super::repo::{Oid, RepositoryContext};
use super::write;

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Validate a branch name with `git check-ref-format --branch`.
pub fn validate_branch_name(ctx: &RepositoryContext, name: &str) -> Result<(), GitError> {
    if name.is_empty() || name.trim() != name || name.starts_with('-') {
        return Err(failed(format!("invalid branch name: {name}")));
    }
    match GitCommand::read(ctx.root.as_path(), ["check-ref-format", "--branch", name])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(_) => Ok(()),
        Err(GitError::Failed { .. }) => Err(failed(format!("invalid branch name: {name}"))),
        Err(err) => Err(err),
    }
}

fn resolve_commit_optional(ctx: &RepositoryContext, rev: &str) -> Result<Option<Oid>, GitError> {
    let expression = format!("{rev}^{{commit}}");
    let (code, out, stderr) = GitCommand::read(
        ctx.root.as_path(),
        ["rev-parse", "--verify", "--quiet", &expression],
    )
    .timeout(TIMEOUT_PROBE)
    .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "commit",
                    detail: format!("rev-parse output truncated for {rev}"),
                });
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Oid::new(&text).map(Some)
        }
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn local_branch_tip(ctx: &RepositoryContext, branch: &str) -> Result<Oid, GitError> {
    let full = format!("refs/heads/{branch}");
    resolve_commit_optional(ctx, &full)?.ok_or_else(|| failed(format!("branch {branch} not found")))
}

fn local_branch_exists(ctx: &RepositoryContext, branch: &str) -> Result<bool, GitError> {
    Ok(resolve_commit_optional(ctx, &format!("refs/heads/{branch}"))?.is_some())
}

fn remote_branch_exists(ctx: &RepositoryContext, branch: &str) -> Result<bool, GitError> {
    Ok(resolve_commit_optional(ctx, &format!("refs/remotes/{branch}"))?.is_some())
}

fn current_head_branch(ctx: &RepositoryContext) -> Result<Option<String>, GitError> {
    let (code, out, stderr) = GitCommand::read(
        ctx.root.as_path(),
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .timeout(TIMEOUT_PROBE)
    .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "head branch",
                    detail: "symbolic-ref output truncated".to_string(),
                });
            }
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok((!name.is_empty()).then_some(name))
        }
        Some(1) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Validate a new branch name and refuse a local branch that already exists.
pub fn validate_new_branch_name(ctx: &RepositoryContext, name: &str) -> Result<(), GitError> {
    validate_branch_name(ctx, name)?;
    if local_branch_exists(ctx, name)? {
        return Err(failed(format!("branch {name} already exists")));
    }
    Ok(())
}

/// Where a new branch starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchSource {
    /// The current HEAD commit.
    Head,
    /// An explicit commit.
    Commit(Oid),
    /// An existing local branch.
    LocalBranch(String),
    /// A remote-tracking branch (sets its upstream with `--track`).
    RemoteBranch(String),
}

impl BranchSource {
    /// Human-readable source description for dialogs.
    pub fn label(&self) -> String {
        match self {
            BranchSource::Head => "HEAD".to_string(),
            BranchSource::Commit(oid) => oid.as_str().chars().take(7).collect(),
            BranchSource::LocalBranch(branch) => branch.clone(),
            BranchSource::RemoteBranch(branch) => branch.clone(),
        }
    }
}

/// Create a local branch from `source`. From a remote-tracking branch the
/// new branch is created with `--track` so the upstream is configured.
/// With `checkout`, the branch is switched to through the existing safe
/// `git switch` path after it is created.
pub fn create_branch(
    ctx: &RepositoryContext,
    name: &str,
    source: &BranchSource,
    checkout: bool,
) -> Result<(), GitError> {
    validate_new_branch_name(ctx, name)?;
    if checkout {
        in_progress::refuse_in_progress(ctx, "checkout")?;
    }
    let mut args: Vec<OsString> = vec![OsString::from("branch")];
    let (start, track) = match source {
        BranchSource::Head => {
            resolve_commit_optional(ctx, "HEAD")?
                .ok_or_else(|| failed("cannot create branch from HEAD: no commits yet"))?;
            (OsString::from("HEAD"), false)
        }
        BranchSource::Commit(oid) => (OsString::from(oid.as_str()), false),
        BranchSource::LocalBranch(branch) => {
            validate_branch_name(ctx, branch)?;
            if !local_branch_exists(ctx, branch)? {
                return Err(failed(format!("branch {branch} not found")));
            }
            (OsString::from(format!("refs/heads/{branch}")), false)
        }
        BranchSource::RemoteBranch(branch) => {
            validate_branch_name(ctx, branch)?;
            if !remote_branch_exists(ctx, branch)? {
                return Err(failed(format!("remote branch {branch} not found")));
            }
            (OsString::from(format!("refs/remotes/{branch}")), true)
        }
    };
    if track {
        args.push(OsString::from("--track"));
    } else {
        args.push(OsString::from("--no-track"));
    }
    args.push(OsString::from(name));
    args.push(start);
    GitCommand::write(&ctx.root, args).run()?;
    if checkout {
        write::checkout_branch(ctx, name)?;
    }
    Ok(())
}

/// Rename a local branch without forcing (`git branch -m`, never `-M`).
/// Renaming the current branch is allowed; upstream configuration moves with
/// it (git does this). An existing target name is refused.
pub fn rename_branch(ctx: &RepositoryContext, old: &str, new: &str) -> Result<(), GitError> {
    if !local_branch_exists(ctx, old)? {
        return Err(failed(format!("branch {old} not found")));
    }
    validate_new_branch_name(ctx, new)?;
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("branch"),
            OsString::from("-m"),
            OsString::from(old),
            OsString::from(new),
        ],
    )
    .run()?;
    Ok(())
}

/// Facts used for the branch-delete confirmation and re-checked under the
/// repository lock before deleting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteBranchInfo {
    pub branch: String,
    pub tip: Oid,
    /// Fully merged into its upstream branch or HEAD (`git branch -d`).
    pub merged: bool,
    /// Commits reachable from `tip` but from no other ref (excluding this
    /// branch). Only computed for unmerged branches.
    pub unreachable_count: usize,
    /// Up to three subjects of those unreachable commits.
    pub unreachable_subjects: Vec<String>,
    /// Resolved upstream ref full name when configured.
    pub upstream: Option<String>,
}

impl DeleteBranchInfo {
    /// Snapshot of the dialog-time facts that [`delete_branch`] re-checks.
    pub fn expectation(&self) -> DeleteBranchExpectation {
        DeleteBranchExpectation {
            tip: self.tip.clone(),
            merged: self.merged,
        }
    }
}

/// Dialog-time delete facts re-checked under the repository lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteBranchExpectation {
    pub tip: Oid,
    pub merged: bool,
}

/// Remote-tracking branches for upstream pickers, sorted by name.
pub fn remote_branches(ctx: &RepositoryContext) -> Result<Vec<String>, GitError> {
    let mut names: Vec<String> = super::refs::refs(ctx)?
        .into_iter()
        .filter(|git_ref| git_ref.kind == super::refs::RefKind::RemoteBranch)
        .map(|git_ref| git_ref.name)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// The full upstream ref configured for a local branch, if any.
pub fn upstream_of(ctx: &RepositoryContext, branch: &str) -> Result<Option<String>, GitError> {
    if !local_branch_exists(ctx, branch)? {
        return Err(failed(format!("branch {branch} not found")));
    }
    branch_upstream_ref(ctx, branch)
}

/// Set a local branch's upstream to an existing remote-tracking branch
/// (`git branch --set-upstream-to=<remote>/<branch> <branch>`).
pub fn set_upstream(ctx: &RepositoryContext, branch: &str, upstream: &str) -> Result<(), GitError> {
    if !local_branch_exists(ctx, branch)? {
        return Err(failed(format!("branch {branch} not found")));
    }
    validate_branch_name(ctx, upstream)?;
    if !remote_branch_exists(ctx, upstream)? {
        return Err(failed(format!("remote branch {upstream} not found")));
    }
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("branch"),
            OsString::from(format!("--set-upstream-to={upstream}")),
            OsString::from(branch),
        ],
    )
    .run()?;
    Ok(())
}

/// Remove a local branch's upstream configuration
/// (`git branch --unset-upstream <branch>`).
pub fn unset_upstream(ctx: &RepositoryContext, branch: &str) -> Result<(), GitError> {
    if !local_branch_exists(ctx, branch)? {
        return Err(failed(format!("branch {branch} not found")));
    }
    if branch_upstream_ref(ctx, branch)?.is_none() {
        return Err(failed(format!("branch {branch} has no upstream")));
    }
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("branch"),
            OsString::from("--unset-upstream"),
            OsString::from(branch),
        ],
    )
    .run()?;
    Ok(())
}

fn branch_upstream_ref(ctx: &RepositoryContext, branch: &str) -> Result<Option<String>, GitError> {
    let full = format!("refs/heads/{branch}");
    let out = GitCommand::read(
        ctx.root.as_path(),
        ["for-each-ref", "--format=%(upstream)", full.as_str()],
    )
    .timeout(TIMEOUT_PROBE)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "branch upstream",
            detail: "for-each-ref output truncated".to_string(),
        });
    }
    let upstream = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!upstream.is_empty()).then_some(upstream))
}

fn is_ancestor(
    ctx: &RepositoryContext,
    ancestor: &Oid,
    descendant: &Oid,
) -> Result<bool, GitError> {
    let (code, _, stderr) = GitCommand::read(
        ctx.root.as_path(),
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

fn branch_merged(
    ctx: &RepositoryContext,
    branch: &str,
    tip: &Oid,
) -> Result<(bool, Option<String>), GitError> {
    let upstream = branch_upstream_ref(ctx, branch)?;
    if let Some(head) = resolve_commit_optional(ctx, "HEAD")?
        && is_ancestor(ctx, tip, &head)?
    {
        return Ok((true, upstream));
    }
    if let Some(upstream_ref) = &upstream
        && let Some(upstream_tip) = resolve_commit_optional(ctx, upstream_ref)?
        && is_ancestor(ctx, tip, &upstream_tip)?
    {
        return Ok((true, upstream));
    }
    Ok((false, upstream))
}

fn refuse_checked_out(ctx: &RepositoryContext, branch: &str) -> Result<(), GitError> {
    if current_head_branch(ctx)?.as_deref() == Some(branch) {
        return Err(failed(format!(
            "refusing to delete the current branch {branch}"
        )));
    }
    let worktrees = super::worktree::list_worktrees(ctx)?;
    for worktree in worktrees {
        if worktree.branch.as_deref() == Some(branch) {
            if worktree.is_current {
                return Err(failed(format!(
                    "refusing to delete the current branch {branch}"
                )));
            }
            return Err(failed(format!(
                "refusing to delete branch {branch}: checked out in worktree {}",
                worktree.path.display()
            )));
        }
    }
    Ok(())
}

fn unreachable_from_other_refs(
    ctx: &RepositoryContext,
    branch: &str,
    tip: &Oid,
) -> Result<(usize, Vec<String>), GitError> {
    let exclude = format!("--exclude=refs/heads/{branch}");
    let count_out = GitCommand::read(
        ctx.root.as_path(),
        [
            "rev-list",
            "--count",
            tip.as_str(),
            "--not",
            exclude.as_str(),
            "--all",
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if count_out.truncated {
        return Err(GitError::Parse {
            what: "unreachable commits",
            detail: "rev-list --count output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&count_out.stdout);
    let count = text.trim().parse::<usize>().map_err(|_| GitError::Parse {
        what: "unreachable commits",
        detail: format!("invalid rev-list count: {text:?}"),
    })?;
    if count == 0 {
        return Ok((0, Vec::new()));
    }
    let log_out = GitCommand::read(
        ctx.root.as_path(),
        [
            "log",
            "-n",
            "3",
            "--format=%s",
            tip.as_str(),
            "--not",
            exclude.as_str(),
            "--all",
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if log_out.truncated {
        return Err(GitError::Parse {
            what: "unreachable commits",
            detail: "log output truncated".to_string(),
        });
    }
    let subjects = String::from_utf8_lossy(&log_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(3)
        .map(str::to_string)
        .collect();
    Ok((count, subjects))
}

/// Fresh delete facts for `branch`. Refuses the current branch and any
/// branch checked out in a worktree (naming the worktree path).
pub fn delete_branch_info(
    ctx: &RepositoryContext,
    branch: &str,
) -> Result<DeleteBranchInfo, GitError> {
    let tip = local_branch_tip(ctx, branch)?;
    refuse_checked_out(ctx, branch)?;
    let (merged, upstream) = branch_merged(ctx, branch, &tip)?;
    let (unreachable_count, unreachable_subjects) = if merged {
        (0, Vec::new())
    } else {
        unreachable_from_other_refs(ctx, branch, &tip)?
    };
    Ok(DeleteBranchInfo {
        branch: branch.to_string(),
        tip,
        merged,
        unreachable_count,
        unreachable_subjects,
        upstream,
    })
}

/// Delete `branch`. Re-checks the current/checked-out refusal, merged state,
/// and tip under the caller's repository lock: if the tip moved or the
/// merged state changed since the dialog, the delete aborts with
/// "confirm again". Merged branches use `git branch -d`; unmerged branches
/// require the danger-path expectation and use `-D`.
pub fn delete_branch(
    ctx: &RepositoryContext,
    branch: &str,
    expected: &DeleteBranchExpectation,
) -> Result<(), GitError> {
    let info = delete_branch_info(ctx, branch)?;
    if info.tip != expected.tip {
        return Err(failed(format!(
            "branch {branch} moved since confirmation, confirm again"
        )));
    }
    if info.merged != expected.merged {
        return Err(failed(format!(
            "branch {branch} merge state changed since confirmation, confirm again"
        )));
    }
    let flag = if info.merged { "-d" } else { "-D" };
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("branch"),
            OsString::from(flag),
            OsString::from(branch),
        ],
    )
    .run()?;
    Ok(())
}
