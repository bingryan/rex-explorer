//! Working-tree writes: stage, unstage, discard tracked paths, and commit.
//!
//! Every operation runs through the bounded [`GitCommand`] executor with
//! [`GitAccess::Write`] and the 30 s write timeout. Paths are re-validated as
//! [`RepoPath`] and stay under the repository root; they are always passed
//! after `--`. `discard` never touches untracked or unknown paths and never
//! calls `git clean`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Component;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status;

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Re-validate every path and ensure it resolves under the repository root.
fn validated_paths(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<Vec<OsString>, GitError> {
    if paths.is_empty() {
        return Err(failed("no paths specified"));
    }
    let root = ctx.root.as_path();
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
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
        let full = root.join(relative);
        if !full.starts_with(root) {
            return Err(GitError::Parse {
                what: "repo path",
                detail: format!("path escapes the repository: {}", path.display_lossy()),
            });
        }
        out.push(relative.as_os_str().to_os_string());
    }
    Ok(out)
}

fn run_write(
    ctx: &RepositoryContext,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
) -> Result<(), GitError> {
    let mut command = GitCommand::write(&ctx.root, args);
    if let Some(bytes) = stdin {
        command = command.stdin(bytes);
    }
    command.run().map(|_| ())
}

/// Name of the first in-progress operation recorded in the worktree's own
/// git dir, for the write guard below. The full detector lives in
/// `in_progress`; this local probe keeps history actions self-contained.
fn in_progress_label(ctx: &RepositoryContext) -> Option<&'static str> {
    let dir = &ctx.git_dir;
    if dir.join("REVERT_HEAD").exists() {
        Some("revert")
    } else if dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherry-pick")
    } else if dir.join("MERGE_HEAD").exists() {
        Some("merge")
    } else if dir.join("rebase-merge").is_dir() || dir.join("rebase-apply").is_dir() {
        Some("rebase")
    } else {
        None
    }
}

fn refuse_in_progress(ctx: &RepositoryContext, action: &str) -> Result<(), GitError> {
    if let Some(operation) = in_progress_label(ctx) {
        return Err(failed(format!(
            "refusing to {action}: {operation} in progress; continue or abort it first"
        )));
    }
    Ok(())
}

fn history_args(
    operation: &str,
    oid: &Oid,
    mainline: Option<u32>,
) -> Result<Vec<OsString>, GitError> {
    if mainline == Some(0) {
        return Err(failed("mainline parent must be 1 or greater"));
    }
    let mut args: Vec<OsString> = vec![OsString::from(operation), OsString::from("--no-edit")];
    if let Some(mainline) = mainline {
        args.push(OsString::from("-m"));
        args.push(OsString::from(mainline.to_string()));
    }
    args.push(OsString::from(oid.as_str()));
    Ok(args)
}

/// Run a history action and classify a failure as [`GitError::Conflict`]
/// whenever the operation's state file exists afterwards. The state file,
/// not only stderr text, decides that the repository is left mid-operation.
fn run_history_action(
    ctx: &RepositoryContext,
    args: Vec<OsString>,
    state_file: &str,
) -> Result<(), GitError> {
    match GitCommand::write(&ctx.root, args).run() {
        Ok(_) => Ok(()),
        Err(GitError::Failed { code, stderr }) => {
            if ctx.git_dir.join(state_file).exists() {
                Err(GitError::Conflict { stderr })
            } else {
                Err(GitError::Failed { code, stderr })
            }
        }
        Err(other) => Err(other),
    }
}

/// Revert `oid` with `git revert --no-edit` (no editor ever opens). Merge
/// commits require `mainline` (the 1-based parent number, `-m <n>`).
/// Refused while another operation is in progress.
pub fn revert(ctx: &RepositoryContext, oid: &Oid, mainline: Option<u32>) -> Result<(), GitError> {
    refuse_in_progress(ctx, "revert")?;
    let args = history_args("revert", oid, mainline)?;
    run_history_action(ctx, args, "REVERT_HEAD")
}

/// Cherry-pick `oid` with `git cherry-pick --no-edit`. Merge commits require
/// `mainline` (`-m <n>`). Refused while another operation is in progress.
pub fn cherry_pick(
    ctx: &RepositoryContext,
    oid: &Oid,
    mainline: Option<u32>,
) -> Result<(), GitError> {
    refuse_in_progress(ctx, "cherry-pick")?;
    let args = history_args("cherry-pick", oid, mainline)?;
    run_history_action(ctx, args, "CHERRY_PICK_HEAD")
}

