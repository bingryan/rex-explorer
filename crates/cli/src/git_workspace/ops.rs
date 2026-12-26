//! Serialized Git writes for the workspace pane (design §6.3).
//!
//! One `GitWriter` thread per pane runs jobs one at a time from a queue.
//! Each job takes the per-repository pid lock under the per-user runtime
//! directory; a held lock fails visibly with
//! [`LOCK_HELD_MESSAGE`] instead of racing another window.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rex_explorer_core::git::GitError;
use rex_explorer_core::git::blame::{BLAME_TIMEOUT, Blame, blame_with_timeout};
use rex_explorer_core::git::branch::{
    self, BranchSource, DeleteBranchExpectation, MergeStrategy, RebaseOutcome,
};
use rex_explorer_core::git::commit::{
    CommitDetail, CommitPage, LogQuery, SignatureStatus, log_page_with_cancel, show, signature,
    validate_filter_date,
};
use rex_explorer_core::git::compare::{
    BranchCompare, BranchComparePage, BranchCompareQuery, CompareTarget, compare_changes,
    compare_commit_page, compare_with,
};
use rex_explorer_core::git::conflict::{
    self, ConflictEntry, ConflictExpectation, ConflictKind, SideLabels,
};
use rex_explorer_core::git::diff::{DiffPair, DiffSide, LoadedBlob, load_side};
use rex_explorer_core::git::exec::{CancelToken, GitCommand, TIMEOUT_PROBE};
use rex_explorer_core::git::history::{FileHistoryPage, file_history_with_generation};
use rex_explorer_core::git::ignore::{self, AddOutcome, AddStatus, IgnoreKind, IgnoreTarget};
use rex_explorer_core::git::in_progress::{self, InProgressKind};
use rex_explorer_core::git::patch::{
    LineRef, PatchOp, PatchSource, WholeFileReason, apply_mode_change, apply_selection,
};
use rex_explorer_core::git::reflog::{ReflogEntry, ReflogPage, reflog_page};
use rex_explorer_core::git::refs::{GitRef, refs};
use rex_explorer_core::git::repo::{
    Head, Oid, RepoPath, RepositoryContext, discover, is_shallow, locate_worktree,
};
use rex_explorer_core::git::reset::{self, ResetFingerprint, ResetMode};
use rex_explorer_core::git::stash::{
    self, StashApplyOutcome, StashCreateKind, StashDetail, StashPopOutcome, StashRef,
};
use rex_explorer_core::git::status::{FileChange, GitStatus, status};
use rex_explorer_core::git::submodule::{SubmoduleEntry, submodule_status};
use rex_explorer_core::git::sync::{self, PullOutcome, PullStrategy, SyncOptions};
use rex_explorer_core::git::tag;
use rex_explorer_core::git::worktree::{
    IgnoredDigest, IgnoredEntries, NewWorktree, WorktreeSummary, add_worktree, ignored_entries,
    ignored_walk_limit_label, list_worktrees, prune_worktrees, remove_worktree, worktree_summary,
};
use rex_explorer_core::git::write;

use serde_json::{Value, json};

use crate::diff::PatchView;

use super::conflict_action::{self, ConflictWriteKind};
use super::socket;
use super::stash_action::StashAction;
use super::state::{
    ChangesSide, CommitAgentLink, GitWorkspaceState, GraphFilter, GraphSearch, ViewState,
    WorktreeAgentLink, WorktreeRow, short_oid,
};
use super::tag_action::{self, TagAction};
use crate::lock;
use crate::rex_do::{kill_dialog_child, read_pipe, rex_do_json, why_set};
use crate::spawn::{output_with_txtbsy_retry, spawn_with_txtbsy_retry};

/// User-visible error when another workspace window holds the repository lock.
pub const LOCK_HELD_MESSAGE: &str = "another rex-explorer window is writing to this repository";
/// Footer notice while a dialog is open.
pub const DIALOG_NOTICE: &str = "waiting for confirmation…";
/// Footer notice while a write is running.
pub const RUNNING_NOTICE: &str = "running git operation…";
/// Footer notices while a network operation is running.
pub const FETCHING_NOTICE: &str = "fetching…";
pub const PULLING_NOTICE: &str = "pulling…";
pub const PUSHING_NOTICE: &str = "pushing…";
pub const CANCELLING_NOTICE: &str = "cancelling…";
/// How long a result notice replaces the footer hint.
pub const NOTICE_TTL: Duration = Duration::from_millis(2500);
/// Red notice after a pull whose autostash application conflicted.
pub const AUTOSTASH_CONFLICT_NOTICE: &str = "pulled, but your stashed changes conflict — resolve the files in Changes; your changes are also saved in the stash list";
/// Red notice after a rebase whose autostash application conflicted.
pub const REBASE_AUTOSTASH_CONFLICT_NOTICE: &str = "rebased, but your stashed changes conflict — resolve the files in Changes; your changes are also saved in the stash list";
/// Maximum wait for one terminal process query during worktree removal.
const PROCESS_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

fn short_hash(raw: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in raw.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Resolve the common git directory for a work tree root: `.git` may be a
/// directory or a `gitdir:` file pointing into `<common>/worktrees/<name>`,
/// and the common directory is named by its `commondir` file.
fn common_git_dir(repo_root: &Path) -> PathBuf {
    let entry = repo_root.join(".git");
    let git_dir = if entry.is_dir() {
        entry
    } else if entry.is_file() {
        match std::fs::read_to_string(&entry) {
            Ok(raw) => match raw.strip_prefix("gitdir:") {
                Some(path) => {
                    let trimmed = path.trim();
                    let path = Path::new(trimmed);
                    if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        repo_root.join(path)
                    }
                }
                None => entry,
            },
            Err(_) => entry,
        }
    } else {
        return std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    };
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(raw) if !raw.trim().is_empty() => {
            let path = Path::new(raw.trim());
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                git_dir.join(path)
            }
        }
        _ => git_dir,
    };
    std::fs::canonicalize(&common).unwrap_or(common)
}

/// Per-repository pid lock path (design §6.3):
/// `<runtime dir>/rex-explorer-git-<hash(common git dir)>.lock`. Keying by
/// the common git dir makes worktrees of one repository serialize.
pub fn repo_lock_path(repo_root: &Path) -> PathBuf {
    let common = common_git_dir(repo_root);
    let hash = short_hash(&common.to_string_lossy());
    socket::runtime_dir().join(format!("rex-explorer-git-{hash:016x}.lock"))
}

/// One queued write operation.
#[derive(Debug, Clone)]
pub enum WriteJob {
    Stage {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    Unstage {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    Discard {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    AddIgnore {
        repo: RepositoryContext,
        path: RepoPath,
        kind: IgnoreKind,
        target: IgnoreTarget,
    },
    Patch {
        repo: RepositoryContext,
        path: RepoPath,
        op: PatchOp,
        selection: Vec<LineRef>,
        expected_hash: String,
    },
    Mode {
        repo: RepositoryContext,
        path: RepoPath,
        op: PatchOp,
        expected_hash: String,
    },
    Commit {
        repo: RepositoryContext,
        message: String,
    },
    Amend {
        repo: RepositoryContext,
        message: String,
        expected: write::AmendExpectation,
    },
    Reset {
        repo: RepositoryContext,
        mode: ResetMode,
        target: Oid,
        fingerprint: ResetFingerprint,
    },
    AddWorktree {
        repo: RepositoryContext,
        path: PathBuf,
        mode: NewWorktree,
    },
    RemoveWorktree {
        repo: RepositoryContext,
        path: PathBuf,
        expected_ignored: IgnoredDigest,
    },
    PruneWorktrees {
        repo: RepositoryContext,
    },
    Revert {
        repo: RepositoryContext,
        oid: Oid,
        mainline: Option<u32>,
    },
    CherryPick {
        repo: RepositoryContext,
        oid: Oid,
        mainline: Option<u32>,
    },
    CheckoutBranch {
        repo: RepositoryContext,
        branch: String,
    },
    CheckoutDetached {
        repo: RepositoryContext,
        oid: Oid,
    },
    ContinueOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    AbortOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    SkipOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    Fetch {
        repo: RepositoryContext,
        /// `None` fetches every remote (`fetch --all`).
        remote: Option<String>,
        cancel: Option<CancelToken>,
    },
    Pull {
        repo: RepositoryContext,
        strategy: PullStrategy,
        cancel: Option<CancelToken>,
    },
    Push {
        repo: RepositoryContext,
        remote: Option<String>,
        destination: Option<String>,
        set_upstream: bool,
        cancel: Option<CancelToken>,
    },
    CreateBranch {
        repo: RepositoryContext,
        name: String,
        source: BranchSource,
        checkout: bool,
    },
    RenameBranch {
        repo: RepositoryContext,
        old: String,
        new: String,
    },
    DeleteBranch {
        repo: RepositoryContext,
        branch: String,
        expected: DeleteBranchExpectation,
    },
    SetUpstream {
        repo: RepositoryContext,
        branch: String,
        upstream: String,
    },
    UnsetUpstream {
        repo: RepositoryContext,
        branch: String,
    },
    Merge {
        repo: RepositoryContext,
        branch: String,
        strategy: MergeStrategy,
    },
    Rebase {
        repo: RepositoryContext,
        onto: String,
        confirm_pushed_rewrite: bool,
    },
    CreateStash {
        repo: RepositoryContext,
        kind: StashCreateKind,
        message: String,
    },
    ApplyStash {
        repo: RepositoryContext,
        expected: StashRef,
        restore_index: bool,
    },
    PopStash {
        repo: RepositoryContext,
        expected: StashRef,
        restore_index: bool,
    },
    DropStash {
        repo: RepositoryContext,
        expected: StashRef,
    },
    BranchFromStash {
        repo: RepositoryContext,
        name: String,
        expected: StashRef,
    },
    Conflict {
        repo: RepositoryContext,
        path: RepoPath,
        action: ConflictWriteKind,
        expected: ConflictExpectation,
    },
    CreateTag {
        repo: RepositoryContext,
        name: String,
        target: Oid,
        message: Option<String>,
    },
    DeleteTag {
        repo: RepositoryContext,
        name: String,
        expected_oid: Oid,
    },
    PushTag {
        repo: RepositoryContext,
        remote: String,
        name: String,
        cancel: Option<CancelToken>,
    },
}

/// Follow-up the pane should start after a completed write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFollowUp {
    PullDiverged { ahead: u32, behind: u32 },
    StashRemoved,
}

/// Failure of one queued write, keeping diverged pulls structured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    Message(String),
    Diverged { ahead: u32, behind: u32 },
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Message(message) => f.write_str(message),
            WriteError::Diverged { ahead, behind } => {
                write!(f, "Branch has diverged: {ahead} ahead, {behind} behind")
            }
        }
    }
}

impl WriteJob {
    pub fn repo_root(&self) -> &Path {
        match self {
            WriteJob::Stage { repo, .. }
            | WriteJob::Unstage { repo, .. }
            | WriteJob::Discard { repo, .. }
            | WriteJob::AddIgnore { repo, .. }
            | WriteJob::Patch { repo, .. }
            | WriteJob::Mode { repo, .. }
            | WriteJob::Commit { repo, .. }
            | WriteJob::Amend { repo, .. }
            | WriteJob::Reset { repo, .. }
            | WriteJob::AddWorktree { repo, .. }
            | WriteJob::RemoveWorktree { repo, .. }
            | WriteJob::PruneWorktrees { repo }
            | WriteJob::Revert { repo, .. }
            | WriteJob::CherryPick { repo, .. }
            | WriteJob::CheckoutBranch { repo, .. }
            | WriteJob::CheckoutDetached { repo, .. }
            | WriteJob::ContinueOperation { repo, .. }
            | WriteJob::AbortOperation { repo, .. }
            | WriteJob::SkipOperation { repo, .. }
            | WriteJob::Fetch { repo, .. }
            | WriteJob::Pull { repo, .. }
            | WriteJob::Push { repo, .. }
            | WriteJob::CreateBranch { repo, .. }
            | WriteJob::RenameBranch { repo, .. }
            | WriteJob::DeleteBranch { repo, .. }
            | WriteJob::SetUpstream { repo, .. }
            | WriteJob::UnsetUpstream { repo, .. }
            | WriteJob::Merge { repo, .. }
            | WriteJob::Rebase { repo, .. }
            | WriteJob::CreateStash { repo, .. }
            | WriteJob::ApplyStash { repo, .. }
            | WriteJob::PopStash { repo, .. }
            | WriteJob::DropStash { repo, .. }
            | WriteJob::BranchFromStash { repo, .. }
            | WriteJob::Conflict { repo, .. }
            | WriteJob::CreateTag { repo, .. }
            | WriteJob::DeleteTag { repo, .. }
            | WriteJob::PushTag { repo, .. } => &repo.root,
        }
    }

    /// Follow-up for a successful write (stash pop/drop/branch remove the
    /// entry the Stash Detail view is showing).
    pub fn follow_up(&self) -> Option<WriteFollowUp> {
        match self {
            WriteJob::PopStash { .. }
            | WriteJob::DropStash { .. }
            | WriteJob::BranchFromStash { .. } => Some(WriteFollowUp::StashRemoved),
            _ => None,
        }
    }

    /// Footer text while a network job is running.
    pub fn progress_notice(&self) -> Option<&'static str> {
        match self {
            WriteJob::Fetch { .. } => Some(FETCHING_NOTICE),
            WriteJob::Pull { .. } => Some(PULLING_NOTICE),
            WriteJob::Push { .. } | WriteJob::PushTag { .. } => Some(PUSHING_NOTICE),
            _ => None,
        }
    }

    pub fn cancel_token(&self) -> Option<CancelToken> {
        match self {
            WriteJob::Fetch { cancel, .. }
            | WriteJob::Pull { cancel, .. }
            | WriteJob::Push { cancel, .. }
            | WriteJob::PushTag { cancel, .. } => cancel.clone(),
            _ => None,
        }
    }

    pub fn set_cancel(&mut self, token: CancelToken) {
        match self {
            WriteJob::Fetch { cancel, .. }
            | WriteJob::Pull { cancel, .. }
            | WriteJob::Push { cancel, .. }
            | WriteJob::PushTag { cancel, .. } => *cancel = Some(token),
            _ => {}
        }
    }

    /// Worktree the workspace should switch to after a successful write.
    pub fn switch_target(&self) -> Option<PathBuf> {
        match self {
            WriteJob::AddWorktree { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    /// Success notice text for the footer.
    pub fn label(&self) -> String {
        match self {
            WriteJob::Stage { paths, .. } => format!("staged {} file(s)", paths.len()),
            WriteJob::Unstage { paths, .. } => format!("unstaged {} file(s)", paths.len()),
            WriteJob::Discard { paths, .. } => format!("discarded {} file(s)", paths.len()),
            WriteJob::AddIgnore { path, .. } => {
                format!("add {} to ignore rules", path.display_lossy())
            }
            WriteJob::Patch { op, selection, .. } => match op {
                PatchOp::Stage => format!("staged {} line(s)", selection.len()),
                PatchOp::Unstage => format!("unstaged {} line(s)", selection.len()),
                PatchOp::Discard => format!("discarded {} line(s)", selection.len()),
            },
            WriteJob::Mode { op, .. } => match op {
                PatchOp::Stage => "staged mode change".to_string(),
                PatchOp::Unstage => "unstaged mode change".to_string(),
                PatchOp::Discard => "discarded mode change".to_string(),
            },
            WriteJob::Commit { .. } => "committed".to_string(),
            WriteJob::Amend { expected, .. } => {
                format!("amended {}", short_oid(&expected.head))
            }
            WriteJob::Reset { mode, .. } => format!("reset {}", mode.label()),
            WriteJob::AddWorktree { path, .. } => format!(
                "created worktree {} · Open in new tab (t)",
                worktree_name(path)
            ),
            WriteJob::RemoveWorktree { path, .. } => {
                format!("removed worktree {}", worktree_name(path))
            }
            WriteJob::PruneWorktrees { .. } => "pruned stale worktrees".to_string(),
            WriteJob::Revert { oid, .. } => format!("reverted {}", short_oid(oid)),
            WriteJob::CherryPick { oid, .. } => format!("cherry-picked {}", short_oid(oid)),
            WriteJob::CheckoutBranch { branch, .. } => format!("checked out {branch}"),
            WriteJob::CheckoutDetached { oid, .. } => {
                format!("checked out {} (detached)", short_oid(oid))
            }
            WriteJob::ContinueOperation { kind, .. } => {
                format!("continued {}", kind.command())
            }
            WriteJob::AbortOperation { kind, .. } => format!("aborted {}", kind.command()),
            WriteJob::SkipOperation { kind, .. } => format!("skipped {}", kind.command()),
            WriteJob::Fetch {
                remote: Some(remote),
                ..
            } => format!("fetched {remote}"),
            WriteJob::Fetch { remote: None, .. } => "fetched all remotes".to_string(),
            WriteJob::Pull { strategy, .. } => {
                format!("pulled ({})", strategy.label())
            }
            WriteJob::Push { .. } => "pushed".to_string(),
            WriteJob::CreateBranch { name, checkout, .. } => {
                if *checkout {
                    format!("created and checked out {name}")
                } else {
                    format!("created branch {name}")
                }
            }
            WriteJob::RenameBranch { old, new, .. } => {
                format!("renamed {old} to {new}")
            }
            WriteJob::DeleteBranch { branch, .. } => {
                format!("deleted branch {branch}")
            }
            WriteJob::SetUpstream {
                branch, upstream, ..
            } => format!("set upstream for {branch} to {upstream}"),
            WriteJob::UnsetUpstream { branch, .. } => {
                format!("unset upstream for {branch}")
            }
            WriteJob::Merge { branch, .. } => format!("merged {branch}"),
            WriteJob::Rebase { onto, .. } => format!("rebased onto {onto}"),
            WriteJob::CreateStash { kind, .. } => match kind {
                StashCreateKind::Tracked => "stashed tracked changes".to_string(),
                StashCreateKind::IncludeUntracked => {
                    "stashed changes including untracked".to_string()
                }
                StashCreateKind::StagedOnly => "stashed staged changes".to_string(),
            },
            WriteJob::ApplyStash {
                expected,
                restore_index,
                ..
            } => {
                if *restore_index {
                    format!("applied {} (staged state restored)", expected.name())
                } else {
                    format!("applied {}", expected.name())
                }
            }
            WriteJob::PopStash {
                expected,
                restore_index,
                ..
            } => {
                if *restore_index {
                    format!("popped {} (staged state restored)", expected.name())
                } else {
                    format!("popped {}", expected.name())
                }
            }
            WriteJob::DropStash { expected, .. } => {
                format!("dropped {} ({})", expected.name(), short_oid(&expected.sha))
            }
            WriteJob::BranchFromStash { name, expected, .. } => {
                format!("created branch {name} from {}", expected.name())
            }
            WriteJob::Conflict { path, action, .. } => action.success_label(path),
            WriteJob::CreateTag { name, target, .. } => {
                format!("created tag {name} at {}", short_oid(target))
            }
            WriteJob::DeleteTag { name, .. } => format!("deleted tag {name}"),
            WriteJob::PushTag { remote, name, .. } => format!("pushed tag {name} to {remote}"),
        }
    }

    fn execute(self) -> Result<String, WriteError> {
        let label = self.label();
        let finish = |result: Result<(), GitError>| {
            result
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(error.to_string()))
        };
        match self {
            WriteJob::Discard { repo, paths } => {
                let before =
                    status(&repo).map_err(|error| WriteError::Message(error.to_string()))?;
                write::discard(&repo, &paths)
                    .map_err(|error| WriteError::Message(error.to_string()))?;
                match status(&repo) {
                    Ok(after) => Ok(discard_label(&before, &after, &paths)),
                    Err(_) => Ok(label),
                }
            }
            WriteJob::AddIgnore {
                repo,
                path,
                kind,
                target,
            } => {
                let pattern = ignore::ignore_pattern(&path, kind).ok_or_else(|| {
                    WriteError::Message(format!("{} has no extension", path.display_lossy()))
                })?;
                let outcome = ignore::add_ignore_rule(&repo, target, &pattern)
                    .map_err(|error| WriteError::Message(format_plain_error(error)))?;
                Ok(ignore_notice(target, &outcome))
            }
            WriteJob::Amend {
                repo,
                message,
                expected,
            } => {
                write::amend(&repo, &message, &expected)
                    .map_err(|error| WriteError::Message(format_amend_error(error)))?;
                let new = write::amend_info(&repo)
                    .ok()
                    .flatten()
                    .map(|info| info.head);
                Ok(match new {
                    Some(new) => format!(
                        "amended {} → {} (old commit is in the reflog)",
                        short_oid(&expected.head),
                        short_oid(&new)
                    ),
                    None => "amended last commit (old commit is in the reflog)".to_string(),
                })
            }
            WriteJob::Reset {
                repo,
                mode,
                target,
                fingerprint,
            } => {
                let previous = reset::reset(&repo, mode, &target, &fingerprint)
                    .map_err(|error| WriteError::Message(format_plain_error(error)))?;
                let mut current = repo.clone();
                let _ = current.refresh();
                let label = super::reset_action::head_label(&current);
                Ok(format!(
                    "Reset {label} to {} (was {} — find it in the reflog · open Reflog with g in Commit Graph)",
                    short_oid(&target),
                    short_oid(&previous)
                ))
            }
            WriteJob::Fetch {
                repo,
                remote,
                cancel,
            } => {
                let opts = network_options(cancel);
                match sync::fetch_with(&repo, remote.as_deref(), &opts) {
                    Ok(()) => Ok(match remote {
                        Some(remote) => format!("fetched {remote}"),
                        None => "fetched all remotes".to_string(),
                    }),
                    Err(GitError::Cancelled { .. }) => {
                        Err(WriteError::Message("fetch cancelled".to_string()))
                    }
                    Err(error) => Err(WriteError::Message(error.to_string())),
                }
            }
            WriteJob::Pull {
                repo,
                strategy,
                cancel,
            } => {
                let opts = network_options(cancel);
                match sync::pull_with(&repo, strategy, &opts) {
                    Ok(PullOutcome::AutostashConflicts) => {
                        Err(WriteError::Message(AUTOSTASH_CONFLICT_NOTICE.to_string()))
                    }
                    Ok(outcome) => Ok(pull_outcome_label(outcome)),
                    Err(GitError::Diverged { ahead, behind }) => {
                        Err(WriteError::Diverged { ahead, behind })
                    }
                    Err(GitError::Cancelled { .. }) => {
                        Err(WriteError::Message("pull cancelled".to_string()))
                    }
                    Err(error) => Err(WriteError::Message(format_checkout_error(error))),
                }
            }
            WriteJob::CreateBranch {
                repo,
                name,
                source,
                checkout,
            } => branch::create_branch(&repo, &name, &source, checkout)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::RenameBranch { repo, old, new } => branch::rename_branch(&repo, &old, &new)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::DeleteBranch {
                repo,
                branch: target,
                expected,
            } => branch::delete_branch(&repo, &target, &expected)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::SetUpstream {
                repo,
                branch: target,
                upstream,
            } => branch::set_upstream(&repo, &target, &upstream)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::UnsetUpstream {
                repo,
                branch: target,
            } => branch::unset_upstream(&repo, &target)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::Merge {
                repo,
                branch: target,
                strategy,
            } => branch::merge_branch(&repo, &target, strategy)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_branch_operation_error(error))),
            WriteJob::Rebase {
                repo,
                onto,
                confirm_pushed_rewrite,
            } => match branch::rebase_onto(&repo, &onto, confirm_pushed_rewrite) {
                Ok(RebaseOutcome::AutostashConflicts) => Err(WriteError::Message(
                    REBASE_AUTOSTASH_CONFLICT_NOTICE.to_string(),
                )),
                Ok(RebaseOutcome::Rebased) => Ok(label.clone()),
                Err(error) => Err(WriteError::Message(format_branch_operation_error(error))),
            },
            WriteJob::CreateStash {
                repo,
                kind,
                message,
            } => stash::create_stash(&repo, kind, &message)
                .map(|_| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::ApplyStash {
                repo,
                expected,
                restore_index,
            } => match stash::apply_stash(&repo, &expected, restore_index) {
                Ok(StashApplyOutcome::Applied) => Ok(label.clone()),
                Ok(StashApplyOutcome::Conflicts { paths, stash_kept }) => Err(WriteError::Message(
                    stash_apply_conflict_notice(&expected, &paths, stash_kept),
                )),
                Err(error) => Err(WriteError::Message(format_plain_error(error))),
            },
            WriteJob::PopStash {
                repo,
                expected,
                restore_index,
            } => match stash::pop_stash(&repo, &expected, restore_index) {
                Ok(StashPopOutcome::Popped) => Ok(label.clone()),
                Ok(StashPopOutcome::Conflicts { paths, stash_kept }) => Err(WriteError::Message(
                    stash_pop_conflict_notice(&expected, &paths, stash_kept),
                )),
                Err(error) => Err(WriteError::Message(format_plain_error(error))),
            },
            WriteJob::DropStash { repo, expected } => stash::drop_stash(&repo, &expected)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::BranchFromStash {
                repo,
                name,
                expected,
            } => stash::branch_from_stash(&repo, &name, &expected)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::Conflict {
                repo,
                path,
                action,
                expected,
            } => {
                conflict::check_expectation(&repo, &expected)
                    .map_err(|error| WriteError::Message(format_plain_error(error)))?;
                match &action {
                    ConflictWriteKind::TakeSide { side, .. } => {
                        conflict::resolve_side(&repo, &path, *side)
                    }
                    ConflictWriteKind::KeepFile => conflict::resolve_keep(&repo, &path),
                    ConflictWriteKind::DeleteFile => conflict::resolve_delete(&repo, &path),
                    ConflictWriteKind::MarkResolved => conflict::resolve_mark(&repo, &path),
                }
                .map(|()| action.success_label(&path))
                .map_err(|error| WriteError::Message(format_plain_error(error)))
            }
            WriteJob::CreateTag {
                repo,
                name,
                target,
                message,
            } => tag::create_tag(&repo, &name, &target, message.as_deref())
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::DeleteTag {
                repo,
                name,
                expected_oid,
            } => tag::delete_local_tag(&repo, &name, &expected_oid)
                .map(|()| label.clone())
                .map_err(|error| WriteError::Message(format_plain_error(error))),
            WriteJob::PushTag {
                repo,
                remote,
                name,
                cancel,
            } => match tag::push_tag(&repo, &remote, &name, cancel) {
                Ok(()) => Ok(label.clone()),
                Err(GitError::Cancelled { .. }) => {
                    Err(WriteError::Message("push cancelled".to_string()))
                }
                Err(GitError::Failed { stderr, .. }) => Err(WriteError::Message(stderr)),
                Err(error) => Err(WriteError::Message(error.to_string())),
            },
            WriteJob::Push {
                repo,
                remote,
                destination,
                set_upstream,
                cancel,
            } => {
                let opts = network_options(cancel);
                match sync::push_with_destination(
                    &repo,
                    remote.as_deref(),
                    destination.as_deref(),
                    set_upstream,
                    &opts,
                ) {
                    Ok(result) => Ok(if result.set_upstream {
                        format!(
                            "pushed {} to {} and set upstream",
                            result.branch, result.remote
                        )
                    } else {
                        format!("pushed {} to {}", result.branch, result.remote)
                    }),
                    Err(GitError::Cancelled { .. }) => {
                        Err(WriteError::Message("push cancelled".to_string()))
                    }
                    Err(error) => Err(WriteError::Message(error.to_string())),
                }
            }
            job => finish(match job {
                WriteJob::Stage { repo, paths } => write::stage(&repo, &paths),
                WriteJob::Unstage { repo, paths } => write::unstage(&repo, &paths),
                WriteJob::Patch {
                    repo,
                    path,
                    op,
                    selection,
                    expected_hash,
                } => apply_selection(&repo, &path, op, &selection, &expected_hash),
                WriteJob::Mode {
                    repo,
                    path,
                    op,
                    expected_hash,
                } => apply_mode_change(&repo, &path, op, &expected_hash),
                WriteJob::Commit { repo, message } => write::commit(&repo, &message),
                WriteJob::AddWorktree { repo, path, mode } => add_worktree(&repo, &path, mode),
                WriteJob::RemoveWorktree {
                    repo,
                    path,
                    expected_ignored,
                } => remove_worktree(&repo, &path, expected_ignored),
                WriteJob::PruneWorktrees { repo } => prune_worktrees(&repo),
                WriteJob::Revert {
                    repo,
                    oid,
                    mainline,
                } => write::revert(&repo, &oid, mainline),
                WriteJob::CherryPick {
                    repo,
                    oid,
                    mainline,
                } => write::cherry_pick(&repo, &oid, mainline),
                WriteJob::CheckoutBranch { repo, branch } => write::checkout_branch(&repo, &branch)
                    .map_err(|error| rex_explorer_core::git::GitError::Failed {
                        code: None,
                        stderr: format_checkout_error(error),
                    }),
                WriteJob::CheckoutDetached { repo, oid } => write::checkout_detached(&repo, &oid)
                    .map_err(|error| rex_explorer_core::git::GitError::Failed {
                        code: None,
                        stderr: format_checkout_error(error),
                    }),
                WriteJob::ContinueOperation { repo, kind } => {
                    in_progress::continue_operation(&repo, kind)
                }
                WriteJob::AbortOperation { repo, kind } => {
                    in_progress::abort_operation(&repo, kind)
                }
                WriteJob::SkipOperation { repo, kind } => in_progress::skip_operation(&repo, kind),
                WriteJob::Discard { .. }
                | WriteJob::AddIgnore { .. }
                | WriteJob::Amend { .. }
                | WriteJob::Reset { .. }
                | WriteJob::Fetch { .. }
                | WriteJob::Pull { .. }
                | WriteJob::Push { .. }
                | WriteJob::CreateBranch { .. }
                | WriteJob::RenameBranch { .. }
                | WriteJob::DeleteBranch { .. }
                | WriteJob::SetUpstream { .. }
                | WriteJob::UnsetUpstream { .. }
                | WriteJob::Merge { .. }
                | WriteJob::Rebase { .. }
                | WriteJob::CreateStash { .. }
                | WriteJob::ApplyStash { .. }
                | WriteJob::PopStash { .. }
                | WriteJob::DropStash { .. }
                | WriteJob::BranchFromStash { .. }
                | WriteJob::Conflict { .. }
                | WriteJob::CreateTag { .. }
                | WriteJob::DeleteTag { .. }
                | WriteJob::PushTag { .. } => unreachable!("handled above"),
            }),
        }
    }
}

/// Amend failures carry user-facing messages directly; other git errors keep
/// the executor's detailed display.
pub fn format_plain_error(error: GitError) -> String {
    match error {
        GitError::Failed {
            code: None, stderr, ..
        } => stderr,
        other => other.to_string(),
    }
}

/// Notice shown after an ignore rule was added (or already existed). Tracked
/// matches are warned about but never untracked automatically.
pub fn ignore_notice(target: IgnoreTarget, outcome: &AddOutcome) -> String {
    let location = match target {
        IgnoreTarget::RepoGitignore => ".gitignore",
        IgnoreTarget::InfoExclude => "local exclude",
    };
    let mut notice = match outcome.status {
        AddStatus::Added => format!("Added `{}` to {location}", outcome.pattern),
        AddStatus::AlreadyPresent => format!("`{}` already in {location}", outcome.pattern),
    };
    if !outcome.tracked_paths.is_empty() {
        let count = outcome.tracked_paths.len();
        let (noun, verb) = if count == 1 {
            ("file", "matches")
        } else {
            ("files", "match")
        };
        notice.push_str(&format!(
            " · {count} tracked {noun} still {verb} — ignore has no effect until you untrack them (git rm --cached)"
        ));
    }
    notice
}

fn format_branch_operation_error(error: GitError) -> String {
    match error {
        GitError::Conflict { .. } => {
            "conflict — resolve the files in Changes, then Continue or Abort".to_string()
        }
        other => format_checkout_error(other),
    }
}

fn conflict_paths_label(paths: &[RepoPath]) -> String {
    let names: Vec<String> = paths.iter().take(3).map(RepoPath::display_lossy).collect();
    let mut text = names.join(", ");
    if paths.len() > 3 {
        text.push_str(&format!(" (+{} more)", paths.len() - 3));
    }
    text
}

fn stash_apply_conflict_notice(
    expected: &StashRef,
    paths: &[RepoPath],
    stash_kept: bool,
) -> String {
    let kept = if stash_kept {
        format!("{} kept", expected.name())
    } else {
        format!("{} is no longer in the stash list", expected.name())
    };
    format!(
        "stash applied with conflicts — resolve {} in Changes; {kept}",
        conflict_paths_label(paths)
    )
}

fn stash_pop_conflict_notice(expected: &StashRef, paths: &[RepoPath], stash_kept: bool) -> String {
    let kept = if stash_kept {
        format!("{} kept (git keeps the stash on conflict)", expected.name())
    } else {
        format!("{} is no longer in the stash list", expected.name())
    };
    format!(
        "stash pop conflicts — resolve {} in Changes; {kept}",
        conflict_paths_label(paths)
    )
}

fn format_amend_error(error: GitError) -> String {
    match error {
        GitError::Failed {
            code: None, stderr, ..
        } => stderr,
        other => other.to_string(),
    }
}

fn network_options(cancel: Option<CancelToken>) -> SyncOptions {
    let mut opts = SyncOptions::default();
    if let Some(cancel) = cancel {
        opts = opts.with_cancel(cancel);
    }
    opts
}

fn pull_outcome_label(outcome: PullOutcome) -> String {
    match outcome {
        PullOutcome::UpToDate => "already up to date".to_string(),
        PullOutcome::FastForward => "pulled (fast-forward)".to_string(),
        PullOutcome::Rebase => "pulled (rebase)".to_string(),
        PullOutcome::Merge => "pulled (merge)".to_string(),
        PullOutcome::AutostashConflicts => AUTOSTASH_CONFLICT_NOTICE.to_string(),
    }
}

/// Keep git's refusal message and make the overwritten file list visible on
/// one footer/notice line.
fn format_checkout_error(error: rex_explorer_core::git::GitError) -> String {
    let rex_explorer_core::git::GitError::Failed { stderr, .. } = &error else {
        return error.to_string();
    };
    let message = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("checkout refused");
    let files: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with('\t') || line.starts_with("  "))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if files.is_empty() {
        message.to_string()
    } else {
        format!("{message} · files: {}", files.join(", "))
    }
}

fn worktree_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Result of one queued job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCompletion {
    pub label: String,
    pub result: Result<(), String>,
    pub switch_to: Option<PathBuf>,
    pub follow_up: Option<WriteFollowUp>,
    /// Remaining unmerged paths after a successful conflict write.
    pub conflicts_remaining: Option<usize>,
}

/// One background writer thread per pane.
pub struct GitWriter {
    tx: mpsc::Sender<WriteJob>,
    rx: mpsc::Receiver<WriteCompletion>,
}

impl GitWriter {
    pub fn spawn() -> Self {
        let (tx, job_rx) = mpsc::channel::<WriteJob>();
        let (result_tx, rx) = mpsc::channel::<WriteCompletion>();
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let fallback = job.label();
                let switch_to = job.switch_target();
                let success_follow_up = job.follow_up();
                let conflict_repo = match &job {
                    WriteJob::Conflict { repo, .. } => Some(repo.clone()),
                    _ => None,
                };
                let (label, result, follow_up) = match run_locked(job) {
                    Ok(label) => (label.clone(), Ok(()), success_follow_up),
                    Err(WriteError::Diverged { ahead, behind }) => (
                        fallback,
                        Err(WriteError::Diverged { ahead, behind }.to_string()),
                        Some(WriteFollowUp::PullDiverged { ahead, behind }),
                    ),
                    Err(WriteError::Message(message)) => (fallback, Err(message), None),
                };
                let ok = result.is_ok();
                let conflicts_remaining = if ok {
                    conflict_repo
                        .and_then(|repo| status(&repo).ok().map(|status| status.conflicted.len()))
                } else {
                    None
                };
                let completion = WriteCompletion {
                    label,
                    result,
                    switch_to: if ok { switch_to } else { None },
                    follow_up,
                    conflicts_remaining,
                };
                if result_tx.send(completion).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }

    pub fn submit(&self, job: WriteJob) -> bool {
        self.tx.send(job).is_ok()
    }

    pub fn try_recv(&self) -> Option<WriteCompletion> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<WriteCompletion, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

fn path_signature(status: &GitStatus, path: &RepoPath) -> Vec<String> {
    let mut out = Vec::new();
    for (side, changes) in [("staged", &status.staged), ("unstaged", &status.unstaged)] {
        for change in changes {
            if change.path == *path || change.old_path.as_ref() == Some(path) {
                out.push(format!(
                    "{side}:{:?}:{}:{:?}:{:?}:{:?}:{}",
                    change.kind,
                    change.path,
                    change.old_path,
                    change.additions,
                    change.deletions,
                    change.binary
                ));
            }
        }
    }
    if status.untracked.contains(path) {
        out.push("untracked".to_string());
    }
    if status.conflicted.contains(path) {
        out.push("conflicted".to_string());
    }
    out
}

/// Report what `git restore --worktree` actually changed by comparing the
/// path's status before and after the write.
fn discard_label(before: &GitStatus, after: &GitStatus, paths: &[RepoPath]) -> String {
    let changed = paths
        .iter()
        .filter(|path| path_signature(before, path) != path_signature(after, path))
        .count();
    let total = paths.len();
    if changed == 0 {
        if total == 1 {
            "no changes discarded (1 file unchanged)".to_string()
        } else {
            format!("no changes discarded ({total} files unchanged)")
        }
    } else if changed == total {
        format!("discarded {total} file(s)")
    } else {
        format!("discarded {changed} of {total} file(s)")
    }
}

fn run_locked(job: WriteJob) -> Result<String, WriteError> {
    let dir = socket::runtime_dir();
    lock::ensure_private_dir(&dir).map_err(|error| WriteError::Message(error.to_string()))?;
    let lock_path = repo_lock_path(job.repo_root());
    // A short wait absorbs an fd briefly inherited by a concurrently spawned
    // child before its CLOEXEC close on exec; a real other writer still fails
    // visibly after this window.
    let _guard = lock::acquire(&lock_path, Duration::from_millis(250)).map_err(|error| {
        WriteError::Message(if error.to_string().contains("held") {
            LOCK_HELD_MESSAGE.to_string()
        } else {
            error.to_string()
        })
    })?;
    job.execute()
}

/// One background read job. Results carry the generation they were issued
/// under so the pane can drop stale answers (design §6.4).
#[derive(Debug, Clone)]
pub enum ReadJob {
    Changes {
        generation: u64,
        repo: RepositoryContext,
    },
    Diff {
        generation: u64,
        repo: RepositoryContext,
        pair: DiffPair,
        path: RepoPath,
        old_path: Option<RepoPath>,
        side: Option<ChangesSide>,
        context: Option<usize>,
    },
    GraphPage {
        generation: u64,
        repo: RepositoryContext,
        skip: usize,
        limit: usize,
        filter: GraphFilter,
        cancel: CancelToken,
    },
    CommitDetail {
        generation: u64,
        repo: RepositoryContext,
        oid: Oid,
    },
    CommitSignature {
        generation: u64,
        repo: RepositoryContext,
        oid: Oid,
    },
    Worktrees {
        generation: u64,
        repo: RepositoryContext,
    },
    Compare {
        generation: u64,
        repo: RepositoryContext,
        commit: Oid,
        target: CompareTarget,
    },
    OperationStatus {
        generation: u64,
        repo: RepositoryContext,
    },
    AmendStatus {
        generation: u64,
        repo: RepositoryContext,
    },
    FileHistory {
        generation: u64,
        repo: RepositoryContext,
        path: RepoPath,
        page: usize,
    },
    Blob {
        generation: u64,
        repo: RepositoryContext,
        rev: Oid,
        path: RepoPath,
    },
    BranchCompare {
        generation: u64,
        repo: RepositoryContext,
        base: String,
        target: String,
        page: usize,
        limit: usize,
    },
    BranchComparePage {
        generation: u64,
        repo: RepositoryContext,
        base: String,
        target: String,
        base_oid: Oid,
        target_oid: Oid,
        page: usize,
        limit: usize,
    },
    Blame {
        generation: u64,
        repo: RepositoryContext,
        path: RepoPath,
        rev: Option<Oid>,
        cancel: CancelToken,
    },
    StashDetail {
        generation: u64,
        repo: RepositoryContext,
        index: usize,
    },
    ReflogPage {
        generation: u64,
        repo: RepositoryContext,
        ref_name: String,
        skip: usize,
        limit: usize,
    },
    AgentSnapshot {
        generation: u64,
        repo_root: PathBuf,
    },
    SessionChanges {
        generation: u64,
        block_id: Option<String>,
        session_id: String,
        agent: String,
        worktree_path: PathBuf,
    },
    SessionDiff {
        generation: u64,
        worktree_path: PathBuf,
        base: Oid,
        path: RepoPath,
    },
}

/// Status plus conflict metadata loaded for the Changes view.
#[derive(Debug, Clone)]
pub struct ChangesData {
    pub status: GitStatus,
    pub head_oid: Option<Oid>,
    pub conflicts: Vec<ConflictEntry>,
    pub side_labels: SideLabels,
    pub submodules: Vec<SubmoduleEntry>,
}

/// Why a filtered/paged graph read did not return a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphPageError {
    Cancelled,
    Failed(String),
}

/// Result of one background read.
#[derive(Debug, Clone)]
pub enum ReadResult {
    Changes {
        generation: u64,
        repo_root: PathBuf,
        result: Result<ChangesData, String>,
    },
    Diff {
        generation: u64,
        repo_root: PathBuf,
        pair: DiffPair,
        path: RepoPath,
        old_path: Option<RepoPath>,
        side: Option<ChangesSide>,
        result: Result<crate::diff::DiffLoad, String>,
    },
    GraphPage {
        generation: u64,
        repo_root: PathBuf,
        skip: usize,
        result: Result<(CommitPage, bool), GraphPageError>,
    },
    CommitDetail {
        generation: u64,
        repo_root: PathBuf,
        oid: Oid,
        result: Result<(CommitDetail, Vec<GitRef>), String>,
    },
    CommitSignature {
        generation: u64,
        repo_root: PathBuf,
        oid: Oid,
        result: SignatureStatus,
    },
    Worktrees {
        generation: u64,
        repo_root: PathBuf,
        result: Result<Vec<WorktreeRow>, String>,
    },
    Compare {
        generation: u64,
        repo_root: PathBuf,
        commit: Oid,
        target: CompareTarget,
        result: Result<(Vec<FileChange>, DiffPair), String>,
    },
    OperationStatus {
        generation: u64,
        repo_root: PathBuf,
        result: Result<(Option<InProgressKind>, Option<usize>, bool), String>,
    },
    AmendStatus {
        generation: u64,
        repo_root: PathBuf,
        result: Result<Option<write::AmendInfo>, String>,
    },
    FileHistory {
        generation: u64,
        repo_root: PathBuf,
        path: RepoPath,
        page: usize,
        result: Result<FileHistoryPage, String>,
    },
    Blob {
        generation: u64,
        repo_root: PathBuf,
        rev: Oid,
        path: RepoPath,
        result: Result<LoadedBlob, String>,
    },
    BranchCompare {
        generation: u64,
        repo_root: PathBuf,
        base: String,
        target: String,
        page: usize,
        result: Result<BranchCompare, String>,
    },
    BranchComparePage {
        generation: u64,
        repo_root: PathBuf,
        base: String,
        target: String,
        page: usize,
        result: Result<BranchComparePage, String>,
    },
    Blame {
        generation: u64,
        repo_root: PathBuf,
        path: RepoPath,
        rev: Option<Oid>,
        result: Result<Blame, String>,
    },
    StashDetail {
        generation: u64,
        repo_root: PathBuf,
        index: usize,
        result: Result<StashDetail, String>,
    },
    ReflogPage {
        generation: u64,
        repo_root: PathBuf,
        ref_name: String,
        skip: usize,
        result: Result<ReflogPage, String>,
    },
    AgentSnapshot {
        generation: u64,
        repo_root: PathBuf,
        commits: HashMap<Oid, CommitAgentLink>,
        worktrees: HashMap<PathBuf, WorktreeAgentLink>,
    },
    SessionChanges {
        generation: u64,
        block_id: Option<String>,
        result: Result<SessionChangesData, String>,
    },
    SessionDiff {
        generation: u64,
        worktree_path: PathBuf,
        base: Oid,
        path: RepoPath,
        result: Result<crate::diff::DiffLoad, String>,
    },
}

/// Resolved data for opening the Session Changes view.
#[derive(Debug, Clone)]
pub struct SessionChangesData {
    pub session_id: String,
    pub agent: String,
    pub live: bool,
    pub worktree_path: PathBuf,
    pub base: Option<Oid>,
    pub from_first_commit: bool,
    pub no_tracked: bool,
    pub files: Vec<FileChange>,
    pub pair: Option<DiffPair>,
}

/// Git's empty tree object id; used as Session Changes base for a root commit.
pub(crate) const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn worktree_head_time(path: &Path, oid: Option<&str>) -> i64 {
    let Some(oid) = oid else { return 0 };
    if !path.is_dir() {
        return 0;
    }
    GitCommand::read(path, ["log", "-1", "--format=%ct", oid])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()
        .filter(|out| !out.truncated)
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<i64>()
                .ok()
        })
        .unwrap_or(0)
}

fn load_worktree_rows(repo: &RepositoryContext) -> Result<Vec<WorktreeRow>, String> {
    let list = list_worktrees(repo).map_err(|error| error.to_string())?;
    let mut rows = Vec::with_capacity(list.len());
    for worktree in list {
        let name = worktree
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| worktree.path.display().to_string());
        let parent = worktree
            .path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let head = worktree.head.as_ref().map(|oid| oid.as_str().to_string());
        let (summary, summary_error) = match worktree_summary(&worktree.path) {
            Ok(summary) => (summary, false),
            Err(_) => (
                WorktreeSummary {
                    missing: !worktree.path.is_dir(),
                    ..Default::default()
                },
                true,
            ),
        };
        let head_time = if summary.missing || summary_error {
            0
        } else {
            worktree_head_time(&worktree.path, head.as_deref())
        };
        rows.push(WorktreeRow {
            path: worktree.path,
            name,
            parent,
            head,
            branch: worktree.branch,
            detached: worktree.detached,
            bare: worktree.bare,
            locked: worktree.locked,
            prunable: worktree.prunable,
            is_main: worktree.is_main,
            is_current: worktree.is_current,
            dirty_count: summary.dirty_count,
            ahead: summary.ahead,
            behind: summary.behind,
            missing: summary.missing,
            summary_error,
            head_time,
        });
    }
    Ok(rows)
}

fn load_diff(
    root: &Path,
    side: Option<ChangesSide>,
    pair: &DiffPair,
    path: &RepoPath,
    old_path: Option<&RepoPath>,
    context: Option<usize>,
) -> Result<crate::diff::DiffLoad, GitError> {
    match side {
        Some(ChangesSide::Staged) => {
            crate::diff::load_patch_diff(root, PatchSource::Staged, path, old_path)
        }
        Some(ChangesSide::Unstaged) => {
            crate::diff::load_patch_diff(root, PatchSource::Unstaged, path, old_path)
        }
        Some(ChangesSide::Untracked) => crate::diff::load_placeholder_diff(
            root,
            pair,
            path,
            old_path,
            context,
            PatchSource::Unstaged,
            WholeFileReason::Untracked,
        ),
        Some(ChangesSide::Conflicted) => crate::diff::load_placeholder_diff(
            root,
            pair,
            path,
            old_path,
            context,
            PatchSource::Unstaged,
            WholeFileReason::Conflicted,
        ),
        None => crate::diff::load_revision_diff(root, pair, path, old_path, context),
    }
}

/// One background reader thread per pane; reads never run on the render
/// loop. The writer is separate, so reads keep working during writes.
/// Blame and filtered graph pages run on their own workers so a slow query
/// never delays other reads.
pub struct GitReader {
    tx: mpsc::Sender<ReadJob>,
    blame_tx: mpsc::Sender<ReadJob>,
    graph_tx: mpsc::Sender<ReadJob>,
    commit_target: std::sync::Arc<std::sync::Mutex<Option<Oid>>>,
    rx: mpsc::Receiver<ReadResult>,
}

impl GitReader {
    pub fn spawn() -> Self {
        Self::spawn_with(run_read_job)
    }

    fn spawn_with<F>(runner: F) -> Self
    where
        F: Fn(ReadJob) -> ReadResult + Send + Sync + 'static,
    {
        let runner = std::sync::Arc::new(runner);
        let (tx, job_rx) = mpsc::channel::<ReadJob>();
        let (blame_tx, blame_job_rx) = mpsc::channel::<ReadJob>();
        let (graph_tx, graph_job_rx) = mpsc::channel::<ReadJob>();
        let (result_tx, rx) = mpsc::channel::<ReadResult>();
        let commit_target = std::sync::Arc::new(std::sync::Mutex::new(None));
        let spawn_worker =
            |job_rx: mpsc::Receiver<ReadJob>,
             runner: std::sync::Arc<F>,
             commit_target: std::sync::Arc<std::sync::Mutex<Option<Oid>>>| {
                let results = result_tx.clone();
                std::thread::spawn(move || {
                    while let Ok(job) = job_rx.recv() {
                        if let ReadJob::CommitDetail { oid, .. }
                        | ReadJob::CommitSignature { oid, .. } = &job
                        {
                            let target = commit_target
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if target.as_ref() != Some(oid) {
                                // The commit is no longer shown; drop the
                                // queued detail/signature read.
                                continue;
                            }
                        }
                        if results.send(runner(job)).is_err() {
                            break;
                        }
                    }
                });
            };
        spawn_worker(
            job_rx,
            std::sync::Arc::clone(&runner),
            std::sync::Arc::clone(&commit_target),
        );
        spawn_worker(
            blame_job_rx,
            std::sync::Arc::clone(&runner),
            std::sync::Arc::clone(&commit_target),
        );
        spawn_worker(graph_job_rx, runner, std::sync::Arc::clone(&commit_target));
        Self {
            tx,
            blame_tx,
            graph_tx,
            commit_target,
            rx,
        }
    }

    /// Commit Detail currently on screen; queued detail/signature reads for
    /// any other commit are dropped.
    pub fn set_commit_target(&self, oid: Option<Oid>) {
        *self
            .commit_target
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = oid;
    }

    pub fn submit(&self, job: ReadJob) -> bool {
        match &job {
            ReadJob::CommitDetail { oid, .. } | ReadJob::CommitSignature { oid, .. } => {
                self.set_commit_target(Some(oid.clone()));
                self.tx.send(job).is_ok()
            }
            ReadJob::Blame { .. } => self.blame_tx.send(job).is_ok(),
            ReadJob::GraphPage { filter, .. } if filter.is_active() => {
                self.graph_tx.send(job).is_ok()
            }
            _ => self.tx.send(job).is_ok(),
        }
    }

    pub fn try_recv(&self) -> Option<ReadResult> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<ReadResult, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

fn run_read_job(job: ReadJob) -> ReadResult {
    match job {
        ReadJob::Changes { generation, repo } => {
            let repo_root = repo.root.clone();
            let value = status(&repo)
                .map(|status| {
                    let (conflicts, side_labels) = if status.conflicted.is_empty() {
                        (Vec::new(), SideLabels::default())
                    } else {
                        (
                            conflict::conflict_entries(&repo).unwrap_or_default(),
                            conflict::side_labels(
                                &repo,
                                in_progress::detect(&repo).map(|operation| operation.kind),
                            ),
                        )
                    };
                    let needs_submodules = status
                        .staged
                        .iter()
                        .chain(status.unstaged.iter())
                        .any(|change| change.submodule)
                        || conflicts.iter().any(|entry| entry.submodule);
                    let submodules = if needs_submodules {
                        submodule_status(&repo).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    ChangesData {
                        status,
                        head_oid: head_oid(&repo.root),
                        conflicts,
                        side_labels,
                        submodules,
                    }
                })
                .map_err(|error| error.to_string());
            ReadResult::Changes {
                generation,
                repo_root,
                result: value,
            }
        }
        ReadJob::CommitDetail {
            generation,
            repo,
            oid,
        } => {
            let repo_root = repo.root.clone();
            let result = show(&repo, &oid)
                .map(|detail| (detail, refs(&repo).unwrap_or_default()))
                .map_err(|error| error.to_string());
            ReadResult::CommitDetail {
                generation,
                repo_root,
                oid,
                result,
            }
        }
        ReadJob::CommitSignature {
            generation,
            repo,
            oid,
        } => {
            let repo_root = repo.root.clone();
            let result = signature(&repo, &oid);
            ReadResult::CommitSignature {
                generation,
                repo_root,
                oid,
                result,
            }
        }
        ReadJob::Worktrees { generation, repo } => {
            let repo_root = repo.root.clone();
            let result = load_worktree_rows(&repo);
            ReadResult::Worktrees {
                generation,
                repo_root,
                result,
            }
        }
        ReadJob::AmendStatus { generation, repo } => {
            let repo_root = repo.root.clone();
            let result = write::amend_info(&repo).map_err(|error| error.to_string());
            ReadResult::AmendStatus {
                generation,
                repo_root,
                result,
            }
        }
        ReadJob::FileHistory {
            generation,
            repo,
            path,
            page,
        } => {
            let repo_root = repo.root.clone();
            let result = file_history_with_generation(&repo, &path, page, generation)
                .map_err(|error| error.to_string());
            ReadResult::FileHistory {
                generation,
                repo_root,
                path,
                page,
                result,
            }
        }
        ReadJob::Blob {
            generation,
            repo,
            rev,
            path,
        } => {
            let repo_root = repo.root.clone();
            let result = load_side(&repo.root, &DiffSide::Rev(rev.clone()), &path)
                .map_err(|error| error.to_string());
            ReadResult::Blob {
                generation,
                repo_root,
                rev,
                path,
                result,
            }
        }
        ReadJob::Blame {
            generation,
            repo,
            path,
            rev,
            cancel,
        } => {
            let repo_root = repo.root.clone();
            let result =
                blame_with_timeout(&repo, &path, rev.as_ref(), BLAME_TIMEOUT, Some(cancel))
                    .map_err(|error| error.to_string());
            ReadResult::Blame {
                generation,
                repo_root,
                path,
                rev,
                result,
            }
        }
        ReadJob::StashDetail {
            generation,
            repo,
            index,
        } => {
            let repo_root = repo.root.clone();
            let result = stash::stash_detail(&repo, index).map_err(|error| error.to_string());
            ReadResult::StashDetail {
                generation,
                repo_root,
                index,
                result,
            }
        }
        ReadJob::ReflogPage {
            generation,
            repo,
            ref_name,
            skip,
            limit,
        } => {
            let repo_root = repo.root.clone();
            let result =
                reflog_page(&repo, &ref_name, skip, limit).map_err(|error| error.to_string());
            ReadResult::ReflogPage {
                generation,
                repo_root,
                ref_name,
                skip,
                result,
            }
        }
        ReadJob::BranchCompare {
            generation,
            repo,
            base,
            target,
            page,
            limit,
        } => {
            let repo_root = repo.root.clone();
            let result = compare_with(
                &repo,
                BranchCompareQuery {
                    base: &base,
                    target: &target,
                    page,
                    limit,
                },
            )
            .map_err(|error| error.to_string());
            ReadResult::BranchCompare {
                generation,
                repo_root,
                base,
                target,
                page,
                result,
            }
        }
        ReadJob::BranchComparePage {
            generation,
            repo,
            base,
            target,
            base_oid,
            target_oid,
            page,
            limit,
        } => {
            let repo_root = repo.root.clone();
            let result = compare_commit_page(&repo, &base_oid, &target_oid, page, limit)
                .map_err(|error| error.to_string());
            ReadResult::BranchComparePage {
                generation,
                repo_root,
                base,
                target,
                page,
                result,
            }
        }
        ReadJob::OperationStatus { generation, repo } => {
            let repo_root = repo.root.clone();
            let result = match in_progress::detect(&repo) {
                Some(operation) => {
                    let conflicts = in_progress::conflict_count(&repo).ok();
                    let empty = conflicts == Some(0)
                        && in_progress::is_empty_operation(&repo).unwrap_or(false);
                    Ok((Some(operation.kind), conflicts, empty))
                }
                None => Ok((None, None, false)),
            };
            ReadResult::OperationStatus {
                generation,
                repo_root,
                result,
            }
        }
        ReadJob::Compare {
            generation,
            repo,
            commit,
            target,
        } => {
            let repo_root = repo.root.clone();
            let result = (|| -> Result<(Vec<FileChange>, DiffPair), String> {
                let new = match target {
                    CompareTarget::Head => {
                        let head = rex_explorer_core::git::compare::head_oid(&repo)
                            .map_err(|error| error.to_string())?
                            .ok_or_else(|| "HEAD has no commits yet".to_string())?;
                        DiffSide::Rev(head)
                    }
                    CompareTarget::WorkTree => DiffSide::WorkTree,
                };
                let files =
                    compare_changes(&repo, &commit, target).map_err(|error| error.to_string())?;
                Ok((
                    files,
                    DiffPair {
                        old: DiffSide::Rev(commit.clone()),
                        new,
                    },
                ))
            })();
            ReadResult::Compare {
                generation,
                repo_root,
                commit,
                target,
                result,
            }
        }
        ReadJob::GraphPage {
            generation,
            repo,
            skip,
            limit,
            filter,
            cancel,
        } => {
            let repo_root = repo.root.clone();
            let query = LogQuery {
                all: true,
                limit,
                skip,
                author: filter.author.clone(),
                paths: filter.paths.clone(),
                since: filter.since.clone(),
                until: filter.until.clone(),
                pickaxe: filter.pickaxe.clone(),
            };
            let result = log_page_with_cancel(&repo, query, Some(cancel))
                .map(|page| (page, is_shallow(&repo.root)))
                .map_err(|error| match error {
                    GitError::Cancelled { .. } => GraphPageError::Cancelled,
                    other => GraphPageError::Failed(other.to_string()),
                });
            ReadResult::GraphPage {
                generation,
                repo_root,
                skip,
                result,
            }
        }
        ReadJob::Diff {
            generation,
            repo,
            pair,
            path,
            old_path,
            side,
            context,
        } => {
            let result = load_diff(&repo.root, side, &pair, &path, old_path.as_ref(), context)
                .map_err(|error| error.to_string());
            ReadResult::Diff {
                generation,
                repo_root: repo.root,
                pair,
                path,
                old_path,
                side,
                result,
            }
        }
        ReadJob::AgentSnapshot {
            generation,
            repo_root,
        } => {
            let (commits, worktrees) = load_agent_snapshot(&repo_root);
            ReadResult::AgentSnapshot {
                generation,
                repo_root,
                commits,
                worktrees,
            }
        }
        ReadJob::SessionChanges {
            generation,
            block_id,
            session_id,
            agent,
            worktree_path,
        } => {
            let result =
                load_session_changes(block_id.as_deref(), &session_id, &agent, &worktree_path)
                    .map_err(|error| error.to_string());
            ReadResult::SessionChanges {
                generation,
                block_id,
                result,
            }
        }
        ReadJob::SessionDiff {
            generation,
            worktree_path,
            base,
            path,
        } => {
            let result = (|| -> Result<crate::diff::DiffLoad, String> {
                let ctx = discover(&worktree_path).map_err(|error| error.to_string())?;
                let pair = DiffPair {
                    old: DiffSide::Rev(base.clone()),
                    new: DiffSide::WorkTree,
                };
                crate::diff::load_revision_diff(&ctx.root, &pair, &path, None, Some(3))
                    .map_err(|error| error.to_string())
            })();
            ReadResult::SessionDiff {
                generation,
                worktree_path,
                base,
                path,
                result,
            }
        }
    }
}

static AGENT_DB_WARNED: AtomicBool = AtomicBool::new(false);

fn warn_agent_db_once(context: &str, error: &dyn std::fmt::Display) {
    if !AGENT_DB_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!("agent attribution unavailable ({context}): {error}");
    }
}

fn db_file() -> Option<rex_explorer_storage::Database> {
    let path = crate::data_dir().join("database.sqlite");
    if !path.exists() {
        return None;
    }
    match rex_explorer_storage::Database::open(&path) {
        Ok(db) => Some(db),
        Err(error) => {
            warn_agent_db_once("database open", &error);
            None
        }
    }
}

/// Common git directory identity of the workspace repository.
pub(crate) fn workspace_repo_id(repo_root: &Path) -> PathBuf {
    locate_worktree(repo_root)
        .map(|location| location.common_dir)
        .unwrap_or_else(|| {
            std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf())
        })
}

fn load_agent_snapshot(
    repo_root: &Path,
) -> (
    HashMap<Oid, CommitAgentLink>,
    HashMap<PathBuf, WorktreeAgentLink>,
) {
    let db = db_file();
    load_agent_snapshot_from(db.as_ref(), repo_root)
}

fn load_agent_snapshot_from(
    db: Option<&rex_explorer_storage::Database>,
    repo_root: &Path,
) -> (
    HashMap<Oid, CommitAgentLink>,
    HashMap<PathBuf, WorktreeAgentLink>,
) {
    let Some(db) = db else {
        return (HashMap::new(), HashMap::new());
    };
    let wanted_repo = workspace_repo_id(repo_root);
    let repo = db.agent_repo();
    let panes = match repo.all_panes() {
        Ok(panes) => panes,
        Err(error) => {
            warn_agent_db_once("all_panes", &error);
            return (HashMap::new(), HashMap::new());
        }
    };
    let mut by_block: HashMap<String, rex_explorer_storage::AgentPane> = HashMap::new();
    let mut live_by_worktree: HashMap<String, Vec<&rex_explorer_storage::AgentPane>> =
        HashMap::new();
    for pane in &panes {
        by_block.insert(pane.block_id.clone(), pane.clone());
        if pane.closed_at.is_none() {
            live_by_worktree
                .entry(pane.worktree_path.clone())
                .or_default()
                .push(pane);
        }
    }
    let mut worktrees = HashMap::new();
    for (path, listed) in live_by_worktree {
        if listed.len() != 1 {
            continue;
        }
        let pane = listed[0];
        let canonical_path = std::fs::canonicalize(&path).unwrap_or_else(|_| PathBuf::from(&path));
        worktrees.insert(
            canonical_path,
            WorktreeAgentLink {
                block_id: pane.block_id.clone(),
                agent: pane.agent.clone(),
                session_id: pane.session_id.clone(),
                status: pane.status.clone(),
                worktree_path: PathBuf::from(&pane.worktree_path),
            },
        );
    }
    let mut commits = HashMap::new();
    let rows = match repo.all_commits() {
        Ok(rows) => rows,
        Err(error) => {
            warn_agent_db_once("all_commits", &error);
            return (commits, worktrees);
        }
    };
    for row in rows {
        let row_repo =
            std::fs::canonicalize(&row.repo_root).unwrap_or_else(|_| PathBuf::from(&row.repo_root));
        if row_repo != wanted_repo {
            continue;
        }
        let Ok(oid) = Oid::new(&row.sha) else {
            continue;
        };
        let pane = row
            .block_id
            .as_deref()
            .and_then(|block| by_block.get(block));
        commits.insert(
            oid,
            CommitAgentLink {
                block_id: row.block_id.clone(),
                agent: row.agent.clone(),
                session_id: row.session_id.clone(),
                live: pane.is_some_and(|pane| pane.closed_at.is_none()),
                status: pane.and_then(|pane| pane.status.clone()),
                worktree_path: pane
                    .map(|pane| PathBuf::from(&pane.worktree_path))
                    .unwrap_or_else(|| PathBuf::from(&row.repo_root)),
            },
        );
    }
    (commits, worktrees)
}

fn canonical_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn load_session_changes(
    block_id: Option<&str>,
    session_id: &str,
    agent: &str,
    worktree_path: &Path,
) -> Result<SessionChangesData, String> {
    let db = db_file();
    load_session_changes_from(db.as_ref(), block_id, session_id, agent, worktree_path)
}

fn load_session_changes_from(
    db_opt: Option<&rex_explorer_storage::Database>,
    block_id: Option<&str>,
    session_id: &str,
    agent: &str,
    worktree_path: &Path,
) -> Result<SessionChangesData, String> {
    let mut session_id = session_id.to_string();
    let mut agent = agent.to_string();
    let mut worktree_path = worktree_path.to_path_buf();
    let mut live = false;
    if session_id.is_empty() || agent.is_empty() || worktree_path.as_os_str().is_empty() {
        let db = db_opt.ok_or_else(|| "agent database unavailable".to_string())?;
        let block = block_id.ok_or_else(|| "no agent block for this view".to_string())?;
        let pane = db
            .agent_repo()
            .pane_for_block(block)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("no recorded agent pane for {block}"))?;
        if session_id.is_empty() {
            session_id = pane.session_id.clone().unwrap_or_default();
        }
        if agent.is_empty() {
            agent = pane.agent.clone();
        }
        if worktree_path.as_os_str().is_empty() {
            worktree_path = PathBuf::from(&pane.worktree_path);
        }
        live = pane.closed_at.is_none();
    }
    if session_id.is_empty() {
        return Err("no transcript session recorded for this pane".to_string());
    }
    if worktree_path.as_os_str().is_empty() {
        return Err("no worktree recorded for this session".to_string());
    }
    let root_str = canonical_string(&worktree_path);
    let repo_id = locate_worktree(&worktree_path)
        .map(|location| canonical_string(&location.common_dir))
        .unwrap_or_else(|| root_str.clone());
    if let Some(db) = db_opt {
        let panes = match db.agent_repo().all_panes() {
            Ok(panes) => panes,
            Err(error) => {
                warn_agent_db_once("session panes", &error);
                Vec::new()
            }
        };
        if let Some(block) = block_id
            && let Some(pane) = panes.iter().find(|pane| pane.block_id == block)
        {
            live = pane.closed_at.is_none();
        }
        if !live {
            live = panes.iter().any(|pane| {
                pane.session_id.as_deref() == Some(session_id.as_str())
                    && canonical_string(Path::new(&pane.worktree_path)) == root_str
                    && pane.closed_at.is_none()
            });
        }
        if agent.is_empty()
            && let Some(pane) = panes
                .iter()
                .find(|pane| pane.session_id.as_deref() == Some(session_id.as_str()))
        {
            agent = pane.agent.clone();
        }
    }
    let earliest = db_opt
        .and_then(
            |db| match db.agent_repo().commits_for_session(&session_id) {
                Ok(rows) => Some(rows),
                Err(error) => {
                    warn_agent_db_once("commits_for_session", &error);
                    None
                }
            },
        )
        .and_then(|rows| {
            rows.into_iter().find(|row| {
                canonical_string(Path::new(&row.repo_root)) == repo_id
                    && locate_worktree(Path::new(&row.cwd))
                        .is_some_and(|location| canonical_string(&location.root) == root_str)
            })
        });
    let Some(earliest) = earliest else {
        return Ok(SessionChangesData {
            session_id,
            agent,
            live,
            worktree_path,
            base: None,
            from_first_commit: false,
            no_tracked: true,
            files: Vec::new(),
            pair: None,
        });
    };
    let spec = format!("{}^", earliest.sha);
    let parent = GitCommand::read(
        &worktree_path,
        ["rev-parse", "--verify", "--quiet", spec.as_str()],
    )
    .timeout(TIMEOUT_PROBE)
    .run_unchecked()
    .map_err(|error| error.to_string())?;
    let (base, from_first_commit) = if parent.0 == Some(0) {
        (
            Oid::new(String::from_utf8_lossy(&parent.1.stdout).trim())
                .map_err(|error| error.to_string())?,
            false,
        )
    } else {
        // Root commit: diff against git's empty tree.
        (
            Oid::new(EMPTY_TREE_OID).map_err(|error| error.to_string())?,
            true,
        )
    };
    let ctx = discover(&worktree_path).map_err(|error| error.to_string())?;
    let files =
        compare_changes(&ctx, &base, CompareTarget::WorkTree).map_err(|error| error.to_string())?;
    let pair = DiffPair {
        old: DiffSide::Rev(base.clone()),
        new: DiffSide::WorkTree,
    };
    Ok(SessionChangesData {
        session_id,
        agent,
        live,
        worktree_path: ctx.root,
        base: Some(base),
        from_first_commit,
        no_tracked: false,
        files,
        pair: Some(pair),
    })
}

/// Resolve HEAD's commit id, or `None` on an unborn branch.
fn head_oid(root: &Path) -> Option<Oid> {
    let out = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    Oid::new(String::from_utf8_lossy(&out.stdout).trim()).ok()
}

/// One operation result kept in the workspace state (full error text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationResult {
    pub ok: bool,
    pub message: String,
}

/// Write/dialog state for the pane.
#[derive(Debug, Clone, Default)]
pub struct OperationState {
    pub running: bool,
    pub dialog_open: bool,
    pub last_result: Option<OperationResult>,
    /// When `last_result` arrived, used to expire the footer notice.
    pub result_at: Option<Instant>,
    /// Progress text for a running network job (`fetching…`, …).
    pub running_notice: Option<&'static str>,
    /// Cancellation handle while a network job is running.
    pub cancel: Option<CancelToken>,
    /// A diverged pull waiting for its rebase/merge picker.
    pub pending_pull_diverged: Option<(u32, u32)>,
}

impl OperationState {
    /// Footer text for an in-flight state, if any.
    pub fn active_notice(&self) -> Option<&'static str> {
        if self.dialog_open {
            Some(DIALOG_NOTICE)
        } else if self.running {
            Some(self.running_notice.unwrap_or(RUNNING_NOTICE))
        } else {
            None
        }
    }

    /// Clear a result notice older than [`NOTICE_TTL`].
    pub fn expire_notice(&mut self, now: Instant) {
        if let Some(at) = self.result_at
            && now.saturating_duration_since(at) >= NOTICE_TTL
        {
            self.last_result = None;
            self.result_at = None;
        }
    }

    fn set_notice(&mut self, ok: bool, message: impl Into<String>, now: Instant) {
        self.last_result = Some(OperationResult {
            ok,
            message: message.into(),
        });
        self.result_at = Some(now);
    }
}

/// Show a footer result notice (used by Copy SHA and other pane actions).
pub fn show_notice(
    state: &mut GitWorkspaceState,
    ok: bool,
    message: impl Into<String>,
    now: Instant,
) {
    state.op.set_notice(ok, message, now);
}

/// Refuse a write or dialog action while one is already running or open,
/// leaving a footer notice.
pub fn refuse_if_busy(state: &mut GitWorkspaceState, now: Instant) -> Option<String> {
    let reason = if state.op.dialog_open {
        "a dialog is already open".to_string()
    } else if state.op.running {
        "a git operation is already running".to_string()
    } else {
        return None;
    };
    state.op.set_notice(false, reason.clone(), now);
    Some(reason)
}

/// Mark a write as running (or refuse with a notice while busy).
pub fn begin_write(state: &mut GitWorkspaceState, now: Instant) -> Result<(), String> {
    if let Some(reason) = refuse_if_busy(state, now) {
        return Err(reason);
    }
    state.op.running = true;
    state.op.running_notice = None;
    state.op.cancel = None;
    state.op.last_result = None;
    state.op.result_at = None;
    Ok(())
}

/// Cancel the running network job's process group, if any.
pub fn cancel_running(state: &mut GitWorkspaceState) -> bool {
    let Some(token) = state.op.cancel.take() else {
        return false;
    };
    token.cancel();
    state.op.running_notice = Some(CANCELLING_NOTICE);
    true
}

/// Apply a finished write: clear `running`, show the result notice, and bump
/// the repository generation so the current view's queries refresh.
pub fn finish_write(state: &mut GitWorkspaceState, completion: WriteCompletion, now: Instant) {
    state.op.running = false;
    state.op.running_notice = None;
    state.op.cancel = None;
    let ok = completion.result.is_ok();
    match completion.result {
        Ok(()) => {
            if completion.conflicts_remaining == Some(0)
                && state
                    .in_progress
                    .kind
                    .is_some_and(|kind| kind.continue_available())
            {
                state
                    .op
                    .set_notice(true, "all conflicts resolved — Continue is available", now);
            } else {
                state.op.set_notice(true, completion.label, now);
            }
        }
        Err(error) => state.op.set_notice(false, error, now),
    }
    match completion.follow_up {
        Some(WriteFollowUp::PullDiverged { ahead, behind }) => {
            state.op.pending_pull_diverged = Some((ahead, behind));
        }
        Some(WriteFollowUp::StashRemoved) if ok => state.leave_stash_view(),
        _ => {}
    }
    if ok
        && let Some(path) = completion.switch_to
        && let Ok(ctx) = discover(&path)
    {
        state.switch_repo(ctx);
        state.view = ViewState::Worktrees {
            selected: Some(path),
            scroll: 0,
        };
    }
    state.bump_generation();
}

/// Start the diverged-pull picker when a pull reported divergence.
pub fn start_pending_dialog(
    state: &mut GitWorkspaceState,
    dialog_tx: &mpsc::Sender<DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some((ahead, behind)) = state.op.pending_pull_diverged else {
        return false;
    };
    if state.op.dialog_open || state.op.running {
        return false;
    }
    state.op.pending_pull_diverged = None;
    let job = DialogJob::PullDiverged {
        repo: state.repo.clone(),
        ahead,
        behind,
    };
    start_dialog(state, dialog_tx, session, job, now).is_ok()
}

/// Arguments for the `explorer_git_confirm` Lua action (design §11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub title: String,
    pub detail: Option<String>,
    pub confirm: String,
    pub danger: bool,
}

/// Arguments for the `explorer_git_input` Lua action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRequest {
    pub title: String,
    pub placeholder: Option<String>,
    pub value: Option<String>,
}

fn plural(count: usize, singular: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {singular}s")
    }
}

/// Discard confirmation naming the file count and stating that untracked
/// files are not affected (design §11.2/§11.3).
pub fn discard_confirmation(paths: &[RepoPath]) -> ConfirmRequest {
    let count = paths.len();
    ConfirmRequest {
        title: format!("Discard changes in {}?", plural(count, "file")),
        detail: Some("This cannot be undone. Untracked files are not affected.".to_string()),
        confirm: format!("Discard {}", plural(count, "file")),
        danger: true,
    }
}

/// Danger confirmation for discarding selected hunk lines. The detail lists
/// the changed lines that will be lost in the work tree.
pub fn discard_lines_confirmation(
    path: &RepoPath,
    patch: &PatchView,
    selection: &[LineRef],
) -> ConfirmRequest {
    const MAX_DETAIL_LINES: usize = 12;
    let mut lines = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    for line_ref in selection.iter() {
        if let Some((origin, _)) = patch.line_text(*line_ref) {
            match origin {
                '+' => added += 1,
                '-' => removed += 1,
                _ => {}
            }
        }
    }
    for line_ref in selection.iter().take(MAX_DETAIL_LINES) {
        if let Some((origin, text)) = patch.line_text(*line_ref) {
            let line = crate::render::sanitize_terminal_line(&format!("{origin}{text}"));
            lines.push(line);
        }
    }
    let total = selection.len();
    let mut detail = String::from("This cannot be undone. ");
    match (added > 0, removed > 0) {
        (true, true) => detail.push_str(
            "Selected + lines will be removed from the file; selected - lines will be restored:",
        ),
        (true, false) => detail.push_str("Selected + lines will be removed from the file:"),
        (false, true) => detail.push_str("Selected - lines will be restored:"),
        (false, false) => detail.push_str("These changed lines will be lost from the work tree:"),
    }
    if !lines.is_empty() {
        detail.push('\n');
        detail.push_str(&lines.join("\n"));
        if total > lines.len() {
            detail.push_str(&format!("\n… and {} more", total - lines.len()));
        }
    }
    let count = plural(total, "line");
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    ConfirmRequest {
        title: format!("Discard {count} in {path_text}?"),
        detail: Some(detail),
        confirm: format!("Discard {count}"),
        danger: true,
    }
}

/// Danger confirmation for discarding a mode change (the work-tree
/// executable bit is reset to the index mode).
pub fn discard_mode_confirmation(path: &RepoPath) -> ConfirmRequest {
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    ConfirmRequest {
        title: format!("Discard mode change in {path_text}?"),
        detail: Some(
            "This cannot be undone. The file's executable bit will be reset to the index mode."
                .to_string(),
        ),
        confirm: "Discard mode change".to_string(),
        danger: true,
    }
}

/// Commit message input dialog.
pub fn commit_input_request() -> InputRequest {
    InputRequest {
        title: "Commit message".to_string(),
        placeholder: Some("Describe the change".to_string()),
        value: None,
    }
}

/// Commit Graph search input dialog.
pub fn find_commit_input_request() -> InputRequest {
    InputRequest {
        title: "Find commit".to_string(),
        placeholder: Some("Search subject, author, or SHA".to_string()),
        value: None,
    }
}

/// Branch-name input for the New worktree flow.
pub fn new_worktree_branch_request() -> InputRequest {
    InputRequest {
        title: "New worktree branch".to_string(),
        placeholder: Some("feature/name".to_string()),
        value: None,
    }
}

/// Path input for the New worktree flow, prefilled with the default path.
pub fn new_worktree_path_request(default_path: &str) -> InputRequest {
    InputRequest {
        title: "New worktree path".to_string(),
        placeholder: Some(default_path.to_string()),
        value: Some(default_path.to_string()),
    }
}

/// Turn a branch name into a path-friendly slug (`feature/name` →
/// `feature-name`).
pub fn branch_slug(branch: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in branch.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "worktree".to_string()
    } else {
        slug
    }
}

/// Default worktree path: `<repo-parent>/<repo-name>-<branch-slug>`.
pub fn default_worktree_path(repo_root: &Path, branch: &str) -> String {
    let parent = repo_root.parent().unwrap_or(repo_root);
    let name = repo_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());
    parent
        .join(format!("{name}-{}", branch_slug(branch)))
        .display()
        .to_string()
}

fn main_worktree_root(repo: &RepositoryContext) -> PathBuf {
    list_worktrees(repo)
        .ok()
        .and_then(|worktrees| worktrees.into_iter().find(|worktree| worktree.is_main))
        .map(|worktree| worktree.path)
        .unwrap_or_else(|| repo.root.clone())
}

/// Expand a leading `~/` (or bare `~`) to the user's home directory.
fn expand_home_path(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

pub fn new_worktree_confirmation(path: &str, branch: &str) -> ConfirmRequest {
    ConfirmRequest {
        title: format!("Create worktree {path} on new branch {branch}?"),
        detail: None,
        confirm: "Create worktree".to_string(),
        danger: false,
    }
}

pub fn remove_worktree_confirmation(
    name: &str,
    path: &Path,
    branch: Option<&str>,
    ignored: &IgnoredEntries,
) -> ConfirmRequest {
    let name = crate::render::sanitize_terminal_line(name);
    let path = crate::render::sanitize_terminal_line(&path.display().to_string());
    let branch = crate::render::sanitize_terminal_line(branch.unwrap_or("(detached)"));
    if ignored.is_unverifiable() {
        let examples: Vec<String> = ignored
            .examples
            .iter()
            .map(|example| crate::render::sanitize_terminal_line(&example.label()))
            .collect();
        let base = if examples.is_empty() {
            format!(
                "Deletes the directory {path}, including {} ignored entries.",
                ignored.count_label()
            )
        } else {
            format!(
                "Deletes the directory {path}, including {} ignored entries ({}).",
                ignored.count_label(),
                examples.join(", ")
            )
        };
        let mut clauses = Vec::new();
        if !ignored.capped.is_empty() {
            let names: Vec<String> = ignored
                .capped
                .iter()
                .map(|entry| crate::render::sanitize_terminal_line(entry))
                .collect();
            let names = names.join(", ");
            let verb = if ignored.capped.len() == 1 {
                "is"
            } else {
                "are"
            };
            clauses.push(format!(
                "{names} {verb} too large to check ({} entries)",
                ignored_walk_limit_label()
            ));
        }
        if !ignored.not_checked.is_empty() {
            let names: Vec<String> = ignored
                .not_checked
                .iter()
                .map(|entry| crate::render::sanitize_terminal_line(entry))
                .collect();
            let names = names.join(", ");
            let verb = if ignored.not_checked.len() == 1 {
                "was"
            } else {
                "were"
            };
            clauses.push(format!("{names} {verb} not checked (ran out of time)"));
        }
        if !ignored.unreadable.is_empty() {
            let names: Vec<String> = ignored
                .unreadable
                .iter()
                .map(|entry| crate::render::sanitize_terminal_line(entry))
                .collect();
            clauses.push(format!("{} cannot be read", names.join(", ")));
        }
        let detail = format!(
            "{base} {}. Everything in it will be deleted, including files added after this confirmation. The branch {branch} is kept.",
            clauses.join(". ")
        );
        ConfirmRequest {
            title: format!("Remove worktree {name}?"),
            detail: Some(detail),
            confirm: "Remove worktree without checking ignored contents".to_string(),
            danger: true,
        }
    } else if ignored.count > 0 {
        let examples: Vec<String> = ignored
            .examples
            .iter()
            .map(|example| crate::render::sanitize_terminal_line(&example.label()))
            .collect();
        let entries = if ignored.count == 1 {
            "ignored entry"
        } else {
            "ignored entries"
        };
        let detail = if examples.is_empty() {
            format!(
                "Deletes the directory {path}, including {} {entries}. The branch {branch} is kept.",
                ignored.count_label()
            )
        } else {
            format!(
                "Deletes the directory {path}, including {} {entries} ({}). The branch {branch} is kept.",
                ignored.count_label(),
                examples.join(", ")
            )
        };
        ConfirmRequest {
            title: format!("Remove worktree {name}?"),
            detail: Some(detail),
            confirm: "Remove worktree and ignored entries".to_string(),
            danger: true,
        }
    } else {
        ConfirmRequest {
            title: format!("Remove worktree {name}?"),
            detail: Some(format!(
                "Deletes the directory {path}. Worktrees with uncommitted or untracked changes cannot be removed. The branch {branch} is kept."
            )),
            confirm: "Remove worktree".to_string(),
            danger: true,
        }
    }
}

pub fn prune_confirmation(count: usize) -> ConfirmRequest {
    let entries = if count == 1 {
        "1 stale worktree entry".to_string()
    } else {
        format!("{count} stale worktree entries")
    };
    ConfirmRequest {
        title: "Prune worktrees?".to_string(),
        detail: Some(format!("Removes {entries} whose directories are gone.")),
        confirm: format!("Prune {entries}"),
        danger: false,
    }
}

/// Commit confirmation after the message is known.
pub fn commit_confirmation(staged_count: usize, subject: &str) -> ConfirmRequest {
    ConfirmRequest {
        title: format!("Commit {}?", plural(staged_count, "staged file")),
        detail: None,
        confirm: format!("Commit \"{subject}\""),
        danger: false,
    }
}

/// Message input for amending: prefilled with HEAD's full message.
pub fn amend_input_request(info: &write::AmendInfo) -> InputRequest {
    InputRequest {
        title: "Amend commit message".to_string(),
        placeholder: Some("Describe the change".to_string()),
        value: Some(info.message.clone()),
    }
}

/// Confirmation before rewriting the last commit; names staged files that
/// will join the commit and warns on detached HEAD.
pub fn amend_confirmation(info: &write::AmendInfo) -> ConfirmRequest {
    let short = short_oid(&info.head);
    let subject = info.message.lines().next().unwrap_or("").trim().to_string();
    let mut detail =
        format!("Amend {short} {subject} — this rewrites the last commit and its SHA.");
    let confirm = if info.staged.is_empty() {
        detail.push_str("\nOnly the message changes.");
        format!("Amend {short}")
    } else {
        let files = plural(info.staged.len(), "staged file");
        let mut names: Vec<String> = info
            .staged
            .iter()
            .take(3)
            .map(|path| path.display_lossy())
            .collect();
        if info.staged.len() > 3 {
            names.push("…".to_string());
        }
        detail.push_str(&format!(
            "\n{files} will be added to this commit ({})",
            names.join(", ")
        ));
        format!("Amend with {files}")
    };
    if info.detached {
        detail.push_str(
            "\nHEAD is detached: the amended commit will be reachable only from HEAD and the reflog once you check out something else — create a branch first to keep it",
        );
    }
    ConfirmRequest {
        title: "Amend last commit?".to_string(),
        detail: Some(detail),
        confirm,
        danger: false,
    }
}

/// Picker offered by the Changes Commit action when amending is available.
pub fn commit_choice_request(info: &write::AmendInfo) -> PickRequest {
    let short = short_oid(&info.head);
    let subject = info.message.lines().next().unwrap_or("").trim().to_string();
    PickRequest {
        title: "Commit staged changes".to_string(),
        detail: None,
        options: vec![
            ("new".to_string(), "New commit".to_string()),
            ("amend".to_string(), format!("Amend {short} {subject}")),
        ],
    }
}

/// Run the amend input → confirm chain for a freshly read HEAD.
fn amend_dialog_with_bin(bin: &str, session: &str, repo: RepositoryContext) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "amend") {
        return DialogOutcome::Failed(format_amend_error(error));
    }
    let info = match write::amend_info(&repo) {
        Ok(Some(info)) => info,
        Ok(None) => {
            return DialogOutcome::Failed("cannot amend: HEAD has no commits yet".to_string());
        }
        Err(error) => return DialogOutcome::Failed(format_amend_error(error)),
    };
    if info.merge {
        return DialogOutcome::Failed("cannot amend a merge commit".to_string());
    }
    if let Some(reason) = info.published_reason() {
        return DialogOutcome::Failed(reason);
    }
    let Some(message) = run_input_with_bin(bin, session, &amend_input_request(&info)) else {
        return DialogOutcome::Cancelled;
    };
    if run_confirm_with_bin(bin, session, &amend_confirmation(&info)) {
        DialogOutcome::Amend {
            repo,
            message,
            expected: info.expectation(),
        }
    } else {
        DialogOutcome::Cancelled
    }
}

pub(crate) fn resolve_rex_bin() -> String {
    crate::panel::resolve_rex_bin()
}

fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn same_worktree_path(left: &Path, right: &Path) -> bool {
    canonical_or_self(left) == canonical_or_self(right)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionTerminalCwd {
    window: String,
    block: String,
    cwds: Vec<PathBuf>,
}

fn rex_session_view_with_bin(bin: &str, session: &str) -> Result<Value, String> {
    let mut command = Command::new(bin);
    command.args([
        "--autostart=false",
        "-s",
        session,
        "api",
        "call",
        "session.view",
    ]);
    let out = output_with_txtbsy_retry(&mut command)
        .map_err(|error| format!("failed to run `{bin}`: {error}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "`{bin} session.view` failed with exit status {}",
                out.status
            )
        } else {
            format!("`{bin} session.view` failed: {stderr}")
        });
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|error| format!("invalid session.view JSON: {error}"))
}

/// Query one terminal block's foreground and ancestor cwds. Any failure,
/// timeout, invalid reply, or missing cwd is an error so callers can fail
/// closed instead of assuming the block is outside the target worktree.
fn process_cwds_with_bin(bin: &str, session: &str, block_id: &str) -> Result<Vec<PathBuf>, String> {
    let mut command = Command::new(bin);
    command
        .args([
            "--autostart=false",
            "-s",
            session,
            "api",
            "call",
            "com.superlogical.terminal.process",
        ])
        .arg(json!({ "block_id": block_id }).to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = spawn_with_txtbsy_retry(&mut command)
        .map_err(|error| format!("failed to run process query: {error}"))?;
    let pid = child.id();
    let stdout_rx = child.stdout.take().map(|pipe| read_pipe(pipe, 1024 * 1024));
    let stderr_rx = child.stderr.take().map(|pipe| read_pipe(pipe, 64 * 1024));
    let deadline = Instant::now() + PROCESS_QUERY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_dialog_child(&mut child, pid);
                return Err("process query timed out".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                kill_dialog_child(&mut child, pid);
                return Err(format!("process query failed: {error}"));
            }
        }
    };
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    let stdout = stdout_rx
        .ok_or_else(|| "process query produced no stdout".to_string())?
        .recv_timeout(remaining)
        .map_err(|_| "process query output timed out".to_string())?;
    if let Some(rx) = stderr_rx {
        let _ = rx.recv_timeout(remaining);
    }
    if !status.success() {
        return Err(format!("process query exited with {status}"));
    }
    let value: Value = serde_json::from_slice(&stdout)
        .map_err(|error| format!("invalid process JSON: {error}"))?;
    let mut cwds = Vec::new();
    if let Some(cwd) = value
        .get("foreground")
        .and_then(|foreground| foreground.get("cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
    {
        cwds.push(PathBuf::from(cwd));
    }
    if let Some(ancestors) = value.get("ancestors").and_then(Value::as_array) {
        for ancestor in ancestors {
            if let Some(cwd) = ancestor
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|cwd| !cwd.is_empty())
            {
                let path = PathBuf::from(cwd);
                if !cwds.contains(&path) {
                    cwds.push(path);
                }
            }
        }
    }
    if cwds.is_empty() {
        return Err("process query reported no cwd".to_string());
    }
    Ok(cwds)
}

/// The session's terminal blocks and their foreground/ancestor cwds. One
/// `session.view` query plus one process query per block, run off the render
/// loop. A failed process query is an error naming the tab.
fn session_terminal_cwds_with_bin(
    bin: &str,
    session: &str,
) -> Result<Vec<SessionTerminalCwd>, String> {
    let view = rex_session_view_with_bin(bin, session)?;
    let windows = view
        .get("windows")
        .and_then(Value::as_array)
        .ok_or_else(|| "session.view returned no windows".to_string())?;
    let mut terminals = Vec::new();
    let mut seen_blocks: std::collections::HashSet<String> = std::collections::HashSet::new();
    for window in windows {
        let window_id = window
            .get("window_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let window_label = window
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(window_id);
        let Some(layers) = window.get("layers").and_then(Value::as_array) else {
            continue;
        };
        for layer in layers {
            let Some(blocks) = layer.get("blocks").and_then(Value::as_array) else {
                continue;
            };
            for block in blocks {
                let Some(block_id) = block.get("block_id").and_then(Value::as_str) else {
                    continue;
                };
                if !seen_blocks.insert(block_id.to_string()) {
                    continue;
                }
                let block_label = block
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .unwrap_or(block_id);
                let cwds = process_cwds_with_bin(bin, session, block_id).map_err(|error| {
                    format!("could not check tab {window_label} ({block_label}): {error}")
                })?;
                terminals.push(SessionTerminalCwd {
                    window: window_label.to_string(),
                    block: block_label.to_string(),
                    cwds,
                });
            }
        }
    }
    Ok(terminals)
}

/// Refuse removing a worktree when it is the pane's current worktree or any
/// session terminal has its cwd inside it.
fn remove_worktree_refusal_with_bin(
    bin: &str,
    session: &str,
    repo_root: &Path,
    path: &Path,
    name: &str,
) -> Result<(), String> {
    if same_worktree_path(repo_root, path) {
        return Err(format!(
            "refusing to remove the current worktree: {}",
            path.display()
        ));
    }
    let target = canonical_or_self(path);
    let terminals = session_terminal_cwds_with_bin(bin, session)
        .map_err(|error| format!("cannot remove worktree {name}: {error}"))?;
    for terminal in terminals {
        for cwd in &terminal.cwds {
            if canonical_or_self(cwd).starts_with(&target) {
                return Err(format!(
                    "cannot remove worktree {name}: in use by tab {} ({}) at {}",
                    terminal.window,
                    terminal.block,
                    cwd.display()
                ));
            }
        }
    }
    Ok(())
}

/// Copy `text` to the system clipboard through a platform tool when one is
/// present. Returns false when no clipboard tool succeeded (caller shows the
/// SHA in the notice instead).
pub fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(target_os = "linux")]
    let candidates: &[(&str, &[&str])] =
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let candidates: &[(&str, &[&str])] = &[];
    for (bin, args) in candidates {
        let mut command = Command::new(bin);
        command
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let Ok(mut child) = command.spawn() else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let pid = child.id();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return true;
                    }
                    break;
                }
                Ok(None) if Instant::now() >= deadline => {
                    kill_dialog_child(&mut child, pid);
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => {
                    kill_dialog_child(&mut child, pid);
                    break;
                }
            }
        }
    }
    false
}

/// `rex window new` treats a leading `-` as a flag; a leading space keeps the
/// label positional.
fn window_label(name: &str) -> String {
    if name.starts_with('-') {
        format!(" {name}")
    } else {
        name.to_string()
    }
}

/// Open a worktree in a new Rex tab of the same session (`rex window new`).
pub fn open_worktree_tab(path: &Path, name: &str, session: &str) -> Result<(), String> {
    open_worktree_tab_with_bin(&resolve_rex_bin(), path, name, session)
}

/// Same as [`open_worktree_tab`] with an explicit rex binary (test seam).
pub fn open_worktree_tab_with_bin(
    program: &str,
    path: &Path,
    name: &str,
    session: &str,
) -> Result<(), String> {
    let path_text = path.display().to_string();
    let label = window_label(name);
    let mut command = Command::new(program);
    command.args([
        "window", "new", &label, "-s", session, "--cwd", &path_text, "--json",
    ]);
    let out = output_with_txtbsy_retry(&mut command)
        .map_err(|error| format!("failed to run `{program}`: {error}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!(
            "`rex window new` failed: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        ));
    }
    Ok(())
}

/// Serial worker for opening a worktree in a new tab so the render loop never
/// blocks on the Rex CLI.
pub struct TabWorker {
    tx: mpsc::Sender<(PathBuf, String, String)>,
    rx: mpsc::Receiver<Result<(), String>>,
}

impl TabWorker {
    pub fn spawn() -> Self {
        let (tx, job_rx) = mpsc::channel::<(PathBuf, String, String)>();
        let (result_tx, rx) = mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            while let Ok((path, name, session)) = job_rx.recv() {
                let result = open_worktree_tab(&path, &name, &session);
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }

    pub fn submit(&self, path: PathBuf, name: String, session: String) -> bool {
        self.tx.send((path, name, session)).is_ok()
    }

    pub fn try_recv(&self) -> Option<Result<(), String>> {
        self.rx.try_recv().ok()
    }
}

/// Footer notice produced by a finished clipboard copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardNotice {
    pub message: String,
}

/// Serial worker for Copy SHA so a slow clipboard helper never blocks the
/// render/input thread.
pub struct ClipboardWorker {
    tx: mpsc::Sender<(String, String)>,
    rx: mpsc::Receiver<ClipboardNotice>,
}

impl ClipboardWorker {
    pub fn spawn() -> Self {
        Self::spawn_with(copy_to_clipboard)
    }

    pub(crate) fn spawn_with(copy: impl Fn(&str) -> bool + Send + 'static) -> Self {
        let (tx, job_rx) = mpsc::channel::<(String, String)>();
        let (result_tx, rx) = mpsc::channel::<ClipboardNotice>();
        std::thread::spawn(move || {
            while let Ok((text, label)) = job_rx.recv() {
                let copied = copy(&text);
                let message = if copied {
                    format!("copied {label}")
                } else {
                    format!("could not copy {label}: {text}")
                };
                if result_tx.send(ClipboardNotice { message }).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }

    pub fn submit(&self, sha: String) -> bool {
        let label: String = sha.chars().take(7).collect();
        self.tx.send((sha, label)).is_ok()
    }

    /// Copy arbitrary text (a tag name) with a custom success label.
    pub fn submit_named(&self, text: String, label: String) -> bool {
        self.tx.send((text, label)).is_ok()
    }

    pub fn try_recv(&self) -> Option<ClipboardNotice> {
        self.rx.try_recv().ok()
    }
}

/// Run a confirm dialog. Only `confirmed: true` with no `why` proceeds.
pub fn run_confirm_with_bin(bin: &str, session: &str, request: &ConfirmRequest) -> bool {
    let args = json!({
        "title": request.title,
        "detail": request.detail,
        "confirm": request.confirm,
        "danger": request.danger,
    });
    let Some(value) = rex_do_json(bin, session, "explorer_git_confirm", &args) else {
        return false;
    };
    if why_set(&value) {
        return false;
    }
    value.get("confirmed").and_then(Value::as_bool) == Some(true)
}

pub fn run_confirm(session: &str, request: &ConfirmRequest) -> bool {
    run_confirm_with_bin(&resolve_rex_bin(), session, request)
}

/// Run a text input dialog. Only non-empty text with no `why` proceeds.
pub fn run_input_with_bin(bin: &str, session: &str, request: &InputRequest) -> Option<String> {
    let args = json!({
        "title": request.title,
        "placeholder": request.placeholder,
        "value": request.value,
    });
    let value = rex_do_json(bin, session, "explorer_git_input", &args)?;
    if why_set(&value) {
        return None;
    }
    let text = value.get("text").and_then(Value::as_str)?;
    if text.trim().is_empty() {
        return None;
    }
    Some(text.to_string())
}

/// Input dialog where an empty answer is meaningful (an optional stash
/// message): returns `Some("")` for empty text and `None` only for cancel,
/// `why`, or a failed call.
pub fn run_optional_input_with_bin(
    bin: &str,
    session: &str,
    request: &InputRequest,
) -> Option<String> {
    let args = json!({
        "title": request.title,
        "placeholder": request.placeholder,
        "value": request.value,
    });
    let value = rex_do_json(bin, session, "explorer_git_input", &args)?;
    if why_set(&value) {
        return None;
    }
    value
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn run_input(session: &str, request: &InputRequest) -> Option<String> {
    run_input_with_bin(&resolve_rex_bin(), session, request)
}

/// One choice offered by the `explorer_git_pick` UI-only Lua action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickRequest {
    pub title: String,
    pub detail: Option<String>,
    /// `(id, title)` pairs; the returned id selects the entry.
    pub options: Vec<(String, String)>,
}

/// Run a picker dialog. Only a non-empty id with no `why` proceeds.
pub fn run_pick_with_bin(bin: &str, session: &str, request: &PickRequest) -> Option<String> {
    let options: Vec<Value> = request
        .options
        .iter()
        .map(|(id, title)| json!({ "id": id, "title": title }))
        .collect();
    let args = json!({
        "title": request.title,
        "detail": request.detail,
        "options": Value::Array(options).to_string(),
    });
    let value = rex_do_json(bin, session, "explorer_git_pick", &args)?;
    if why_set(&value) {
        return None;
    }
    let id = value.get("id").and_then(Value::as_str)?;
    if id.trim().is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

pub fn run_pick(session: &str, request: &PickRequest) -> Option<String> {
    run_pick_with_bin(&resolve_rex_bin(), session, request)
}

pub(crate) fn commit_subject(repo: &RepositoryContext, oid: &Oid) -> Option<String> {
    let out = GitCommand::read(
        &repo.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "--format=%s",
            oid.as_str(),
        ],
    )
    .run()
    .ok()?;
    if out.truncated {
        return None;
    }
    let subject = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!subject.is_empty()).then_some(subject)
}

fn resolve_branch_commit(repo: &RepositoryContext, branch: &str) -> Result<(Oid, String), String> {
    let full = format!("refs/heads/{branch}");
    let out = GitCommand::read(&repo.root, ["rev-parse", "--verify", "--quiet", &full])
        .run()
        .map_err(|error| format!("branch {branch} not found: {error}"))?;
    if out.truncated {
        return Err(format!("branch {branch} resolution truncated"));
    }
    let oid =
        Oid::new(String::from_utf8_lossy(&out.stdout).trim()).map_err(|error| error.to_string())?;
    let subject = commit_subject(repo, &oid).unwrap_or_else(|| short_oid(&oid));
    Ok((oid, subject))
}

fn clean_text(text: &str) -> String {
    crate::render::sanitize_terminal_line(text)
}

/// Confirmation for reverting a commit: names the short SHA and subject.
pub fn revert_confirmation(oid: &Oid, subject: &str) -> ConfirmRequest {
    let short = short_oid(oid);
    let subject = clean_text(subject);
    ConfirmRequest {
        title: format!("Revert commit {short}?"),
        detail: Some(format!(
            "{short} {subject} — creates a new commit that undoes this change."
        )),
        confirm: format!("Revert {short}"),
        danger: false,
    }
}

/// Confirmation for cherry-picking a commit: names the short SHA and subject.
pub fn cherry_pick_confirmation(oid: &Oid, subject: &str) -> ConfirmRequest {
    let short = short_oid(oid);
    let subject = clean_text(subject);
    ConfirmRequest {
        title: format!("Cherry-pick commit {short}?"),
        detail: Some(format!("{short} {subject} — applies this commit here.")),
        confirm: format!("Cherry-pick {short}"),
        danger: false,
    }
}

/// Confirmation for switching to a branch, naming its tip commit.
pub fn checkout_branch_confirmation(branch: &str, oid: &Oid, subject: &str) -> ConfirmRequest {
    let branch = clean_text(branch);
    let short = short_oid(oid);
    let subject = clean_text(subject);
    ConfirmRequest {
        title: format!("Checkout branch {branch}?"),
        detail: Some(format!("Switch to {branch} at {short} {subject}.")),
        confirm: format!("Checkout {branch}"),
        danger: false,
    }
}

/// Danger confirmation for a detached checkout, explaining detached HEAD.
pub fn checkout_detached_confirmation(oid: &Oid, subject: &str) -> ConfirmRequest {
    let short = short_oid(oid);
    let subject = clean_text(subject);
    ConfirmRequest {
        title: format!("Checkout commit {short} (detached HEAD)?"),
        detail: Some(format!(
            "Switch to {short} {subject}. You will no longer be on a branch (detached HEAD)."
        )),
        confirm: format!("Detach to {short}"),
        danger: true,
    }
}

/// Confirmation for continuing an in-progress operation.
pub fn continue_confirmation(kind: InProgressKind) -> ConfirmRequest {
    ConfirmRequest {
        title: format!("Continue {}?", kind.label()),
        detail: Some(format!(
            "Completes the in-progress {} with the resolved changes.",
            kind.command()
        )),
        confirm: format!("Continue {}", kind.command()),
        danger: false,
    }
}

/// Danger confirmation for aborting an in-progress operation.
pub fn abort_confirmation(kind: InProgressKind) -> ConfirmRequest {
    let detail = match kind {
        InProgressKind::Merge => concat!(
            "Discards the in-progress merge and may not restore uncommitted ",
            "changes that existed before the merge."
        )
        .to_string(),
        InProgressKind::Rebase => concat!(
            "Discards the in-progress rebase and drops commits already ",
            "rewritten (recoverable from the reflog)."
        )
        .to_string(),
        InProgressKind::CherryPick | InProgressKind::Revert => format!(
            "Discards the in-progress {} and restores HEAD and the working tree.",
            kind.command()
        ),
        InProgressKind::Am | InProgressKind::Bisect | InProgressKind::StaleRebase => format!(
            "Cannot abort {} here; {}",
            kind.command(),
            kind.manual_hint().unwrap_or("finish it in the terminal")
        ),
    };
    ConfirmRequest {
        title: format!("Abort {}?", kind.label()),
        detail: Some(detail),
        confirm: format!("Abort {}", kind.command()),
        danger: true,
    }
}

/// Branch-name input for creating a branch from `source`.
pub fn create_branch_input_request(source: &BranchSource) -> InputRequest {
    let title = match source {
        BranchSource::Head => "New branch".to_string(),
        BranchSource::Commit(oid) => format!("New branch at {}", short_oid(oid)),
        BranchSource::LocalBranch(branch) => {
            format!("New branch from {}", clean_text(branch))
        }
        BranchSource::RemoteBranch(branch) => {
            format!("New branch from {}", clean_text(branch))
        }
    };
    InputRequest {
        title,
        placeholder: Some("feature/name".to_string()),
        value: None,
    }
}

/// Picker offered after naming a new branch.
pub fn create_branch_options_request(name: &str, source: &BranchSource) -> PickRequest {
    PickRequest {
        title: format!("Create branch {}?", clean_text(name)),
        detail: Some(format!("Start point: {}", clean_text(&source.label()))),
        options: vec![
            ("create".to_string(), "Create".to_string()),
            ("checkout".to_string(), "Create and check out".to_string()),
        ],
    }
}

/// Input for renaming a branch, prefilled with the current name.
pub fn rename_branch_input_request(branch: &str) -> InputRequest {
    InputRequest {
        title: format!("Rename branch {}", clean_text(branch)),
        placeholder: Some("New branch name".to_string()),
        value: Some(branch.to_string()),
    }
}

/// Confirmation for deleting a branch. Merged branches get a normal
/// confirmation; unmerged branches get a danger confirmation naming the
/// commits that become unreachable from any ref and how to recover them.
pub fn delete_branch_confirmation(info: &branch::DeleteBranchInfo) -> ConfirmRequest {
    let branch = clean_text(&info.branch);
    if info.merged {
        return ConfirmRequest {
            title: format!("Delete branch {branch}?"),
            detail: Some(format!(
                "Branch {branch} is fully merged at {}. Delete it?",
                short_oid(&info.tip)
            )),
            confirm: "Delete branch".to_string(),
            danger: false,
        };
    }
    let commits = plural(info.unreachable_count, "commit");
    let mut detail = format!(
        "Branch {branch} is not merged into HEAD or its upstream.\nDeleting it makes {commits} unreachable from any ref:"
    );
    for subject in &info.unreachable_subjects {
        detail.push_str(&format!("\n  {}", clean_text(subject)));
    }
    if info.unreachable_count > info.unreachable_subjects.len() {
        detail.push_str("\n  …");
    }
    detail.push_str(&format!(
        "\nTip {}\nThese commits will be unreachable. Recover with `git branch <name> <tip>` until git garbage-collects them.",
        info.tip.as_str()
    ));
    ConfirmRequest {
        title: format!("Delete unmerged branch {branch}?"),
        detail: Some(detail),
        confirm: "Delete branch".to_string(),
        danger: true,
    }
}

/// Picker of remote branches for setting a local branch's upstream. When an
/// upstream is configured, `Unset upstream` is offered as well.
pub fn set_upstream_request(branch: &str, remotes: &[String], has_upstream: bool) -> PickRequest {
    let mut options: Vec<(String, String)> = remotes
        .iter()
        .map(|remote| (remote.clone(), remote.clone()))
        .collect();
    if has_upstream {
        options.push(("__unset__".to_string(), "Unset upstream".to_string()));
    }
    PickRequest {
        title: format!("Set upstream for {}", clean_text(branch)),
        detail: Some("Choose a remote branch to track".to_string()),
        options,
    }
}

/// Picker for how to merge a branch into the current branch.
pub fn merge_strategy_request(current: &str, branch: &str) -> PickRequest {
    PickRequest {
        title: format!("Merge {} into {}?", clean_text(branch), clean_text(current)),
        detail: Some("Choose how to merge".to_string()),
        options: vec![
            (
                "ff".to_string(),
                MergeStrategy::FastForwardIfPossible.label().to_string(),
            ),
            (
                "no-ff".to_string(),
                MergeStrategy::NoFastForward.label().to_string(),
            ),
            (
                "ff-only".to_string(),
                MergeStrategy::FastForwardOnly.label().to_string(),
            ),
        ],
    }
}

/// Normal rebase confirmation.
pub fn rebase_confirmation(plan: &branch::RebasePlan) -> ConfirmRequest {
    let branch = clean_text(&plan.branch);
    let onto = clean_text(&plan.onto);
    ConfirmRequest {
        title: format!("Rebase {branch} onto {onto}?"),
        detail: Some(format!(
            "Rewrites {} onto {onto}.",
            plural(plan.rewrite_count, "commit"),
        )),
        confirm: format!("Rebase onto {onto}"),
        danger: false,
    }
}

/// Danger confirmation when the rebase would rewrite commits already on a
/// remote; the workspace never pushes for the user.
pub fn rebase_pushed_confirmation(plan: &branch::RebasePlan) -> ConfirmRequest {
    ConfirmRequest {
        title: "Rebase would rewrite pushed commits?".to_string(),
        detail: Some(format!(
            "Rebasing {} onto {} rewrites {} ({} already on a remote). A force push would be needed to update the remote; rex-explorer will not push for you.",
            clean_text(&plan.branch),
            clean_text(&plan.onto),
            plural(plan.rewrite_count, "commit"),
            plural(plan.pushed_commits, "commit")
        )),
        confirm: "Rebase anyway".to_string(),
        danger: true,
    }
}

/// Picker for what a new stash includes. `Stash staged only` is hidden
/// when the repository's git is older than 2.35.
pub fn stash_create_request(staged_supported: bool) -> PickRequest {
    let mut options = vec![
        (
            "tracked".to_string(),
            StashCreateKind::Tracked.label().to_string(),
        ),
        (
            "untracked".to_string(),
            StashCreateKind::IncludeUntracked.label().to_string(),
        ),
    ];
    if staged_supported {
        options.push((
            "staged".to_string(),
            StashCreateKind::StagedOnly.label().to_string(),
        ));
    }
    PickRequest {
        title: "Stash changes".to_string(),
        detail: Some("Choose what to include".to_string()),
        options,
    }
}

/// Optional message input for a new stash. An empty answer still creates
/// the stash; only cancelling aborts.
pub fn stash_message_request() -> InputRequest {
    InputRequest {
        title: "Stash message (optional)".to_string(),
        placeholder: Some("Describe the stash".to_string()),
        value: None,
    }
}

/// Picker offering a plain apply or restoring the staged state (`--index`).
pub fn stash_apply_request(detail: &StashDetail) -> PickRequest {
    PickRequest {
        title: format!("Apply stash@{{{}}}?", detail.index),
        detail: Some(format!(
            "{} · {}",
            clean_text(&detail.message),
            short_oid(&detail.sha)
        )),
        options: vec![
            ("apply".to_string(), "Apply".to_string()),
            (
                "index".to_string(),
                "Apply and restore staged state too (--index)".to_string(),
            ),
        ],
    }
}

/// Confirmation for popping a stash (apply, then drop only when clean).
pub fn stash_pop_confirmation(detail: &StashDetail) -> ConfirmRequest {
    ConfirmRequest {
        title: format!("Pop stash@{{{}}}?", detail.index),
        detail: Some(format!(
            "{}\nApplies the stash and drops it only when the apply is clean; a conflicting apply keeps the stash.",
            clean_text(&detail.message)
        )),
        confirm: "Pop stash".to_string(),
        danger: false,
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Danger confirmation for dropping a stash. Names the message, file count,
/// and stash commit SHA, with recovery commands for both the entry and its
/// changes.
pub fn stash_drop_confirmation(detail: &StashDetail) -> ConfirmRequest {
    let message = clean_text(&detail.message);
    let subject = shell_single_quote(&clean_text(&detail.subject));
    let files = plural(detail.file_count(), "file");
    let sha = detail.sha.as_str();
    ConfirmRequest {
        title: format!("Drop stash@{{{}}}?", detail.index),
        detail: Some(format!(
            "{message}\n{files} · commit {sha}\nDropping removes the stash entry. Restore the entry with `git stash store -m {subject} {sha}`, or apply the changes with `git stash apply {sha}`, until git garbage-collects it."
        )),
        confirm: "Drop stash".to_string(),
        danger: true,
    }
}

/// Branch-name input for branching from a stash.
pub fn stash_branch_input_request(expected: &StashRef) -> InputRequest {
    InputRequest {
        title: format!("Branch from {}", expected.name()),
        placeholder: Some("feature/name".to_string()),
        value: None,
    }
}

/// Confirmation for creating a branch from a stash.
pub fn stash_branch_confirmation(name: &str, expected: &StashRef) -> ConfirmRequest {
    ConfirmRequest {
        title: format!(
            "Create branch {} from {}?",
            clean_text(name),
            expected.name()
        ),
        detail: Some(
            "The branch starts at the stash base; the stash is applied and dropped on success."
                .to_string(),
        ),
        confirm: "Create branch".to_string(),
        danger: false,
    }
}

/// A background dialog flow (design §11.3).
#[derive(Debug, Clone)]
pub enum DialogJob {
    Discard {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    DiscardPatch {
        repo: RepositoryContext,
        path: RepoPath,
        selection: Vec<LineRef>,
        expected_hash: String,
        request: ConfirmRequest,
    },
    DiscardMode {
        repo: RepositoryContext,
        path: RepoPath,
        expected_hash: String,
        request: ConfirmRequest,
    },
    Revert {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
        parents: Vec<Oid>,
    },
    CherryPick {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
        parents: Vec<Oid>,
    },
    CheckoutBranch {
        repo: RepositoryContext,
        branch: String,
    },
    CheckoutDetached {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
    },
    ContinueOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    AbortOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    Commit {
        repo: RepositoryContext,
    },
    Amend {
        repo: RepositoryContext,
    },
    Reset {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
    },
    CommitMenu {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
    },
    FindCommit,
    CompareBranches {
        repo: RepositoryContext,
    },
    NewWorktree {
        repo: RepositoryContext,
    },
    RemoveWorktree {
        repo: RepositoryContext,
        path: PathBuf,
        name: String,
        branch: Option<String>,
    },
    PruneWorktrees {
        repo: RepositoryContext,
        prunable: usize,
    },
    Fetch {
        repo: RepositoryContext,
    },
    PullDiverged {
        repo: RepositoryContext,
        ahead: u32,
        behind: u32,
    },
    Push {
        repo: RepositoryContext,
    },
    CreateBranch {
        repo: RepositoryContext,
        source: BranchSource,
    },
    RenameBranch {
        repo: RepositoryContext,
        branch: String,
    },
    DeleteBranch {
        repo: RepositoryContext,
        branch: String,
    },
    SetUpstream {
        repo: RepositoryContext,
        branch: String,
    },
    MergeBranch {
        repo: RepositoryContext,
        branch: String,
    },
    RebaseBranch {
        repo: RepositoryContext,
        onto: String,
    },
    StashCreate {
        repo: RepositoryContext,
    },
    StashApply {
        repo: RepositoryContext,
        expected: StashRef,
    },
    StashPop {
        repo: RepositoryContext,
        expected: StashRef,
    },
    StashDrop {
        repo: RepositoryContext,
        expected: StashRef,
    },
    StashBranch {
        repo: RepositoryContext,
        expected: StashRef,
    },
    ReflogMenu {
        entry: ReflogEntry,
    },
    ReflogRefPicker {
        repo: RepositoryContext,
        current_ref: String,
    },
    GraphFilterPicker {
        current: GraphFilter,
        suggested_path: Option<RepoPath>,
    },
    Conflict {
        repo: RepositoryContext,
        path: RepoPath,
        action: ConflictWriteKind,
        expected: ConflictExpectation,
        request: ConfirmRequest,
    },
    ConflictMenu {
        repo: RepositoryContext,
        path: RepoPath,
        kind: ConflictKind,
        labels: SideLabels,
        expected: ConflictExpectation,
    },
    IgnoreMenu {
        repo: RepositoryContext,
        path: RepoPath,
    },
    CreateTag {
        repo: RepositoryContext,
        oid: Oid,
        subject: String,
    },
    TagMenu {
        repo: RepositoryContext,
        name: String,
    },
    TagAction {
        repo: RepositoryContext,
        name: String,
        target: Oid,
        action: TagAction,
    },
}

/// What the pane should do after a dialog flow finishes.
#[derive(Debug, Clone)]
pub enum DialogOutcome {
    Discard {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    DiscardPatch {
        repo: RepositoryContext,
        path: RepoPath,
        selection: Vec<LineRef>,
        expected_hash: String,
    },
    DiscardMode {
        repo: RepositoryContext,
        path: RepoPath,
        expected_hash: String,
    },
    Revert {
        repo: RepositoryContext,
        oid: Oid,
        mainline: Option<u32>,
    },
    CherryPick {
        repo: RepositoryContext,
        oid: Oid,
        mainline: Option<u32>,
    },
    CheckoutBranch {
        repo: RepositoryContext,
        branch: String,
    },
    CheckoutDetached {
        repo: RepositoryContext,
        oid: Oid,
    },
    ContinueOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    AbortOperation {
        repo: RepositoryContext,
        kind: InProgressKind,
    },
    Commit {
        repo: RepositoryContext,
        message: String,
    },
    Amend {
        repo: RepositoryContext,
        message: String,
        expected: write::AmendExpectation,
    },
    Reset {
        repo: RepositoryContext,
        mode: ResetMode,
        target: Oid,
        fingerprint: ResetFingerprint,
    },
    FindCommit {
        query: String,
    },
    CompareBranches {
        branch: String,
    },
    AddWorktree {
        repo: RepositoryContext,
        path: PathBuf,
        mode: NewWorktree,
    },
    RemoveWorktree {
        repo: RepositoryContext,
        path: PathBuf,
        expected_ignored: IgnoredDigest,
    },
    PruneWorktrees {
        repo: RepositoryContext,
    },
    Fetch {
        repo: RepositoryContext,
        remote: Option<String>,
    },
    Pull {
        repo: RepositoryContext,
        strategy: PullStrategy,
    },
    Push {
        repo: RepositoryContext,
        remote: Option<String>,
        destination: Option<String>,
        set_upstream: bool,
    },
    CreateBranch {
        repo: RepositoryContext,
        name: String,
        source: BranchSource,
        checkout: bool,
    },
    RenameBranch {
        repo: RepositoryContext,
        old: String,
        new: String,
    },
    DeleteBranch {
        repo: RepositoryContext,
        branch: String,
        expected: DeleteBranchExpectation,
    },
    SetUpstream {
        repo: RepositoryContext,
        branch: String,
        upstream: String,
    },
    UnsetUpstream {
        repo: RepositoryContext,
        branch: String,
    },
    Merge {
        repo: RepositoryContext,
        branch: String,
        strategy: MergeStrategy,
    },
    Rebase {
        repo: RepositoryContext,
        onto: String,
        confirm_pushed_rewrite: bool,
    },
    CreateStash {
        repo: RepositoryContext,
        kind: StashCreateKind,
        message: String,
    },
    ApplyStash {
        repo: RepositoryContext,
        expected: StashRef,
        restore_index: bool,
    },
    PopStash {
        repo: RepositoryContext,
        expected: StashRef,
    },
    DropStash {
        repo: RepositoryContext,
        expected: StashRef,
    },
    BranchFromStash {
        repo: RepositoryContext,
        name: String,
        expected: StashRef,
    },
    ReflogMenu {
        entry: ReflogEntry,
        action: Option<super::render::ReflogAction>,
    },
    ReflogRef {
        ref_name: String,
    },
    GraphFilter {
        filter: GraphFilter,
    },
    Conflict {
        repo: RepositoryContext,
        path: RepoPath,
        action: ConflictWriteKind,
        expected: ConflictExpectation,
    },
    OpenEditor {
        path: RepoPath,
    },
    AddIgnore {
        repo: RepositoryContext,
        path: RepoPath,
        kind: IgnoreKind,
        target: IgnoreTarget,
    },
    CreateTag {
        repo: RepositoryContext,
        name: String,
        target: Oid,
        message: Option<String>,
    },
    DeleteTag {
        repo: RepositoryContext,
        name: String,
        expected_oid: Oid,
    },
    PushTag {
        repo: RepositoryContext,
        name: String,
        remote: String,
    },
    CopyTagName {
        name: String,
    },
    Cancelled,
    Failed(String),
}

fn create_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    source: BranchSource,
) -> DialogOutcome {
    let Some(raw) = run_input_with_bin(bin, session, &create_branch_input_request(&source)) else {
        return DialogOutcome::Cancelled;
    };
    let name = raw.trim().to_string();
    if name.is_empty() {
        return DialogOutcome::Cancelled;
    }
    if let Err(error) = branch::validate_new_branch_name(&repo, &name) {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let Some(choice) =
        run_pick_with_bin(bin, session, &create_branch_options_request(&name, &source))
    else {
        return DialogOutcome::Cancelled;
    };
    match choice.as_str() {
        "create" => DialogOutcome::CreateBranch {
            repo,
            name,
            source,
            checkout: false,
        },
        "checkout" => DialogOutcome::CreateBranch {
            repo,
            name,
            source,
            checkout: true,
        },
        _ => DialogOutcome::Cancelled,
    }
}

fn rename_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    old: String,
) -> DialogOutcome {
    let Some(raw) = run_input_with_bin(bin, session, &rename_branch_input_request(&old)) else {
        return DialogOutcome::Cancelled;
    };
    let new = raw.trim().to_string();
    if new.is_empty() {
        return DialogOutcome::Cancelled;
    }
    if let Err(error) = branch::validate_new_branch_name(&repo, &new) {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    DialogOutcome::RenameBranch { repo, old, new }
}

fn delete_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    branch_name: String,
) -> DialogOutcome {
    let info = match branch::delete_branch_info(&repo, &branch_name) {
        Ok(info) => info,
        Err(error) => return DialogOutcome::Failed(format_plain_error(error)),
    };
    let request = delete_branch_confirmation(&info);
    if run_confirm_with_bin(bin, session, &request) {
        DialogOutcome::DeleteBranch {
            repo,
            branch: branch_name,
            expected: info.expectation(),
        }
    } else {
        DialogOutcome::Cancelled
    }
}

fn set_upstream_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    branch_name: String,
) -> DialogOutcome {
    let remotes = match branch::remote_branches(&repo) {
        Ok(remotes) => remotes,
        Err(error) => return DialogOutcome::Failed(format_plain_error(error)),
    };
    let current = match branch::upstream_of(&repo, &branch_name) {
        Ok(upstream) => upstream,
        Err(error) => return DialogOutcome::Failed(format_plain_error(error)),
    };
    if remotes.is_empty() && current.is_none() {
        return DialogOutcome::Failed("no remote branches — fetch first".to_string());
    }
    let request = set_upstream_request(&branch_name, &remotes, current.is_some());
    let Some(choice) = run_pick_with_bin(bin, session, &request) else {
        return DialogOutcome::Cancelled;
    };
    if choice == "__unset__" && current.is_some() {
        DialogOutcome::UnsetUpstream {
            repo,
            branch: branch_name,
        }
    } else if remotes.contains(&choice) {
        DialogOutcome::SetUpstream {
            repo,
            branch: branch_name,
            upstream: choice,
        }
    } else {
        DialogOutcome::Cancelled
    }
}

fn merge_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    branch_name: String,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "merge") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let current = match &repo.head {
        Head::Branch(branch) => branch.clone(),
        Head::Detached(_) => {
            return DialogOutcome::Failed(
                "cannot merge: detached HEAD — check out a branch first".to_string(),
            );
        }
        Head::Unborn(branch) => {
            return DialogOutcome::Failed(format!(
                "cannot merge: branch {branch} has no commits yet"
            ));
        }
    };
    let Some(choice) = run_pick_with_bin(
        bin,
        session,
        &merge_strategy_request(&current, &branch_name),
    ) else {
        return DialogOutcome::Cancelled;
    };
    let strategy = match choice.as_str() {
        "ff" => MergeStrategy::FastForwardIfPossible,
        "no-ff" => MergeStrategy::NoFastForward,
        "ff-only" => MergeStrategy::FastForwardOnly,
        _ => return DialogOutcome::Cancelled,
    };
    DialogOutcome::Merge {
        repo,
        branch: branch_name,
        strategy,
    }
}

fn rebase_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    onto: String,
) -> DialogOutcome {
    let plan = match branch::rebase_plan(&repo, &onto) {
        Ok(plan) => plan,
        Err(error) => return DialogOutcome::Failed(format_plain_error(error)),
    };
    let rewrites_pushed = plan.rewrites_pushed;
    let request = if rewrites_pushed {
        rebase_pushed_confirmation(&plan)
    } else {
        rebase_confirmation(&plan)
    };
    if !run_confirm_with_bin(bin, session, &request) {
        return DialogOutcome::Cancelled;
    }
    DialogOutcome::Rebase {
        repo,
        onto,
        confirm_pushed_rewrite: rewrites_pushed,
    }
}

/// Turn a sidebar-routed branch action into its pane dialog job.
pub fn dialog_job_for_branch_action(
    repo: RepositoryContext,
    action: super::branch_action::BranchAction,
) -> DialogJob {
    match action {
        super::branch_action::BranchAction::Create { source } => {
            DialogJob::CreateBranch { repo, source }
        }
        super::branch_action::BranchAction::Rename { branch } => {
            DialogJob::RenameBranch { repo, branch }
        }
        super::branch_action::BranchAction::Delete { branch } => {
            DialogJob::DeleteBranch { repo, branch }
        }
        super::branch_action::BranchAction::SetUpstream { branch } => {
            DialogJob::SetUpstream { repo, branch }
        }
        super::branch_action::BranchAction::Merge { branch } => {
            DialogJob::MergeBranch { repo, branch }
        }
        super::branch_action::BranchAction::Rebase { onto } => {
            DialogJob::RebaseBranch { repo, onto }
        }
    }
}

fn stash_detail_for_expected(
    repo: &RepositoryContext,
    expected: &StashRef,
) -> Result<StashDetail, String> {
    let detail = stash::stash_detail(repo, expected.index).map_err(format_plain_error)?;
    if detail.sha != expected.sha {
        return Err("stash list changed — refresh and try again".to_string());
    }
    Ok(detail)
}

fn stash_create_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "stash") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let current = match status(&repo) {
        Ok(current) => current,
        Err(error) => return DialogOutcome::Failed(format_plain_error(error)),
    };
    if current.staged.is_empty() && current.unstaged.is_empty() && current.untracked.is_empty() {
        return DialogOutcome::Failed("nothing to stash".to_string());
    }
    let supported = stash::stash_staged_supported(&repo.root);
    let Some(choice) = run_pick_with_bin(bin, session, &stash_create_request(supported)) else {
        return DialogOutcome::Cancelled;
    };
    let kind = match choice.as_str() {
        "tracked" => StashCreateKind::Tracked,
        "untracked" => StashCreateKind::IncludeUntracked,
        "staged" if supported => StashCreateKind::StagedOnly,
        _ => return DialogOutcome::Cancelled,
    };
    let Some(message) = run_optional_input_with_bin(bin, session, &stash_message_request()) else {
        return DialogOutcome::Cancelled;
    };
    DialogOutcome::CreateStash {
        repo,
        kind,
        message,
    }
}

fn stash_apply_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    expected: StashRef,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "apply stash") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let detail = match stash_detail_for_expected(&repo, &expected) {
        Ok(detail) => detail,
        Err(error) => return DialogOutcome::Failed(error),
    };
    let Some(choice) = run_pick_with_bin(bin, session, &stash_apply_request(&detail)) else {
        return DialogOutcome::Cancelled;
    };
    let restore_index = match choice.as_str() {
        "apply" => false,
        "index" => true,
        _ => return DialogOutcome::Cancelled,
    };
    DialogOutcome::ApplyStash {
        repo,
        expected: detail.reference(),
        restore_index,
    }
}

fn stash_pop_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    expected: StashRef,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "pop stash") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let detail = match stash_detail_for_expected(&repo, &expected) {
        Ok(detail) => detail,
        Err(error) => return DialogOutcome::Failed(error),
    };
    if !run_confirm_with_bin(bin, session, &stash_pop_confirmation(&detail)) {
        return DialogOutcome::Cancelled;
    }
    DialogOutcome::PopStash {
        repo,
        expected: detail.reference(),
    }
}

fn stash_drop_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    expected: StashRef,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "drop stash") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let detail = match stash_detail_for_expected(&repo, &expected) {
        Ok(detail) => detail,
        Err(error) => return DialogOutcome::Failed(error),
    };
    if !run_confirm_with_bin(bin, session, &stash_drop_confirmation(&detail)) {
        return DialogOutcome::Cancelled;
    }
    DialogOutcome::DropStash {
        repo,
        expected: detail.reference(),
    }
}

fn stash_branch_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    expected: StashRef,
) -> DialogOutcome {
    if let Err(error) = in_progress::refuse_in_progress(&repo, "branch from stash") {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    let detail = match stash_detail_for_expected(&repo, &expected) {
        Ok(detail) => detail,
        Err(error) => return DialogOutcome::Failed(error),
    };
    let Some(raw) = run_input_with_bin(bin, session, &stash_branch_input_request(&expected)) else {
        return DialogOutcome::Cancelled;
    };
    let name = raw.trim().to_string();
    if name.is_empty() {
        return DialogOutcome::Cancelled;
    }
    if let Err(error) = branch::validate_new_branch_name(&repo, &name) {
        return DialogOutcome::Failed(format_plain_error(error));
    }
    if !run_confirm_with_bin(bin, session, &stash_branch_confirmation(&name, &expected)) {
        return DialogOutcome::Cancelled;
    }
    DialogOutcome::BranchFromStash {
        repo,
        name,
        expected: detail.reference(),
    }
}

/// Turn a sidebar-routed stash action into its pane dialog job.
pub fn dialog_job_for_stash_action(
    repo: RepositoryContext,
    index: usize,
    sha: Oid,
    action: StashAction,
) -> DialogJob {
    let expected = StashRef { index, sha };
    match action {
        StashAction::Apply => DialogJob::StashApply { repo, expected },
        StashAction::Pop => DialogJob::StashPop { repo, expected },
        StashAction::Drop => DialogJob::StashDrop { repo, expected },
        StashAction::Branch => DialogJob::StashBranch { repo, expected },
    }
}

/// Native row menu request for a Reflog entry.
pub fn reflog_menu_request(entry: &ReflogEntry) -> PickRequest {
    let mut options = Vec::new();
    if entry.exists {
        options.push(("open".to_string(), "Open commit".to_string()));
        options.push(("branch".to_string(), "Create branch here…".to_string()));
        options.push(("checkout".to_string(), "Checkout (detached)".to_string()));
        options.push((
            "reset".to_string(),
            super::reset_action::RESET_LABEL.to_string(),
        ));
    }
    options.push(("copy".to_string(), "Copy SHA".to_string()));
    options.push(("cancel".to_string(), "Cancel".to_string()));
    let detail = if entry.exists {
        if entry.subject.is_empty() {
            clean_text(&entry.message)
        } else {
            format!(
                "{} · {}",
                clean_text(&entry.subject),
                clean_text(&entry.message)
            )
        }
    } else {
        "object missing — only Copy SHA is available".to_string()
    };
    PickRequest {
        title: format!("Reflog {}", clean_text(&entry.selector)),
        detail: Some(detail),
        options,
    }
}

fn reflog_menu_action(choice: &str) -> Option<super::render::ReflogAction> {
    match choice {
        "open" => Some(super::render::ReflogAction::OpenCommit),
        "branch" => Some(super::render::ReflogAction::CreateBranch),
        "checkout" => Some(super::render::ReflogAction::Checkout),
        "reset" => Some(super::render::ReflogAction::Reset),
        "copy" => Some(super::render::ReflogAction::CopySha),
        _ => None,
    }
}

/// Execute one dialog flow with an explicit rex binary (test seam).
pub fn run_dialog_job_with_bin(bin: &str, session: &str, job: DialogJob) -> DialogOutcome {
    match job {
        DialogJob::Discard { repo, paths } => {
            let request = discard_confirmation(&paths);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::Discard { repo, paths }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::DiscardPatch {
            repo,
            path,
            selection,
            expected_hash,
            request,
        } => {
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::DiscardPatch {
                    repo,
                    path,
                    selection,
                    expected_hash,
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::DiscardMode {
            repo,
            path,
            expected_hash,
            request,
        } => {
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::DiscardMode {
                    repo,
                    path,
                    expected_hash,
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::FindCommit => {
            match run_input_with_bin(bin, session, &find_commit_input_request()) {
                Some(query) => DialogOutcome::FindCommit { query },
                None => DialogOutcome::Cancelled,
            }
        }
        DialogJob::CompareBranches { repo } => {
            let mut options: Vec<(String, String)> = refs(&repo)
                .unwrap_or_default()
                .into_iter()
                .filter(|git_ref| {
                    git_ref.kind == rex_explorer_core::git::refs::RefKind::LocalBranch
                })
                .map(|git_ref| (git_ref.name.clone(), git_ref.name))
                .collect();
            if options.is_empty() {
                return DialogOutcome::Cancelled;
            }
            options.sort_by(|left, right| left.1.cmp(&right.1));
            let request = PickRequest {
                title: "Compare branch".to_string(),
                detail: Some("Choose a branch to compare with HEAD".to_string()),
                options,
            };
            match run_pick_with_bin(bin, session, &request) {
                Some(branch) => DialogOutcome::CompareBranches { branch },
                None => DialogOutcome::Cancelled,
            }
        }
        DialogJob::NewWorktree { repo } => {
            let Some(branch) = run_input_with_bin(bin, session, &new_worktree_branch_request())
            else {
                return DialogOutcome::Cancelled;
            };
            let branch = branch.trim().to_string();
            if branch.is_empty() {
                return DialogOutcome::Cancelled;
            }
            let default_path = default_worktree_path(&main_worktree_root(&repo), &branch);
            let Some(path_text) =
                run_input_with_bin(bin, session, &new_worktree_path_request(&default_path))
            else {
                return DialogOutcome::Cancelled;
            };
            let path_text = path_text.trim().to_string();
            if path_text.is_empty() {
                return DialogOutcome::Cancelled;
            }
            let path = expand_home_path(&path_text);
            let request = new_worktree_confirmation(&path.display().to_string(), &branch);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::AddWorktree {
                    repo,
                    path,
                    mode: NewWorktree::NewBranch(branch),
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::RemoveWorktree {
            repo,
            path,
            name,
            branch,
        } => {
            if let Err(reason) =
                remove_worktree_refusal_with_bin(bin, session, &repo.root, &path, &name)
            {
                return DialogOutcome::Failed(reason);
            }
            let ignored = match ignored_entries(&path) {
                Ok(ignored) => ignored,
                Err(error) => {
                    return DialogOutcome::Failed(format!(
                        "cannot inspect worktree ignored files: {error}"
                    ));
                }
            };
            let request = remove_worktree_confirmation(&name, &path, branch.as_deref(), &ignored);
            if !run_confirm_with_bin(bin, session, &request) {
                return DialogOutcome::Cancelled;
            }
            if let Err(reason) =
                remove_worktree_refusal_with_bin(bin, session, &repo.root, &path, &name)
            {
                return DialogOutcome::Failed(reason);
            }
            let expected_ignored = if ignored.is_unverifiable() {
                ignored.digest.allowing_unverifiable()
            } else {
                ignored.digest
            };
            DialogOutcome::RemoveWorktree {
                repo,
                path,
                expected_ignored,
            }
        }
        DialogJob::PruneWorktrees { repo, prunable } => {
            let request = prune_confirmation(prunable);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::PruneWorktrees { repo }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::Amend { repo } => amend_dialog_with_bin(bin, session, repo),
        DialogJob::Reset { repo, oid, subject } => {
            super::reset_action::run_dialog_with_bin(bin, session, repo, &oid, &subject)
        }
        DialogJob::CommitMenu { repo, oid, subject } => {
            super::reset_action::run_commit_menu_with_bin(bin, session, repo, &oid, &subject)
        }
        DialogJob::Commit { repo } => {
            let staged = match status(&repo) {
                Ok(status) => status.staged.len(),
                Err(error) => return DialogOutcome::Failed(error.to_string()),
            };
            if staged == 0 {
                return DialogOutcome::Failed("nothing staged".to_string());
            }
            let amend = match write::amend_info(&repo) {
                Ok(Some(info))
                    if !info.merge
                        && info.published_reason().is_none()
                        && in_progress::detect(&repo).is_none() =>
                {
                    Some(info)
                }
                Ok(_) => None,
                Err(error) => return DialogOutcome::Failed(format_amend_error(error)),
            };
            if let Some(info) = amend {
                let Some(choice) = run_pick_with_bin(bin, session, &commit_choice_request(&info))
                else {
                    return DialogOutcome::Cancelled;
                };
                match choice.as_str() {
                    "amend" => {
                        let Some(message) =
                            run_input_with_bin(bin, session, &amend_input_request(&info))
                        else {
                            return DialogOutcome::Cancelled;
                        };
                        return if run_confirm_with_bin(bin, session, &amend_confirmation(&info)) {
                            DialogOutcome::Amend {
                                repo,
                                message,
                                expected: info.expectation(),
                            }
                        } else {
                            DialogOutcome::Cancelled
                        };
                    }
                    "new" => {}
                    _ => return DialogOutcome::Cancelled,
                }
            }
            let Some(message) = run_input_with_bin(bin, session, &commit_input_request()) else {
                return DialogOutcome::Cancelled;
            };
            let subject = message.lines().next().unwrap_or("").trim().to_string();
            let request = commit_confirmation(staged, &subject);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::Commit { repo, message }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::Revert {
            repo,
            oid,
            subject,
            parents,
        } => {
            let Some(mainline) =
                pick_mainline(bin, session, "revert", &repo, &oid, &subject, &parents)
            else {
                return DialogOutcome::Cancelled;
            };
            let request = revert_confirmation(&oid, &subject);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::Revert {
                    repo,
                    oid,
                    mainline,
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::CherryPick {
            repo,
            oid,
            subject,
            parents,
        } => {
            let Some(mainline) =
                pick_mainline(bin, session, "cherry-pick", &repo, &oid, &subject, &parents)
            else {
                return DialogOutcome::Cancelled;
            };
            let request = cherry_pick_confirmation(&oid, &subject);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::CherryPick {
                    repo,
                    oid,
                    mainline,
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::CheckoutBranch { repo, branch } => {
            let (oid, subject) = match resolve_branch_commit(&repo, &branch) {
                Ok(resolved) => resolved,
                Err(error) => return DialogOutcome::Failed(error),
            };
            let request = checkout_branch_confirmation(&branch, &oid, &subject);
            if !run_confirm_with_bin(bin, session, &request) {
                return DialogOutcome::Cancelled;
            }
            match resolve_branch_commit(&repo, &branch) {
                Ok((after, _)) if after == oid => DialogOutcome::CheckoutBranch { repo, branch },
                Ok(_) => DialogOutcome::Failed("branch moved, confirm again".to_string()),
                Err(error) => DialogOutcome::Failed(error),
            }
        }
        DialogJob::CheckoutDetached { repo, oid, subject } => {
            let request = checkout_detached_confirmation(&oid, &subject);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::CheckoutDetached { repo, oid }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::ContinueOperation { repo, kind } => {
            let request = continue_confirmation(kind);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::ContinueOperation { repo, kind }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::AbortOperation { repo, kind } => {
            let request = abort_confirmation(kind);
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::AbortOperation { repo, kind }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::Conflict {
            repo,
            path,
            action,
            expected,
            request,
        } => {
            if run_confirm_with_bin(bin, session, &request) {
                DialogOutcome::Conflict {
                    repo,
                    path,
                    action,
                    expected,
                }
            } else {
                DialogOutcome::Cancelled
            }
        }
        DialogJob::IgnoreMenu { repo, path } => {
            ignore_menu_dialog_with_bin(bin, session, repo, path)
        }
        DialogJob::ConflictMenu {
            repo,
            path,
            kind,
            labels,
            expected,
        } => {
            let request = conflict_action::menu_request(&path, kind, &labels);
            let Some(id) = run_pick_with_bin(bin, session, &request) else {
                return DialogOutcome::Cancelled;
            };
            if id == conflict_action::EDITOR_PICK_ID {
                return DialogOutcome::OpenEditor { path };
            }
            let Some(action) = conflict_action::action_from_pick(&id, kind, &labels) else {
                return DialogOutcome::Cancelled;
            };
            let file_path = repo.root.join(path.as_path());
            let marker_scan = conflict::scan_conflict_markers(&file_path);
            let file_missing = !file_path.exists();
            if let Some(confirm) =
                conflict_action::confirm_request(&path, &action, marker_scan, file_missing, &labels)
                && !run_confirm_with_bin(bin, session, &confirm)
            {
                return DialogOutcome::Cancelled;
            }
            DialogOutcome::Conflict {
                repo,
                path,
                action,
                expected,
            }
        }
        DialogJob::Fetch { repo } => fetch_dialog_with_bin(bin, session, repo),
        DialogJob::PullDiverged {
            repo,
            ahead,
            behind,
        } => {
            let preferred = sync::preferred_pull_strategy(&repo);
            let (first, second) = if preferred == PullStrategy::Rebase {
                (("rebase", "Pull with rebase"), ("merge", "Pull with merge"))
            } else {
                (("merge", "Pull with merge"), ("rebase", "Pull with rebase"))
            };
            let request = PickRequest {
                title: "Pull diverged branch".to_string(),
                detail: Some(format!(
                    "Branch has diverged: {ahead} ahead, {behind} behind"
                )),
                options: vec![
                    (first.0.to_string(), first.1.to_string()),
                    (second.0.to_string(), second.1.to_string()),
                ],
            };
            match run_pick_with_bin(bin, session, &request).as_deref() {
                Some("rebase") => DialogOutcome::Pull {
                    repo,
                    strategy: PullStrategy::Rebase,
                },
                Some("merge") => DialogOutcome::Pull {
                    repo,
                    strategy: PullStrategy::Merge,
                },
                _ => DialogOutcome::Cancelled,
            }
        }
        DialogJob::Push { repo } => push_dialog_with_bin(bin, session, repo),
        DialogJob::CreateBranch { repo, source } => {
            create_branch_dialog_with_bin(bin, session, repo, source)
        }
        DialogJob::RenameBranch { repo, branch } => {
            rename_branch_dialog_with_bin(bin, session, repo, branch)
        }
        DialogJob::DeleteBranch { repo, branch } => {
            delete_branch_dialog_with_bin(bin, session, repo, branch)
        }
        DialogJob::SetUpstream { repo, branch } => {
            set_upstream_dialog_with_bin(bin, session, repo, branch)
        }
        DialogJob::MergeBranch { repo, branch } => {
            merge_branch_dialog_with_bin(bin, session, repo, branch)
        }
        DialogJob::RebaseBranch { repo, onto } => {
            rebase_branch_dialog_with_bin(bin, session, repo, onto)
        }
        DialogJob::StashCreate { repo } => stash_create_dialog_with_bin(bin, session, repo),
        DialogJob::StashApply { repo, expected } => {
            stash_apply_dialog_with_bin(bin, session, repo, expected)
        }
        DialogJob::StashPop { repo, expected } => {
            stash_pop_dialog_with_bin(bin, session, repo, expected)
        }
        DialogJob::StashDrop { repo, expected } => {
            stash_drop_dialog_with_bin(bin, session, repo, expected)
        }
        DialogJob::StashBranch { repo, expected } => {
            stash_branch_dialog_with_bin(bin, session, repo, expected)
        }
        DialogJob::ReflogMenu { entry } => {
            let action = run_pick_with_bin(bin, session, &reflog_menu_request(&entry))
                .and_then(|choice| reflog_menu_action(&choice));
            DialogOutcome::ReflogMenu { entry, action }
        }
        DialogJob::CreateTag { repo, oid, subject } => {
            tag_action::run_create_tag_dialog_with_bin(bin, session, repo, &oid, &subject)
        }
        DialogJob::TagMenu { repo, name } => {
            tag_action::run_tag_menu_dialog_with_bin(bin, session, repo, &name)
        }
        DialogJob::TagAction {
            repo,
            name,
            target,
            action,
        } => tag_action::run_tag_action_with_bin(bin, session, repo, &name, &target, action),
        DialogJob::ReflogRefPicker { repo, current_ref } => {
            let mut options = vec![("HEAD".to_string(), "HEAD".to_string())];
            let branches = refs(&repo).unwrap_or_default();
            for git_ref in branches.into_iter().filter(|git_ref| {
                git_ref.kind == rex_explorer_core::git::refs::RefKind::LocalBranch
            }) {
                options.push((format!("refs/heads/{}", git_ref.name), git_ref.name.clone()));
            }
            let request = PickRequest {
                title: "Reflog ref".to_string(),
                detail: Some(format!("Current: {}", clean_text(&current_ref))),
                options,
            };
            match run_pick_with_bin(bin, session, &request) {
                Some(choice) if choice == "HEAD" || choice.starts_with("refs/heads/") => {
                    DialogOutcome::ReflogRef { ref_name: choice }
                }
                _ => DialogOutcome::Cancelled,
            }
        }
        DialogJob::GraphFilterPicker {
            current,
            suggested_path,
        } => graph_filter_picker_dialog_with_bin(bin, session, current, suggested_path),
    }
}

/// Menu for an untracked Changes row: choose where to write the rule, then
/// which literal form (`this file` or `all *.ext`). The pane writes it through
/// the GitWriter under the repository lock.
fn ignore_menu_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    path: RepoPath,
) -> DialogOutcome {
    let display = clean_text(&path.display_lossy());
    let target_request = PickRequest {
        title: "Add to ignore".to_string(),
        detail: Some(display.clone()),
        options: vec![
            ("gitignore".to_string(), "Add to .gitignore…".to_string()),
            ("exclude".to_string(), "Add to local exclude…".to_string()),
            ("cancel".to_string(), "Cancel".to_string()),
        ],
    };
    let target = match run_pick_with_bin(bin, session, &target_request).as_deref() {
        Some("gitignore") => IgnoreTarget::RepoGitignore,
        Some("exclude") => IgnoreTarget::InfoExclude,
        _ => return DialogOutcome::Cancelled,
    };
    let mut options = vec![("file".to_string(), "This file".to_string())];
    if let Some(pattern) = ignore::ignore_pattern(&path, IgnoreKind::Extension) {
        options.push(("extension".to_string(), format!("All `{pattern}`")));
    }
    options.push(("cancel".to_string(), "Cancel".to_string()));
    let title = match target {
        IgnoreTarget::RepoGitignore => "Add to .gitignore",
        IgnoreTarget::InfoExclude => "Add to local exclude",
    };
    let kind_request = PickRequest {
        title: title.to_string(),
        detail: Some(display),
        options,
    };
    let kind = match run_pick_with_bin(bin, session, &kind_request).as_deref() {
        Some("file") => IgnoreKind::File,
        Some("extension") if ignore::ignore_pattern(&path, IgnoreKind::Extension).is_some() => {
            IgnoreKind::Extension
        }
        _ => return DialogOutcome::Cancelled,
    };
    DialogOutcome::AddIgnore {
        repo,
        path,
        kind,
        target,
    }
}

fn graph_filter_picker_dialog_with_bin(
    bin: &str,
    session: &str,
    current: GraphFilter,
    suggested_path: Option<RepoPath>,
) -> DialogOutcome {
    let request = PickRequest {
        title: "Filter commit graph".to_string(),
        detail: Some(if current.is_active() {
            format!("Active: {}", clean_text(&current.summary()))
        } else {
            "No active filters".to_string()
        }),
        options: vec![
            ("author".to_string(), "Author…".to_string()),
            ("path".to_string(), "Path…".to_string()),
            ("since".to_string(), "Since…".to_string()),
            ("until".to_string(), "Until…".to_string()),
            ("pickaxe".to_string(), "Contains text (-S)…".to_string()),
            ("clear".to_string(), "Clear all".to_string()),
        ],
    };
    let Some(choice) = run_pick_with_bin(bin, session, &request) else {
        return DialogOutcome::Cancelled;
    };
    if choice == "clear" {
        return DialogOutcome::GraphFilter {
            filter: GraphFilter::default(),
        };
    }
    let (title, placeholder, value) = match choice.as_str() {
        "author" => (
            "Filter by author",
            "Exact author name or email",
            current.author.clone(),
        ),
        "path" => (
            "Filter by path",
            "Repo-relative file or directory",
            suggested_path
                .or_else(|| current.paths.first().cloned())
                .map(|path| path.display_lossy()),
        ),
        "since" => (
            "Show commits since",
            "YYYY-MM-DD or N days ago",
            current.since.clone(),
        ),
        "until" => (
            "Show commits until",
            "YYYY-MM-DD or N days ago",
            current.until.clone(),
        ),
        "pickaxe" => (
            "Contains text (-S)",
            "Literal text added or removed",
            current.pickaxe.clone(),
        ),
        _ => return DialogOutcome::Cancelled,
    };
    let request = InputRequest {
        title: title.to_string(),
        placeholder: Some(placeholder.to_string()),
        value,
    };
    let Some(text) = run_input_with_bin(bin, session, &request) else {
        return DialogOutcome::Cancelled;
    };
    let mut filter = current;
    match choice.as_str() {
        "author" => filter.author = Some(text),
        "path" => match RepoPath::new(&text) {
            Ok(path) => filter.paths = vec![path],
            Err(error) => return DialogOutcome::Failed(format!("invalid path: {error}")),
        },
        "since" | "until" => {
            let text = text.trim().to_string();
            if let Err(error) = validate_filter_date(&text) {
                return DialogOutcome::Failed(error.to_string());
            }
            if choice == "since" {
                filter.since = Some(text);
            } else {
                filter.until = Some(text);
            }
        }
        "pickaxe" => filter.pickaxe = Some(text),
        _ => return DialogOutcome::Cancelled,
    }
    DialogOutcome::GraphFilter { filter }
}

/// Resolve the remote for a fetch, asking only when the branch has no
/// configured remote and several remotes exist.
fn fetch_dialog_with_bin(bin: &str, session: &str, repo: RepositoryContext) -> DialogOutcome {
    let remotes = match sync::remotes(&repo) {
        Ok(remotes) => remotes,
        Err(error) => return DialogOutcome::Failed(error.to_string()),
    };
    if remotes.is_empty() {
        return DialogOutcome::Failed("no remotes configured".to_string());
    }
    match sync::branch_remote(&repo) {
        Ok(Some(remote)) => {
            return DialogOutcome::Fetch {
                repo,
                remote: Some(remote),
            };
        }
        Ok(None) => {}
        Err(error) => return DialogOutcome::Failed(error.to_string()),
    }
    let mut options: Vec<(String, String)> = remotes
        .iter()
        .map(|remote| (remote.clone(), remote.clone()))
        .collect();
    options.push(("__all__".to_string(), "Fetch all remotes".to_string()));
    let request = PickRequest {
        title: "Fetch from which remote?".to_string(),
        detail: None,
        options,
    };
    match run_pick_with_bin(bin, session, &request) {
        Some(choice) if choice == "__all__" => DialogOutcome::Fetch { repo, remote: None },
        Some(choice) if remotes.contains(&choice) => DialogOutcome::Fetch {
            repo,
            remote: Some(choice),
        },
        _ => DialogOutcome::Cancelled,
    }
}

/// Offer the push destination flow. When the resolved destination differs
/// from the local branch name, always pick between a same-named new branch
/// and the differently named upstream. Otherwise pick the remote when needed
/// and confirm "Push and set upstream".
fn push_dialog_with_bin(bin: &str, session: &str, repo: RepositoryContext) -> DialogOutcome {
    let remotes = match sync::remotes(&repo) {
        Ok(remotes) => remotes,
        Err(error) => return DialogOutcome::Failed(error.to_string()),
    };
    if remotes.is_empty() {
        return DialogOutcome::Failed("no remotes configured".to_string());
    }
    let branch = match &repo.head {
        Head::Branch(branch) => branch.clone(),
        Head::Detached(_) => {
            return DialogOutcome::Failed(
                "cannot push: detached HEAD — check out a branch first".to_string(),
            );
        }
        Head::Unborn(branch) => {
            return DialogOutcome::Failed(format!(
                "cannot push: branch {branch} has no commits yet"
            ));
        }
    };
    let default_remote = match sync::default_push_remote(&repo, &branch) {
        Ok(remote) => remote,
        Err(error) => return DialogOutcome::Failed(error.to_string()),
    };
    let remote = if let Some(remote) = default_remote {
        remote
    } else if remotes.len() == 1 {
        remotes[0].clone()
    } else {
        let options: Vec<(String, String)> = remotes
            .iter()
            .map(|remote| (remote.clone(), remote.clone()))
            .collect();
        let request = PickRequest {
            title: "Choose remote to push to".to_string(),
            detail: Some(format!("Push branch {branch}")),
            options,
        };
        match run_pick_with_bin(bin, session, &request) {
            Some(choice) if remotes.contains(&choice) => choice,
            _ => return DialogOutcome::Cancelled,
        }
    };
    let destination = match sync::push_destination(&repo, &branch, &remote) {
        Ok(destination) => destination,
        Err(error) => return DialogOutcome::Failed(error.to_string()),
    };
    if destination != branch {
        let new_label = format!("Push {branch} to a new branch {remote}/{branch}");
        let upstream_label = format!("Push {branch} into {remote}/{destination}");
        let options = if sync::push_prefers_upstream(&repo) {
            vec![
                ("upstream".to_string(), upstream_label),
                ("new".to_string(), new_label),
            ]
        } else {
            vec![
                ("new".to_string(), new_label),
                ("upstream".to_string(), upstream_label),
            ]
        };
        let request = PickRequest {
            title: format!("Push {branch} to a different branch?"),
            detail: Some(format!(
                "Branch {branch} tracks {remote}/{destination}, which has a different name."
            )),
            options,
        };
        return match run_pick_with_bin(bin, session, &request).as_deref() {
            Some("new") => DialogOutcome::Push {
                repo,
                remote: Some(remote),
                destination: Some(branch),
                set_upstream: true,
            },
            Some("upstream") => DialogOutcome::Push {
                repo,
                remote: Some(remote),
                destination: Some(destination),
                set_upstream: false,
            },
            _ => DialogOutcome::Cancelled,
        };
    }
    let detail = format!("Push {branch} to {remote} and set it as upstream.");
    let request = ConfirmRequest {
        title: "Push and set upstream?".to_string(),
        detail: Some(detail),
        confirm: "Push and set upstream".to_string(),
        danger: false,
    };
    if run_confirm_with_bin(bin, session, &request) {
        DialogOutcome::Push {
            repo,
            remote: Some(remote),
            destination: None,
            set_upstream: true,
        }
    } else {
        DialogOutcome::Cancelled
    }
}

/// A merge commit needs an explicit mainline parent. Returns
/// `Some(None)` for a single-parent commit, `Some(Some(n))` for a chosen
/// parent, and `None` when the picker was cancelled or returned an invalid
/// choice (callers treat that as Cancelled).
fn pick_mainline(
    bin: &str,
    session: &str,
    operation: &str,
    repo: &RepositoryContext,
    oid: &Oid,
    subject: &str,
    parents: &[Oid],
) -> Option<Option<u32>> {
    if parents.len() <= 1 {
        return Some(None);
    }
    let short = short_oid(oid);
    let options: Vec<(String, String)> = parents
        .iter()
        .enumerate()
        .map(|(index, parent)| {
            let parent_short = short_oid(parent);
            let parent_subject = commit_subject(repo, parent).unwrap_or_default();
            let title = if parent_subject.is_empty() {
                format!("parent {} · {parent_short}", index + 1)
            } else {
                format!(
                    "parent {} · {parent_short} {}",
                    index + 1,
                    clean_text(&parent_subject)
                )
            };
            ((index + 1).to_string(), title)
        })
        .collect();
    let request = PickRequest {
        title: format!("Choose mainline parent to {operation} {short}?"),
        detail: Some(format!("{short} {}", clean_text(subject))),
        options,
    };
    let choice = run_pick_with_bin(bin, session, &request)?;
    let number = choice.trim().parse::<u32>().ok()?;
    if number >= 1 && (number as usize) <= parents.len() {
        Some(Some(number))
    } else {
        None
    }
}

/// Execute one dialog flow using the resolved `rex` binary.
pub fn run_dialog_job(session: &str, job: DialogJob) -> DialogOutcome {
    run_dialog_job_with_bin(&resolve_rex_bin(), session, job)
}

/// Submit a write job after checking that no write/dialog is active.
pub fn submit_write(
    state: &mut GitWorkspaceState,
    writer: &GitWriter,
    mut job: WriteJob,
    now: Instant,
) -> Result<(), String> {
    begin_write(state, now)?;
    if let Some(notice) = job.progress_notice() {
        let token = CancelToken::new();
        job.set_cancel(token.clone());
        state.op.running_notice = Some(notice);
        state.op.cancel = Some(token);
    }
    if !writer.submit(job) {
        let message = "the git writer is not running".to_string();
        state.op.running = false;
        state.op.running_notice = None;
        state.op.cancel = None;
        state.op.set_notice(false, message.clone(), now);
        return Err(message);
    }
    Ok(())
}

/// Start a dialog flow on a background thread, refusing while busy.
pub fn start_dialog(
    state: &mut GitWorkspaceState,
    dialog_tx: &mpsc::Sender<DialogOutcome>,
    session: &str,
    job: DialogJob,
    now: Instant,
) -> Result<(), String> {
    if let Some(reason) = refuse_if_busy(state, now) {
        return Err(reason);
    }
    state.op.dialog_open = true;
    state.op.last_result = None;
    state.op.result_at = None;
    let tx = dialog_tx.clone();
    let session = session.to_string();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_dialog_job(&session, job)
        }))
        .unwrap_or_else(|_| DialogOutcome::Failed("dialog failed".to_string()));
        let _ = tx.send(outcome);
    });
    Ok(())
}

/// Apply a finished dialog flow: clear the dialog state and either start the
/// confirmed write or show the failure notice. Cancelled changes nothing.
pub fn finish_dialog(
    state: &mut GitWorkspaceState,
    outcome: DialogOutcome,
    writer: &GitWriter,
    now: Instant,
) {
    finish_dialog_with_session(state, outcome, writer, "", now);
}

/// Same as [`finish_dialog`] with the Rex session used by editor actions.
pub fn finish_dialog_with_session(
    state: &mut GitWorkspaceState,
    outcome: DialogOutcome,
    writer: &GitWriter,
    session: &str,
    now: Instant,
) {
    state.op.dialog_open = false;
    match outcome {
        DialogOutcome::Discard { repo, paths } => {
            let _ = submit_write(state, writer, WriteJob::Discard { repo, paths }, now);
        }
        DialogOutcome::DiscardPatch {
            repo,
            path,
            selection,
            expected_hash,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Patch {
                    repo,
                    path,
                    op: PatchOp::Discard,
                    selection,
                    expected_hash,
                },
                now,
            );
        }
        DialogOutcome::DiscardMode {
            repo,
            path,
            expected_hash,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Mode {
                    repo,
                    path,
                    op: PatchOp::Discard,
                    expected_hash,
                },
                now,
            );
        }
        DialogOutcome::Commit { repo, message } => {
            let _ = submit_write(state, writer, WriteJob::Commit { repo, message }, now);
        }
        DialogOutcome::Amend {
            repo,
            message,
            expected,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Amend {
                    repo,
                    message,
                    expected,
                },
                now,
            );
        }
        DialogOutcome::Reset {
            repo,
            mode,
            target,
            fingerprint,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Reset {
                    repo,
                    mode,
                    target,
                    fingerprint,
                },
                now,
            );
        }
        DialogOutcome::Revert {
            repo,
            oid,
            mainline,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Revert {
                    repo,
                    oid,
                    mainline,
                },
                now,
            );
        }
        DialogOutcome::CherryPick {
            repo,
            oid,
            mainline,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::CherryPick {
                    repo,
                    oid,
                    mainline,
                },
                now,
            );
        }
        DialogOutcome::CheckoutBranch { repo, branch } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::CheckoutBranch { repo, branch },
                now,
            );
        }
        DialogOutcome::CheckoutDetached { repo, oid } => {
            let _ = submit_write(state, writer, WriteJob::CheckoutDetached { repo, oid }, now);
        }
        DialogOutcome::ContinueOperation { repo, kind } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::ContinueOperation { repo, kind },
                now,
            );
        }
        DialogOutcome::AbortOperation { repo, kind } => {
            let _ = submit_write(state, writer, WriteJob::AbortOperation { repo, kind }, now);
        }
        DialogOutcome::FindCommit { query } => {
            state.graph_search = Some(GraphSearch {
                query,
                pending: false,
                cursor: None,
                needs_resolve: true,
            });
        }
        DialogOutcome::CompareBranches { branch } => {
            state.branch_compare = super::state::BranchCompareState {
                base: Some(branch.clone()),
                target: Some("HEAD".to_string()),
                loading: true,
                ..Default::default()
            };
            state.push_view(ViewState::BranchCompare {
                base: branch,
                target: "HEAD".to_string(),
                tab: super::state::CompareTab::MergeBase,
                selected_file: None,
                selected_commit: None,
                scroll: 0,
            });
        }
        DialogOutcome::AddWorktree { repo, path, mode } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::AddWorktree { repo, path, mode },
                now,
            );
        }
        DialogOutcome::RemoveWorktree {
            repo: _,
            path,
            expected_ignored,
        } => {
            let ctx = match discover(&state.repo.root) {
                Ok(ctx) => ctx,
                Err(error) => {
                    state.op.set_notice(
                        false,
                        format!("cannot refresh repository before removing worktree: {error}"),
                        now,
                    );
                    return;
                }
            };
            if same_worktree_path(&ctx.root, &path) {
                state.op.set_notice(
                    false,
                    format!(
                        "refusing to remove the current worktree: {}",
                        path.display()
                    ),
                    now,
                );
                return;
            }
            let _ = submit_write(
                state,
                writer,
                WriteJob::RemoveWorktree {
                    repo: ctx,
                    path,
                    expected_ignored,
                },
                now,
            );
        }
        DialogOutcome::PruneWorktrees { repo } => {
            let _ = submit_write(state, writer, WriteJob::PruneWorktrees { repo }, now);
        }
        DialogOutcome::Fetch { repo, remote } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Fetch {
                    repo,
                    remote,
                    cancel: None,
                },
                now,
            );
        }
        DialogOutcome::Pull { repo, strategy } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Pull {
                    repo,
                    strategy,
                    cancel: None,
                },
                now,
            );
        }
        DialogOutcome::Push {
            repo,
            remote,
            destination,
            set_upstream,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Push {
                    repo,
                    remote,
                    destination,
                    set_upstream,
                    cancel: None,
                },
                now,
            );
        }
        DialogOutcome::CreateBranch {
            repo,
            name,
            source,
            checkout,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::CreateBranch {
                    repo,
                    name,
                    source,
                    checkout,
                },
                now,
            );
        }
        DialogOutcome::RenameBranch { repo, old, new } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::RenameBranch { repo, old, new },
                now,
            );
        }
        DialogOutcome::DeleteBranch {
            repo,
            branch,
            expected,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::DeleteBranch {
                    repo,
                    branch,
                    expected,
                },
                now,
            );
        }
        DialogOutcome::SetUpstream {
            repo,
            branch,
            upstream,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::SetUpstream {
                    repo,
                    branch,
                    upstream,
                },
                now,
            );
        }
        DialogOutcome::UnsetUpstream { repo, branch } => {
            let _ = submit_write(state, writer, WriteJob::UnsetUpstream { repo, branch }, now);
        }
        DialogOutcome::Merge {
            repo,
            branch,
            strategy,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Merge {
                    repo,
                    branch,
                    strategy,
                },
                now,
            );
        }
        DialogOutcome::Rebase {
            repo,
            onto,
            confirm_pushed_rewrite,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Rebase {
                    repo,
                    onto,
                    confirm_pushed_rewrite,
                },
                now,
            );
        }
        DialogOutcome::CreateStash {
            repo,
            kind,
            message,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::CreateStash {
                    repo,
                    kind,
                    message,
                },
                now,
            );
        }
        DialogOutcome::ApplyStash {
            repo,
            expected,
            restore_index,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::ApplyStash {
                    repo,
                    expected,
                    restore_index,
                },
                now,
            );
        }
        DialogOutcome::PopStash { repo, expected } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::PopStash {
                    repo,
                    expected,
                    restore_index: false,
                },
                now,
            );
        }
        DialogOutcome::DropStash { repo, expected } => {
            let _ = submit_write(state, writer, WriteJob::DropStash { repo, expected }, now);
        }
        DialogOutcome::BranchFromStash {
            repo,
            name,
            expected,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::BranchFromStash {
                    repo,
                    name,
                    expected,
                },
                now,
            );
        }
        DialogOutcome::Conflict {
            repo,
            path,
            action,
            expected,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::Conflict {
                    repo,
                    path,
                    action,
                    expected,
                },
                now,
            );
        }
        DialogOutcome::OpenEditor { path } => {
            conflict_action::open_in_editor(state, session, &path, now);
        }
        DialogOutcome::AddIgnore {
            repo,
            path,
            kind,
            target,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::AddIgnore {
                    repo,
                    path,
                    kind,
                    target,
                },
                now,
            );
        }
        DialogOutcome::CreateTag {
            repo,
            name,
            target,
            message,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::CreateTag {
                    repo,
                    name,
                    target,
                    message,
                },
                now,
            );
        }
        DialogOutcome::DeleteTag {
            repo,
            name,
            expected_oid,
        } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::DeleteTag {
                    repo,
                    name,
                    expected_oid,
                },
                now,
            );
        }
        DialogOutcome::PushTag { repo, name, remote } => {
            let _ = submit_write(
                state,
                writer,
                WriteJob::PushTag {
                    repo,
                    remote,
                    name,
                    cancel: None,
                },
                now,
            );
        }
        DialogOutcome::ReflogRef { ref_name } => {
            let same = matches!(
                &state.view,
                ViewState::Reflog { ref_name: current, .. } if current == &ref_name
            );
            if !same {
                state.reflog = super::state::ReflogState::default();
                if let ViewState::Reflog {
                    ref_name: current,
                    selected,
                    scroll,
                } = &mut state.view
                {
                    *current = ref_name;
                    *selected = None;
                    *scroll = 0;
                } else {
                    state.push_view(ViewState::Reflog {
                        ref_name,
                        selected: None,
                        scroll: 0,
                    });
                }
            }
        }
        DialogOutcome::GraphFilter { filter } => {
            if matches!(state.view, ViewState::Graph { .. }) {
                let _ = state.set_graph_filter(filter);
            }
        }
        DialogOutcome::ReflogMenu { .. } | DialogOutcome::CopyTagName { .. } => {
            // Consumed by the pane loop, which owns the clipboard worker.
        }
        DialogOutcome::Cancelled => {}
        DialogOutcome::Failed(error) => state.op.set_notice(false, error, now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_workspace::state::{ChangesFilter, ViewState};
    use crate::rex_do::rex_do_json_with_timeout;
    use crate::spawn::{retry_with_txtbsy, write_script};
    use rex_explorer_core::git::repo::discover;
    use rex_explorer_core::git::worktree::IgnoredExample;
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn test_repo() -> (tempfile::TempDir, RepositoryContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git_ok(&root, &["add", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "init"]);
        let ctx = discover(&root).unwrap();
        (tmp, ctx)
    }

    fn test_state(ctx: RepositoryContext) -> GitWorkspaceState {
        GitWorkspaceState::with_view(
            ctx,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        )
    }

    fn merge_conflict(dir: &Path, branch: &str) {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
                "merge",
                "--no-edit",
                branch,
            ])
            .output()
            .expect("git merge spawns");
        assert!(!out.status.success(), "expected a merge conflict");
    }

    #[test]
    fn changes_reads_probe_submodules_only_for_gitlink_conflicts() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !git_available() {
            return;
        }

        // A normal file conflict next to a clean, initialized submodule: the
        // submodule probe must not run.
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        git_ok(&sub, &["init", "-q", "-b", "main"]);
        commit_file(&sub, "s.txt", "s\n", "sub");
        let root = tmp.path().join("super");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        commit_file(&root, "a.txt", "a\n", "init");
        git_ok(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub.to_str().unwrap(),
                "libs/foo",
            ],
        );
        git_ok(&root, &["commit", "-q", "-m", "add submodule"]);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        commit_file(&root, "a.txt", "feature\n", "feature");
        git_ok(&root, &["checkout", "-q", "main"]);
        commit_file(&root, "a.txt", "main\n", "main");
        merge_conflict(&root, "feature");
        let ctx = discover(&root).unwrap();
        let ReadResult::Changes { result, .. } = run_read_job(ReadJob::Changes {
            generation: 1,
            repo: ctx,
        }) else {
            panic!("expected a Changes result");
        };
        let data = result.unwrap();
        assert_eq!(data.conflicts.len(), 1, "{:?}", data.conflicts);
        assert!(!data.conflicts[0].submodule);
        assert!(
            data.submodules.is_empty(),
            "normal conflict must not probe submodules: {:?}",
            data.submodules
        );

        // A real gitlink conflict does trigger the submodule probe.
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        git_ok(&sub, &["init", "-q", "-b", "main"]);
        commit_file(&sub, "a.txt", "one\n", "one");
        let first = git_stdout(&sub, &["rev-parse", "HEAD"]).trim().to_string();
        commit_file(&sub, "a.txt", "two\n", "two");
        let second = git_stdout(&sub, &["rev-parse", "HEAD"]).trim().to_string();
        commit_file(&sub, "a.txt", "three\n", "three");
        let root = tmp.path().join("super");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        commit_file(&root, "root.txt", "root\n", "init");
        git_ok(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub.to_str().unwrap(),
                "libs/foo",
            ],
        );
        git_ok(&root, &["commit", "-q", "-m", "add submodule"]);
        git_ok(&root, &["branch", "feature"]);
        let foo = root.join("libs/foo");
        git_ok(&foo, &["checkout", "-q", &second]);
        git_ok(&root, &["add", "libs/foo"]);
        git_ok(&root, &["commit", "-q", "-m", "main bump"]);
        git_ok(&root, &["checkout", "-q", "feature"]);
        git_ok(&foo, &["checkout", "-q", &first]);
        git_ok(&root, &["add", "libs/foo"]);
        git_ok(&root, &["commit", "-q", "-m", "feature bump"]);
        git_ok(&root, &["checkout", "-q", "main"]);
        merge_conflict(&root, "feature");
        let ctx = discover(&root).unwrap();
        let ReadResult::Changes { result, .. } = run_read_job(ReadJob::Changes {
            generation: 1,
            repo: ctx,
        }) else {
            panic!("expected a Changes result");
        };
        let data = result.unwrap();
        assert_eq!(data.conflicts.len(), 1, "{:?}", data.conflicts);
        assert!(data.conflicts[0].submodule);
        assert!(
            data.submodules.iter().any(|entry| {
                entry.path == "libs/foo"
                    && entry.state == rex_explorer_core::git::submodule::SubmoduleState::Conflict
            }),
            "gitlink conflict must probe submodules: {:?}",
            data.submodules
        );
    }

    #[test]
    fn slow_filtered_graph_page_does_not_delay_changes_reads() {
        let repo = || RepositoryContext {
            root: PathBuf::from("/tmp/test-repo"),
            git_dir: PathBuf::from("/tmp/test-repo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let reader = GitReader::spawn_with(|job| match job {
            ReadJob::GraphPage {
                generation,
                repo,
                skip,
                ..
            } => {
                std::thread::sleep(Duration::from_millis(600));
                ReadResult::GraphPage {
                    generation,
                    repo_root: repo.root,
                    skip,
                    result: Err(GraphPageError::Failed("slow".into())),
                }
            }
            ReadJob::Changes { generation, repo } => ReadResult::Changes {
                generation,
                repo_root: repo.root,
                result: Err("fast".into()),
            },
            other => panic!("unexpected job: {other:?}"),
        });
        let cancel = CancelToken::new();
        assert!(reader.submit(ReadJob::GraphPage {
            generation: 1,
            repo: repo(),
            skip: 0,
            limit: 200,
            filter: GraphFilter {
                author: Some("Ada".into()),
                ..Default::default()
            },
            cancel,
        }));
        assert!(reader.submit(ReadJob::Changes {
            generation: 1,
            repo: repo(),
        }));
        let started = Instant::now();
        let result = reader
            .recv_timeout(Duration::from_millis(300))
            .expect("changes result must not wait for the filtered graph page");
        assert!(
            matches!(result, ReadResult::Changes { .. }),
            "expected Changes result, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "changes read was delayed: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn queued_commit_reads_for_commits_no_longer_shown_are_dropped() {
        use std::sync::{Arc, Mutex};
        let repo = || RepositoryContext {
            root: PathBuf::from("/tmp/test-repo"),
            git_dir: PathBuf::from("/tmp/test-repo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let ran = Arc::new(Mutex::new(Vec::<String>::new()));
        let ran_for_runner = Arc::clone(&ran);
        let reader = GitReader::spawn_with(move |job| match job {
            ReadJob::Changes { generation, repo } => {
                std::thread::sleep(Duration::from_millis(120));
                ReadResult::Changes {
                    generation,
                    repo_root: repo.root,
                    result: Err("blocker done".into()),
                }
            }
            ReadJob::CommitDetail {
                generation,
                repo,
                oid,
            } => {
                ran_for_runner
                    .lock()
                    .unwrap()
                    .push(format!("detail:{}", oid.as_str()));
                ReadResult::CommitDetail {
                    generation,
                    repo_root: repo.root,
                    oid,
                    result: Err("ran".into()),
                }
            }
            ReadJob::CommitSignature {
                generation,
                repo,
                oid,
            } => {
                ran_for_runner
                    .lock()
                    .unwrap()
                    .push(format!("signature:{}", oid.as_str()));
                ReadResult::CommitSignature {
                    generation,
                    repo_root: repo.root,
                    oid,
                    result: SignatureStatus::unavailable(),
                }
            }
            other => panic!("unexpected job: {other:?}"),
        });
        let a = Oid::new(&"a".repeat(40)).unwrap();
        let b = Oid::new(&"b".repeat(40)).unwrap();
        assert!(reader.submit(ReadJob::Changes {
            generation: 1,
            repo: repo(),
        }));
        assert!(reader.submit(ReadJob::CommitDetail {
            generation: 1,
            repo: repo(),
            oid: a.clone(),
        }));
        assert!(reader.submit(ReadJob::CommitSignature {
            generation: 1,
            repo: repo(),
            oid: a.clone(),
        }));
        assert!(reader.submit(ReadJob::CommitDetail {
            generation: 1,
            repo: repo(),
            oid: b.clone(),
        }));
        let first = reader
            .recv_timeout(Duration::from_secs(2))
            .expect("blocker result");
        assert!(matches!(first, ReadResult::Changes { .. }));
        let second = reader
            .recv_timeout(Duration::from_secs(2))
            .expect("current commit result");
        assert!(
            matches!(
                &second,
                ReadResult::CommitDetail { oid, .. } if oid == &b
            ),
            "only the current commit detail may run: {second:?}"
        );
        assert_eq!(
            *ran.lock().unwrap(),
            vec![format!("detail:{}", b.as_str())],
            "queued reads for the previous commit must be dropped"
        );

        let signature_ran = Arc::new(Mutex::new(Vec::<String>::new()));
        let ran_for_runner = Arc::clone(&signature_ran);
        let reader = GitReader::spawn_with(move |job| match job {
            ReadJob::Changes { generation, repo } => {
                std::thread::sleep(Duration::from_millis(120));
                ReadResult::Changes {
                    generation,
                    repo_root: repo.root,
                    result: Err("blocker done".into()),
                }
            }
            ReadJob::CommitSignature { oid, .. } => {
                ran_for_runner
                    .lock()
                    .unwrap()
                    .push(format!("signature:{}", oid.as_str()));
                panic!("queued signature read must be dropped");
            }
            other => panic!("unexpected job: {other:?}"),
        });
        assert!(reader.submit(ReadJob::Changes {
            generation: 1,
            repo: repo(),
        }));
        assert!(reader.submit(ReadJob::CommitSignature {
            generation: 1,
            repo: repo(),
            oid: a.clone(),
        }));
        reader.set_commit_target(None);
        let first = reader
            .recv_timeout(Duration::from_secs(2))
            .expect("blocker result");
        assert!(matches!(first, ReadResult::Changes { .. }));
        assert!(signature_ran.lock().unwrap().is_empty());
        assert!(
            reader.recv_timeout(Duration::from_millis(100)).is_err(),
            "dropped signature job must produce no result"
        );
    }

    #[test]
    fn jobs_run_serially_and_second_window_lock_fails_visibly() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        std::fs::write(ctx.root.join("c.txt"), "c\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("b.txt").unwrap()],
        }));
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("c.txt").unwrap()],
        }));
        let first = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("first job completes");
        let second = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("second job completes");
        assert!(first.result.is_ok(), "{first:?}");
        assert!(second.result.is_ok(), "{second:?}");
        let status = rex_explorer_core::git::status::status(&ctx).unwrap();
        assert_eq!(status.staged.len(), 2, "both files staged");

        // Another window holding the repository lock makes a write fail
        // visibly with the exact lock message.
        lock::ensure_private_dir(&socket::runtime_dir()).unwrap();
        let held = lock::acquire(&repo_lock_path(&ctx.root), Duration::from_millis(0)).unwrap();
        std::fs::write(ctx.root.join("d.txt"), "d\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("d.txt").unwrap()],
        }));
        let blocked = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("blocked job completes");
        assert_eq!(
            blocked.result,
            Err(LOCK_HELD_MESSAGE.to_string()),
            "second window must get the visible lock error"
        );
        drop(held);
        let status = rex_explorer_core::git::status::status(&ctx).unwrap();
        assert!(
            !status
                .staged
                .iter()
                .any(|c| c.path == RepoPath::new("d.txt").unwrap()),
            "blocked write must not touch the index"
        );
    }

    #[test]
    fn discard_notice_reports_what_git_actually_changed() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        let a = RepoPath::new("a.txt").unwrap();

        // Unstaged edit: discard restores the file and reports one file.
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();
        assert!(writer.submit(WriteJob::Discard {
            repo: ctx.clone(),
            paths: vec![a.clone()],
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "discarded 1 file(s)");
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "a\n"
        );

        // Staged-only modification: restore --worktree changes nothing, and
        // the notice says so instead of claiming a file was discarded.
        std::fs::write(ctx.root.join("a.txt"), "staged\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        assert!(writer.submit(WriteJob::Discard {
            repo: ctx.clone(),
            paths: vec![a.clone()],
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(
            completion.label.contains("no changes discarded"),
            "unchanged path must be reported: {:?}",
            completion.label
        );
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "staged\n"
        );

        // MM: discarding the unstaged side clears only the worktree edit.
        std::fs::write(ctx.root.join("a.txt"), "unstaged\n").unwrap();
        assert!(writer.submit(WriteJob::Discard {
            repo: ctx.clone(),
            paths: vec![a],
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "discarded 1 file(s)");
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "staged\n"
        );
        let st = status(&ctx).unwrap();
        assert_eq!(st.staged.len(), 1, "staged edit kept: {st:?}");
        assert!(st.unstaged.is_empty(), "unstaged edit discarded: {st:?}");
    }

    #[test]
    fn writer_runs_commit_with_message_on_stdin() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("a.txt").unwrap()],
        }));
        let staged = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(staged.result.is_ok(), "{staged:?}");
        assert!(writer.submit(WriteJob::Commit {
            repo: ctx.clone(),
            message: "feat: writer commit\n".into(),
        }));
        let committed = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(committed.result.is_ok(), "{committed:?}");
        let body = Command::new("git")
            .current_dir(&ctx.root)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&body.stdout).trim(),
            "feat: writer commit"
        );
    }

    #[test]
    fn generation_bumps_after_write_and_busy_actions_are_refused() {
        let (_tmp, ctx) = test_repo();
        let mut state = test_state(ctx);
        let now = Instant::now();
        begin_write(&mut state, now).unwrap();
        assert!(state.op.running);
        // While a write runs, another write/dialog action is refused with a notice.
        let refused = refuse_if_busy(&mut state, now).expect("running write refuses");
        assert!(refused.contains("already running"), "{refused}");
        assert!(state.op.last_result.as_ref().is_some_and(|r| !r.ok));

        let before = state.generation;
        finish_write(
            &mut state,
            WriteCompletion {
                label: "staged 1 file(s)".into(),
                result: Ok(()),
                switch_to: None,
                follow_up: None,
                conflicts_remaining: None,
            },
            now,
        );
        assert_eq!(state.generation, before + 1, "generation bumps after write");
        assert!(!state.op.running);
        assert!(state.op.last_result.as_ref().is_some_and(|r| r.ok));

        // An open dialog also refuses writes.
        state.op.dialog_open = true;
        assert!(begin_write(&mut state, now).is_err());
        assert!(!state.op.running, "refused write must not start");
        assert!(state.op.last_result.as_ref().is_some_and(|r| !r.ok));

        // The notice expires after 2.5 s.
        state.op.expire_notice(now + Duration::from_millis(2500));
        assert!(state.op.last_result.is_none());
    }

    fn fake_rex(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("fake-rex");
        write_script(&script, body);
        script
    }

    #[test]
    fn confirm_dialog_only_proceeds_on_confirmed_true_without_why() {
        let tmp = tempfile::tempdir().unwrap();
        let request = ConfirmRequest {
            title: "Discard 1 file?".into(),
            detail: Some("d".into()),
            confirm: "Discard 1 file".into(),
            danger: true,
        };
        let cases = [
            (
                r#"#!/bin/sh
printf '{"confirmed":true}\n'
"#,
                true,
            ),
            (
                r#"#!/bin/sh
printf '{"confirmed":false,"why":"cancelled"}\n'
"#,
                false,
            ),
            (
                r#"#!/bin/sh
printf '{"confirmed":true,"why":"esc"}\n'
"#,
                false,
            ),
            (
                r#"#!/bin/sh
printf 'not json\n'
"#,
                false,
            ),
            (
                r#"#!/bin/sh
printf '{"confirmed":true}\n'
exit 1
"#,
                false,
            ),
        ];
        for (index, (body, expected)) in cases.iter().enumerate() {
            let bin = fake_rex(tmp.path(), body);
            assert_eq!(
                run_confirm_with_bin(bin.to_str().unwrap(), "session:s", &request),
                *expected,
                "case {index}"
            );
        }
    }

    #[test]
    fn input_dialog_only_proceeds_on_non_empty_text() {
        let tmp = tempfile::tempdir().unwrap();
        let request = commit_input_request();
        let cases = [
            (
                r#"#!/bin/sh
printf '{"text":"feat: subject"}\n'
"#,
                Some("feat: subject"),
            ),
            (
                r#"#!/bin/sh
printf '{"text":""}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"text":"   "}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"text":null,"why":"cancelled"}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"text":"msg","why":"esc"}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"text":"msg"}\n'
exit 2
"#,
                None,
            ),
        ];
        for (index, (body, expected)) in cases.iter().enumerate() {
            let bin = fake_rex(tmp.path(), body);
            let got = run_input_with_bin(bin.to_str().unwrap(), "session:s", &request);
            assert_eq!(got.as_deref(), *expected, "case {index}");
        }
    }

    #[test]
    fn commit_chain_only_writes_when_input_and_confirm_both_yes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        let counter = tmp.path().join("calls");
        // Calls: pick (new commit), input dialog, confirm dialog.
        let script = format!(
            r#"#!/bin/sh
n=$(cat {counter:?} 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > {counter:?}
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"new"}}\n' ;;
  *" explorer_git_input "*) printf '{{"text":"feat: subject"}}\n' ;;
  *" explorer_git_confirm "*)
    if [ -n "$CONFIRM_YES" ]; then
      printf '{{"confirmed":true}}\n'
    else
      printf '{{"confirmed":false,"why":"cancelled"}}\n'
    fi ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);

        // Confirm says no: no commit message flows back.
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Commit { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let confirm = std::fs::read_to_string(&counter).unwrap();
        assert_eq!(confirm.trim(), "3", "pick, input, then confirm all ran");
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled chain must not submit a write"
        );

        // Both yes: returns the message for the writer.
        let _ = std::fs::remove_file(&counter);
        let bin_yes = fake_rex(
            tmp.path(),
            &format!(
                "#!/bin/sh\nCONFIRM_YES=1\n{}",
                script.trim_start_matches("#!/bin/sh\n")
            ),
        );
        let outcome = run_dialog_job_with_bin(
            bin_yes.to_str().unwrap(),
            "session:s",
            DialogJob::Commit { repo: ctx.clone() },
        );
        match &outcome {
            DialogOutcome::Commit { message, .. } => assert_eq!(message, "feat: subject"),
            other => panic!("expected commit outcome, got {other:?}"),
        }
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("confirmed commit runs through the writer");
        assert!(completion.result.is_ok(), "{completion:?}");
        let subject = Command::new("git")
            .current_dir(&ctx.root)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&subject.stdout).trim(),
            "feat: subject"
        );
    }

    #[test]
    fn dialog_timeout_kills_process_group_and_returns_no() {
        let tmp = tempfile::tempdir().unwrap();
        let timeout = Duration::from_secs(5);
        let marker = "30.4242";
        let read_pids = |path: &Path| -> Option<Vec<i32>> {
            let text = std::fs::read_to_string(path).ok()?;
            let pids: Vec<i32> = text
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect();
            (!pids.is_empty()).then_some(pids)
        };
        let mut recorded_pids = None;
        for attempt in 1..=2 {
            let pidfile = tmp.path().join(format!("child-{attempt}.pid"));
            let script = format!(
                "#!/bin/sh\necho $$ > {pidfile:?}\nsleep {marker} &\necho $! >> {pidfile:?}\nwait\n"
            );
            let bin = fake_rex(tmp.path(), &script);
            let start = Instant::now();
            let got = rex_do_json_with_timeout(
                bin.to_str().unwrap(),
                "session:s",
                "explorer_git_confirm",
                &json!({}),
                timeout,
            );
            assert!(got.is_none(), "timed-out dialog is no");
            assert!(
                start.elapsed() < timeout + Duration::from_secs(3),
                "timeout must bound the call"
            );
            recorded_pids = read_pids(&pidfile);
            if recorded_pids.is_some() {
                break;
            }
        }
        let pids = recorded_pids.unwrap_or_else(|| {
            panic!(
                "timed-out dialog test inconclusive: the fake rex wrote no pidfile in two attempts"
            )
        });
        assert!(
            pids.len() <= 2,
            "pidfile records the shell and at most one sleep pid: {pids:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        for child_pid in pids {
            loop {
                let alive = unsafe { libc::kill(child_pid, 0) } == 0;
                if !alive {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "descendant {child_pid} survived the process-group kill"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let out = Command::new("pgrep")
            .args(["-f", marker])
            .output()
            .expect("pgrep runs");
        assert!(
            out.stdout.is_empty(),
            "orphaned sleep {marker} survived: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    #[test]
    fn finish_dialog_always_clears_dialog_open() {
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        for outcome in [
            DialogOutcome::Cancelled,
            DialogOutcome::Failed("timed out".into()),
        ] {
            let mut state = test_state(ctx.clone());
            state.op.dialog_open = true;
            finish_dialog(&mut state, outcome, &writer, Instant::now());
            assert!(!state.op.dialog_open, "dialog_open must always clear");
        }
    }

    #[test]
    fn find_commit_dialog_sets_the_search_query() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_rex(
            tmp.path(),
            "#!/bin/sh\nprintf '{\"text\":\"fix parser\"}\\n'\n",
        );
        let outcome =
            run_dialog_job_with_bin(bin.to_str().unwrap(), "session:s", DialogJob::FindCommit);
        match &outcome {
            DialogOutcome::FindCommit { query } => assert_eq!(query, "fix parser"),
            other => panic!("expected find outcome, got {other:?}"),
        }
        let (_repo_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx);
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let search = state.graph_search.expect("search set");
        assert_eq!(search.query, "fix parser");
        assert!(search.needs_resolve);
    }

    #[test]
    fn dialog_confirm_text_and_cancel_flow() {
        let paths = vec![
            RepoPath::new("a.txt").unwrap(),
            RepoPath::new("b.txt").unwrap(),
        ];
        let request = discard_confirmation(&paths);
        assert_eq!(request.title, "Discard changes in 2 files?");
        assert!(request.confirm.contains("2 files"));
        assert!(
            request
                .detail
                .as_deref()
                .unwrap()
                .contains("Untracked files are not affected")
        );
        assert!(request.danger);

        let commit = commit_confirmation(3, "feat: x");
        assert_eq!(commit.title, "Commit 3 staged files?");
        assert!(commit.confirm.contains("feat: x"));
    }

    #[test]
    fn worktree_requests_and_default_path() {
        let branch = new_worktree_branch_request();
        assert_eq!(branch.title, "New worktree branch");
        assert_eq!(branch.placeholder.as_deref(), Some("feature/name"));
        assert_eq!(branch.value, None);

        let root = Path::new("/work/myrepo");
        assert_eq!(
            default_worktree_path(root, "feature/name"),
            "/work/myrepo-feature-name"
        );
        assert_eq!(branch_slug("fix//weird  name"), "fix-weird-name");
        let path = new_worktree_path_request("/work/myrepo-feature-name");
        assert_eq!(path.value.as_deref(), Some("/work/myrepo-feature-name"));

        let create = new_worktree_confirmation("/work/myrepo-feature-name", "feature/name");
        assert_eq!(
            create.title,
            "Create worktree /work/myrepo-feature-name on new branch feature/name?"
        );
        assert!(!create.danger);

        let remove = remove_worktree_confirmation(
            "feat",
            Path::new("/work/myrepo-feat"),
            Some("feature/name"),
            &IgnoredEntries::default(),
        );
        assert_eq!(remove.title, "Remove worktree feat?");
        assert!(remove.danger);
        assert_eq!(remove.confirm, "Remove worktree");
        let detail = remove.detail.as_deref().unwrap();
        assert!(
            detail.contains("Deletes the directory /work/myrepo-feat."),
            "{detail}"
        );
        assert!(
            detail.contains("Worktrees with uncommitted or untracked changes cannot be removed."),
            "{detail}"
        );
        assert!(
            !detail.contains("Only clean worktrees"),
            "misleading sentence removed: {detail}"
        );
        assert!(
            detail.contains("The branch feature/name is kept."),
            "{detail}"
        );

        let ignored = IgnoredEntries {
            count: 3,
            examples: vec![
                IgnoredExample {
                    path: ".env".to_string(),
                    directory: false,
                    files: 0,
                    large: false,
                    unreadable: false,
                    not_checked: false,
                },
                IgnoredExample {
                    path: "target/".to_string(),
                    directory: true,
                    files: 1234,
                    large: false,
                    unreadable: false,
                    not_checked: false,
                },
                IgnoredExample {
                    path: "node_modules/".to_string(),
                    directory: true,
                    files: 2,
                    large: false,
                    unreadable: false,
                    not_checked: false,
                },
            ],
            digest: IgnoredDigest::default(),
            capped: Vec::new(),
            not_checked: Vec::new(),
            unreadable: Vec::new(),
        };
        let remove = remove_worktree_confirmation(
            "feat",
            Path::new("/work/myrepo-feat"),
            Some("feature/name"),
            &ignored,
        );
        assert_eq!(remove.confirm, "Remove worktree and ignored entries");
        assert_eq!(
            remove.detail.as_deref().unwrap(),
            "Deletes the directory /work/myrepo-feat, including 3 ignored entries (.env, target/ (directory, 1 234 files), node_modules/ (directory, 2 files)). The branch feature/name is kept."
        );
        let many = IgnoredEntries {
            count: 250,
            examples: vec![IgnoredExample {
                path: ".env".to_string(),
                directory: false,
                files: 0,
                large: false,
                unreadable: false,
                not_checked: false,
            }],
            digest: IgnoredDigest::default(),
            capped: Vec::new(),
            not_checked: Vec::new(),
            unreadable: Vec::new(),
        };
        let remove = remove_worktree_confirmation(
            "feat",
            Path::new("/work/myrepo-feat"),
            Some("feature/name"),
            &many,
        );
        assert!(
            remove
                .detail
                .as_deref()
                .unwrap()
                .contains("including 200+ ignored entries (.env)."),
            "{:?}",
            remove.detail
        );

        let capped = IgnoredEntries {
            count: 1,
            examples: vec![IgnoredExample {
                path: "target/".to_string(),
                directory: true,
                files: 0,
                large: true,
                unreadable: false,
                not_checked: false,
            }],
            digest: IgnoredDigest::default(),
            capped: vec!["target/".to_string()],
            not_checked: Vec::new(),
            unreadable: Vec::new(),
        };
        let remove = remove_worktree_confirmation(
            "feat",
            Path::new("/work/myrepo-feat"),
            Some("feature/name"),
            &capped,
        );
        assert_eq!(
            remove.confirm,
            "Remove worktree without checking ignored contents"
        );
        assert!(
            remove
                .detail
                .as_deref()
                .unwrap()
                .contains(
                    "target/ is too large to check (10 000+ entries). Everything in it will be deleted, including files added after this confirmation."
                ),
            "{:?}",
            remove.detail
        );

        let not_checked = IgnoredEntries {
            count: 2,
            examples: vec![IgnoredExample {
                path: "zz-cache/".to_string(),
                directory: true,
                files: 0,
                large: false,
                unreadable: false,
                not_checked: true,
            }],
            digest: IgnoredDigest::default(),
            capped: Vec::new(),
            not_checked: vec!["zz-cache/".to_string()],
            unreadable: Vec::new(),
        };
        let remove = remove_worktree_confirmation(
            "feat",
            Path::new("/work/myrepo-feat"),
            Some("feature/name"),
            &not_checked,
        );
        assert_eq!(
            remove.confirm,
            "Remove worktree without checking ignored contents"
        );
        let detail = remove.detail.as_deref().unwrap();
        assert!(detail.contains("zz-cache/ (not checked)"), "{detail}");
        assert!(
            detail.contains("zz-cache/ was not checked (ran out of time)"),
            "{detail}"
        );

        let prune = prune_confirmation(2);
        assert!(!prune.danger);
        assert!(
            prune
                .detail
                .as_deref()
                .unwrap()
                .contains("2 stale worktree entries")
        );
    }

    #[test]
    fn open_worktree_tab_prefixes_hyphen_prefixed_labels() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("argv.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {log:?}\nprintf '{{\"window_id\":\"window:1\"}}\\n'\n",
            log = log.display().to_string()
        );
        let rex = fake_rex(tmp.path(), &script);
        open_worktree_tab_with_bin(
            rex.to_str().unwrap(),
            Path::new("/tmp/wt-x"),
            "-x",
            "session:s",
        )
        .unwrap();
        let args: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(&args[..3], ["window", "new", " -x"], "{args:?}");
        assert!(args.iter().any(|arg| arg == "--cwd"), "{args:?}");

        open_worktree_tab_with_bin(
            rex.to_str().unwrap(),
            Path::new("/tmp/wt"),
            "feature",
            "session:s",
        )
        .unwrap();
        let args: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(&args[..3], ["window", "new", "feature"], "{args:?}");
    }

    #[test]
    fn worktree_path_expands_home_and_defaults_from_the_main_worktree() {
        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_home_path("~/wt/feature"), home.join("wt/feature"));
            assert_eq!(expand_home_path("~"), home);
        }
        assert_eq!(expand_home_path("/abs/wt"), PathBuf::from("/abs/wt"));
        if !git_available() {
            return;
        }
        let (repo_tmp, ctx) = test_repo();
        let linked = repo_tmp.path().join("repo-feat-a");
        add_worktree(&ctx, &linked, NewWorktree::NewBranch("feat-a".into())).unwrap();
        let linked_ctx = discover(&linked).unwrap();
        let main_root = main_worktree_root(&linked_ctx);
        assert_eq!(main_root.file_name().unwrap(), "repo");
        let default = PathBuf::from(default_worktree_path(&main_root, "feature-b"));
        assert_eq!(default.file_name().unwrap(), "repo-feature-b");
        assert_eq!(
            default.parent().unwrap(),
            std::fs::canonicalize(repo_tmp.path()).unwrap()
        );
    }

    #[test]
    fn new_worktree_dialog_expands_home_path() {
        if !git_available() {
            return;
        }
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let counter = tmp.path().join("calls");
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_input "*)
    n=$(cat {counter:?} 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > {counter:?}
    if [ "$n" -eq 1 ]; then
      printf '{{"text":"feature/home"}}\n'
    else
      printf '{{"text":"~/wt-home"}}\n'
    fi ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#,
            counter = counter.to_str().unwrap()
        );
        let rex = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::NewWorktree { repo: ctx },
        );
        match outcome {
            DialogOutcome::AddWorktree { path, .. } => {
                assert_eq!(path, home.join("wt-home"));
            }
            other => panic!("expected AddWorktree, got {other:?}"),
        }
    }

    #[test]
    fn new_worktree_dialog_chain_cancel_paths_write_nothing() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();

        // Cancel at the branch input.
        let cancel_first = fake_rex(
            tmp.path(),
            "#!/bin/sh\nprintf '{\"why\":\"cancelled\"}\\n'\n",
        );
        let outcome = run_dialog_job_with_bin(
            cancel_first.to_str().unwrap(),
            "session:s",
            DialogJob::NewWorktree { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled branch input must not submit a write"
        );

        // Cancel at the path input (second input dialog).
        let counter = tmp.path().join("calls");
        let cancel_second = fake_rex(
            tmp.path(),
            &format!(
                r#"#!/bin/sh
case " $* " in
  *" explorer_git_input "*)
    n=$(cat {counter:?} 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > {counter:?}
    if [ "$n" -eq 1 ]; then
      printf '{{"text":"feature/name"}}\n'
    else
      printf '{{"why":"cancelled"}}\n'
    fi ;;
  *) exit 1 ;;
esac
"#
            ),
        );
        let outcome = run_dialog_job_with_bin(
            cancel_second.to_str().unwrap(),
            "session:s",
            DialogJob::NewWorktree { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled path input must not submit a write"
        );

        // Cancel at the confirmation.
        let _ = std::fs::remove_file(&counter);
        let cancel_confirm = fake_rex(
            tmp.path(),
            &format!(
                r#"#!/bin/sh
case " $* " in
  *" explorer_git_input "*)
    n=$(cat {counter:?} 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > {counter:?}
    if [ "$n" -eq 1 ]; then
      printf '{{"text":"feature/name"}}\n'
    else
      printf '{{"text":"/tmp/wt-feature"}}\n'
    fi ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":false,"why":"cancelled"}}\n' ;;
  *) exit 1 ;;
esac
"#
            ),
        );
        let outcome = run_dialog_job_with_bin(
            cancel_confirm.to_str().unwrap(),
            "session:s",
            DialogJob::NewWorktree { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled confirmation must not submit a write"
        );

        // All yes returns the add-worktree outcome.
        let _ = std::fs::remove_file(&counter);
        let accept = fake_rex(
            tmp.path(),
            &format!(
                r#"#!/bin/sh
case " $* " in
  *" explorer_git_input "*)
    n=$(cat {counter:?} 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > {counter:?}
    if [ "$n" -eq 1 ]; then
      printf '{{"text":"feature/name"}}\n'
    else
      printf '{{"text":"/tmp/wt-feature"}}\n'
    fi ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
            ),
        );
        let outcome = run_dialog_job_with_bin(
            accept.to_str().unwrap(),
            "session:s",
            DialogJob::NewWorktree { repo: ctx.clone() },
        );
        match outcome {
            DialogOutcome::AddWorktree { path, mode, .. } => {
                assert_eq!(path, PathBuf::from("/tmp/wt-feature"));
                assert_eq!(mode, NewWorktree::NewBranch("feature/name".into()));
            }
            other => panic!("expected AddWorktree, got {other:?}"),
        }
    }

    #[test]
    fn remove_and_prune_confirm_cancel_first_and_only_proceed_when_confirmed() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let writer = GitWriter::spawn();

        let cancel = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" session.view "*) printf '{"windows":[]}\n' ;;
  *" explorer_git_confirm "*) printf '{"confirmed":false,"why":"cancelled"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            cancel.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled remove must not submit a write"
        );

        let yes = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" session.view "*) printf '{"windows":[]}\n' ;;
  *" explorer_git_confirm "*) printf '{"confirmed":true}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::RemoveWorktree { .. }),
            "{outcome:?}"
        );

        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::PruneWorktrees {
                repo: ctx.clone(),
                prunable: 2,
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::PruneWorktrees { .. }),
            "{outcome:?}"
        );
    }

    #[test]
    fn remove_confirmation_marks_ignored_directories_with_file_counts() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join(".gitignore"), "*.env\ntarget/\n").unwrap();
        git_ok(&ctx.root, &["add", ".gitignore"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "ignore"]);
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        std::fs::create_dir(wt.join("target")).unwrap();
        for index in 0..1234 {
            std::fs::write(wt.join("target").join(format!("f{index}.txt")), "x\n").unwrap();
        }

        let ignored = ignored_entries(&wt).unwrap();
        assert_eq!(ignored.count, 2, "{ignored:?}");
        let request = remove_worktree_confirmation("feat", &wt, Some("feature/x"), &ignored);
        let detail = request.detail.as_deref().unwrap();
        assert!(
            detail.contains("including 2 ignored entries"),
            "must count ignored entries, not files: {detail}"
        );
        assert!(
            detail.contains("target/ (directory, 1 234 files)"),
            "ignored directory must show its file count: {detail}"
        );
        assert!(detail.contains(".env"), "{detail}");
    }

    #[test]
    fn remove_dialog_marks_capped_ignored_entries_as_unverifiable() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join(".gitignore"), "target/\n").unwrap();
        git_ok(&ctx.root, &["add", ".gitignore"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "ignore"]);
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let target = wt.join("target");
        std::fs::create_dir(&target).unwrap();
        for index in 0..10_050 {
            std::fs::write(target.join(format!("f{index:05}.txt")), "x\n").unwrap();
        }
        let yes = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" session.view "*) printf '{"windows":[]}\n' ;;
  *" explorer_git_confirm "*) printf '{"confirmed":true}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        let DialogOutcome::RemoveWorktree {
            expected_ignored, ..
        } = outcome
        else {
            panic!("expected RemoveWorktree, got {outcome:?}");
        };
        assert!(expected_ignored.allow_unverifiable, "{expected_ignored:?}");
        std::fs::write(target.join("zzz-new-user-file"), "new\n").unwrap();
        remove_worktree(&ctx, &wt, expected_ignored).unwrap();
        assert!(!wt.exists());
    }

    #[test]
    fn remove_dialog_names_unreadable_ignored_directory() {
        use std::os::unix::fs::PermissionsExt;
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join(".gitignore"), "target/\n").unwrap();
        git_ok(&ctx.root, &["add", ".gitignore"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "ignore"]);
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let locked = wt.join("target").join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let ignored = ignored_entries(&wt).unwrap();
        let request = remove_worktree_confirmation("feat", &wt, Some("feature/x"), &ignored);
        let detail = request.detail.as_deref().unwrap();
        assert!(detail.contains("target/locked/"), "{detail}");
        assert!(detail.contains("cannot be read"), "{detail}");
        assert_eq!(
            request.confirm,
            "Remove worktree without checking ignored contents"
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn remove_worktree_write_aborts_when_ignored_count_grows_after_confirm() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join(".gitignore"), "*.env\n").unwrap();
        git_ok(&ctx.root, &["add", ".gitignore"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "ignore"]);
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();

        let yes = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" session.view "*) printf '{"windows":[]}\n' ;;
  *" explorer_git_confirm "*) printf '{"confirmed":true}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        let DialogOutcome::RemoveWorktree {
            expected_ignored, ..
        } = outcome
        else {
            panic!("expected RemoveWorktree, got {outcome:?}");
        };
        assert_eq!(expected_ignored, ignored_entries(&wt).unwrap().digest);
        // A new ignored file appears between the dialog and the locked write.
        std::fs::write(wt.join("second.env"), "SECRET=2\n").unwrap();
        let result = remove_worktree(&ctx, &wt, expected_ignored);
        assert!(result.is_err(), "count grew; removal must abort");
        assert!(wt.join(".env").is_file());
        assert!(wt.join("second.env").is_file());
    }

    #[test]
    fn remove_worktree_refuses_when_a_session_terminal_is_inside_the_target() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let wt_canonical = std::fs::canonicalize(&wt).unwrap();
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" session.view "*)
    printf '%s\n' '{{"windows":[{{"window_id":"window:w1","label":"work","layers":[{{"blocks":[{{"block_id":"block:term","label":"shell"}}]}}]}}]}}' ;;
  *" com.superlogical.terminal.process "*)
    printf '%s\n' '{{"foreground":{{"cwd":{cwd:?}}}}}' ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#,
            cwd = wt_canonical.to_str().unwrap()
        );
        let rex = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("tab work"), "{reason}");
                assert!(reason.contains("shell"), "{reason}");
            }
            other => panic!("expected Failed refusal, got {other:?}"),
        }
        assert!(wt.is_dir(), "refused worktree stays intact");
    }

    #[test]
    fn remove_worktree_refuses_when_an_ancestor_cwd_is_inside_the_target() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let wt_canonical = std::fs::canonicalize(&wt).unwrap();
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" session.view "*)
    printf '%s\n' '{{"windows":[{{"window_id":"window:w1","label":"work","layers":[{{"blocks":[{{"block_id":"block:term","label":"shell"}}]}}]}}]}}' ;;
  *" com.superlogical.terminal.process "*)
    printf '%s\n' '{{"foreground":{{"cwd":"/tmp"}},"ancestors":[{{"cwd":"/tmp"}},{{"cwd":{cwd:?}}}]}}' ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#,
            cwd = wt_canonical.to_str().unwrap()
        );
        let rex = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("tab work"), "{reason}");
                assert!(reason.contains("shell"), "{reason}");
            }
            other => panic!("expected Failed refusal, got {other:?}"),
        }
        assert!(wt.is_dir(), "refused worktree stays intact");
    }

    #[test]
    fn remove_worktree_refuses_when_a_terminal_process_query_fails() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let script = r#"#!/bin/sh
case " $* " in
  *" session.view "*)
    printf '%s\n' '{"windows":[{"window_id":"window:w1","label":"work","layers":[{"blocks":[{"block_id":"block:term","label":"shell"}]}]}]}' ;;
  *" com.superlogical.terminal.process "*)
    exit 1 ;;
  *" explorer_git_confirm "*)
    printf '{"confirmed":true}\n' ;;
  *) exit 1 ;;
esac
"#;
        let rex = fake_rex(tmp.path(), script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("tab work"), "{reason}");
                assert!(reason.contains("shell"), "{reason}");
            }
            other => panic!("expected Failed refusal, got {other:?}"),
        }
        assert!(wt.is_dir(), "refused worktree stays intact");
    }

    #[test]
    fn remove_worktree_refuses_the_current_repo_root_before_asking_session() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let rex = fake_rex(tmp.path(), "#!/bin/sh\nexit 1\n");
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: ctx.root.clone(),
                name: "repo".into(),
                branch: Some("main".into()),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("current worktree"), "{reason}");
            }
            other => panic!("expected Failed refusal, got {other:?}"),
        }
    }

    #[test]
    fn finish_dialog_refuses_when_the_pane_switched_to_the_target() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let wt_ctx = discover(&wt).unwrap();
        let writer = GitWriter::spawn();
        let mut state = test_state(wt_ctx);
        let outcome = DialogOutcome::RemoveWorktree {
            repo: ctx,
            path: wt.clone(),
            expected_ignored: IgnoredDigest::default(),
        };
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "switched pane must not submit the write"
        );
        let notice = state.op.last_result.expect("refusal notice");
        assert!(!notice.ok);
        assert!(
            notice.message.contains("current worktree"),
            "{}",
            notice.message
        );
        assert!(wt.is_dir(), "worktree stays intact");
    }

    #[test]
    fn remove_worktree_rechecks_session_terminals_after_confirm() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let wt = tmp.path().join("feat");
        add_worktree(&ctx, &wt, NewWorktree::NewBranch("feature/x".into())).unwrap();
        let wt_canonical = std::fs::canonicalize(&wt).unwrap();
        let counter = tmp.path().join("view-calls");
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" session.view "*)
    n=$(cat {counter:?} 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > {counter:?}
    if [ "$n" -eq 1 ]; then
      printf '{{"windows":[]}}\n'
    else
      printf '%s\n' '{{"windows":[{{"window_id":"window:w1","label":"late","layers":[{{"blocks":[{{"block_id":"block:term","label":"shell"}}]}}]}}]}}'
    fi ;;
  *" com.superlogical.terminal.process "*)
    printf '%s\n' '{{"foreground":{{"cwd":{cwd:?}}}}}' ;;
  *" explorer_git_confirm "*)
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#,
            counter = counter.to_str().unwrap(),
            cwd = wt_canonical.to_str().unwrap()
        );
        let rex = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::RemoveWorktree {
                repo: ctx.clone(),
                path: wt.clone(),
                name: "feat".into(),
                branch: Some("feature/x".into()),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("tab late"), "{reason}");
            }
            other => panic!("expected post-confirm Failed refusal, got {other:?}"),
        }
        assert!(wt.is_dir(), "refused worktree stays intact");
    }

    #[test]
    fn pick_dialog_only_proceeds_on_valid_id_without_why() {
        let tmp = tempfile::tempdir().unwrap();
        let request = PickRequest {
            title: "Choose mainline".into(),
            detail: Some("abc1234 subject".into()),
            options: vec![
                ("1".into(), "parent 1 · aaaaaaa one".into()),
                ("2".into(), "parent 2 · bbbbbbb two".into()),
            ],
        };
        let cases = [
            (
                r#"#!/bin/sh
printf '{"id":"2"}\n'
"#,
                Some("2"),
            ),
            (
                r#"#!/bin/sh
printf '{"id":""}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"id":null,"why":"cancelled"}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"id":"1","why":"esc"}\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf 'not json\n'
"#,
                None,
            ),
            (
                r#"#!/bin/sh
printf '{"id":"1"}\n'
exit 2
"#,
                None,
            ),
        ];
        for (index, (body, expected)) in cases.iter().enumerate() {
            let bin = fake_rex(tmp.path(), body);
            let got = run_pick_with_bin(bin.to_str().unwrap(), "session:s", &request);
            assert_eq!(got.as_deref(), *expected, "case {index}");
        }
    }

    #[test]
    fn commit_action_confirmations_name_sha_and_subject() {
        let oid = Oid::new(&"a".repeat(40)).unwrap();
        let revert = revert_confirmation(&oid, "Fix bug");
        assert!(revert.title.contains("aaaaaaa"), "{revert:?}");
        assert!(revert.detail.as_deref().unwrap().contains("Fix bug"));
        assert!(!revert.danger, "revert is not destructive");

        let cherry = cherry_pick_confirmation(&oid, "Add feature");
        assert!(cherry.title.contains("aaaaaaa"), "{cherry:?}");
        assert!(cherry.detail.as_deref().unwrap().contains("Add feature"));
        assert!(!cherry.danger);

        let branch = checkout_branch_confirmation("feature", &oid, "Feature tip");
        assert!(branch.title.contains("feature"), "{branch:?}");
        assert!(branch.detail.as_deref().unwrap().contains("aaaaaaa"));
        assert!(branch.detail.as_deref().unwrap().contains("Feature tip"));
        assert!(!branch.danger);

        let detached = checkout_detached_confirmation(&oid, "Feature tip");
        assert!(detached.title.contains("aaaaaaa"), "{detached:?}");
        assert!(
            detached
                .detail
                .as_deref()
                .unwrap()
                .contains("detached HEAD")
        );
        assert!(detached.detail.as_deref().unwrap().contains("Feature tip"));
        assert!(detached.danger, "detached checkout is destructive");
    }

    #[test]
    fn abort_confirmation_wording_matches_operation_kind() {
        let merge = abort_confirmation(InProgressKind::Merge);
        assert!(
            merge
                .detail
                .as_deref()
                .unwrap()
                .contains("may not restore uncommitted changes that existed before the merge"),
            "{merge:?}"
        );
        let rebase = abort_confirmation(InProgressKind::Rebase);
        assert!(
            rebase
                .detail
                .as_deref()
                .unwrap()
                .contains("drops commits already rewritten (recoverable from the reflog)"),
            "{rebase:?}"
        );
        for kind in [InProgressKind::CherryPick, InProgressKind::Revert] {
            let request = abort_confirmation(kind);
            assert!(
                request
                    .detail
                    .as_deref()
                    .unwrap()
                    .contains("restores HEAD and the working tree"),
                "{request:?}"
            );
        }
    }

    #[test]
    fn merge_pick_and_confirm_cancel_paths_write_nothing() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let head = Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        let parents = vec![
            Oid::new(&"a".repeat(40)).unwrap(),
            Oid::new(&"b".repeat(40)).unwrap(),
        ];
        let counter = tmp.path().join("calls");
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*)
    echo pick >> {counter:?}
    if [ -n "$PICK_CANCEL" ]; then
      printf '{{"id":null,"why":"cancelled"}}\n'
    else
      printf '{{"id":"2"}}\n'
    fi ;;
  *" explorer_git_confirm "*)
    echo confirm >> {counter:?}
    if [ -n "$CONFIRM_YES" ]; then
      printf '{{"confirmed":true}}\n'
    else
      printf '{{"confirmed":false,"why":"cancelled"}}\n'
    fi ;;
  *) exit 1 ;;
esac
"#
        );
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());

        // Picker cancelled: confirm never runs, nothing writes.
        let cancel_pick = fake_rex(
            tmp.path(),
            &format!(
                "#!/bin/sh\nPICK_CANCEL=1\n{}",
                script.trim_start_matches("#!/bin/sh\n")
            ),
        );
        let _ = std::fs::remove_file(&counter);
        let outcome = run_dialog_job_with_bin(
            cancel_pick.to_str().unwrap(),
            "session:s",
            DialogJob::Revert {
                repo: ctx.clone(),
                oid: head.clone(),
                subject: "Merge feature".into(),
                parents: parents.clone(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "pick");
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(
            writer.recv_timeout(Duration::from_millis(100)).is_err(),
            "cancelled pick must not write"
        );

        // Picker chooses parent 2, confirm cancelled: outcome Cancelled.
        let bin = fake_rex(tmp.path(), &script);
        let _ = std::fs::remove_file(&counter);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CherryPick {
                repo: ctx.clone(),
                oid: head.clone(),
                subject: "Merge feature".into(),
                parents: parents.clone(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().trim(),
            "pick\nconfirm"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(writer.recv_timeout(Duration::from_millis(100)).is_err());

        // Both yes: mainline choice flows into the outcome.
        let yes = fake_rex(
            tmp.path(),
            &format!(
                "#!/bin/sh\nCONFIRM_YES=1\n{}",
                script.trim_start_matches("#!/bin/sh\n")
            ),
        );
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::Revert {
                repo: ctx.clone(),
                oid: head.clone(),
                subject: "Merge feature".into(),
                parents,
            },
        );
        match outcome {
            DialogOutcome::Revert { mainline, oid, .. } => {
                assert_eq!(mainline, Some(2));
                assert_eq!(oid, head);
            }
            other => panic!("expected Revert outcome, got {other:?}"),
        }
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            head.as_str(),
            "building the outcome never runs git"
        );
    }

    #[test]
    fn checkout_and_history_cancel_paths_write_nothing_and_confirm_switches() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "feature commit"]);
        let feature_oid = Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        let main_oid = Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        let head_before = git_stdout(&ctx.root, &["rev-parse", "HEAD"]);

        let log = tmp.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_confirm "*)
    if [ -n "$CONFIRM_YES" ]; then
      printf '{{"confirmed":true}}\n'
    else
      printf '{{"confirmed":false,"why":"cancelled"}}\n'
    fi ;;
  *) exit 1 ;;
esac
"#
        );
        let cancel = fake_rex(tmp.path(), &script);
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        let jobs = [
            DialogJob::Revert {
                repo: ctx.clone(),
                oid: main_oid.clone(),
                subject: "init".into(),
                parents: vec![],
            },
            DialogJob::CherryPick {
                repo: ctx.clone(),
                oid: feature_oid.clone(),
                subject: "feature commit".into(),
                parents: vec![],
            },
            DialogJob::CheckoutBranch {
                repo: ctx.clone(),
                branch: "feature".into(),
            },
            DialogJob::CheckoutDetached {
                repo: ctx.clone(),
                oid: feature_oid.clone(),
                subject: "feature commit".into(),
            },
        ];
        for job in jobs {
            let outcome = run_dialog_job_with_bin(cancel.to_str().unwrap(), "session:s", job);
            assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
            finish_dialog(&mut state, outcome, &writer, Instant::now());
            assert!(
                writer.recv_timeout(Duration::from_millis(100)).is_err(),
                "cancelled dialog must not submit a write"
            );
            assert_eq!(
                git_stdout(&ctx.root, &["rev-parse", "HEAD"]),
                head_before,
                "cancelled dialog must not move HEAD"
            );
        }

        // Confirm branch checkout resolves the branch commit and switches.
        let yes = fake_rex(
            tmp.path(),
            &format!(
                "#!/bin/sh\nCONFIRM_YES=1\n{}",
                script.trim_start_matches("#!/bin/sh\n")
            ),
        );
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::CheckoutBranch {
                repo: ctx.clone(),
                branch: "feature".into(),
            },
        );
        assert!(
            matches!(&outcome, DialogOutcome::CheckoutBranch { branch, .. } if branch == "feature"),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("feature"), "{logged}");
        assert!(logged.contains("feature commit"), "{logged}");
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("checkout write completes");
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "checked out feature");
        assert_eq!(
            git_stdout(&ctx.root, &["symbolic-ref", "--short", "HEAD"]).trim(),
            "feature"
        );
    }

    #[test]
    fn checkout_branch_resolves_tip_at_confirm_time_and_aborts_if_moved() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "first tip"]);
        std::fs::write(ctx.root.join("b.txt"), "b2\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "second tip"]);
        let tip = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        let main_head = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let head_before = git_stdout(&ctx.root, &["rev-parse", "HEAD"]);

        let log = tmp.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_confirm "*)
    printf '{{"confirmed":false,"why":"cancelled"}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let cancel = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            cancel.to_str().unwrap(),
            "session:s",
            DialogJob::CheckoutBranch {
                repo: ctx.clone(),
                branch: "feature".into(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(&tip[..7]),
            "confirm must name the fresh tip: {logged}"
        );
        assert!(logged.contains("second tip"), "{logged}");

        let moving_script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_confirm "*)
    git -C {root:?} branch -f feature {main_head}
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#,
            log = log,
            root = ctx.root,
            main_head = main_head,
        );
        let moving = fake_rex(tmp.path(), &moving_script);
        let outcome = run_dialog_job_with_bin(
            moving.to_str().unwrap(),
            "session:s",
            DialogJob::CheckoutBranch {
                repo: ctx.clone(),
                branch: "feature".into(),
            },
        );
        match outcome {
            DialogOutcome::Failed(reason) => {
                assert!(reason.contains("branch moved, confirm again"), "{reason}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]),
            head_before,
            "moved branch aborts without switching"
        );
    }

    #[test]
    fn writer_commit_actions_and_checkout_refusal_lists_files() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(ctx.root.join("a.txt"), "feature\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "feature change"]);
        let feature_commit =
            Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        std::fs::write(ctx.root.join("a.txt"), "dirty\n").unwrap();
        let writer = GitWriter::spawn();

        // Dirty overwrite refusal shows git's message and the file list.
        assert!(writer.submit(WriteJob::CheckoutBranch {
            repo: ctx.clone(),
            branch: "feature".into(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        let error = completion.result.expect_err("dirty checkout refuses");
        assert!(error.contains("would be overwritten"), "{error}");
        assert!(error.contains("a.txt"), "{error}");
        assert_eq!(
            git_stdout(&ctx.root, &["symbolic-ref", "--short", "HEAD"]).trim(),
            "main"
        );
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "dirty\n"
        );

        // Clean checkout succeeds with the git branch.
        std::fs::write(ctx.root.join("a.txt"), "a\n").unwrap();
        assert!(writer.submit(WriteJob::CheckoutBranch {
            repo: ctx.clone(),
            branch: "feature".into(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "checked out feature");

        // Revert a commit and cherry-pick it back.
        assert!(writer.submit(WriteJob::Revert {
            repo: ctx.clone(),
            oid: feature_commit.clone(),
            mainline: None,
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(completion.label.starts_with("reverted "), "{completion:?}");
        assert!(
            !ctx.root.join("a.txt").exists()
                || std::fs::read_to_string(ctx.root.join("a.txt")).unwrap() == "a\n"
        );
        assert!(writer.submit(WriteJob::CherryPick {
            repo: ctx.clone(),
            oid: feature_commit.clone(),
            mainline: None,
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(
            completion.label.starts_with("cherry-picked "),
            "{completion:?}"
        );

        // Detached checkout succeeds with the short SHA in the label.
        assert!(writer.submit(WriteJob::CheckoutDetached {
            repo: ctx.clone(),
            oid: feature_commit.clone(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            completion.label,
            format!("checked out {} (detached)", short_oid(&feature_commit))
        );
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "HEAD"
        );
    }

    #[test]
    fn continue_and_abort_dialogs_confirm_and_cancel_writes_nothing() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(ctx.root.join("a.txt"), "feature\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "feature change"]);
        let feature = Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        std::fs::write(ctx.root.join("a.txt"), "main\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "main change"]);

        let continue_request = continue_confirmation(InProgressKind::CherryPick);
        assert!(!continue_request.danger, "{continue_request:?}");
        assert!(
            continue_request.title.contains("Continue"),
            "{continue_request:?}"
        );
        let abort_request = abort_confirmation(InProgressKind::CherryPick);
        assert!(abort_request.danger, "abort must be a danger dialog");
        assert!(abort_request.title.contains("Abort"), "{abort_request:?}");

        let err = write::cherry_pick(&ctx, &feature, None).expect_err("cherry-pick conflict");
        assert!(matches!(
            err,
            rex_explorer_core::git::GitError::Conflict { .. }
        ));
        assert!(in_progress::detect(&ctx).is_some());

        let cancel = fake_rex(
            tmp.path(),
            "#!/bin/sh\nprintf '{\"confirmed\":false,\"why\":\"cancelled\"}\\n'\n",
        );
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        for job in [
            DialogJob::ContinueOperation {
                repo: ctx.clone(),
                kind: InProgressKind::CherryPick,
            },
            DialogJob::AbortOperation {
                repo: ctx.clone(),
                kind: InProgressKind::CherryPick,
            },
        ] {
            let outcome = run_dialog_job_with_bin(cancel.to_str().unwrap(), "session:s", job);
            assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
            finish_dialog(&mut state, outcome, &writer, Instant::now());
            assert!(
                writer.recv_timeout(Duration::from_millis(100)).is_err(),
                "cancelled continue/abort must not write"
            );
            assert!(
                in_progress::detect(&ctx).is_some(),
                "cancelled dialog leaves the operation in place"
            );
        }

        let yes = fake_rex(tmp.path(), "#!/bin/sh\nprintf '{\"confirmed\":true}\\n'\n");
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::AbortOperation {
                repo: ctx.clone(),
                kind: InProgressKind::CherryPick,
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::AbortOperation { .. }),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "aborted cherry-pick");
        finish_write(&mut state, completion, Instant::now());
        assert!(in_progress::detect(&ctx).is_none());
        assert_eq!(git_stdout(&ctx.root, &["status", "--porcelain"]), "");

        // Conflict again, resolve, and continue.
        let _ = write::cherry_pick(&ctx, &feature, None).expect_err("conflict");
        let head_before = git_stdout(&ctx.root, &["rev-parse", "HEAD"]);
        std::fs::write(ctx.root.join("a.txt"), "resolved\n").unwrap();
        write::stage(&ctx, &[RepoPath::new("a.txt").unwrap()]).unwrap();
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::ContinueOperation {
                repo: ctx.clone(),
                kind: InProgressKind::CherryPick,
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::ContinueOperation { .. }),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "continued cherry-pick");
        assert!(in_progress::detect(&ctx).is_none());
        assert_ne!(git_stdout(&ctx.root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "resolved\n"
        );
    }

    #[test]
    fn skip_write_job_skips_empty_cherry_pick() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "add b"]);
        let feature = Oid::new(git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim()).unwrap();
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        write::cherry_pick(&ctx, &feature, None).unwrap();
        let err = write::cherry_pick(&ctx, &feature, None).expect_err("already applied");
        assert!(
            matches!(err, rex_explorer_core::git::GitError::Empty { .. }),
            "expected Empty, got {err:?}"
        );

        let writer = GitWriter::spawn();
        assert!(writer.submit(WriteJob::SkipOperation {
            repo: ctx.clone(),
            kind: InProgressKind::CherryPick,
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "skipped cherry-pick");
        assert!(in_progress::detect(&ctx).is_none());
    }

    #[test]
    fn lock_key_is_the_common_git_dir_across_worktrees() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let linked = tmp.path().join("linked");
        add_worktree(&ctx, &linked, NewWorktree::NewBranch("linked".into())).unwrap();
        let linked_ctx = discover(&linked).unwrap();
        assert_eq!(
            repo_lock_path(&ctx.root),
            repo_lock_path(&linked_ctx.root),
            "two worktrees of one repo share the lock"
        );

        lock::ensure_private_dir(&socket::runtime_dir()).unwrap();
        let _held = lock::acquire(&repo_lock_path(&ctx.root), Duration::from_millis(0)).unwrap();
        std::fs::write(linked.join("b.txt"), "b\n").unwrap();
        let blocked = run_locked(WriteJob::Stage {
            repo: linked_ctx,
            paths: vec![RepoPath::new("b.txt").unwrap()],
        });
        assert_eq!(
            blocked,
            Err(WriteError::Message(LOCK_HELD_MESSAGE.to_string()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn txtbsy_retry_uses_exponential_backoff_under_a_one_second_cap() {
        let mut sleeps = Vec::new();
        let error = retry_with_txtbsy::<()>(
            || Err(std::io::Error::from_raw_os_error(26)),
            |delay| sleeps.push(delay),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(26));
        let expected: Vec<Duration> = [10u64, 20, 40, 80, 160, 320]
            .into_iter()
            .map(Duration::from_millis)
            .collect();
        assert_eq!(sleeps, expected);
        assert!(sleeps.iter().sum::<Duration>() <= Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn txtbsy_retry_does_not_sleep_for_other_errors() {
        let mut sleeps = Vec::new();
        let error = retry_with_txtbsy::<()>(
            || Err(std::io::Error::from_raw_os_error(13)),
            |delay| sleeps.push(delay),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(13));
        assert!(sleeps.is_empty());
    }

    fn bare_remote(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        git_ok(path, &["init", "-q", "--bare", "-b", "main"]);
    }

    fn commit_file(dir: &Path, file: &str, content: &str, message: &str) {
        std::fs::write(dir.join(file), content).unwrap();
        git_ok(dir, &["add", "--", file]);
        git_ok(dir, &["commit", "-q", "-m", message]);
    }

    struct SyncFixture {
        tmp: tempfile::TempDir,
        bare: PathBuf,
        updater: PathBuf,
        worker: PathBuf,
    }

    impl SyncFixture {
        fn new() -> Option<Self> {
            if !git_available() {
                return None;
            }
            let tmp = tempfile::tempdir().unwrap();
            let bare = tmp.path().join("origin.git");
            bare_remote(&bare);
            let updater = tmp.path().join("updater");
            std::fs::create_dir_all(&updater).unwrap();
            git_ok(&updater, &["init", "-q", "-b", "main"]);
            git_ok(&updater, &["config", "user.name", "Test"]);
            git_ok(&updater, &["config", "user.email", "test@example.com"]);
            git_ok(&updater, &["config", "commit.gpgsign", "false"]);
            commit_file(&updater, "a.txt", "a\n", "init");
            git_ok(
                &updater,
                &["remote", "add", "origin", bare.to_str().unwrap()],
            );
            git_ok(&updater, &["push", "-q", "-u", "origin", "main"]);
            let worker = tmp.path().join("worker");
            git_ok(
                tmp.path(),
                &[
                    "clone",
                    "-q",
                    bare.to_str().unwrap(),
                    worker.to_str().unwrap(),
                ],
            );
            git_ok(&worker, &["config", "user.name", "Test"]);
            git_ok(&worker, &["config", "user.email", "test@example.com"]);
            git_ok(&worker, &["config", "commit.gpgsign", "false"]);
            Some(Self {
                tmp,
                bare,
                updater,
                worker,
            })
        }

        fn commit_upstream(&self, file: &str, content: &str, message: &str) {
            commit_file(&self.updater, file, content, message);
            git_ok(&self.updater, &["push", "-q", "origin", "main"]);
        }
    }

    #[test]
    fn writer_runs_fetch_pull_push_and_surfaces_dirty_pull_files() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        let writer = GitWriter::spawn();
        fixture.commit_upstream("b.txt", "b\n", "upstream commit");
        let ctx = discover(&fixture.worker).unwrap();
        let mut state = test_state(ctx.clone());
        let now = Instant::now();

        submit_write(
            &mut state,
            &writer,
            WriteJob::Fetch {
                repo: ctx.clone(),
                remote: Some("origin".into()),
                cancel: None,
            },
            now,
        )
        .unwrap();
        let fetched = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(fetched.result.is_ok(), "{fetched:?}");
        assert_eq!(fetched.label, "fetched origin");
        finish_write(&mut state, fetched, now);
        assert_eq!(state.repo.upstream.as_ref().map(|u| u.behind), Some(1));

        // Dirty worktree refused by git keeps git's file list visible.
        std::fs::write(fixture.worker.join("b.txt"), "dirty\n").unwrap();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Pull {
                repo: ctx.clone(),
                strategy: PullStrategy::FastForward,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let dirty = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = dirty.result.as_ref().expect_err("dirty pull refused");
        assert!(error.contains("b.txt"), "file list missing: {error}");
        assert!(
            error.contains("files:") || error.contains("overwritten"),
            "git message missing: {error}"
        );
        finish_write(&mut state, dirty, now);
        std::fs::remove_file(fixture.worker.join("b.txt")).unwrap();

        submit_write(
            &mut state,
            &writer,
            WriteJob::Pull {
                repo: ctx.clone(),
                strategy: PullStrategy::FastForward,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let pulled = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(pulled.result.is_ok(), "{pulled:?}");
        assert_eq!(pulled.label, "pulled (fast-forward)");
        finish_write(&mut state, pulled, now);
        assert!(fixture.worker.join("b.txt").is_file());

        commit_file(&fixture.worker, "c.txt", "c\n", "local commit");
        submit_write(
            &mut state,
            &writer,
            WriteJob::Push {
                repo: ctx.clone(),
                remote: None,
                destination: None,
                set_upstream: false,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let pushed = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(pushed.result.is_ok(), "{pushed:?}");
        assert_eq!(pushed.label, "pushed main to origin");
        finish_write(&mut state, pushed, now);
        let bare_head = git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"])
            .trim()
            .to_string();
        let worker_head = git_stdout(&fixture.worker, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        assert_eq!(bare_head, worker_head);

        // Rejected non-fast-forward: surface git's message, never force.
        git_ok(
            &fixture.updater,
            &["pull", "-q", "--ff-only", "origin", "main"],
        );
        fixture.commit_upstream("d.txt", "d\n", "remote moved");
        commit_file(&fixture.worker, "e.txt", "e\n", "local commit 2");
        submit_write(
            &mut state,
            &writer,
            WriteJob::Push {
                repo: ctx.clone(),
                remote: None,
                destination: None,
                set_upstream: false,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let rejected = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let message = rejected.result.as_ref().expect_err("remote ahead");
        assert!(message.contains("pull"), "{message}");
        assert!(
            message.contains("rejected")
                || message.contains("fetch first")
                || message.contains("non-fast-forward"),
            "{message}"
        );
        finish_write(&mut state, rejected, now);
        let still_remote = git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"])
            .trim()
            .to_string();
        assert_ne!(still_remote, worker_head, "remote was not force-updated");
    }

    #[test]
    fn pull_reports_autostash_conflict_as_red_notice() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        git_ok(&fixture.worker, &["config", "merge.autoStash", "true"]);
        fixture.commit_upstream("a.txt", "remote\n", "remote change");
        std::fs::write(fixture.worker.join("a.txt"), "local\n").unwrap();
        let ctx = discover(&fixture.worker).unwrap();
        let mut state = test_state(ctx.clone());
        let writer = GitWriter::spawn();
        let now = Instant::now();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Pull {
                repo: ctx.clone(),
                strategy: PullStrategy::FastForward,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let message = completion
            .result
            .as_ref()
            .expect_err("autostash conflict must be reported");
        assert!(
            message.contains("pulled, but your stashed changes conflict"),
            "{message}"
        );
        assert!(message.contains("stash list"), "{message}");
        finish_write(&mut state, completion, now);
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|result| !result.ok),
            "notice must be an error (red)"
        );
        let status = rex_explorer_core::git::status::status(&ctx).unwrap();
        assert_eq!(status.conflicted.len(), 1);
    }

    #[test]
    fn diverged_pull_follow_up_dialog_rebases_cleanly() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        fixture.commit_upstream("u.txt", "u\n", "remote change");
        commit_file(&fixture.worker, "w.txt", "w\n", "local change");
        let ctx = discover(&fixture.worker).unwrap();
        let mut state = test_state(ctx.clone());
        let writer = GitWriter::spawn();
        let now = Instant::now();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Pull {
                repo: ctx.clone(),
                strategy: PullStrategy::FastForward,
                cancel: None,
            },
            now,
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            completion.result,
            Err("Branch has diverged: 1 ahead, 1 behind".to_string())
        );
        assert_eq!(
            completion.follow_up,
            Some(WriteFollowUp::PullDiverged {
                ahead: 1,
                behind: 1
            })
        );
        finish_write(&mut state, completion, now);
        assert_eq!(state.op.pending_pull_diverged, Some((1, 1)));
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|result| !result.ok && result.message.contains("diverged"))
        );

        let tmp = tempfile::tempdir().unwrap();
        let rex = fake_rex(
            tmp.path(),
            "#!/bin/sh\ncase \" $* \" in\n  *explorer_git_pick*) printf '{\"id\":\"rebase\"}\\n';;\n  *) exit 1 ;;\nesac\n",
        );
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::PullDiverged {
                repo: ctx.clone(),
                ahead: 1,
                behind: 1,
            },
        );
        finish_dialog(&mut state, outcome, &writer, now);
        let pulled = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(pulled.result.is_ok(), "{pulled:?}");
        assert_eq!(pulled.label, "pulled (rebase)");
        let subjects = git_stdout(&fixture.worker, &["log", "-2", "--format=%s"]);
        assert_eq!(
            subjects.lines().collect::<Vec<_>>(),
            vec!["local change", "remote change"]
        );
    }

    #[test]
    fn conflicting_rebase_and_merge_pull_show_banner() {
        for (strategy, expected_kind) in [
            (PullStrategy::Rebase, InProgressKind::Rebase),
            (PullStrategy::Merge, InProgressKind::Merge),
        ] {
            let Some(fixture) = SyncFixture::new() else {
                return;
            };
            std::fs::write(fixture.updater.join("a.txt"), "remote\n").unwrap();
            git_ok(&fixture.updater, &["add", "a.txt"]);
            git_ok(&fixture.updater, &["commit", "-q", "-m", "remote change"]);
            git_ok(&fixture.updater, &["push", "-q", "origin", "main"]);
            std::fs::write(fixture.worker.join("a.txt"), "local\n").unwrap();
            git_ok(&fixture.worker, &["add", "a.txt"]);
            git_ok(&fixture.worker, &["commit", "-q", "-m", "local change"]);

            let ctx = discover(&fixture.worker).unwrap();
            let mut state = test_state(ctx.clone());
            let writer = GitWriter::spawn();
            let now = Instant::now();
            submit_write(
                &mut state,
                &writer,
                WriteJob::Pull {
                    repo: ctx.clone(),
                    strategy,
                    cancel: None,
                },
                now,
            )
            .unwrap();
            let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(
                completion.result.is_err(),
                "{strategy:?}: conflict must fail: {completion:?}"
            );
            finish_write(&mut state, completion, now);
            let operation = in_progress::detect(&state.repo).expect("in-progress state");
            assert_eq!(operation.kind, expected_kind, "{strategy:?}");
            state.in_progress = crate::git_workspace::state::InProgressState {
                kind: Some(operation.kind),
                conflicts: Some(1),
                empty: false,
                generation: Some(state.generation),
                loading: false,
            };
            let frame = crate::git_workspace::render::render_frame(&state, 80, 20, false);
            let expected = format!("{} in progress", expected_kind.label());
            assert!(frame.contains(&expected), "{strategy:?}: {frame}");
            assert!(frame.contains("Continue"), "{strategy:?}: {frame}");
            assert!(frame.contains("Abort"), "{strategy:?}: {frame}");
            let _ = fixture.tmp;
        }
    }

    #[test]
    fn push_dialog_offers_set_upstream_and_picks_remote() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first.git");
        let second = tmp.path().join("second.git");
        bare_remote(&first);
        bare_remote(&second);
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "Test"]);
        git_ok(&repo, &["config", "user.email", "test@example.com"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        commit_file(&repo, "a.txt", "a\n", "init");
        git_ok(&repo, &["remote", "add", "alpha", first.to_str().unwrap()]);
        git_ok(
            &repo,
            &["remote", "add", "upstream", second.to_str().unwrap()],
        );
        let ctx = discover(&repo).unwrap();
        let mut state = test_state(ctx.clone());
        let writer = GitWriter::spawn();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("rex-args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":\"upstream\"}}\\n';;\n  *explorer_git_confirm*) printf '{{\"confirmed\":true}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let rex = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx.clone() },
        );
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Push {
                    remote: Some(remote),
                    set_upstream: true,
                    ..
                } if remote == "upstream"
            ),
            "{outcome:?}"
        );
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(
            completion.label.contains("pushed main to upstream"),
            "{completion:?}"
        );
        assert!(
            git_stdout(&second, &["rev-parse", "refs/heads/main"])
                .trim()
                .len()
                == 40
        );
        assert!(!first.join("refs/heads/main").exists());
        finish_write(&mut state, completion, now);
        assert!(
            state.repo.upstream.is_some(),
            "upstream refreshed after push"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("Push main to upstream and set it as upstream"),
            "confirm dialog must name the remote: {logged}"
        );

        // Cancelling the remote picker writes nothing.
        let cancel_dir = tempfile::tempdir().unwrap();
        let cancel_rex = fake_rex(
            cancel_dir.path(),
            "#!/bin/sh\nprintf '{\"id\":null,\"why\":\"cancelled\"}\\n'\n",
        );
        let cancelled = run_dialog_job_with_bin(
            cancel_rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx.clone() },
        );
        assert!(
            matches!(cancelled, DialogOutcome::Cancelled),
            "{cancelled:?}"
        );
    }

    #[test]
    fn push_dialog_names_branch_push_remote_in_confirm_and_notice() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        let backup = fixture.tmp.path().join("backup.git");
        bare_remote(&backup);
        git_ok(
            &fixture.worker,
            &["remote", "add", "backup", backup.to_str().unwrap()],
        );
        commit_file(&fixture.worker, "w.txt", "w\n", "local");
        git_ok(
            &fixture.worker,
            &["config", "branch.main.pushRemote", "backup"],
        );
        let ctx = discover(&fixture.worker).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("rex-args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_confirm*) printf '{{\"confirmed\":true}}\\n';;\n  *explorer_git_pick*) exit 2 ;;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let rex = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx.clone() },
        );
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Push {
                    remote: Some(remote),
                    set_upstream: true,
                    ..
                } if remote == "backup"
            ),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("Push main to backup and set it as upstream"),
            "confirm must name the resolved pushRemote: {logged}"
        );
        let mut state = test_state(ctx);
        let writer = GitWriter::spawn();
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(
            completion.label.contains("pushed main to backup"),
            "success notice must name the resolved pushRemote: {completion:?}"
        );
        assert_eq!(
            git_stdout(&backup, &["rev-parse", "refs/heads/main"])
                .trim()
                .len(),
            40
        );
    }

    fn feature_tracking_main(fixture: &SyncFixture) {
        git_ok(&fixture.worker, &["config", "push.default", "simple"]);
        git_ok(&fixture.worker, &["checkout", "-q", "-b", "feat"]);
        git_ok(
            &fixture.worker,
            &["branch", "--set-upstream-to=origin/main", "feat"],
        );
        commit_file(&fixture.worker, "f.txt", "f\n", "feature");
    }

    #[test]
    fn push_dialog_offers_new_branch_or_upstream_and_cancel() {
        // Choice 1: push feat to a new branch origin/feat and set upstream.
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        feature_tracking_main(&fixture);
        let main_before = git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"]);
        let local = git_stdout(&fixture.worker, &["rev-parse", "HEAD"]);
        let ctx = discover(&fixture.worker).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("rex-args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":\"new\"}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let rex = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx.clone() },
        );
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Push {
                    remote: Some(remote),
                    destination: Some(destination),
                    set_upstream: true,
                    ..
                } if remote == "origin" && destination == "feat"
            ),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("Push feat to a new branch origin/feat"),
            "new-branch option must be offered: {logged}"
        );
        assert!(
            logged.contains("Push feat into origin/main"),
            "upstream option must be offered: {logged}"
        );
        assert!(
            logged.find("new branch origin/feat").unwrap()
                < logged.find("into origin/main").unwrap(),
            "new branch must be first by default: {logged}"
        );
        let mut state = test_state(ctx);
        let writer = GitWriter::spawn();
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            git_stdout(&fixture.bare, &["rev-parse", "refs/heads/feat"]).trim(),
            local.trim()
        );
        assert_eq!(
            git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"]),
            main_before,
            "main must stay untouched"
        );
        assert_eq!(
            git_stdout(
                &fixture.worker,
                &["config", "--local", "--get", "branch.feat.merge"]
            )
            .trim(),
            "refs/heads/feat"
        );

        // Choice 2: push feat into the differently named upstream origin/main.
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        feature_tracking_main(&fixture);
        let local = git_stdout(&fixture.worker, &["rev-parse", "HEAD"]);
        let ctx = discover(&fixture.worker).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let rex = fake_rex(
            rex_dir.path(),
            "#!/bin/sh\ncase \" $* \" in\n  *explorer_git_pick*) printf '{\"id\":\"upstream\"}\\n';;\n  *) exit 1 ;;\nesac\n",
        );
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx.clone() },
        );
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Push {
                    remote: Some(remote),
                    destination: Some(destination),
                    set_upstream: false,
                    ..
                } if remote == "origin" && destination == "main"
            ),
            "{outcome:?}"
        );
        let mut state = test_state(ctx);
        let writer = GitWriter::spawn();
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"]).trim(),
            local.trim()
        );
        assert!(
            !fixture.bare.join("refs/heads/feat").exists(),
            "must not create a same-named remote branch"
        );

        // Cancel: writes nothing.
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        feature_tracking_main(&fixture);
        let main_before = git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"]);
        let ctx = discover(&fixture.worker).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let rex = fake_rex(
            rex_dir.path(),
            "#!/bin/sh\nprintf '{\"id\":null,\"why\":\"cancelled\"}\\n'\n",
        );
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert_eq!(
            git_stdout(&fixture.bare, &["rev-parse", "refs/heads/main"]),
            main_before
        );
        assert!(!fixture.bare.join("refs/heads/feat").exists());
    }

    #[test]
    fn push_dialog_respects_push_default_upstream_order() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        feature_tracking_main(&fixture);
        git_ok(&fixture.worker, &["config", "push.default", "upstream"]);
        let ctx = discover(&fixture.worker).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("rex-args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":null,\"why\":\"cancelled\"}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let rex = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            rex.to_str().unwrap(),
            "session:s",
            DialogJob::Push { repo: ctx },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.find("into origin/main").unwrap()
                < logged.find("new branch origin/feat").unwrap(),
            "push.default=upstream must put the upstream choice first without skipping the picker: {logged}"
        );
    }

    #[test]
    fn fetch_dialog_picks_remote_or_all_and_skips_pick_when_unambiguous() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first.git");
        let second = tmp.path().join("second.git");
        bare_remote(&first);
        bare_remote(&second);
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "Test"]);
        git_ok(&repo, &["config", "user.email", "test@example.com"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        commit_file(&repo, "a.txt", "a\n", "init");
        git_ok(&repo, &["remote", "add", "origin", first.to_str().unwrap()]);
        git_ok(
            &repo,
            &["remote", "add", "upstream", second.to_str().unwrap()],
        );
        let ctx = discover(&repo).unwrap();
        let rex_dir = tempfile::tempdir().unwrap();
        let all_rex = fake_rex(
            rex_dir.path(),
            "#!/bin/sh\nprintf '{\"id\":\"__all__\"}\\n'\n",
        );
        let outcome = run_dialog_job_with_bin(
            all_rex.to_str().unwrap(),
            "session:s",
            DialogJob::Fetch { repo: ctx.clone() },
        );
        assert!(
            matches!(outcome, DialogOutcome::Fetch { remote: None, .. }),
            "{outcome:?}"
        );
        let pick_rex = fake_rex(
            rex_dir.path(),
            "#!/bin/sh\nprintf '{\"id\":\"origin\"}\\n'\n",
        );
        let outcome = run_dialog_job_with_bin(
            pick_rex.to_str().unwrap(),
            "session:s",
            DialogJob::Fetch { repo: ctx.clone() },
        );
        assert!(
            matches!(&outcome, DialogOutcome::Fetch { remote: Some(r), .. } if r == "origin"),
            "{outcome:?}"
        );

        git_ok(&repo, &["remote", "remove", "upstream"]);
        let ctx = discover(&repo).unwrap();
        let never_rex = fake_rex(rex_dir.path(), "#!/bin/sh\nexit 1\n");
        let outcome = run_dialog_job_with_bin(
            never_rex.to_str().unwrap(),
            "session:s",
            DialogJob::Fetch { repo: ctx },
        );
        assert!(
            matches!(&outcome, DialogOutcome::Fetch { remote: Some(r), .. } if r == "origin"),
            "single remote needs no picker: {outcome:?}"
        );
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cancel_running_fetch_kills_process_group_and_restores_footer() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "Test"]);
        git_ok(&repo, &["config", "user.email", "test@example.com"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        commit_file(&repo, "a.txt", "a\n", "init");
        git_ok(
            &repo,
            &["remote", "add", "origin", "ssh://example.invalid/repo.git"],
        );
        let pid_file = tmp.path().join("ssh-child.pid");
        let fake_ssh = tmp.path().join("fake-ssh");
        write_script(
            &fake_ssh,
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        );
        let previous = std::env::var_os("GIT_SSH_COMMAND");
        // SAFETY: test-only env mutation, restored below.
        unsafe {
            std::env::set_var("GIT_SSH_COMMAND", &fake_ssh);
        }
        let result = std::panic::catch_unwind(|| {
            let ctx = discover(&repo).unwrap();
            let mut state = test_state(ctx.clone());
            let writer = GitWriter::spawn();
            let now = Instant::now();
            submit_write(
                &mut state,
                &writer,
                WriteJob::Fetch {
                    repo: ctx,
                    remote: Some("origin".into()),
                    cancel: None,
                },
                now,
            )
            .unwrap();
            assert!(state.op.running);
            assert_eq!(state.op.active_notice(), Some(FETCHING_NOTICE));
            assert!(state.op.cancel.is_some());
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pid_file.is_file() {
                assert!(Instant::now() < deadline, "fake ssh never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(cancel_running(&mut state), "cancel handle present");
            assert_eq!(state.op.active_notice(), Some(CANCELLING_NOTICE));
            let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(completion.result, Err("fetch cancelled".to_string()));
            finish_write(&mut state, completion, now);
            assert!(!state.op.running);
            assert!(state.op.cancel.is_none());
            assert_eq!(state.op.active_notice(), None);
            let notice = state.op.last_result.as_ref().expect("notice");
            assert!(!notice.ok);
            assert_eq!(notice.message, "fetch cancelled");
            let pid = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .to_string();
            let mut dead = false;
            for _ in 0..200 {
                let status = Command::new("kill")
                    .args(["-0", &pid])
                    .status()
                    .expect("kill spawns");
                if !status.success() {
                    dead = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(dead, "cancelled ssh child {pid} survived");
        });
        // SAFETY: restore the previous value under the same test.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("GIT_SSH_COMMAND", value),
                None => std::env::remove_var("GIT_SSH_COMMAND"),
            }
        }
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn amend_dialog_prefills_head_message_and_writer_reports_old_new_short_shas() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let info = write::amend_info(&ctx).unwrap().expect("born HEAD");
        assert_eq!(info.message, "init");
        let request = amend_input_request(&info);
        assert_eq!(request.value.as_deref(), Some("init"));
        let log = tmp.path().join("args.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_input "*) printf '%s\n' '{{"text":"feat: amended"}}' ;;
  *" explorer_git_confirm "*) printf '%s\n' '{{"confirmed":true}}' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Amend { repo: ctx.clone() },
        );
        let DialogOutcome::Amend {
            message, expected, ..
        } = outcome
        else {
            panic!("expected amend outcome, got {outcome:?}");
        };
        assert_eq!(message, "feat: amended");
        assert_eq!(expected, info.expectation());
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("init"),
            "input prefilled with HEAD: {logged}"
        );

        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        let now = Instant::now();
        finish_dialog(
            &mut state,
            DialogOutcome::Amend {
                repo: ctx.clone(),
                message,
                expected: expected.clone(),
            },
            &writer,
            now,
        );
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        let new_head = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let old_short: String = expected.head.as_str().chars().take(7).collect();
        let new_short: String = new_head.chars().take(7).collect();
        assert!(
            completion
                .label
                .contains(&format!("amended {old_short} → {new_short}")),
            "{}",
            completion.label
        );
        assert!(completion.label.contains("reflog"), "{}", completion.label);
        finish_write(&mut state, completion, now);
        let notice = state.op.last_result.as_ref().expect("notice");
        assert!(notice.ok);
        assert_eq!(
            git_stdout(&ctx.root, &["log", "-1", "--format=%s"]).trim(),
            "feat: amended"
        );
        assert_eq!(
            git_stdout(&ctx.root, &["log", "-1", "--format=%an"]).trim(),
            "Test",
            "author kept"
        );
    }

    #[test]
    fn commit_picker_offers_new_then_amend_and_amend_includes_staged_files() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        let info = write::amend_info(&ctx).unwrap().unwrap();
        let choice = commit_choice_request(&info);
        assert_eq!(
            choice
                .options
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["new", "amend"]
        );
        assert_eq!(choice.options[0].1, "New commit");
        assert!(
            choice.options[1]
                .1
                .starts_with(&format!("Amend {} init", short_oid(&info.head))),
            "{:?}",
            choice.options[1]
        );
        let script = r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '%s\n' '{"id":"amend"}' ;;
  *" explorer_git_input "*) printf '%s\n' '{"text":"amended with b"}' ;;
  *" explorer_git_confirm "*) printf '%s\n' '{"confirmed":true}' ;;
  *) exit 1 ;;
esac
"#;
        let bin = fake_rex(tmp.path(), script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Commit { repo: ctx.clone() },
        );
        let DialogOutcome::Amend {
            message, expected, ..
        } = outcome
        else {
            panic!("expected amend outcome, got {outcome:?}");
        };
        assert_eq!(message, "amended with b");
        assert_eq!(expected, info.expectation());
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        finish_dialog(
            &mut state,
            DialogOutcome::Amend {
                repo: ctx.clone(),
                message,
                expected: expected.clone(),
            },
            &writer,
            Instant::now(),
        );
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            git_stdout(&ctx.root, &["rev-list", "--count", "HEAD"]).trim(),
            "1",
            "amended rather than a new commit"
        );
        let files = git_stdout(&ctx.root, &["show", "--name-only", "--format=", "HEAD"]);
        assert!(files.contains("b.txt"), "{files}");
        assert_eq!(git_stdout(&ctx.root, &["status", "--porcelain"]).trim(), "");
    }

    #[test]
    fn amend_writer_aborts_on_moved_head_pushed_head_hook_failure_and_empty_message() {
        if !git_available() {
            return;
        }
        // Moved HEAD.
        let (_tmp, ctx) = test_repo();
        let expected = write::amend_info(&ctx).unwrap().unwrap().expectation();
        git_ok(&ctx.root, &["commit", "--allow-empty", "-q", "-m", "moved"]);
        let moved_head = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        let now = Instant::now();
        finish_dialog(
            &mut state,
            DialogOutcome::Amend {
                repo: ctx.clone(),
                message: "stale".into(),
                expected,
            },
            &writer,
            now,
        );
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("HEAD changed, confirm again".to_string())
        );
        finish_write(&mut state, completion, now);
        let notice = state.op.last_result.as_ref().unwrap();
        assert!(!notice.ok);
        assert_eq!(notice.message, "HEAD changed, confirm again");
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            moved_head
        );

        // Pushed between dialog and write.
        let expected = write::amend_info(&ctx).unwrap().unwrap().expectation();
        git_ok(
            &ctx.root,
            &[
                "update-ref",
                "refs/remotes/origin/main",
                expected.head.as_str(),
            ],
        );
        finish_dialog(
            &mut state,
            DialogOutcome::Amend {
                repo: ctx.clone(),
                message: "pushed".into(),
                expected: expected.clone(),
            },
            &writer,
            now,
        );
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("already pushed — amending would require a force push".to_string())
        );
        finish_write(&mut state, completion, now);
        assert_eq!(
            state.op.last_result.as_ref().unwrap().message,
            "already pushed — amending would require a force push"
        );
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            moved_head
        );

        // Empty message and hook failure on a clean unpushed HEAD.
        let (_tmp, ctx) = test_repo();
        let expected = write::amend_info(&ctx).unwrap().unwrap().expectation();
        let before = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        assert!(writer.submit(WriteJob::Amend {
            repo: ctx.clone(),
            message: "   ".into(),
            expected: expected.clone(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("commit message is empty".to_string())
        );
        let hook = ctx.root.join(".git/hooks/commit-msg");
        write_script(&hook, "#!/bin/sh\necho 'hook rejects amend' >&2\nexit 1\n");
        assert!(writer.submit(WriteJob::Amend {
            repo: ctx.clone(),
            message: "should fail".into(),
            expected,
        }));
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        let error = completion.result.expect_err("hook failure");
        assert!(error.contains("hook rejects amend"), "{error}");
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            before,
            "HEAD unchanged after failures"
        );

        // Staged set changed after the dialog.
        let (_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        git_ok(&ctx.root, &["add", "b.txt"]);
        let expected = write::amend_info(&ctx).unwrap().unwrap().expectation();
        std::fs::write(ctx.root.join("c.txt"), "c\n").unwrap();
        git_ok(&ctx.root, &["add", "c.txt"]);
        let before = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let mut state = test_state(ctx.clone());
        finish_dialog(
            &mut state,
            DialogOutcome::Amend {
                repo: ctx.clone(),
                message: "staged changed".into(),
                expected,
            },
            &writer,
            Instant::now(),
        );
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("staged changes changed, confirm again".to_string())
        );
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            before,
            "HEAD unchanged when the staged set changed"
        );
    }

    #[test]
    fn reset_dialog_refuses_hard_when_untracked_files_would_be_overwritten() {
        if !git_available() {
            return;
        }
        let (tmp, ctx) = test_repo();
        let root = ctx.root.clone();
        let target = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        git_ok(&root, &["rm", "-q", "a.txt"]);
        commit_file(&root, "b.txt", "B\n", "remove a");
        std::fs::write(root.join("a.txt"), "untracked replacement\n").unwrap();
        let ctx = discover(&root).unwrap();
        let log = tmp.path().join("reset.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" >> {log:?}
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"hard"}}\n' ;;
  *" explorer_git_confirm "*) printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Reset {
                repo: ctx,
                oid: target,
                subject: "init".to_string(),
            },
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(!logged.contains("explorer_git_confirm"), "{logged}");
        match outcome {
            DialogOutcome::Failed(message) => {
                assert!(
                    message.contains("these untracked files would be overwritten: a.txt"),
                    "{message}"
                );
                assert!(message.ends_with(" — move them first"), "{message}");
            }
            other => panic!("expected refusal notice, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "untracked replacement\n"
        );
    }

    #[test]
    fn reset_dialog_aborts_when_tracked_file_changes_during_confirm() {
        if !git_available() {
            return;
        }
        let (tmp, ctx) = test_repo();
        let root = ctx.root.clone();
        let a = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        commit_file(&root, "b.txt", "B\n", "B");
        let b = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        let ctx = discover(&root).unwrap();
        let edited = root.join("a.txt");
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"mixed"}}\n' ;;
  *" explorer_git_confirm "*)
    printf 'changed during confirm\n' > {edited:?}
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Reset {
                repo: ctx.clone(),
                oid: a.clone(),
                subject: "init".to_string(),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::Reset { .. }),
            "{outcome:?}"
        );
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx);
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("Working tree changed — confirm again".to_string())
        );
        finish_write(&mut state, completion, now);
        let notice = state.op.last_result.as_ref().expect("notice");
        assert!(!notice.ok);
        assert_eq!(notice.message, "Working tree changed — confirm again");
        assert_eq!(
            git_stdout(&root, &["rev-parse", "HEAD"]).trim(),
            b.as_str(),
            "drifted reset must not move HEAD"
        );
        assert_eq!(
            std::fs::read_to_string(&edited).unwrap(),
            "changed during confirm\n",
            "drifted reset must not touch the work tree"
        );
    }

    #[test]
    fn reset_dialog_per_mode_confirms_and_writer_reports_previous_head() {
        if !git_available() {
            return;
        }
        for (pick_id, expected_mode, danger) in [
            ("soft", ResetMode::Soft, false),
            ("mixed", ResetMode::Mixed, false),
            ("hard", ResetMode::Hard, true),
        ] {
            let (tmp, ctx) = test_repo();
            let root = ctx.root.clone();
            let a = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
            commit_file(&root, "b.txt", "B\n", "B");
            let b = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
            std::fs::write(root.join("a.txt"), "A edited\n").unwrap();
            std::fs::write(root.join("b.txt"), "B edited\n").unwrap();
            git_ok(&root, &["add", "b.txt"]);
            std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
            let ctx = discover(&root).unwrap();

            let log = tmp.path().join("args.log");
            let script = format!(
                r#"#!/bin/sh
printf '%s\n' "$@" >> {log:?}
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"{pick_id}"}}\n' ;;
  *" explorer_git_confirm "*) printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
            );
            let bin = fake_rex(tmp.path(), &script);
            let outcome = run_dialog_job_with_bin(
                bin.to_str().unwrap(),
                "session:s",
                DialogJob::Reset {
                    repo: ctx.clone(),
                    oid: a.clone(),
                    subject: "B subject".to_string(),
                },
            );
            let logged = std::fs::read_to_string(&log).unwrap();
            for explanation in [
                "Soft — keep changes staged",
                "Mixed — keep changes unstaged",
                "Hard — discard all tracked changes",
            ] {
                assert!(logged.contains(explanation), "{pick_id}: {logged}");
            }
            assert!(
                logged.contains("1 commit leaves the branch"),
                "{pick_id}: {logged}"
            );
            assert_eq!(
                logged.contains("\"danger\":true"),
                danger,
                "{pick_id}: {logged}"
            );
            if danger {
                assert!(
                    logged.contains("Hard discards changes in 2 files (1 staged, 1 unstaged)"),
                    "{logged}"
                );
                assert!(logged.contains("untracked files are kept"), "{logged}");
            }
            let (mode, target, fingerprint) = match outcome {
                DialogOutcome::Reset {
                    repo: _,
                    mode,
                    target,
                    fingerprint,
                } => (mode, target, fingerprint),
                other => panic!("{pick_id}: expected reset outcome, got {other:?}"),
            };
            assert_eq!(mode, expected_mode);
            assert_eq!(target, a);
            assert_eq!(fingerprint.head, b);

            let writer = GitWriter::spawn();
            let mut state = test_state(ctx.clone());
            let now = Instant::now();
            finish_dialog(
                &mut state,
                DialogOutcome::Reset {
                    repo: ctx.clone(),
                    mode,
                    target: target.clone(),
                    fingerprint: fingerprint.clone(),
                },
                &writer,
                now,
            );
            let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
            let expected_label = format!(
                "Reset main to {} (was {} — find it in the reflog · open Reflog with g in Commit Graph)",
                short_oid(&a),
                short_oid(&b)
            );
            assert!(completion.result.is_ok(), "{pick_id}: {completion:?}");
            assert_eq!(completion.label, expected_label);
            finish_write(&mut state, completion, now);
            let notice = state.op.last_result.as_ref().expect("notice");
            assert!(notice.ok, "{pick_id}: {notice:?}");
            assert_eq!(notice.message, expected_label);
            assert_eq!(
                git_stdout(&root, &["rev-parse", "HEAD"]).trim(),
                a.as_str(),
                "{pick_id}: HEAD moved to target"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("u.txt")).unwrap(),
                "untracked\n",
                "{pick_id}: untracked file survives"
            );
        }
    }

    #[test]
    fn commit_menu_routes_to_reset_and_stale_head_aborts_with_notice() {
        if !git_available() {
            return;
        }
        // Graph row menu: pick reset, then soft, then confirm.
        let (tmp, ctx) = test_repo();
        let root = ctx.root.clone();
        commit_file(&root, "b.txt", "B\n", "B");
        let a =
            Oid::new(git_stdout(&root, &["rev-list", "--max-parents=0", "HEAD"]).trim()).unwrap();
        let b = Oid::new(git_stdout(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        let ctx = discover(&root).unwrap();
        let log = tmp.path().join("menu.log");
        let count = tmp.path().join("menu.count");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" >> {log:?}
n=$(cat {count:?} 2>/dev/null || echo 0)
n=$((n+1))
echo "$n" > {count:?}
case " $* " in
  *" explorer_git_pick "*)
    if [ "$n" = 1 ]; then printf '{{"id":"reset"}}\n'; else printf '{{"id":"soft"}}\n'; fi ;;
  *" explorer_git_confirm "*) printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CommitMenu {
                repo: ctx.clone(),
                oid: a.clone(),
                subject: "B subject".to_string(),
            },
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Reset current branch to here…"), "{logged}");
        assert!(logged.contains("Soft — keep changes staged"), "{logged}");
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Reset {
                    mode: ResetMode::Soft,
                    target,
                    fingerprint,
                    ..
                } if target == &a && fingerprint.head == b
            ),
            "{outcome:?}"
        );

        // HEAD moves while the confirm dialog is open: the write aborts with
        // a notice instead of resetting the new HEAD.
        let (tmp2, ctx2) = test_repo();
        let root2 = ctx2.root.clone();
        commit_file(&root2, "b.txt", "B\n", "B");
        let a2 =
            Oid::new(git_stdout(&root2, &["rev-list", "--max-parents=0", "HEAD"]).trim()).unwrap();
        let ctx2 = discover(&root2).unwrap();
        let script = format!(
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"mixed"}}\n' ;;
  *" explorer_git_confirm "*)
    git -C {root2:?} -c user.name=Test -c user.email=test@example.com -c commit.gpgsign=false commit -q --allow-empty -m moved
    printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp2.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::Reset {
                repo: ctx2.clone(),
                oid: a2.clone(),
                subject: "B subject".to_string(),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::Reset { .. }),
            "{outcome:?}"
        );
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx2.clone());
        let now = Instant::now();
        finish_dialog(&mut state, outcome, &writer, now);
        let completion = writer.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(
            completion.result,
            Err("HEAD changed, confirm again".to_string())
        );
        finish_write(&mut state, completion, now);
        let notice = state.op.last_result.as_ref().expect("notice");
        assert!(!notice.ok);
        assert_eq!(notice.message, "HEAD changed, confirm again");
        assert_ne!(
            git_stdout(&root2, &["rev-parse", "HEAD"]).trim(),
            a2.as_str(),
            "stale reset must not move HEAD"
        );
    }

    #[test]
    fn amend_confirmation_says_when_staged_changes_join_and_warns_detached() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        for (file, content) in [
            ("b.txt", "b\n"),
            ("c.txt", "c\n"),
            ("d.txt", "d\n"),
            ("e.txt", "e\n"),
        ] {
            std::fs::write(ctx.root.join(file), content).unwrap();
        }
        git_ok(&ctx.root, &["add", "b.txt", "c.txt", "d.txt", "e.txt"]);
        let info = write::amend_info(&ctx).unwrap().unwrap();
        let request = amend_confirmation(&info);
        let detail = request.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("4 staged files will be added to this commit (b.txt, c.txt, d.txt"),
            "{detail}"
        );
        assert!(
            !detail.contains("e.txt"),
            "the file list is capped at 3: {detail}"
        );
        assert!(!detail.contains("Only the message changes"), "{detail}");
        assert_eq!(request.confirm, "Amend with 4 staged files");

        let (_tmp2, ctx2) = test_repo();
        let info2 = write::amend_info(&ctx2).unwrap().unwrap();
        let request2 = amend_confirmation(&info2);
        assert!(
            request2
                .detail
                .unwrap_or_default()
                .contains("Only the message changes")
        );
        assert!(
            request2.confirm.starts_with("Amend "),
            "{}",
            request2.confirm
        );

        git_ok(&ctx2.root, &["switch", "-q", "--detach", "HEAD"]);
        let info3 = write::amend_info(&ctx2).unwrap().unwrap();
        let detached = amend_confirmation(&info3).detail.unwrap_or_default();
        assert!(
            detached.contains(
                "HEAD is detached: the amended commit will be reachable only from HEAD and the reflog once you check out something else — create a branch first to keep it"
            ),
            "{detached}"
        );
    }

    #[test]
    fn amend_cancel_paths_write_nothing_and_in_progress_and_detached_are_handled() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let head_before = git_stdout(&ctx.root, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        // Cancel at input.
        let cancel_input = fake_rex(
            tmp.path(),
            "#!/bin/sh\ncase \" $* \" in\n  *\" explorer_git_input \"*) printf '%s\\n' '{\"text\":\"\",\"why\":\"cancelled\"}' ;;\n  *) printf '%s\\n' '{\"confirmed\":false,\"why\":\"cancelled\"}' ;;\nesac\n",
        );
        let outcome = run_dialog_job_with_bin(
            cancel_input.to_str().unwrap(),
            "session:s",
            DialogJob::Amend { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");

        // Cancel at confirm.
        let cancel_confirm = fake_rex(
            tmp.path(),
            "#!/bin/sh\ncase \" $* \" in\n  *\" explorer_git_input \"*) printf '%s\\n' '{\"text\":\"changed\"}' ;;\n  *) printf '%s\\n' '{\"confirmed\":false,\"why\":\"cancelled\"}' ;;\nesac\n",
        );
        let outcome = run_dialog_job_with_bin(
            cancel_confirm.to_str().unwrap(),
            "session:s",
            DialogJob::Amend { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");

        // Cancel the commit picker.
        std::fs::write(ctx.root.join("staged.txt"), "s\n").unwrap();
        git_ok(&ctx.root, &["add", "staged.txt"]);
        let cancel_pick = fake_rex(
            tmp.path(),
            "#!/bin/sh\nprintf '%s\\n' '{\"id\":null,\"why\":\"esc\"}'\n",
        );
        let outcome = run_dialog_job_with_bin(
            cancel_pick.to_str().unwrap(),
            "session:s",
            DialogJob::Commit { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert_eq!(
            git_stdout(&ctx.root, &["rev-parse", "HEAD"]).trim(),
            head_before
        );

        // Detached HEAD warns in the confirmation.
        git_ok(&ctx.root, &["switch", "-q", "--detach", "HEAD"]);
        let info = write::amend_info(&ctx).unwrap().unwrap();
        assert!(info.detached);
        let request = amend_confirmation(&info);
        let detail = request.detail.unwrap_or_default();
        assert!(detail.contains("detached"), "{detail}");

        // In-progress operation is refused before any dialog opens.
        std::fs::write(ctx.root.join(".git/CHERRY_PICK_HEAD"), info.head.as_str()).unwrap();
        let outcome = run_dialog_job_with_bin(
            cancel_input.to_str().unwrap(),
            "session:s",
            DialogJob::Amend { repo: ctx.clone() },
        );
        match outcome {
            DialogOutcome::Failed(error) => {
                assert!(error.contains("cherry-pick in progress"), "{error}");
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn patch_write_job_stages_lines_and_rejects_stale_hash() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let a = RepoPath::new("a.txt").unwrap();
        std::fs::write(ctx.root.join("a.txt"), "a\nB\n").unwrap();
        let loaded =
            rex_explorer_core::git::patch::load_patch(&ctx.root, PatchSource::Unstaged, &a)
                .unwrap();
        let selection: Vec<LineRef> = loaded.parsed.hunks[0]
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.is_change())
            .map(|(line, _)| LineRef { hunk: 0, line })
            .collect();
        assert_eq!(selection.len(), 1);
        let writer = GitWriter::spawn();
        assert!(writer.submit(WriteJob::Patch {
            repo: ctx.clone(),
            path: a.clone(),
            op: PatchOp::Stage,
            selection,
            expected_hash: loaded.hash.clone(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(completion.label.contains("staged 1 line"), "{completion:?}");
        assert_eq!(git_stdout(&ctx.root, &["show", ":a.txt"]), "a\nB\n");

        std::fs::write(ctx.root.join("a.txt"), "a\nC\n").unwrap();
        let loaded =
            rex_explorer_core::git::patch::load_patch(&ctx.root, PatchSource::Unstaged, &a)
                .unwrap();
        let selection: Vec<LineRef> = loaded.parsed.hunks[0]
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.is_change())
            .map(|(line, _)| LineRef { hunk: 0, line })
            .collect();
        std::fs::write(ctx.root.join("a.txt"), "a\nD\n").unwrap();
        assert!(writer.submit(WriteJob::Patch {
            repo: ctx.clone(),
            path: a.clone(),
            op: PatchOp::Stage,
            selection,
            expected_hash: loaded.hash,
        }));
        let stale = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(stale.result.is_err(), "{stale:?}");
        assert!(
            stale
                .result
                .as_ref()
                .unwrap_err()
                .contains("file changed, refresh and try again"),
            "{stale:?}"
        );
        assert_eq!(
            git_stdout(&ctx.root, &["show", ":a.txt"]),
            "a\nB\n",
            "stale action changes nothing"
        );
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "a\nD\n"
        );
    }

    #[test]
    fn discard_lines_confirmation_lists_lost_lines_and_cancel_writes_nothing() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = test_repo();
        let a = RepoPath::new("a.txt").unwrap();
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();
        let loaded =
            crate::diff::load_patch_diff(&ctx.root, PatchSource::Unstaged, &a, None).unwrap();
        let patch = loaded.patch.expect("patch data");
        let selection = patch.hunk_changed_lines(0);
        let request = discard_lines_confirmation(&a, &patch, &selection);
        assert!(request.danger, "discard lines is a danger confirm");
        assert_eq!(request.title, "Discard 2 lines in a.txt?");
        assert_eq!(request.confirm, "Discard 2 lines");
        let detail = request.detail.clone().unwrap();
        assert!(detail.contains("-a"), "{detail}");
        assert!(detail.contains("+changed"), "{detail}");
        assert!(
            detail.contains("removed from the file"),
            "names selected + lines: {detail}"
        );
        assert!(
            detail.contains("restored"),
            "names selected - lines: {detail}"
        );

        let bin = fake_rex(
            tmp.path(),
            "#!/bin/sh\nprintf '{\"confirmed\":false,\"why\":\"cancelled\"}\\n'\n",
        );
        let job = DialogJob::DiscardPatch {
            repo: ctx.clone(),
            path: a.clone(),
            selection: selection.clone(),
            expected_hash: patch.hash.clone(),
            request: request.clone(),
        };
        let outcome = run_dialog_job_with_bin(bin.to_str().unwrap(), "session:s", job);
        assert!(matches!(outcome, DialogOutcome::Cancelled));
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "changed\n",
            "cancelled discard changes nothing"
        );

        let bin = fake_rex(tmp.path(), "#!/bin/sh\nprintf '{\"confirmed\":true}\\n'\n");
        let job = DialogJob::DiscardPatch {
            repo: ctx.clone(),
            path: a,
            selection,
            expected_hash: patch.hash,
            request,
        };
        let outcome = run_dialog_job_with_bin(bin.to_str().unwrap(), "session:s", job);
        assert!(matches!(outcome, DialogOutcome::DiscardPatch { .. }));
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "a\n"
        );
        assert_eq!(completion.label, "discarded 2 line(s)", "{completion:?}");
    }

    #[test]
    fn branch_create_rename_delete_dialog_flows_and_cancel_paths() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("args.log");
        let make_script = |input: &str, pick: Option<&str>, confirm: bool| -> PathBuf {
            let pick_case = match pick {
                Some(id) => format!("  *explorer_git_pick*) printf '{{\"id\":\"{id}\"}}\\n';;\n"),
                None => String::new(),
            };
            let input_json = if input == "__cancel__" {
                r#"{"text":null,"why":"cancelled"}"#.to_string()
            } else {
                format!(r#"{{"text":"{input}"}}"#)
            };
            let confirm_json = if confirm {
                r#"{"confirmed":true}"#
            } else {
                r#"{"confirmed":false,"why":"cancelled"}"#
            };
            let body = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_input*) printf '{}\\n';;\n{}(  *explorer_git_confirm*) printf '{}\\n';;\n  *) exit 1 ;;\nesac\n",
                log.display(),
                input_json.replace('\'', "'\\''"),
                pick_case,
                confirm_json.replace('\'', "'\\''"),
            );
            fake_rex(rex_dir.path(), &body)
        };

        // Cancel input and invalid/existing names write nothing.
        let bin = make_script("__cancel__", Some("create"), true);
        let cancelled = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateBranch {
                repo: ctx.clone(),
                source: BranchSource::Head,
            },
        );
        assert!(matches!(cancelled, DialogOutcome::Cancelled));
        let bin = make_script("main", Some("create"), true);
        let existing = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateBranch {
                repo: ctx.clone(),
                source: BranchSource::Head,
            },
        );
        assert!(
            matches!(&existing, DialogOutcome::Failed(message) if message.contains("already exists")),
            "{existing:?}"
        );

        // Create without checkout.
        let bin = make_script("feature", Some("create"), true);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateBranch {
                repo: ctx.clone(),
                source: BranchSource::Head,
            },
        );
        assert!(
            matches!(
                outcome,
                DialogOutcome::CreateBranch {
                    checkout: false,
                    ..
                }
            ),
            "{outcome:?}"
        );
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "created branch feature");
        finish_write(&mut state, completion, Instant::now());
        assert!(
            git_stdout(&ctx.root, &["rev-parse", "--verify", "refs/heads/feature"])
                .trim()
                .len()
                == 40
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("New branch"), "{logged}");
        assert!(logged.contains("Create and check out"), "{logged}");

        // Create and check out uses the safe switch path.
        let bin = make_script("feature2", Some("checkout"), true);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateBranch {
                repo: ctx.clone(),
                source: BranchSource::Head,
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::CreateBranch { checkout: true, .. }),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            git_stdout(&ctx.root, &["symbolic-ref", "--short", "HEAD"]).trim(),
            "feature2"
        );
        git_ok(&ctx.root, &["checkout", "-q", "main"]);

        // Rename and cancel paths.
        let bin = make_script("renamed", None, true);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::RenameBranch {
                repo: ctx.clone(),
                branch: "feature".to_string(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::RenameBranch { .. }));
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(completion.label, "renamed feature to renamed");
        finish_write(&mut state, completion, Instant::now());
        assert!(
            git_stdout(&ctx.root, &["branch", "--list", "feature"])
                .trim()
                .is_empty()
        );
        let bin = make_script("main", None, true);
        let collision = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::RenameBranch {
                repo: ctx.clone(),
                branch: "renamed".to_string(),
            },
        );
        assert!(
            matches!(&collision, DialogOutcome::Failed(message) if message.contains("already exists")),
            "{collision:?}"
        );

        // Merged branch: normal confirmation; cancel writes nothing.
        let bin = make_script("", None, false);
        let cancel_delete = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::DeleteBranch {
                repo: ctx.clone(),
                branch: "feature2".to_string(),
            },
        );
        assert!(matches!(cancel_delete, DialogOutcome::Cancelled));
        assert!(
            git_stdout(&ctx.root, &["rev-parse", "--verify", "refs/heads/feature2"])
                .trim()
                .len()
                == 40
        );
        let bin = make_script("", None, true);
        let delete = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::DeleteBranch {
                repo: ctx.clone(),
                branch: "feature2".to_string(),
            },
        );
        assert!(matches!(delete, DialogOutcome::DeleteBranch { .. }));
        finish_dialog(&mut state, delete, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "deleted branch feature2");
        finish_write(&mut state, completion, Instant::now());

        // Unmerged branch: danger confirm names the commits, tip, and reflog.
        git_ok(&ctx.root, &["checkout", "-q", "-b", "risky"]);
        commit_file(&ctx.root, "r.txt", "r\n", "risky work");
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        let ctx = discover(&ctx.root).unwrap();
        let bin = make_script("", None, false);
        let cancel = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::DeleteBranch {
                repo: ctx.clone(),
                branch: "risky".to_string(),
            },
        );
        assert!(matches!(cancel, DialogOutcome::Cancelled));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Delete unmerged branch risky?"), "{logged}");
        assert!(logged.contains("risky work"), "{logged}");
        assert!(
            logged.contains(
                "These commits will be unreachable. Recover with `git branch <name> <tip>` until git garbage-collects them."
            ),
            "{logged}"
        );
        assert!(!logged.contains("reflog expiry period"), "{logged}");
        assert!(logged.contains("\"danger\":true"), "{logged}");
        let tip = git_stdout(&ctx.root, &["rev-parse", "refs/heads/risky"])
            .trim()
            .to_string();
        assert!(logged.contains(&tip), "danger detail names tip: {logged}");
        let bin = make_script("", None, true);
        let delete = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::DeleteBranch {
                repo: ctx.clone(),
                branch: "risky".to_string(),
            },
        );
        assert!(matches!(delete, DialogOutcome::DeleteBranch { .. }));
        finish_dialog(&mut state, delete, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        finish_write(&mut state, completion, Instant::now());
        assert!(
            git_stdout(&ctx.root, &["branch", "--list", "risky"])
                .trim()
                .is_empty()
        );
    }

    #[test]
    fn set_upstream_dialog_picks_remote_and_offers_unset() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        git_ok(&fixture.worker, &["branch", "feat"]);
        let ctx = discover(&fixture.worker).unwrap();
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":\"origin/main\"}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let bin = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::SetUpstream {
                repo: ctx.clone(),
                branch: "feat".to_string(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::SetUpstream { .. }));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("origin/main"), "{logged}");
        assert!(!logged.contains("Unset upstream"), "{logged}");
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            git_stdout(
                &fixture.worker,
                &["config", "--local", "--get", "branch.feat.remote"]
            )
            .trim(),
            "origin"
        );

        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":\"__unset__\"}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let bin = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::SetUpstream {
                repo: ctx.clone(),
                branch: "feat".to_string(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::UnsetUpstream { .. }));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Unset upstream"), "{logged}");
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        finish_write(&mut state, completion, Instant::now());
        assert!(
            git_stdout(&fixture.worker, &["config", "--local", "--list"])
                .lines()
                .all(|line| !line.starts_with("branch.feat.remote="))
        );

        // Cancel the picker: writes nothing.
        let bin = fake_rex(
            rex_dir.path(),
            "#!/bin/sh\nprintf '{\"id\":null,\"why\":\"cancelled\"}\\n'\n",
        );
        let cancel = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::SetUpstream {
                repo: ctx.clone(),
                branch: "feat".to_string(),
            },
        );
        assert!(matches!(cancel, DialogOutcome::Cancelled));
    }

    #[test]
    fn merge_and_rebase_dialogs_confirm_and_route_to_writer() {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        // A merge pick: cancel writes nothing; ff actually merges.
        git_ok(&fixture.worker, &["checkout", "-q", "-b", "feature"]);
        commit_file(&fixture.worker, "f.txt", "f\n", "feature");
        let feature_tip = git_stdout(&fixture.worker, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        git_ok(&fixture.worker, &["checkout", "-q", "main"]);
        let ctx = discover(&fixture.worker).unwrap();
        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_pick*) printf '{{\"id\":\"ff\"}}\\n';;\n  *) exit 1 ;;\nesac\n",
            log.display()
        );
        let bin = fake_rex(rex_dir.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::MergeBranch {
                repo: ctx.clone(),
                branch: "feature".to_string(),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::Merge { .. }),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        for label in [
            "Merge (fast-forward if possible)",
            "Merge commit (--no-ff)",
            "Fast-forward only (--ff-only)",
        ] {
            assert!(logged.contains(label), "missing {label}: {logged}");
        }
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "merged feature");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            git_stdout(&fixture.worker, &["rev-parse", "HEAD"]).trim(),
            feature_tip
        );

        // Dirty worktree refusal keeps git's file list in the notice.
        git_ok(&fixture.worker, &["checkout", "-q", "-b", "dirtybranch"]);
        commit_file(&fixture.worker, "a.txt", "branch change\n", "branch change");
        git_ok(&fixture.worker, &["checkout", "-q", "main"]);
        std::fs::write(fixture.worker.join("a.txt"), "dirty local\n").unwrap();
        let ctx = discover(&fixture.worker).unwrap();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Merge {
                repo: ctx,
                branch: "dirtybranch".to_string(),
                strategy: MergeStrategy::FastForwardIfPossible,
            },
            Instant::now(),
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = completion.result.as_ref().expect_err("dirty merge refused");
        assert!(
            error.contains("a.txt"),
            "must show git's file list: {error}"
        );
        finish_write(&mut state, completion, Instant::now());
        git_ok(&fixture.worker, &["checkout", "--", "a.txt"]);

        // Rebase pushed warning: cancel writes nothing; confirm passes.
        let Some(rebase_fixture) = SyncFixture::new() else {
            return;
        };
        git_ok(&rebase_fixture.worker, &["checkout", "-q", "-b", "feature"]);
        commit_file(&rebase_fixture.worker, "f.txt", "f\n", "feature");
        git_ok(
            &rebase_fixture.worker,
            &["push", "-q", "-u", "origin", "feature"],
        );
        let original = git_stdout(&rebase_fixture.worker, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        git_ok(&rebase_fixture.worker, &["checkout", "-q", "main"]);
        rebase_fixture.commit_upstream("u.txt", "u\n", "upstream");
        git_ok(&rebase_fixture.worker, &["fetch", "-q", "origin"]);
        git_ok(
            &rebase_fixture.worker,
            &["merge", "-q", "--ff-only", "origin/main"],
        );
        git_ok(&rebase_fixture.worker, &["checkout", "-q", "feature"]);
        let ctx = discover(&rebase_fixture.worker).unwrap();
        // Use an explicit confirm file next to the script.
        let rex_dir2 = tempfile::tempdir().unwrap();
        let confirm = rex_dir2.path().join("confirm");
        let log2 = rex_dir2.path().join("args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n  *explorer_git_confirm*) cat '{}';;\n  *) exit 1 ;;\nesac\n",
            log2.display(),
            confirm.display()
        );
        let bin = fake_rex(rex_dir2.path(), &script);
        std::fs::write(&confirm, r#"{"confirmed":false,"why":"cancel"}"#).unwrap();
        let cancel = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::RebaseBranch {
                repo: ctx.clone(),
                onto: "main".to_string(),
            },
        );
        assert!(matches!(cancel, DialogOutcome::Cancelled));
        assert_eq!(
            git_stdout(&rebase_fixture.worker, &["rev-parse", "HEAD"]).trim(),
            original
        );
        let logged = std::fs::read_to_string(&log2).unwrap();
        assert!(logged.contains("force push"), "{logged}");
        assert!(logged.contains("will not push"), "{logged}");
        assert!(logged.contains("\"danger\":true"), "{logged}");

        std::fs::write(&confirm, r#"{"confirmed":true}"#).unwrap();
        let rebase = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::RebaseBranch {
                repo: ctx.clone(),
                onto: "main".to_string(),
            },
        );
        assert!(
            matches!(
                rebase,
                DialogOutcome::Rebase {
                    confirm_pushed_rewrite: true,
                    ..
                }
            ),
            "{rebase:?}"
        );
        let mut state = test_state(ctx);
        finish_dialog(&mut state, rebase, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        finish_write(&mut state, completion, Instant::now());
        assert_ne!(
            git_stdout(&rebase_fixture.worker, &["rev-parse", "HEAD"]).trim(),
            original
        );

        // Autostash conflict maps to the same red notice style as pull.
        let (_tmp, ctx) = test_repo();
        git_ok(&ctx.root, &["branch", "upstream"]);
        git_ok(&ctx.root, &["checkout", "-q", "upstream"]);
        commit_file(&ctx.root, "a.txt", "upstream\n", "upstream");
        git_ok(&ctx.root, &["checkout", "-q", "main"]);
        std::fs::write(ctx.root.join("a.txt"), "local\n").unwrap();
        git_ok(&ctx.root, &["config", "rebase.autoStash", "true"]);
        let ctx = discover(&ctx.root).unwrap();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Rebase {
                repo: ctx,
                onto: "upstream".to_string(),
                confirm_pushed_rewrite: false,
            },
            Instant::now(),
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            completion.result,
            Err(REBASE_AUTOSTASH_CONFLICT_NOTICE.to_string())
        );
    }

    fn stash_rex_script(
        dir: &Path,
        pick: Option<&str>,
        input: Option<&str>,
        confirm: Option<bool>,
        log: &Path,
    ) -> PathBuf {
        let pick_body = match pick {
            Some(id) => format!("  *explorer_git_pick*) printf '{{\"id\":\"{id}\"}}\\n';;\n"),
            None => "  *explorer_git_pick*) printf '{\"id\":null}\\n';;\n".to_string(),
        };
        let input_body = match input {
            Some("__cancel__") => {
                "  *explorer_git_input*) printf '{\"text\":null,\"why\":\"cancelled\"}\\n';;\n"
                    .to_string()
            }
            Some(text) => {
                format!("  *explorer_git_input*) printf '{{\"text\":\"{text}\"}}\\n';;\n")
            }
            None => "  *explorer_git_input*) printf '{\"text\":null,\"why\":\"cancelled\"}\\n';;\n"
                .to_string(),
        };
        let confirm_body = match confirm {
            Some(true) => "  *explorer_git_confirm*) printf '{\"confirmed\":true}\\n';;\n",
            _ => {
                "  *explorer_git_confirm*) printf '{\"confirmed\":false,\"why\":\"cancelled\"}\\n';;\n"
            }
        };
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\ncase \" $* \" in\n{pick_body}{input_body}{confirm_body}  *) exit 1 ;;\nesac\n",
            log.display()
        );
        fake_rex(dir, &body)
    }

    #[test]
    fn stash_create_dialog_options_cancel_paths_and_writer() {
        if !git_available() {
            return;
        }
        let old = stash_create_request(false);
        assert_eq!(
            old.options
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["tracked", "untracked"]
        );
        let new = stash_create_request(true);
        assert_eq!(
            new.options
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["tracked", "untracked", "staged"]
        );
        assert_eq!(new.options[2].1, "Stash staged only");
        assert_eq!(stash_message_request().title, "Stash message (optional)");

        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("args.log");
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();

        // Cancelling the message input writes nothing.
        let bin = stash_rex_script(
            rex_dir.path(),
            Some("tracked"),
            Some("__cancel__"),
            None,
            &log,
        );
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashCreate { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        let mut state = test_state(ctx.clone());
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        assert!(git_stdout(&ctx.root, &["stash", "list"]).trim().is_empty());
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "changed\n"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Stash changes"), "{logged}");
        assert!(logged.contains("Stash message (optional)"), "{logged}");

        // Cancelling the picker writes nothing.
        let bin = stash_rex_script(rex_dir.path(), None, None, None, &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashCreate { repo: ctx.clone() },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert!(git_stdout(&ctx.root, &["stash", "list"]).trim().is_empty());

        // Empty message is allowed and creates a stash with the default
        // subject; the writer notice reports the chosen kind.
        let bin = stash_rex_script(rex_dir.path(), Some("tracked"), Some(""), None, &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashCreate { repo: ctx.clone() },
        );
        assert!(
            matches!(
                outcome,
                DialogOutcome::CreateStash {
                    kind: StashCreateKind::Tracked,
                    ref message,
                    ..
                } if message.is_empty()
            ),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "stashed tracked changes");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(git_stdout(&ctx.root, &["stash", "list"]).lines().count(), 1);
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "a\n"
        );

        // Dialogs started while an operation is in progress refuse before
        // opening any Rex dialog.
        let expected = stash::stash_detail(&ctx, 0).unwrap().reference();
        std::fs::write(ctx.git_dir.join("MERGE_HEAD"), "deadbeef\n").unwrap();
        let jobs = [
            DialogJob::StashCreate { repo: ctx.clone() },
            DialogJob::StashApply {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
            DialogJob::StashPop {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
            DialogJob::StashDrop {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
            DialogJob::StashBranch {
                repo: ctx.clone(),
                expected,
            },
        ];
        for (index, job) in jobs.into_iter().enumerate() {
            let log = rex_dir.path().join(format!("in-progress-{index}.log"));
            let bin =
                stash_rex_script(rex_dir.path(), Some("tracked"), Some("x"), Some(true), &log);
            let outcome = run_dialog_job_with_bin(bin.to_str().unwrap(), "session:s", job);
            assert!(
                matches!(&outcome, DialogOutcome::Failed(message) if message.contains("in progress")),
                "job {index}: {outcome:?}"
            );
            assert!(
                !log.exists(),
                "job {index}: no dialog may open while in progress"
            );
        }
        std::fs::remove_file(ctx.git_dir.join("MERGE_HEAD")).ok();
    }

    #[test]
    fn stash_apply_pop_drop_branch_dialogs_cancel_and_write() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        let rex_dir = tempfile::tempdir().unwrap();
        let log = rex_dir.path().join("args.log");

        std::fs::write(ctx.root.join("a.txt"), "stashed\n").unwrap();
        git_ok(&ctx.root, &["stash", "push", "-q", "-m", "wip one's"]);
        let detail = stash::stash_detail(&ctx, 0).unwrap();
        let expected = detail.reference();

        let apply_request = stash_apply_request(&detail);
        assert_eq!(apply_request.title, "Apply stash@{0}?");
        assert!(
            apply_request
                .options
                .iter()
                .any(|(_, title)| title == "Apply and restore staged state too (--index)")
        );
        let pop = stash_pop_confirmation(&detail);
        assert_eq!(pop.title, "Pop stash@{0}?");
        assert!(!pop.danger);
        let drop = stash_drop_confirmation(&detail);
        assert!(drop.danger);
        assert_eq!(drop.title, "Drop stash@{0}?");
        let drop_detail = drop.detail.as_deref().unwrap();
        assert!(drop_detail.contains("wip one"), "{drop_detail}");
        assert!(drop_detail.contains("1 file"), "{drop_detail}");
        assert!(drop_detail.contains(expected.sha.as_str()), "{drop_detail}");
        assert!(
            drop_detail.contains(&format!("git stash apply {}", expected.sha.as_str())),
            "{drop_detail}"
        );
        assert!(
            drop_detail.contains(&format!(
                "git stash store -m 'On main: wip one'\\''s' {}",
                expected.sha.as_str()
            )),
            "{drop_detail}"
        );
        assert!(
            drop_detail.contains("until git garbage-collects it"),
            "{drop_detail}"
        );
        assert_eq!(
            stash_branch_input_request(&expected).title,
            "Branch from stash@{0}"
        );

        // Cancel paths: picker, confirm, branch input and confirm write nothing.
        let cases = [
            (
                DialogJob::StashApply {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
                stash_rex_script(rex_dir.path(), None, None, None, &log),
                "cancelled apply",
            ),
            (
                DialogJob::StashPop {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
                stash_rex_script(rex_dir.path(), None, None, Some(false), &log),
                "cancelled pop",
            ),
            (
                DialogJob::StashDrop {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
                stash_rex_script(rex_dir.path(), None, None, Some(false), &log),
                "cancelled drop",
            ),
            (
                DialogJob::StashBranch {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
                stash_rex_script(rex_dir.path(), None, Some("__cancel__"), None, &log),
                "cancelled branch input",
            ),
            (
                DialogJob::StashBranch {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
                stash_rex_script(rex_dir.path(), None, Some("from-stash"), Some(false), &log),
                "cancelled branch confirm",
            ),
        ];
        let mut state = test_state(ctx.clone());
        for (job, bin, label) in cases {
            let outcome = run_dialog_job_with_bin(bin.to_str().unwrap(), "session:s", job);
            assert!(
                matches!(outcome, DialogOutcome::Cancelled),
                "{label}: {outcome:?}"
            );
            finish_dialog(&mut state, outcome, &writer, Instant::now());
        }
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "a\n"
        );
        assert_eq!(git_stdout(&ctx.root, &["stash", "list"]).lines().count(), 1);

        // Invalid branch names are refused before confirmation.
        for (name, needle) in [
            ("bad name", "invalid branch name"),
            ("main", "already exists"),
        ] {
            let bin = stash_rex_script(rex_dir.path(), None, Some(name), Some(true), &log);
            let outcome = run_dialog_job_with_bin(
                bin.to_str().unwrap(),
                "session:s",
                DialogJob::StashBranch {
                    repo: ctx.clone(),
                    expected: expected.clone(),
                },
            );
            assert!(
                matches!(&outcome, DialogOutcome::Failed(message) if message.contains(needle)),
                "{name}: {outcome:?}"
            );
        }

        // Apply clean with --index keeps the stash and restores the file.
        let bin = stash_rex_script(rex_dir.path(), Some("index"), None, None, &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashApply {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
        );
        assert!(
            matches!(
                outcome,
                DialogOutcome::ApplyStash {
                    restore_index: true,
                    ..
                }
            ),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            completion.label,
            "applied stash@{0} (staged state restored)"
        );
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "stashed\n"
        );
        assert_eq!(git_stdout(&ctx.root, &["stash", "list"]).lines().count(), 1);
        git_ok(&ctx.root, &["reset", "-q", "--hard"]);

        // Pop clean drops the stash.
        let bin = stash_rex_script(rex_dir.path(), None, None, Some(true), &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashPop {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::PopStash { .. }),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "popped stash@{0}");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "stashed\n"
        );
        assert!(git_stdout(&ctx.root, &["stash", "list"]).trim().is_empty());
        git_ok(&ctx.root, &["reset", "-q", "--hard"]);

        // Drop verified.
        std::fs::write(ctx.root.join("a.txt"), "drop me\n").unwrap();
        git_ok(&ctx.root, &["stash", "push", "-q", "-m", "drop"]);
        let expected = stash::stash_detail(&ctx, 0).unwrap().reference();
        let bin = stash_rex_script(rex_dir.path(), None, None, Some(true), &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashDrop {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::DropStash { .. }),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(completion.label.starts_with("dropped stash@{0} ("));
        finish_write(&mut state, completion, Instant::now());
        assert!(git_stdout(&ctx.root, &["stash", "list"]).trim().is_empty());

        // Branch from stash.
        std::fs::write(ctx.root.join("a.txt"), "branch me\n").unwrap();
        git_ok(&ctx.root, &["stash", "push", "-q", "-m", "branch"]);
        let expected = stash::stash_detail(&ctx, 0).unwrap().reference();
        let bin = stash_rex_script(rex_dir.path(), None, Some("from-stash"), Some(true), &log);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::StashBranch {
                repo: ctx.clone(),
                expected: expected.clone(),
            },
        );
        assert!(
            matches!(
                outcome,
                DialogOutcome::BranchFromStash { ref name, .. } if name == "from-stash"
            ),
            "{outcome:?}"
        );
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "created branch from-stash from stash@{0}");
        finish_write(&mut state, completion, Instant::now());
        assert_eq!(
            git_stdout(&ctx.root, &["symbolic-ref", "--short", "HEAD"]).trim(),
            "from-stash"
        );
        assert!(git_stdout(&ctx.root, &["stash", "list"]).trim().is_empty());
    }

    #[test]
    fn stash_writer_conflict_notices_report_paths_and_kept_stash() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        std::fs::write(ctx.root.join("a.txt"), "stashed\n").unwrap();
        git_ok(&ctx.root, &["stash", "push", "-q", "-m", "conflict"]);
        let expected = stash::stash_detail(&ctx, 0).unwrap().reference();
        std::fs::write(ctx.root.join("a.txt"), "moved\n").unwrap();
        git_ok(&ctx.root, &["add", "a.txt"]);
        git_ok(&ctx.root, &["commit", "-q", "-m", "moved"]);

        let writer = GitWriter::spawn();
        let mut state = test_state(ctx.clone());
        submit_write(
            &mut state,
            &writer,
            WriteJob::ApplyStash {
                repo: ctx.clone(),
                expected: expected.clone(),
                restore_index: false,
            },
            Instant::now(),
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let message = completion
            .result
            .as_ref()
            .expect_err("apply must conflict")
            .clone();
        assert!(
            message.contains("stash applied with conflicts"),
            "{message}"
        );
        assert!(message.contains("a.txt"), "{message}");
        assert!(message.contains("stash@{0} kept"), "{message}");
        finish_write(&mut state, completion, Instant::now());
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|result| !result.ok && result.message.contains("conflicts")),
            "{:?}",
            state.op.last_result
        );
        assert!(
            status(&ctx)
                .unwrap()
                .conflicted
                .contains(&RepoPath::new("a.txt").unwrap())
        );
        assert_eq!(git_stdout(&ctx.root, &["stash", "list"]).lines().count(), 1);

        // Clean the conflict and pop: git keeps the stash on conflict and the
        // red notice says so.
        git_ok(&ctx.root, &["reset", "-q", "--hard"]);
        submit_write(
            &mut state,
            &writer,
            WriteJob::PopStash {
                repo: ctx.clone(),
                expected,
                restore_index: false,
            },
            Instant::now(),
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let message = completion
            .result
            .as_ref()
            .expect_err("pop must conflict")
            .clone();
        assert!(message.contains("stash pop conflicts"), "{message}");
        assert!(message.contains("a.txt"), "{message}");
        assert!(
            message.contains("kept (git keeps the stash on conflict)"),
            "{message}"
        );
        finish_write(&mut state, completion, Instant::now());
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|result| !result.ok),
            "{:?}",
            state.op.last_result
        );
        assert_eq!(git_stdout(&ctx.root, &["stash", "list"]).lines().count(), 1);
    }

    /// Merge `feature` into `main` and leave a conflict of the given kind.
    fn conflict_repo(
        kind: ConflictKind,
    ) -> Option<(tempfile::TempDir, RepositoryContext, RepoPath)> {
        if !git_available() {
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "commit.gpgsign", "false"]);
        // Point the editor at `true` so any accidental editor launch is inert.
        git_ok(&root, &["config", "core.editor", "true"]);
        commit_file(&root, "a.txt", "base\n", "base");
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        match kind {
            ConflictKind::BothModified | ConflictKind::BothAdded => {
                commit_file(&root, "a.txt", "feature\n", "feature change");
            }
            ConflictKind::DeletedByUs => {
                commit_file(&root, "a.txt", "feature\n", "feature change");
            }
            ConflictKind::DeletedByThem => {
                git_ok(&root, &["rm", "-q", "a.txt"]);
                git_ok(&root, &["commit", "-q", "-m", "delete file"]);
            }
            other => panic!("unsupported fixture kind {other:?}"),
        }
        git_ok(&root, &["checkout", "-q", "main"]);
        match kind {
            ConflictKind::BothModified | ConflictKind::BothAdded | ConflictKind::DeletedByThem => {
                commit_file(&root, "a.txt", "main\n", "main change");
            }
            ConflictKind::DeletedByUs => {
                git_ok(&root, &["rm", "-q", "a.txt"]);
                git_ok(&root, &["commit", "-q", "-m", "delete file"]);
            }
            other => panic!("unsupported fixture kind {other:?}"),
        }
        let out = Command::new("git")
            .current_dir(&root)
            .args(["merge", "feature"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "merge must conflict for {kind:?}");
        let ctx = discover(&root).unwrap();
        Some((tmp, ctx, RepoPath::new("a.txt").unwrap()))
    }

    fn conflict_expectation(ctx: &RepositoryContext, path: &RepoPath) -> ConflictExpectation {
        conflict::expectation(ctx, path)
            .unwrap()
            .expect("path is conflicted")
    }

    fn run_conflict_write(
        writer: &GitWriter,
        repo: &RepositoryContext,
        path: &RepoPath,
        action: ConflictWriteKind,
        expected: ConflictExpectation,
    ) -> WriteCompletion {
        let mut state = test_state(repo.clone());
        submit_write(
            &mut state,
            writer,
            WriteJob::Conflict {
                repo: repo.clone(),
                path: path.clone(),
                action,
                expected,
            },
            Instant::now(),
        )
        .unwrap();
        writer
            .recv_timeout(Duration::from_secs(10))
            .expect("conflict write completes")
    }

    #[test]
    fn conflict_write_jobs_resolve_take_side_keep_delete_and_mark() {
        let writer = GitWriter::spawn();

        for (side, expected_content) in [
            (conflict::Side::Ours, "main\n"),
            (conflict::Side::Theirs, "feature\n"),
        ] {
            let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
                return;
            };
            let expected = conflict_expectation(&ctx, &path);
            let completion = run_conflict_write(
                &writer,
                &ctx,
                &path,
                ConflictWriteKind::TakeSide {
                    side,
                    side_label: if side == conflict::Side::Ours {
                        "main".into()
                    } else {
                        "feature".into()
                    },
                },
                expected,
            );
            assert!(completion.result.is_ok(), "{completion:?}");
            assert_eq!(
                std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
                expected_content
            );
            assert!(status(&ctx).unwrap().conflicted.is_empty());
        }

        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        std::fs::write(ctx.root.join("a.txt"), "resolved\n").unwrap();
        let expected = conflict_expectation(&ctx, &path);
        let completion = run_conflict_write(
            &writer,
            &ctx,
            &path,
            ConflictWriteKind::MarkResolved,
            expected,
        );
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "marked a.txt resolved");
        assert!(status(&ctx).unwrap().conflicted.is_empty());

        // Modify/delete: keep the remaining file.
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::DeletedByThem) else {
            return;
        };
        let expected = conflict_expectation(&ctx, &path);
        let completion =
            run_conflict_write(&writer, &ctx, &path, ConflictWriteKind::KeepFile, expected);
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "main\n"
        );
        assert!(status(&ctx).unwrap().conflicted.is_empty());

        // Modify/delete: delete the file.
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::DeletedByUs) else {
            return;
        };
        let expected = conflict_expectation(&ctx, &path);
        let completion = run_conflict_write(
            &writer,
            &ctx,
            &path,
            ConflictWriteKind::DeleteFile,
            expected,
        );
        assert!(completion.result.is_ok(), "{completion:?}");
        assert!(!ctx.root.join("a.txt").exists());
        assert!(status(&ctx).unwrap().conflicted.is_empty());
    }

    #[test]
    fn conflict_write_aborts_when_index_or_head_moved_since_dialog() {
        let writer = GitWriter::spawn();

        // Index moved: someone resolved the conflict in the terminal.
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let stale = conflict_expectation(&ctx, &path);
        git_ok(&ctx.root, &["checkout", "--ours", "--", "a.txt"]);
        git_ok(&ctx.root, &["add", "--", "a.txt"]);
        let completion =
            run_conflict_write(&writer, &ctx, &path, ConflictWriteKind::KeepFile, stale);
        let error = completion.result.as_ref().expect_err("index moved");
        assert!(
            error.contains("conflicts changed, refresh and try again"),
            "{error}"
        );

        // HEAD moved: the merge was aborted and a new commit made.
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let stale = conflict_expectation(&ctx, &path);
        git_ok(&ctx.root, &["merge", "--abort"]);
        commit_file(&ctx.root, "b.txt", "b\n", "new head");
        let completion =
            run_conflict_write(&writer, &ctx, &path, ConflictWriteKind::MarkResolved, stale);
        let error = completion.result.as_ref().expect_err("HEAD moved");
        assert!(error.contains("HEAD changed, confirm again"), "{error}");
    }

    #[test]
    fn conflict_dialogs_confirm_with_labels_and_menu_picks() {
        // Direct confirm: cancel leaves the conflict untouched, confirm writes.
        let Some((tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let expected = conflict_expectation(&ctx, &path);
        let action = ConflictWriteKind::TakeSide {
            side: conflict::Side::Ours,
            side_label: "main".to_string(),
        };
        let labels = conflict::side_labels(&ctx, Some(InProgressKind::Merge));
        let request = conflict_action::confirm_request(
            &path,
            &action,
            conflict::MarkerScan::Absent,
            false,
            &labels,
        )
        .unwrap();
        let cancel = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
printf '{"confirmed":false,"why":"cancelled"}\n'
"#,
        );
        let outcome = run_dialog_job_with_bin(
            cancel.to_str().unwrap(),
            "session:s",
            DialogJob::Conflict {
                repo: ctx.clone(),
                path: path.clone(),
                action: action.clone(),
                expected: expected.clone(),
                request: request.clone(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled), "{outcome:?}");
        assert!(!status(&ctx).unwrap().conflicted.is_empty());
        assert!(conflict::has_conflict_markers(&ctx.root.join("a.txt")));

        let log = tmp.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_confirm "*) printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let yes = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            yes.to_str().unwrap(),
            "session:s",
            DialogJob::Conflict {
                repo: ctx.clone(),
                path: path.clone(),
                action,
                expected,
                request,
            },
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Keep main"), "{logged}");
        assert!(logged.contains("a.txt"), "{logged}");
        let mut state = test_state(ctx.clone());
        let writer = GitWriter::spawn();
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer
            .recv_timeout(Duration::from_secs(10))
            .expect("confirmed conflict write completes");
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "kept main for a.txt");
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "main\n"
        );

        // Menu: pick `theirs`, confirm, then write.
        let Some((tmp2, ctx2, path2)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let expected = conflict_expectation(&ctx2, &path2);
        let labels = conflict::side_labels(&ctx2, Some(InProgressKind::Merge));
        assert_eq!(labels.ours, "main");
        assert_eq!(labels.theirs, "feature");
        let log = tmp2.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"theirs"}}\n' ;;
  *" explorer_git_confirm "*) printf '{{"confirmed":true}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let pick = fake_rex(tmp2.path(), &script);
        let outcome = run_dialog_job_with_bin(
            pick.to_str().unwrap(),
            "session:s",
            DialogJob::ConflictMenu {
                repo: ctx2.clone(),
                path: path2.clone(),
                kind: ConflictKind::BothModified,
                labels: labels.clone(),
                expected,
            },
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Keep main"), "{logged}");
        assert!(logged.contains("Keep feature"), "{logged}");
        assert!(logged.contains("Mark resolved"), "{logged}");
        assert!(
            matches!(
                &outcome,
                DialogOutcome::Conflict {
                    action: ConflictWriteKind::TakeSide {
                        side: conflict::Side::Theirs,
                        ..
                    },
                    ..
                }
            ),
            "{outcome:?}"
        );
        let mut state = test_state(ctx2.clone());
        let writer = GitWriter::spawn();
        finish_dialog(&mut state, outcome, &writer, Instant::now());
        let completion = writer
            .recv_timeout(Duration::from_secs(10))
            .expect("menu conflict write completes");
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "kept feature for a.txt");
        assert_eq!(
            std::fs::read_to_string(ctx2.root.join("a.txt")).unwrap(),
            "feature\n"
        );
    }

    #[test]
    fn conflict_menu_editor_choice_returns_open_editor_outcome() {
        let Some((tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let expected = conflict_expectation(&ctx, &path);
        let labels = conflict::side_labels(&ctx, Some(InProgressKind::Merge));
        let pick = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"editor"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            pick.to_str().unwrap(),
            "session:s",
            DialogJob::ConflictMenu {
                repo: ctx.clone(),
                path: path.clone(),
                kind: ConflictKind::BothModified,
                labels,
                expected,
            },
        );
        assert!(
            matches!(&outcome, DialogOutcome::OpenEditor { path: p } if p == &path),
            "{outcome:?}"
        );
    }

    #[test]
    fn resolving_last_conflict_shows_continue_notice() {
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let expected = conflict_expectation(&ctx, &path);
        let mut state = test_state(ctx.clone());
        state.in_progress = crate::git_workspace::state::InProgressState {
            kind: Some(InProgressKind::Merge),
            conflicts: Some(1),
            empty: false,
            generation: None,
            loading: false,
        };
        let writer = GitWriter::spawn();
        let now = Instant::now();
        submit_write(
            &mut state,
            &writer,
            WriteJob::Conflict {
                repo: ctx.clone(),
                path: path.clone(),
                action: ConflictWriteKind::TakeSide {
                    side: conflict::Side::Ours,
                    side_label: "main".to_string(),
                },
                expected,
            },
            now,
        )
        .unwrap();
        let completion = writer
            .recv_timeout(Duration::from_secs(10))
            .expect("conflict write completes");
        assert_eq!(completion.conflicts_remaining, Some(0));
        finish_write(&mut state, completion, now);
        assert_eq!(
            state
                .op
                .last_result
                .as_ref()
                .map(|result| result.message.as_str()),
            Some("all conflicts resolved — Continue is available")
        );
    }

    #[test]
    fn conflicted_preview_loads_working_file_lines_with_markers() {
        let Some((_tmp, ctx, path)) = conflict_repo(ConflictKind::BothModified) else {
            return;
        };
        let pair = DiffPair {
            old: DiffSide::Index,
            new: DiffSide::WorkTree,
        };
        let loaded = load_diff(
            &ctx.root,
            Some(ChangesSide::Conflicted),
            &pair,
            &path,
            None,
            None,
        )
        .unwrap();
        let file = loaded.file.expect("conflicted preview file");
        let lines: Vec<&str> = file.lines.iter().map(|line| line.text.as_str()).collect();
        assert!(
            lines.iter().any(|line| line.starts_with("<<<<<<< ")),
            "{lines:?}"
        );
        assert!(lines.contains(&"======="), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.starts_with(">>>>>>> ")),
            "{lines:?}"
        );
        assert!(lines.contains(&"main"), "{lines:?}");
        assert!(lines.contains(&"feature"), "{lines:?}");
    }
}

#[cfg(test)]
mod agent_repo_identity_tests {
    use super::*;
    use rex_explorer_storage::{AgentCommit, AgentPane, Database};

    fn run_git(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-C", &cwd.display().to_string()])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo(path: &Path) -> String {
        std::fs::create_dir_all(path).unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
        run_git(path, &["config", "user.email", "a@b"]);
        run_git(path, &["config", "user.name", "A"]);
        std::fs::write(path.join("f.txt"), "one\n").unwrap();
        run_git(path, &["add", "f.txt"]);
        run_git(path, &["commit", "-qm", "first"]);
        run_git(path, &["rev-parse", "HEAD"])
    }

    fn insert_attribution(db: &Database, repo_root: &str, worktree: &str, sha: &str, block: &str) {
        let handle = db.agent_repo();
        handle
            .upsert_pane(&AgentPane {
                block_id: block.to_string(),
                session_id: Some(format!("s-{block}")),
                agent: "claude".to_string(),
                cwd: Some(worktree.to_string()),
                worktree_path: worktree.to_string(),
                repo_root: repo_root.to_string(),
                status: Some("working".to_string()),
                first_seen: 1,
                last_seen: 1,
                closed_at: None,
            })
            .unwrap();
        handle
            .record_commit(&AgentCommit {
                repo_root: repo_root.to_string(),
                sha: sha.to_string(),
                agent: "claude".to_string(),
                session_id: format!("s-{block}"),
                block_id: Some(block.to_string()),
                cwd: worktree.to_string(),
                branch: Some("main".to_string()),
                recorded_at: 1,
                line_ordinal: 0,
                alias_of: None,
            })
            .unwrap();
    }

    #[test]
    fn clones_do_not_share_badges_but_worktrees_share_repo_rows() {
        let dir = tempfile::tempdir().unwrap();
        let clone_a = dir.path().join("a");
        let sha = init_repo(&clone_a);
        let clone_b = dir.path().join("b");
        assert!(
            Command::new("git")
                .arg("clone")
                .arg("-q")
                .arg(&clone_a)
                .arg(&clone_b)
                .status()
                .unwrap()
                .success()
        );
        let a_loc = locate_worktree(&clone_a).unwrap();
        let b_loc = locate_worktree(&clone_b).unwrap();
        assert_ne!(a_loc.common_dir, b_loc.common_dir);

        let db_path = dir.path().join("db.sqlite");
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        insert_attribution(
            &db,
            &a_loc.common_dir.to_string_lossy(),
            &a_loc.root.to_string_lossy(),
            &sha,
            "block-a",
        );
        insert_attribution(
            &db,
            &b_loc.common_dir.to_string_lossy(),
            &b_loc.root.to_string_lossy(),
            &sha,
            "block-b",
        );

        let oid = Oid::new(&sha).unwrap();
        let (commits_a, _) = load_agent_snapshot_from(Some(&db), &clone_a);
        let (commits_b, _) = load_agent_snapshot_from(Some(&db), &clone_b);
        assert_eq!(
            commits_a
                .get(&oid)
                .and_then(|link| link.block_id.as_deref()),
            Some("block-a")
        );
        assert_eq!(
            commits_b
                .get(&oid)
                .and_then(|link| link.block_id.as_deref()),
            Some("block-b")
        );

        // A linked worktree of clone A shares clone A's repository rows.
        let linked = dir.path().join("a-wt");
        assert!(
            Command::new("git")
                .args(["-C", &clone_a.display().to_string()])
                .args(["worktree", "add", "-q", "-b", "topic"])
                .arg(&linked)
                .status()
                .unwrap()
                .success()
        );
        let linked_loc = locate_worktree(&linked).unwrap();
        assert_eq!(linked_loc.common_dir, a_loc.common_dir);
        let (commits_linked, _) = load_agent_snapshot_from(Some(&db), &linked);
        assert_eq!(
            commits_linked
                .get(&oid)
                .and_then(|link| link.block_id.as_deref()),
            Some("block-a")
        );
        let (commits_other, _) = load_agent_snapshot_from(Some(&db), &clone_b);
        assert_eq!(
            commits_other
                .get(&oid)
                .and_then(|link| link.block_id.as_deref()),
            Some("block-b")
        );
    }

    #[test]
    fn root_commit_session_changes_uses_empty_tree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let sha = init_repo(&repo);
        let location = locate_worktree(&repo).unwrap();
        let db_path = dir.path().join("db.sqlite");
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        insert_attribution(
            &db,
            &location.common_dir.to_string_lossy(),
            &location.root.to_string_lossy(),
            &sha,
            "block-root",
        );
        let data = load_session_changes_from(
            Some(&db),
            Some("block-root"),
            "s-block-root",
            "claude",
            &location.root,
        )
        .unwrap();
        assert!(data.from_first_commit);
        assert_eq!(
            data.base.as_ref().map(|oid| oid.as_str()),
            Some(EMPTY_TREE_OID)
        );
        assert!(!data.no_tracked);
        assert!(
            data.files
                .iter()
                .any(|change| change.path.to_string() == "f.txt")
        );
    }
}

#[cfg(test)]
mod reflog_dialog_tests {
    use super::*;
    use crate::spawn::write_script;
    use rex_explorer_core::git::reflog::{ReflogAction as ChipAction, ReflogEntry};
    use rex_explorer_core::git::repo::{Oid, discover};
    use std::process::Command;

    fn entry(exists: bool) -> ReflogEntry {
        ReflogEntry {
            sha: Oid::new(&"a".repeat(40)).unwrap(),
            selector: "HEAD@{2}".to_string(),
            action: ChipAction::Reset,
            message: "reset: moving to HEAD~1".to_string(),
            subject: "lost work".to_string(),
            committed_at: 1_704_067_200,
            reflog_at: 1_704_067_200,
            reflog_tz: "+0000".to_string(),
            exists,
            present: exists,
        }
    }

    fn fake_rex(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("fake-rex");
        write_script(&script, body);
        script
    }

    fn repo_with_branch() -> (tempfile::TempDir, RepositoryContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {:?}", out);
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("a.txt"), "A\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-qm", "init"]);
        run(&["branch", "feature"]);
        let ctx = discover(&root).unwrap();
        (tmp, ctx)
    }

    #[test]
    fn reflog_menu_offers_full_actions_for_live_objects_and_copy_only_for_gone() {
        let live = reflog_menu_request(&entry(true));
        let ids: Vec<&str> = live.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            ["open", "branch", "checkout", "reset", "copy", "cancel"]
        );
        assert!(live.title.contains("HEAD@{2}"));
        let gone = reflog_menu_request(&entry(false));
        let ids: Vec<&str> = gone.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["copy", "cancel"]);
    }

    #[test]
    fn reflog_menu_job_maps_picker_choice_to_action() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_rex(tmp.path(), "#!/bin/sh\nprintf '{\"id\":\"reset\"}\\n'\n");
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::ReflogMenu { entry: entry(true) },
        );
        match outcome {
            DialogOutcome::ReflogMenu { action, .. } => {
                assert_eq!(action, Some(super::super::render::ReflogAction::Reset));
            }
            other => panic!("expected ReflogMenu outcome, got {other:?}"),
        }

        let cancel = fake_rex(tmp.path(), "#!/bin/sh\nprintf '{\"id\":\"cancel\"}\\n'\n");
        let outcome = run_dialog_job_with_bin(
            cancel.to_str().unwrap(),
            "session:s",
            DialogJob::ReflogMenu {
                entry: entry(false),
            },
        );
        match outcome {
            DialogOutcome::ReflogMenu { action, .. } => assert_eq!(action, None),
            other => panic!("expected ReflogMenu outcome, got {other:?}"),
        }
    }

    #[test]
    fn reflog_ref_picker_offers_head_and_local_branches() {
        if !Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = repo_with_branch();
        let log = tmp.path().join("args.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log:?}
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"refs/heads/feature"}}\n' ;;
  *) exit 1 ;;
esac
"#
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::ReflogRefPicker {
                repo: ctx.clone(),
                current_ref: "HEAD".to_string(),
            },
        );
        match outcome {
            DialogOutcome::ReflogRef { ref_name } => {
                assert_eq!(ref_name, "refs/heads/feature");
            }
            other => panic!("expected ReflogRef outcome, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("HEAD"), "{logged}");
        assert!(logged.contains("refs/heads/feature"), "{logged}");
        assert!(logged.contains("refs/heads/main"), "{logged}");

        // Cancelling the picker keeps the view unchanged.
        let cancel = fake_rex(tmp.path(), "#!/bin/sh\nexit 1\n");
        let outcome = run_dialog_job_with_bin(
            cancel.to_str().unwrap(),
            "session:s",
            DialogJob::ReflogRefPicker {
                repo: discover(&ctx.root).unwrap(),
                current_ref: "HEAD".to_string(),
            },
        );
        assert!(matches!(outcome, DialogOutcome::Cancelled));
    }
}

#[cfg(test)]
mod tag_dialog_tests {
    use super::*;
    use crate::spawn::write_script;
    use rex_explorer_core::git::repo::{Oid, discover};
    use std::path::PathBuf;
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    struct TagRepo {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        bare: PathBuf,
        backup: PathBuf,
        first: Oid,
        second: Oid,
        ctx: RepositoryContext,
    }

    fn tag_repo(annotated: bool) -> TagRepo {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run_git(&root, &["init", "-q", "-b", "main"]);
        run_git(&root, &["config", "user.name", "Test"]);
        run_git(&root, &["config", "user.email", "test@example.com"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        run_git(&root, &["add", "a.txt"]);
        run_git(&root, &["commit", "-q", "-m", "first commit subject"]);
        let first = Oid::new(run_git(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        run_git(&root, &["add", "b.txt"]);
        run_git(&root, &["commit", "-q", "-m", "second commit subject"]);
        let second = Oid::new(run_git(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
        if annotated {
            run_git(&root, &["tag", "-a", "-m", "release notes", "v1.0"]);
        } else {
            run_git(&root, &["tag", "v1.0"]);
        }
        let bare = tmp.path().join("origin.git");
        let backup = tmp.path().join("backup.git");
        for path in [&bare, &backup] {
            std::fs::create_dir_all(path).unwrap();
            run_git(path, &["init", "-q", "--bare", "-b", "main"]);
        }
        run_git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let ctx = discover(&root).unwrap();
        TagRepo {
            _tmp: tmp,
            root,
            bare,
            backup,
            first,
            second,
            ctx,
        }
    }

    fn add_backup_remote(repo: &TagRepo) {
        run_git(
            &repo.root,
            &["remote", "add", "backup", repo.backup.to_str().unwrap()],
        );
        run_git(&repo.root, &["config", "branch.main.remote", "origin"]);
    }

    #[test]
    fn add_ignore_menu_offers_targets_and_forms_by_path_kind() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (_repo_tmp, ctx) = {
            let repo = tag_repo(false);
            (repo._tmp, repo.ctx)
        };
        let log = tmp.path().join("args.log");
        let body = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *"Add to ignore"*) printf '%s\n' '{{"id":"exclude"}}' ;;
  *"Add to local exclude"*) printf '%s\n' '{{"id":"extension"}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &body);
        let path = RepoPath::new("notes.txt").unwrap();
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::IgnoreMenu {
                repo: ctx.clone(),
                path: path.clone(),
            },
        );
        match outcome {
            DialogOutcome::AddIgnore {
                path: got_path,
                kind,
                target,
                ..
            } => {
                assert_eq!(got_path, path);
                assert_eq!(kind, IgnoreKind::Extension);
                assert_eq!(target, IgnoreTarget::InfoExclude);
            }
            other => panic!("expected AddIgnore, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Add to .gitignore"), "{logged}");
        assert!(logged.contains("Add to local exclude"), "{logged}");
        assert!(logged.contains("This file"), "{logged}");
        assert!(logged.contains("All `*.txt`"), "{logged}");

        // A file without an extension has no "all *.ext" choice.
        let no_ext_log = tmp.path().join("no-ext.log");
        let no_ext_body = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *"Add to ignore"*) printf '%s\n' '{{"id":"gitignore"}}' ;;
  *"Add to .gitignore"*) printf '%s\n' '{{"id":"file"}}' ;;
  *) exit 1 ;;
esac
"#,
            log = no_ext_log.display()
        );
        let bin = fake_rex(tmp.path(), &no_ext_body);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::IgnoreMenu {
                repo: ctx.clone(),
                path: RepoPath::new("Makefile").unwrap(),
            },
        );
        match outcome {
            DialogOutcome::AddIgnore { kind, target, .. } => {
                assert_eq!(kind, IgnoreKind::File);
                assert_eq!(target, IgnoreTarget::RepoGitignore);
            }
            other => panic!("expected AddIgnore, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&no_ext_log).unwrap();
        assert!(!logged.contains("All `*"), "{logged}");
    }

    #[test]
    fn add_ignore_write_reports_added_already_present_and_tracked_matches() {
        if !git_available() {
            return;
        }
        let (_repo_tmp, ctx) = {
            let repo = tag_repo(false);
            (repo._tmp, repo.ctx)
        };
        let path = RepoPath::new("a.txt").unwrap();
        let job = || WriteJob::AddIgnore {
            repo: ctx.clone(),
            path: path.clone(),
            kind: IgnoreKind::File,
            target: IgnoreTarget::RepoGitignore,
        };
        let notice = job().execute().unwrap();
        assert_eq!(
            notice,
            "Added `/a.txt` to .gitignore · 1 tracked file still matches — ignore has no effect until you untrack them (git rm --cached)"
        );
        assert_eq!(
            std::fs::read_to_string(ctx.root.join(".gitignore")).unwrap(),
            "/a.txt\n"
        );
        let again = job().execute().unwrap();
        assert_eq!(
            again,
            "`/a.txt` already in .gitignore · 1 tracked file still matches — ignore has no effect until you untrack them (git rm --cached)"
        );
        // A local exclude rule uses the same notice shape.
        let local = WriteJob::AddIgnore {
            repo: ctx,
            path: RepoPath::new("Makefile").unwrap(),
            kind: IgnoreKind::File,
            target: IgnoreTarget::InfoExclude,
        };
        assert_eq!(
            local.execute().unwrap(),
            "Added `/Makefile` to local exclude"
        );
        // Plural tracked matches use "files".
        assert_eq!(
            ignore_notice(
                IgnoreTarget::RepoGitignore,
                &AddOutcome {
                    status: AddStatus::Added,
                    pattern: "*.txt".to_string(),
                    file: std::path::PathBuf::from(".gitignore"),
                    tracked_paths: vec![
                        RepoPath::new("a.txt").unwrap(),
                        RepoPath::new("b.txt").unwrap(),
                    ],
                }
            ),
            "Added `*.txt` to .gitignore · 2 tracked files still match — ignore has no effect until you untrack them (git rm --cached)"
        );
    }

    fn fake_rex(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("fake-rex");
        write_script(&script, body);
        script
    }

    #[test]
    fn create_tag_dialog_asks_name_and_message_and_maps_empty_to_lightweight() {
        if !git_available() {
            return;
        }
        let repo = tag_repo(false);
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");

        let annotated = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *"Create tag at"*) printf '%s\n' '{{"text":"v2.0"}}' ;;
  *"Tag message"*) printf '%s\n' '{{"text":"line one\nline two"}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &annotated);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateTag {
                repo: repo.ctx.clone(),
                oid: repo.first.clone(),
                subject: "first commit subject".to_string(),
            },
        );
        match outcome {
            DialogOutcome::CreateTag {
                name,
                target,
                message,
                ..
            } => {
                assert_eq!(name, "v2.0");
                assert_eq!(target, repo.first);
                assert_eq!(message.as_deref(), Some("line one\nline two"));
            }
            other => panic!("expected CreateTag, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Create tag at"), "{logged}");
        assert!(logged.contains("first commit subject"), "{logged}");
        assert!(logged.contains("Tag message for v2.0"), "{logged}");
        assert!(!logged.contains("explorer_git_confirm"), "{logged}");

        // Empty message means lightweight.
        let lightweight = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *"Create tag at"*) printf '%s\n' '{{"text":"v3.0"}}' ;;
  *"Tag message"*) printf '%s\n' '{{"text":""}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &lightweight);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateTag {
                repo: repo.ctx.clone(),
                oid: repo.second.clone(),
                subject: "second commit subject".to_string(),
            },
        );
        match outcome {
            DialogOutcome::CreateTag { message, .. } => assert!(message.is_none()),
            other => panic!("expected CreateTag, got {other:?}"),
        }

        // Invalid tag names fail before asking for a message.
        let invalid = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
printf '%s\n' '{{"text":"a..b"}}'
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &invalid);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CreateTag {
                repo: repo.ctx.clone(),
                oid: repo.first.clone(),
                subject: "first".to_string(),
            },
        );
        match outcome {
            DialogOutcome::Failed(message) => {
                assert!(message.contains("invalid tag name"), "{message}")
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn tag_menu_routes_push_delete_and_copy_with_confirm_text() {
        if !git_available() {
            return;
        }
        let repo = tag_repo(true);
        add_backup_remote(&repo);
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");

        // Push with two remotes opens the remote picker (default origin first).
        let push = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *"which remote"*) printf '%s\n' '{{"id":"backup"}}' ;;
  *explorer_git_pick*) printf '%s\n' '{{"id":"push"}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &push);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagMenu {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
            },
        );
        match outcome {
            DialogOutcome::PushTag { name, remote, .. } => {
                assert_eq!(name, "v1.0");
                assert_eq!(remote, "backup");
            }
            other => panic!("expected PushTag, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Push tag to origin"), "{logged}");
        assert!(logged.contains("Delete local tag"), "{logged}");
        assert!(logged.contains("Copy name"), "{logged}");
        assert!(logged.contains("which remote"), "{logged}");

        // Delete goes through the danger confirm naming subject, short SHA,
        // and that remote copies survive.
        let delete = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *explorer_git_pick*) printf '%s\n' '{{"id":"delete"}}' ;;
  *explorer_git_confirm*) printf '%s\n' '{{"confirmed":true}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &delete);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagMenu {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
            },
        );
        match outcome {
            DialogOutcome::DeleteTag {
                name, expected_oid, ..
            } => {
                assert_eq!(name, "v1.0");
                let raw =
                    Oid::new(run_git(&repo.root, &["rev-parse", "refs/tags/v1.0"]).trim()).unwrap();
                assert_eq!(expected_oid, raw);
                assert_ne!(expected_oid, repo.second);
            }
            other => panic!("expected DeleteTag, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Delete local tag v1.0?"), "{logged}");
        assert!(logged.contains("remote copies are not deleted"), "{logged}");
        assert!(logged.contains("second commit subject"), "{logged}");
        let short = &repo.second.as_str()[..7];
        assert!(logged.contains(short), "{logged}");
        assert!(logged.contains("\"danger\":true"), "{logged}");

        // Copy name returns the tag name for the pane's clipboard worker.
        let copy = r#"#!/bin/sh
case " $* " in
  *explorer_git_pick*) printf '%s\n' '{"id":"copy"}' ;;
  *) exit 1 ;;
esac
"#;
        let bin = fake_rex(tmp.path(), copy);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagMenu {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
            },
        );
        assert!(
            matches!(&outcome, DialogOutcome::CopyTagName { name } if name == "v1.0"),
            "{outcome:?}"
        );
    }

    #[test]
    fn commit_menu_lists_commit_tags_and_opens_tag_menu() {
        if !git_available() {
            return;
        }
        let repo = tag_repo(false);
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");
        let count = tmp.path().join("menu.count");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
n=$(cat '{count}' 2>/dev/null || echo 0)
n=$((n+1))
echo "$n" > '{count}'
if [ "$n" = 1 ]; then
  printf '%s\n' '{{"id":"tag:v1.0"}}'
else
  printf '%s\n' '{{"id":"copy"}}'
fi
"#,
            log = log.display(),
            count = count.display()
        );
        let bin = fake_rex(tmp.path(), &script);
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::CommitMenu {
                repo: repo.ctx.clone(),
                oid: repo.second.clone(),
                subject: "second commit subject".to_string(),
            },
        );
        assert!(
            matches!(&outcome, DialogOutcome::CopyTagName { name } if name == "v1.0"),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Create tag here…"), "{logged}");
        assert!(logged.contains("Tag v1.0…"), "{logged}");
        assert!(logged.contains("Copy name"), "{logged}");
    }

    #[test]
    fn tag_action_from_sidebar_checks_target_and_single_remote_skips_picker() {
        if !git_available() {
            return;
        }
        let repo = tag_repo(false);
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *explorer_git_pick*) printf '%s\n' '{{"id":"push"}}' ;;
  *explorer_git_confirm*) printf '%s\n' '{{"confirmed":true}}' ;;
  *) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let bin = fake_rex(tmp.path(), &script);
        std::fs::write(&log, "").unwrap();

        // Stale target (tag points at `second`, sidebar said `first`) refuses.
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagAction {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
                target: repo.first.clone(),
                action: tag_action::TagAction::Push,
            },
        );
        assert!(
            matches!(&outcome, DialogOutcome::Failed(message) if message.contains("moved")),
            "{outcome:?}"
        );

        // Single remote pushes directly without a remote picker.
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagAction {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
                target: repo.second.clone(),
                action: tag_action::TagAction::Push,
            },
        );
        match outcome {
            DialogOutcome::PushTag { remote, .. } => assert_eq!(remote, "origin"),
            other => panic!("expected PushTag, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(!logged.contains("which remote"), "{logged}");

        // Delete from the sidebar still asks the danger confirm.
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::TagAction {
                repo: repo.ctx.clone(),
                name: "v1.0".to_string(),
                target: repo.second.clone(),
                action: tag_action::TagAction::Delete,
            },
        );
        assert!(
            matches!(outcome, DialogOutcome::DeleteTag { .. }),
            "{outcome:?}"
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("Delete local tag v1.0?"), "{logged}");
    }

    #[test]
    fn writer_creates_pushes_and_deletes_tags_with_progress_and_cancel() {
        if !git_available() {
            return;
        }
        let repo = tag_repo(false);
        let writer = GitWriter::spawn();
        let now = Instant::now();

        // CreateTag write job creates the annotated tag.
        assert!(writer.submit(WriteJob::CreateTag {
            repo: repo.ctx.clone(),
            name: "v2.0".to_string(),
            target: repo.first.clone(),
            message: Some("two\nlines".to_string()),
        }));
        let created = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(created.result.is_ok(), "{created:?}");
        assert_eq!(
            created.label,
            format!("created tag v2.0 at {}", &repo.first.as_str()[..7])
        );
        assert_eq!(
            run_git(&repo.root, &["cat-file", "-t", "refs/tags/v2.0"]).trim(),
            "tag"
        );

        // PushTag runs the network path with progress/cancel fields.
        let mut job = WriteJob::PushTag {
            repo: repo.ctx.clone(),
            remote: "origin".to_string(),
            name: "v2.0".to_string(),
            cancel: None,
        };
        assert_eq!(job.progress_notice(), Some(PUSHING_NOTICE));
        let token = CancelToken::new();
        job.set_cancel(token.clone());
        assert!(job.cancel_token().is_some());
        assert!(writer.submit(job));
        let pushed = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(pushed.result.is_ok(), "{pushed:?}");
        assert_eq!(pushed.label, "pushed tag v2.0 to origin");
        assert_eq!(
            run_git(&repo.bare, &["rev-parse", "refs/tags/v2.0^{commit}"]).trim(),
            repo.first.as_str()
        );

        // A cancelled push writes nothing.
        run_git(&repo.root, &["tag", "v3.0"]);
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(writer.submit(WriteJob::PushTag {
            repo: repo.ctx.clone(),
            remote: "origin".to_string(),
            name: "v3.0".to_string(),
            cancel: Some(cancelled),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(completion.result, Err("push cancelled".to_string()));
        let remote = run_git(&repo.bare, &["tag", "-l", "v3.0"]);
        assert!(remote.trim().is_empty(), "{remote:?}");

        // DeleteTag refuses a moved raw ref and then deletes when it matches.
        let raw_v1 =
            Oid::new(run_git(&repo.root, &["rev-parse", "refs/tags/v1.0"]).trim()).unwrap();
        assert!(writer.submit(WriteJob::DeleteTag {
            repo: repo.ctx.clone(),
            name: "v1.0".to_string(),
            expected_oid: repo.first.clone(),
        }));
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = completion.result.expect_err("moved target must fail");
        assert!(error.contains("now points to"), "{error}");
        assert!(
            !run_git(&repo.root, &["tag", "-l", "v1.0"])
                .trim()
                .is_empty(),
            "tag must still exist"
        );
        assert!(writer.submit(WriteJob::DeleteTag {
            repo: repo.ctx.clone(),
            name: "v1.0".to_string(),
            expected_oid: raw_v1,
        }));
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(completion.label, "deleted tag v1.0");
        assert!(
            run_git(&repo.root, &["tag", "-l", "v1.0"])
                .trim()
                .is_empty()
        );

        // A rejected remote update surfaces git's message plainly.
        let mut state = GitWorkspaceState::new(repo.ctx.clone());
        assert!(writer.submit(WriteJob::CreateTag {
            repo: repo.ctx.clone(),
            name: "v4.0".to_string(),
            target: repo.first.clone(),
            message: None,
        }));
        let _ = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(writer.submit(WriteJob::PushTag {
            repo: repo.ctx.clone(),
            remote: "origin".to_string(),
            name: "v4.0".to_string(),
            cancel: None,
        }));
        let _ = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        run_git(&repo.root, &["tag", "-d", "v4.0"]);
        run_git(&repo.root, &["tag", "v4.0", repo.second.as_str()]);
        submit_write(
            &mut state,
            &writer,
            WriteJob::PushTag {
                repo: repo.ctx.clone(),
                remote: "origin".to_string(),
                name: "v4.0".to_string(),
                cancel: None,
            },
            now,
        )
        .unwrap();
        let completion = writer.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = completion
            .result
            .expect_err("tag mismatch must be rejected");
        assert!(
            error.contains("rejected") || error.contains("already exists"),
            "{error}"
        );
        assert_eq!(
            run_git(&repo.bare, &["rev-parse", "refs/tags/v4.0"]).trim(),
            repo.first.as_str(),
            "remote tag must not be overwritten"
        );
    }
}

#[cfg(test)]
mod graph_filter_dialog_tests {
    use super::*;
    use crate::git_workspace::state::{GitWorkspaceState, GraphFilter, ViewState};
    use crate::spawn::write_script;
    use rex_explorer_core::git::commit::{CommitPage, GitCommit};
    use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
    use std::path::{Path, PathBuf};

    fn fake_rex(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("fake-rex");
        write_script(&script, body);
        script
    }

    fn state_with_graph() -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let oid = Oid::new(&"a".repeat(40)).unwrap();
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Graph {
                selected: Some(oid.clone()),
                top: 3,
            },
        );
        state.graph.apply_page(
            0,
            0,
            CommitPage {
                commits: vec![GitCommit {
                    id: oid,
                    parents: vec![],
                    author_name: "Ada".into(),
                    author_email: None,
                    author_time: 1_704_067_200,
                    subject: "subject".into(),
                    body: None,
                }],
                refs: vec![],
                head: None,
                has_more: false,
                simplified: false,
            },
            false,
        );
        state
    }

    #[test]
    fn picker_author_and_path_inputs_become_graph_filters() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"author"}\n' ;;
  *" explorer_git_input "*) printf '{"text":"a.b"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter::default(),
                suggested_path: None,
            },
        );
        match outcome {
            DialogOutcome::GraphFilter { filter } => {
                assert_eq!(filter.author.as_deref(), Some("a.b"));
                assert!(filter.is_active());
            }
            other => panic!("expected GraphFilter, got {other:?}"),
        }

        let bin = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"path"}\n' ;;
  *" explorer_git_input "*) printf '{"text":"with space.txt"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter::default(),
                suggested_path: None,
            },
        );
        match outcome {
            DialogOutcome::GraphFilter { filter } => {
                assert_eq!(filter.paths, vec![RepoPath::new("with space.txt").unwrap()]);
            }
            other => panic!("expected GraphFilter, got {other:?}"),
        }
    }

    #[test]
    fn picker_dates_are_validated_and_clear_resets_all() {
        let tmp = tempfile::tempdir().unwrap();
        let invalid = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"since"}\n' ;;
  *" explorer_git_input "*) printf '{"text":"yesterday"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            invalid.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter::default(),
                suggested_path: None,
            },
        );
        match outcome {
            DialogOutcome::Failed(message) => assert!(
                message.contains("invalid date"),
                "expected date validation error: {message}"
            ),
            other => panic!("expected Failed, got {other:?}"),
        }

        let valid = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"until"}\n' ;;
  *" explorer_git_input "*) printf '{"text":"2024-01-02"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            valid.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter::default(),
                suggested_path: None,
            },
        );
        match outcome {
            DialogOutcome::GraphFilter { filter } => {
                assert_eq!(filter.until.as_deref(), Some("2024-01-02"));
            }
            other => panic!("expected GraphFilter, got {other:?}"),
        }

        let clear = fake_rex(
            tmp.path(),
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{"id":"clear"}\n' ;;
  *) exit 1 ;;
esac
"#,
        );
        let outcome = run_dialog_job_with_bin(
            clear.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter {
                    author: Some("Ada".into()),
                    paths: vec![RepoPath::new("a.rs").unwrap()],
                    ..Default::default()
                },
                suggested_path: None,
            },
        );
        match outcome {
            DialogOutcome::GraphFilter { filter } => assert_eq!(filter, GraphFilter::default()),
            other => panic!("expected cleared GraphFilter, got {other:?}"),
        }
    }

    #[test]
    fn finishing_filter_dialog_resets_paging_and_bumps_generation() {
        let mut state = state_with_graph();
        let writer = GitWriter::spawn();
        let now = Instant::now();
        assert!(!state.graph.commits.is_empty());
        assert_eq!(state.graph.generation, Some(0));
        assert_eq!(state.generation, 0);
        finish_dialog(
            &mut state,
            DialogOutcome::GraphFilter {
                filter: GraphFilter {
                    author: Some("Ada".into()),
                    ..Default::default()
                },
            },
            &writer,
            now,
        );
        assert_eq!(state.generation, 1);
        assert_eq!(state.graph.filter.author.as_deref(), Some("Ada"));
        assert!(state.graph.commits.is_empty());
        assert!(state.graph.rows.is_empty());
        assert_eq!(state.graph.generation, None);
        assert!(matches!(
            state.view,
            ViewState::Graph {
                selected: None,
                top: 0
            }
        ));

        // Re-applying the same filter is a no-op and does not bump.
        let same = state.graph.filter.clone();
        finish_dialog(
            &mut state,
            DialogOutcome::GraphFilter { filter: same },
            &writer,
            now,
        );
        assert_eq!(state.generation, 1);
    }

    #[test]
    fn path_input_prefills_selected_file_then_existing_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("input.log");
        let body = format!(
            r#"#!/bin/sh
case " $* " in
  *" explorer_git_pick "*) printf '{{"id":"path"}}\n' ;;
  *" explorer_git_input "*) printf '%s\n' "$*" > "{}"; printf '{{"text":"src/lib.rs"}}\n' ;;
  *) exit 1 ;;
esac
"#,
            log.display()
        );
        let bin = fake_rex(tmp.path(), &body);
        let suggested = RepoPath::new("crates/core/src/git/commit.rs").unwrap();
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter::default(),
                suggested_path: Some(suggested.clone()),
            },
        );
        match outcome {
            DialogOutcome::GraphFilter { filter } => {
                assert_eq!(filter.paths, vec![RepoPath::new("src/lib.rs").unwrap()]);
            }
            other => panic!("expected GraphFilter, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(suggested.display_lossy().as_str()),
            "selected file must prefill path input: {logged}"
        );

        let existing = RepoPath::new("old/filter.rs").unwrap();
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter {
                    paths: vec![existing.clone()],
                    ..Default::default()
                },
                suggested_path: None,
            },
        );
        assert!(matches!(outcome, DialogOutcome::GraphFilter { .. }));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(existing.display_lossy().as_str()),
            "existing filter must prefill path input: {logged}"
        );

        let preferred = RepoPath::new("newer/file.rs").unwrap();
        let outcome = run_dialog_job_with_bin(
            bin.to_str().unwrap(),
            "session:s",
            DialogJob::GraphFilterPicker {
                current: GraphFilter {
                    paths: vec![existing.clone()],
                    ..Default::default()
                },
                suggested_path: Some(preferred.clone()),
            },
        );
        assert!(matches!(outcome, DialogOutcome::GraphFilter { .. }));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(preferred.display_lossy().as_str()),
            "selected file wins over the existing filter: {logged}"
        );
        assert!(!logged.contains(existing.display_lossy().as_str()));
    }
}
