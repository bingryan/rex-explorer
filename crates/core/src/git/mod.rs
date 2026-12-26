//! Read-only Git metadata probes.
//!
//! Two layers:
//!
//! * Filesystem probes (`current_branch`) read `.git` files directly — no
//!   subprocess, no blocking. Failures degrade to `None`; they never surface
//!   as errors.
//! * Bounded subprocess probes (`repo_status`) run the
//!   `git` CLI with an argument array (never a shell) in a non-interactive
//!   environment under a hard timeout. Any failure — missing binary,
//!   non-repo, non-zero exit, timeout — degrades to `None`.

use std::path::Path;

pub mod blame;
pub mod branch;
pub mod commit;
pub mod compare;
pub mod conflict;
pub mod diff;
pub mod error;
pub mod exec;
pub mod graph;
pub mod history;
pub mod ignore;
pub mod in_progress;
pub mod patch;
pub mod reflog;
pub mod refs;
pub mod repo;
pub mod reset;
pub mod stash;
pub mod status;
pub mod submodule;
pub mod sync;
pub mod tag;
pub mod worktree;
pub mod write;

pub use blame::{BLAME_TIMEOUT, Blame, BlameLine, BlamePrevious, blame, blame_with_timeout};
pub use branch::{
    BranchSource, DeleteBranchExpectation, DeleteBranchInfo, MergeStrategy, RebaseOutcome,
    RebasePlan, create_branch, delete_branch, delete_branch_info, merge_branch, rebase_onto,
    rebase_plan, remote_branches, rename_branch, set_upstream, unset_upstream, upstream_of,
    validate_branch_name, validate_new_branch_name,
};
pub use commit::{
    CommitDetail, CommitPage, FILTERED_LOG_TIMEOUT, GitCommit, LogQuery, SignatureStatus,
    SignatureValidity, log_page, log_page_with_cancel, prune_unloaded_parents, show, signature,
    validate_filter_date,
};
pub use compare::{
    BranchCompare, BranchComparePage, BranchCompareQuery, COMPARE_PAGE_SIZE, CompareTarget,
    compare, compare_changes, compare_commit_page, compare_with, head_oid, resolve_compare_ref,
};
pub use conflict::{
    ConflictEntry, ConflictExpectation, ConflictKind, MAX_MARKER_SCAN_BYTES, MarkerScan, Side,
    SideLabels, check_expectation, conflict_entries, conflict_head_oid, delete_file, expectation,
    has_conflict_markers, keep_file, mark_resolved, resolve_delete, resolve_keep, resolve_mark,
    resolve_side, scan_conflict_markers, side_labels, take_side,
};
pub use diff::{DiffPair, DiffSide, LoadedBlob, MAX_DIFF_BYTES, load_side, load_side_with_timeout};
pub use error::GitError;
pub use exec::{CancelToken, GIT_BIN_ENV, GitAccess, GitCommand, GitOutput, sanitize_remote_urls};
pub use graph::{GraphBuilder, GraphCell, GraphRow, graph_rows};
pub use history::{
    FILE_HISTORY_PAGE_SIZE, FileHistoryEntry, FileHistoryPage, file_history,
    file_history_with_generation,
};
pub use ignore::{
    AddOutcome, AddStatus, IgnoreKind, IgnoreTarget, add_ignore_rule, ignore_pattern,
};
pub use in_progress::{
    InProgress, InProgressKind, abort_operation, conflict_count, continue_operation, detect,
};
pub use patch::{
    Hunk, HunkLine, LineRef, LoadedPatch, MAX_PATCH_BYTES, ModeChange, ParsedDiff, PatchDirection,
    PatchOp, PatchSource, WholeFileReason, apply_mode_change, apply_selection, build_patch,
    diff_hash, load_pair_patch, load_patch, parse_diff,
};
pub use reflog::{ReflogAction, ReflogEntry, ReflogHead, ReflogPage, reflog_page};
pub use refs::{GitRef, GitStash, RefKind};
pub use repo::{
    Head, Oid, RepoPath, RepoStamp, RepositoryContext, Upstream, WorktreeLocation, decorations,
    discover, locate_worktree,
};
pub use reset::{
    ResetFingerprint, ResetMode, ResetPreview, reset, reset_fingerprint, reset_preview,
};
pub use stash::{
    StashApplyOutcome, StashCreateKind, StashDetail, StashPart, StashPopOutcome, StashRef,
    apply_stash, branch_from_stash, create_stash, drop_stash, pop_stash, stash_detail,
    stash_staged_supported,
};
pub use status::{ChangeKind, FileChange, GitStatus, unquote_c_path};
pub use submodule::{
    MAX_SUBMODULE_DEPTH, MAX_SUBMODULE_ENTRIES, SUBMODULE_STATUS_BUDGET, SubmoduleEntry,
    SubmoduleState, submodule_status, submodule_status_with_budget,
};
pub use sync::{
    PullOutcome, PullStrategy, PushResult, SyncOptions, branch_remote, default_push_remote, fetch,
    fetch_all, preferred_pull_strategy, pull, push, push_destination, push_prefers_upstream,
    push_with_destination, remotes,
};
pub use tag::{
    TagDetails, TagKind, create_tag, delete_local_tag, push_tag, tag_details, validate_tag_name,
};
pub use worktree::{
    IGNORED_DISPLAY_CAP, IGNORED_WALK_MAX_ENTRIES, IgnoredDigest, IgnoredEntries, IgnoredExample,
    MAX_IGNORED_EXAMPLES, NewWorktree, Worktree, WorktreeSummary, add_worktree, ignored_entries,
    ignored_walk_limit_label, list_worktrees, parse_ignored_entries, prune_worktrees,
    remove_worktree, worktree_summary,
};
pub use write::{
    checkout_branch, checkout_detached, cherry_pick, commit, discard, revert, stage, unstage,
};