/// Switch to an existing branch with `git switch <branch>` (never forced;
/// git decides whether local changes can be carried). Refused while another
/// operation is in progress.
pub fn checkout_branch(ctx: &RepositoryContext, branch: &str) -> Result<(), GitError> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return Err(failed("branch name is empty"));
    }
    if trimmed.starts_with('-') {
        return Err(failed(format!("invalid branch name: {branch}")));
    }
    refuse_in_progress(ctx, "checkout")?;
    run_write(
        ctx,
        vec![
            OsString::from("switch"),
            OsString::from("--"),
            OsString::from(trimmed),
        ],
        None,
    )
}

/// Detached checkout of a commit with `git switch --detach <oid>` (never
/// forced; git decides whether local changes can be carried). Refused while
/// another operation is in progress.
pub fn checkout_detached(ctx: &RepositoryContext, oid: &Oid) -> Result<(), GitError> {
    refuse_in_progress(ctx, "checkout")?;
    run_write(
        ctx,
        vec![
            OsString::from("switch"),
            OsString::from("--detach"),
            OsString::from("--"),
            OsString::from(oid.as_str()),
        ],
        None,
    )
}

fn path_command(head: &[&str], paths: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = head.iter().map(OsString::from).collect();
    args.push(OsString::from("--"));
    args.extend(paths.iter().cloned());
    args
}

/// Stage the given paths (`git add -- <paths>`).
pub fn stage(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    run_write(ctx, path_command(&["add"], &validated), None)
}

/// Probe HEAD at write time: a context captured at discovery can be stale
/// after the pane commits, and picking `rm --cached` on a born HEAD would
/// stage a deletion.
fn head_is_unborn(root: &std::path::Path) -> Result<bool, GitError> {
    let (code, out, stderr) = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()?;
    match code {
        Some(0) => Ok(false),
        Some(1)
            if !out.truncated
                && out.stdout.iter().all(|byte| byte.is_ascii_whitespace())
                && stderr.trim().is_empty() =>
        {
            Ok(true)
        }
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Unstage the given paths. On an unborn HEAD `git restore --staged` has no
/// HEAD to restore from, so the index entries are removed with `rm --cached`.
pub fn unstage(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    let args = if head_is_unborn(&ctx.root)? {
        path_command(&["rm", "--cached"], &validated)
    } else {
        path_command(&["restore", "--staged"], &validated)
    };
    run_write(ctx, args, None)
}

/// Discard working-tree changes for tracked paths
/// (`git restore --worktree -- <paths>`). Untracked and unknown paths are
/// refused with an error; `git clean` is never called.
pub fn discard(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    // Re-read status immediately before writing so an untracked path can
    // never reach `restore` and an unknown path is an error, not a no-op.
    let current = status::status(ctx)?;
    let untracked: HashSet<&RepoPath> = current.untracked.iter().collect();
    for path in paths {
        let checked = RepoPath::new(path.as_path())?;
        if untracked.contains(&checked) {
            return Err(failed(format!(
                "refusing to discard untracked path: {}",
                checked.display_lossy()
            )));
        }
        let tracked = current
            .staged
            .iter()
            .chain(current.unstaged.iter())
            .any(|change| change.path == checked || change.old_path.as_ref() == Some(&checked))
            || current
                .conflicted
                .iter()
                .any(|conflict| conflict == &checked);
        if !tracked {
            return Err(failed(format!(
                "refusing to discard unknown path: {}",
                checked.display_lossy()
            )));
        }
    }
    run_write(
        ctx,
        path_command(&["restore", "--worktree"], &validated),
        None,
    )
}

/// Commit the staged index with `message` on stdin (`git commit -F -`).
/// Empty/whitespace messages and an empty index are refused; hook and
/// conflict failures surface as [`GitError`] with their stderr intact.
pub fn commit(ctx: &RepositoryContext, message: &str) -> Result<(), GitError> {
    if message.trim().is_empty() {
        return Err(failed("commit message is empty"));
    }
    // `diff --cached --quiet` exits 0 when nothing is staged and 1 when
    // there are staged changes. Anything else is a real error to surface.
    match GitCommand::read(&ctx.root, ["diff", "--cached", "--quiet"]).run() {
        Ok(_) => return Err(failed("nothing staged")),
        Err(GitError::Failed { code: Some(1), .. }) => {}
        Err(err) => return Err(err),
    }
    run_write(
        ctx,
        vec![
            OsString::from("commit"),
            OsString::from("-F"),
            OsString::from("-"),
        ],
        Some(message.as_bytes().to_vec()),
    )
}
