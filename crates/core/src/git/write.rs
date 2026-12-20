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
use super::repo::{RepoPath, RepositoryContext};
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
