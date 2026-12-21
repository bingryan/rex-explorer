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
    /// A lone `REBASE_HEAD` without `rebase-merge/` or `rebase-apply/`.
    StaleRebase,
    Am,
    Bisect,
}

impl InProgressKind {
    /// Lowercase command name used in git arguments and notices.
    pub fn command(self) -> &'static str {
        match self {
            InProgressKind::Revert => "revert",
            InProgressKind::CherryPick => "cherry-pick",
            InProgressKind::Merge => "merge",
            InProgressKind::Rebase | InProgressKind::StaleRebase => "rebase",
            InProgressKind::Am => "am",
            InProgressKind::Bisect => "bisect",
        }
    }

    /// Human label used in banners and confirm dialogs.
    pub fn label(self) -> &'static str {
        match self {
            InProgressKind::Revert => "Revert",
            InProgressKind::CherryPick => "Cherry-pick",
            InProgressKind::Merge => "Merge",
            InProgressKind::Rebase => "Rebase",
            InProgressKind::StaleRebase => "rebase (stale state)",
            InProgressKind::Am => "am",
            InProgressKind::Bisect => "bisect",
        }
    }

    /// Whether this app can continue the operation in its own flow.
    pub fn continue_available(self) -> bool {
        !matches!(
            self,
            InProgressKind::Am | InProgressKind::Bisect | InProgressKind::StaleRebase
        )
    }

    /// Whether this app can abort the operation in its own flow.
    pub fn abort_available(self) -> bool {
        !matches!(
            self,
            InProgressKind::Am | InProgressKind::Bisect | InProgressKind::StaleRebase
        )
    }

    /// Banner hint for operations that must be finished in the terminal.
    pub fn manual_hint(self) -> Option<&'static str> {
        match self {
            InProgressKind::Am => Some("finish it in the terminal"),
            InProgressKind::Bisect => Some("finish with git bisect reset in the terminal"),
            InProgressKind::StaleRebase => {
                Some("run git rebase --abort or remove the stale state in the terminal")
            }
            _ => None,
        }
    }

    /// Whether an empty continuation can be skipped (`cherry-pick --skip`).
    pub fn skip_available(self) -> bool {
        matches!(self, InProgressKind::CherryPick | InProgressKind::Revert)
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
    let kind = if has_dir("rebase-merge") {
        InProgressKind::Rebase
    } else if has_dir("rebase-apply") {
        // `git am` sets rebase-apply/applying; a rebase-apply directory
        // without it is the apply-backend rebase.
        if has_file("rebase-apply/applying") {
            InProgressKind::Am
        } else {
            InProgressKind::Rebase
        }
    } else if has_file("REBASE_HEAD") {
        InProgressKind::StaleRebase
    } else if has_file("REVERT_HEAD") {
        InProgressKind::Revert
    } else if has_file("CHERRY_PICK_HEAD") {
        InProgressKind::CherryPick
    } else if has_file("MERGE_HEAD") {
        InProgressKind::Merge
    } else if has_dir("sequencer") {
        sequencer_kind(git_dir)
    } else if has_file("BISECT_LOG") {
        InProgressKind::Bisect
    } else {
        return None;
    };
    Some(InProgress { kind })
}

/// Multi-commit cherry-pick/revert leaves `sequencer/` even without a
/// `*_HEAD` file. The todo action tells the two apart.
fn sequencer_kind(git_dir: &Path) -> InProgressKind {
    let todo = std::fs::read_to_string(git_dir.join("sequencer/todo")).unwrap_or_default();
    let first_action = todo
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .and_then(|line| line.split_whitespace().next());
    if first_action == Some("revert") {
        InProgressKind::Revert
    } else {
        InProgressKind::CherryPick
    }
}

/// Detect an in-progress operation for the repository context's worktree.
pub fn detect(ctx: &RepositoryContext) -> Option<InProgress> {
    detect_in_git_dir(&ctx.git_dir)
}

/// Refuse a write action while another operation is in progress. The state
/// files, not the caller's view state, decide.
pub fn refuse_in_progress(ctx: &RepositoryContext, action: &str) -> Result<(), GitError> {
    if let Some(operation) = detect(ctx) {
        let next = operation
            .kind
            .manual_hint()
            .unwrap_or("continue or abort it first");
        return Err(failed(format!(
            "refusing to {action}: {} in progress; {next}",
            operation.kind.command()
        )));
    }
    Ok(())
}

