//! Detection and control of in-progress Git operations.
//!
//! State files live in the worktree's own git dir (`REVERT_HEAD`,
//! `CHERRY_PICK_HEAD`, `MERGE_HEAD`, `rebase-merge/`, `rebase-apply/`), which
//! for a linked worktree is `<common>/worktrees/<name>` — never the common
//! dir. Detection is a few `stat` calls and spawns no process.

use std::ffi::OsString;
use std::path::Path;

use super::error::GitError;
use super::exec::GitCommand;
use super::repo::RepositoryContext;
use super::status::status;

/// Which operation left the repository mid-flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InProgressKind {
    Revert,
    CherryPick,
    Merge,
    Rebase,
}

impl InProgressKind {
    /// Lowercase command name used in git arguments and notices.
    pub fn command(self) -> &'static str {
        match self {
            InProgressKind::Revert => "revert",
            InProgressKind::CherryPick => "cherry-pick",
            InProgressKind::Merge => "merge",
            InProgressKind::Rebase => "rebase",
        }
    }

    /// Human label used in banners and confirm dialogs.
    pub fn label(self) -> &'static str {
        match self {
            InProgressKind::Revert => "Revert",
            InProgressKind::CherryPick => "Cherry-pick",
            InProgressKind::Merge => "Merge",
            InProgressKind::Rebase => "Rebase",
        }
    }
}

/// One detected in-progress operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InProgress {
    pub kind: InProgressKind,
}

/// Detect an in-progress operation from the state files in `git_dir`.
/// Returns `None` when the worktree is clean of operation state.
pub fn detect_in_git_dir(git_dir: &Path) -> Option<InProgress> {
    let has_file = |name: &str| git_dir.join(name).is_file();
    let has_dir = |name: &str| git_dir.join(name).is_dir();
    let kind = if has_file("REVERT_HEAD") {
        InProgressKind::Revert
    } else if has_file("CHERRY_PICK_HEAD") {
        InProgressKind::CherryPick
    } else if has_file("MERGE_HEAD") {
        InProgressKind::Merge
    } else if has_dir("rebase-merge") || has_dir("rebase-apply") {
        InProgressKind::Rebase
    } else {
        return None;
    };
    Some(InProgress { kind })
}

/// Detect an in-progress operation for the repository context's worktree.
pub fn detect(ctx: &RepositoryContext) -> Option<InProgress> {
    detect_in_git_dir(&ctx.git_dir)
}

/// Number of unmerged paths in the worktree (requires one status run).
pub fn conflict_count(ctx: &RepositoryContext) -> Result<usize, GitError> {
    Ok(status(ctx)?.conflicted.len())
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn expect_operation(ctx: &RepositoryContext, expected: InProgressKind) -> Result<(), GitError> {
    let Some(current) = detect(ctx) else {
        return Err(failed("no git operation is in progress"));
    };
    if current.kind != expected {
        return Err(failed(format!(
            "{} in progress, not {}",
            current.kind.command(),
            expected.command()
        )));
    }
    Ok(())
}

fn run_operation(ctx: &RepositoryContext, args: [&str; 2]) -> Result<(), GitError> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    GitCommand::write(&ctx.root, args).run().map(|_| ())
}

/// Continue the in-progress operation once no conflicted paths remain.
/// `GIT_EDITOR=true` is set by the executor, so `--continue` never opens an
/// editor even when `core.editor` is configured.
pub fn continue_operation(
    ctx: &RepositoryContext,
    expected: InProgressKind,
) -> Result<(), GitError> {
    expect_operation(ctx, expected)?;
    let conflicts = conflict_count(ctx)?;
    if conflicts > 0 {
        return Err(failed(format!(
            "resolve {conflicts} conflicted {} before continuing",
            if conflicts == 1 { "file" } else { "files" }
        )));
    }
    match run_operation(ctx, [expected.command(), "--continue"]) {
        Ok(()) => Ok(()),
        Err(GitError::Failed { code, stderr }) => {
            if detect(ctx).is_some() && conflict_count(ctx).unwrap_or(0) > 0 {
                Err(GitError::Conflict { stderr })
            } else {
                Err(GitError::Failed { code, stderr })
            }
        }
        Err(error) => Err(error),
    }
}

/// Abort the in-progress operation and restore the pre-operation HEAD/tree.
pub fn abort_operation(ctx: &RepositoryContext, expected: InProgressKind) -> Result<(), GitError> {
    expect_operation(ctx, expected)?;
    run_operation(ctx, [expected.command(), "--abort"])
}