/// Current branch for `root`, when it can be resolved without spawning a
/// process: a symbolic `HEAD` (`ref: refs/heads/<name>`) or a worktree
/// `.git` file (`gitdir: ...`) pointing at such a HEAD. Returns `None` for
/// non-Git directories, detached HEADs, and unreadable files.
pub fn current_branch(root: &Path) -> Option<String> {
    let git_entry = root.join(".git");
    let git_dir = if git_entry.is_dir() {
        git_entry
    } else if git_entry.is_file() {
        let raw = std::fs::read_to_string(&git_entry).ok()?;
        let path = raw.strip_prefix("gitdir:")?.trim();
        // Worktree `.git` files usually point into `<common>/worktrees/<name>`
        // whose `HEAD` mirrors the branch, so the same read applies.
        if Path::new(path).is_absolute() {
            Path::new(path).to_path_buf()
        } else {
            root.join(path)
        }
    } else {
        return None;
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let reference = head.trim().strip_prefix("ref:")?.trim();
    let branch = reference.strip_prefix("refs/heads/")?;
    if branch.is_empty() {
        return None;
    }
    Some(branch.to_string())
}

// ---------------------------------------------------------------------------
// Bounded subprocess probes (read-only).
// ---------------------------------------------------------------------------

/// Run a read-only git command in `root` and return its stdout. Any failure
/// (missing binary, non-repo, non-zero exit, timeout) degrades to `None`.
fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let output = GitCommand::new(root)
        .args(args)
        .timeout(exec::TIMEOUT_PROBE)
        .run()
        .ok()?;
    String::from_utf8(output.stdout).ok()
}

/// Read-only git facts for one repository, used by the `status` renderer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoStatus {
    pub branch: Option<String>,
    /// Entries in `git status --porcelain` (modified + untracked).
    pub dirty: Option<u64>,
    /// Commits on HEAD not on `@{upstream}`.
    pub ahead: Option<u64>,
    /// Commits on `@{upstream}` not on HEAD.
    pub behind: Option<u64>,
}