/// Number of unmerged paths in the worktree (requires one status run).
pub fn conflict_count(ctx: &RepositoryContext) -> Result<usize, GitError> {
    Ok(status(ctx)?.conflicted.len())
}

/// Whether the in-progress cherry-pick/revert would commit an empty result:
/// `CHERRY_PICK_HEAD` or `REVERT_HEAD` is present, no conflicts remain, and
/// nothing is staged relative to HEAD (for example a patch that is already
/// applied). A bare `sequencer/` without a `*_HEAD` file is continuable, not
/// empty (for example after the user committed a resolved conflict in the
/// terminal).
pub fn is_empty_operation(ctx: &RepositoryContext) -> Result<bool, GitError> {
    let Some(operation) = detect(ctx) else {
        return Ok(false);
    };
    if !operation.kind.skip_available() || conflict_count(ctx)? > 0 {
        return Ok(false);
    }
    if !ctx.git_dir.join("CHERRY_PICK_HEAD").is_file() && !ctx.git_dir.join("REVERT_HEAD").is_file()
    {
        return Ok(false);
    }
    let (code, _, stderr) =
        GitCommand::read(&ctx.root, ["diff", "--cached", "--quiet"]).run_unchecked()?;
    match code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed { code, stderr }),
    }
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

/// Remaining entries in `sequencer/todo` (non-empty, non-comment lines).
fn sequencer_entries(git_dir: &Path) -> usize {
    std::fs::read_to_string(git_dir.join("sequencer/todo"))
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .count()
}

/// Whether a multi-commit sequencer is stopped on an entry that produces no
/// commit: no conflicts, nothing staged, and no tracked worktree changes.
fn empty_sequencer_entry(ctx: &RepositoryContext) -> Result<bool, GitError> {
    if sequencer_entries(&ctx.git_dir) == 0 {
        return Ok(false);
    }
    let current = status(ctx)?;
    Ok(current.staged.is_empty() && current.unstaged.is_empty() && current.conflicted.is_empty())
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
    if let Some(hint) = expected.manual_hint() {
        return Err(failed(format!(
            "cannot continue {}; {hint}",
            expected.command()
        )));
    }
    let conflicts = conflict_count(ctx)?;
    if conflicts > 0 {
        return Err(failed(format!(
            "resolve {conflicts} conflicted {} before continuing",
            if conflicts == 1 { "file" } else { "files" }
        )));
    }
    let mut empty_skips = sequencer_entries(&ctx.git_dir);
    loop {
        match run_operation(ctx, [expected.command(), "--continue"]) {
            Ok(()) => return Ok(()),
            Err(GitError::Failed { code, stderr }) => {
                let operation = detect(ctx);
                if operation.is_some() && conflict_count(ctx).unwrap_or(0) > 0 {
                    return Err(GitError::Conflict { stderr });
                }
                // A multi-commit sequencer stops when the next entry is
                // already applied (empty). The banner offers no Skip in that
                // state, so skip the empty entry here and continue.
                if empty_skips > 0
                    && operation.is_some_and(|operation| operation.kind == expected)
                    && empty_sequencer_entry(ctx).unwrap_or(false)
                {
                    empty_skips -= 1;
                    run_operation(ctx, [expected.command(), "--skip"])?;
                    if detect(ctx).is_none() {
                        return Ok(());
                    }
                    continue;
                }
                return Err(GitError::Failed { code, stderr });
            }
            Err(error) => return Err(error),
        }
    }
}

/// Abort the in-progress operation and restore the pre-operation HEAD/tree.
pub fn abort_operation(ctx: &RepositoryContext, expected: InProgressKind) -> Result<(), GitError> {
    expect_operation(ctx, expected)?;
    if let Some(hint) = expected.manual_hint() {
        return Err(failed(format!(
            "cannot abort {}; {hint}",
            expected.command()
        )));
    }
    run_operation(ctx, [expected.command(), "--abort"])
}

/// Skip the current empty cherry-pick/revert entry (`<op> --skip`).
pub fn skip_operation(ctx: &RepositoryContext, expected: InProgressKind) -> Result<(), GitError> {
    expect_operation(ctx, expected)?;
    if !expected.skip_available() {
        return Err(failed(format!("cannot skip {}", expected.command())));
    }
    run_operation(ctx, [expected.command(), "--skip"])
}