/// Probe `root` for branch/dirty/ahead/behind. Every field is independent:
/// `None` means "unknown" (non-repo, detached HEAD, missing upstream, probe
/// failure…), never an error.
pub fn repo_status(root: &Path) -> RepoStatus {
    let branch = current_branch(root);
    let dirty = git_stdout(root, &["--no-optional-locks", "status", "--porcelain"])
        .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count() as u64);
    let (ahead, behind) = match git_stdout(
        root,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    ) {
        Some(out) => {
            let mut parts = out.split_whitespace();
            let behind = parts.next().and_then(|p| p.parse().ok());
            let ahead = parts.next().and_then(|p| p.parse().ok());
            (ahead, behind)
        }
        None => (None, None),
    };
    RepoStatus {
        branch,
        dirty,
        ahead,
        behind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch_file(root: &Path, head: &str) {
        let dir = root.join(".git");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("HEAD"), head).unwrap();
    }

    #[test]
    fn reads_symbolic_head() {
        let tmp = tempfile::tempdir().unwrap();
        branch_file(tmp.path(), "ref: refs/heads/feature/x\n");
        assert_eq!(current_branch(tmp.path()).as_deref(), Some("feature/x"));
    }

    #[test]
    fn detached_head_and_missing_git_return_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(current_branch(tmp.path()), None);
        branch_file(tmp.path(), "9fceb02d0ae598e95dc970b74767f19372d61af8\n");
        assert_eq!(current_branch(tmp.path()), None);
    }

    #[test]
    fn worktree_git_file_points_at_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let real_git = tmp.path().join("real-git");
        std::fs::create_dir_all(&real_git).unwrap();
        std::fs::write(real_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", real_git.display()),
        )
        .unwrap();
        assert_eq!(current_branch(&worktree).as_deref(), Some("main"));
    }

    #[test]
    fn relative_gitdir_is_resolved_against_root() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git/dev")).unwrap();
        std::fs::write(tmp.path().join(".git/dev/HEAD"), "ref: refs/heads/dev\n").unwrap();
        std::fs::write(tmp.path().join(".gitfile"), "").unwrap();
        // Replace the directory `.git` with a file pointing relatively.
        std::fs::remove_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("meta")).unwrap();
        std::fs::write(tmp.path().join("meta/HEAD"), "ref: refs/heads/dev\n").unwrap();
        std::fs::write(tmp.path().join(".git"), "gitdir: meta\n").unwrap();
        assert_eq!(current_branch(tmp.path()).as_deref(), Some("dev"));
    }

    // --- subprocess probe tests -------------------------------------------

    fn git_ok() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git must run");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    fn init_repo(dir: &Path, branch: &str) {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init"]);
        run_git(dir, &["checkout", "-b", branch]);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", "init"]);
    }

    #[test]
    fn repo_status_reads_branch_dirty_and_unknown_upstream() {
        if !git_ok() {
            eprintln!("skipping: git binary not available");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path(), "main");
        // clean tree, no upstream configured yet
        let s = repo_status(tmp.path());
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.dirty, Some(0));
        assert_eq!(s.ahead, None);
        assert_eq!(s.behind, None);
        // one untracked file counts as dirty
        std::fs::write(tmp.path().join("b.txt"), "b").unwrap();
        assert_eq!(repo_status(tmp.path()).dirty, Some(1));
        // plain directory degrades to unknown fields
        let plain = tempfile::tempdir().unwrap();
        let s = repo_status(plain.path());
        assert_eq!(s.branch, None);
        assert_eq!(s.dirty, None);
        assert_eq!(s.ahead, None);
        assert_eq!(s.behind, None);
    }

    #[test]
    fn repo_status_counts_ahead_behind_from_upstream() {
        if !git_ok() {
            eprintln!("skipping: git binary not available");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        init_repo(&origin, "main");
        run_git(tmp.path(), &["clone", origin.to_str().unwrap(), "clone"]);
        let clone = tmp.path().join("clone");
        std::fs::write(clone.join("b.txt"), "b").unwrap();
        run_git(&clone, &["add", "."]);
        run_git(&clone, &["commit", "-m", "local"]);
        let s = repo_status(&clone);
        assert_eq!(s.ahead, Some(1));
        assert_eq!(s.behind, Some(0));
        assert_eq!(s.dirty, Some(0));
    }
}
