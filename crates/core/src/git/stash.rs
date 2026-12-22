//! Stash detail and stash writes: create, apply, pop, drop, and branch.
//!
//! Stash commits are addressed by a verified `(index, sha)` pair. Every write
//! re-resolves `stash@{n}` under the caller's repository lock and refuses when
//! the index no longer points at the confirmed commit, because creating or
//! dropping any stash shifts every later index. Git has no compare-and-swap
//! for `stash drop`; the verified index is dropped immediately after the
//! check and the resulting stash list is compared against the expected list
//! right after, reporting a mismatch instead of pretending success.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;

use super::branch;
use super::commit::parse_name_status;
use super::diff::{DiffPair, DiffSide};
use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::in_progress;
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status::{FileChange, apply_stats, parse_numstat, status};

/// Git's empty tree object id (SHA-1 repositories, the only object ids the
/// domain model accepts).
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Stash commands pass no pathspec arguments, but git's own internals do
/// (`git stash push -u` runs `git clean ... :/`). The executor's
/// `GIT_LITERAL_PATHSPECS=1` would turn that magic pathspec into a literal
/// `:/` and leave untracked files behind, so stash commands opt out.
fn stash_write(ctx: &RepositoryContext, args: Vec<OsString>) -> GitCommand<'_> {
    GitCommand::write(&ctx.root, args).env_remove("GIT_LITERAL_PATHSPECS")
}

fn short_oid(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

/// Which changes a create-stash action includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashCreateKind {
    /// Staged and unstaged changes to tracked files (`git stash push`).
    Tracked,
    /// Tracked changes plus untracked files (`git stash push -u`).
    IncludeUntracked,
    /// Staged changes only (`git stash push --staged`, git 2.35+).
    StagedOnly,
}

impl StashCreateKind {
    pub fn label(self) -> &'static str {
        match self {
            StashCreateKind::Tracked => "Stash tracked changes",
            StashCreateKind::IncludeUntracked => "Stash including untracked",
            StashCreateKind::StagedOnly => "Stash staged only",
        }
    }
}

/// A stash entry confirmed by the user: the reflog index and the commit it
/// pointed at when the dialog opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashRef {
    pub index: usize,
    pub sha: Oid,
}

impl StashRef {
    pub fn name(&self) -> String {
        format!("stash@{{{}}}", self.index)
    }
}

/// Which part of a stash a file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashPart {
    /// `stash^1..stash^2`: changes that were staged.
    Staged,
    /// `stash^2..stash`: unstaged work-tree changes.
    Unstaged,
    /// Empty tree vs `stash^3`: untracked files, when present.
    Untracked,
}

/// Full read-only detail for one stash entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashDetail {
    pub name: String,
    pub index: usize,
    pub sha: Oid,
    /// Subject with the `WIP on <branch>: ` / `On <branch>: ` prefix removed.
    pub message: String,
    /// Branch the stash was created on; `None` for a detached HEAD.
    pub branch: Option<String>,
    pub author_time: i64,
    /// First parent (`stash^1`), the commit the stash was created on.
    pub base: Oid,
    /// Second parent (`stash^2`), the index at stash time.
    pub index_commit: Oid,
    /// Third parent (`stash^3`), the untracked-files commit when present.
    pub untracked_commit: Option<Oid>,
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub untracked: Vec<FileChange>,
}

impl StashDetail {
    pub fn reference(&self) -> StashRef {
        StashRef {
            index: self.index,
            sha: self.sha.clone(),
        }
    }

    /// Revision pair for one part of the stash, used by the read-only diff
    /// viewer. `None` for the untracked part when the stash has no `stash^3`.
    pub fn diff_pair(&self, part: StashPart) -> Option<DiffPair> {
        match part {
            StashPart::Staged => Some(DiffPair {
                old: DiffSide::Rev(self.base.clone()),
                new: DiffSide::Rev(self.index_commit.clone()),
            }),
            StashPart::Unstaged => Some(DiffPair {
                old: DiffSide::Rev(self.index_commit.clone()),
                new: DiffSide::Rev(self.sha.clone()),
            }),
            StashPart::Untracked => self.untracked_commit.clone().map(|oid| DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::Rev(oid),
            }),
        }
    }

    /// Number of distinct paths across all three parts.
    pub fn file_count(&self) -> usize {
        let mut paths: BTreeSet<&RepoPath> = BTreeSet::new();
        for change in self
            .staged
            .iter()
            .chain(self.unstaged.iter())
            .chain(self.untracked.iter())
        {
            paths.insert(&change.path);
        }
        paths.len()
    }
}

/// Result of `git stash apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashApplyOutcome {
    Applied,
    /// The apply conflicted; the stash was kept (or is reported missing if
    /// an external change removed it meanwhile).
    Conflicts {
        paths: Vec<RepoPath>,
        stash_kept: bool,
    },
}

/// Result of popping a stash (apply, then drop only when clean).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashPopOutcome {
    Popped,
    Conflicts {
        paths: Vec<RepoPath>,
        stash_kept: bool,
    },
}

/// Split a stash subject into `(branch, message)`. Custom-message stashes
/// read `On <branch>: <message>`; default stashes read
/// `WIP on <branch>: <short-sha> <subject>`. Detached HEADs record
/// `(no branch)`.
fn parse_stash_subject(subject: &str) -> (Option<String>, String) {
    let Some(rest) = subject
        .strip_prefix("WIP on ")
        .or_else(|| subject.strip_prefix("On "))
    else {
        return (None, subject.to_string());
    };
    let Some((branch, message)) = rest.split_once(": ") else {
        return (None, subject.to_string());
    };
    let branch = if branch.is_empty() || branch == "(no branch)" {
        None
    } else {
        Some(branch.to_string())
    };
    (branch, message.to_string())
}

/// Resolve `stash@{index}` to its commit id, or `None` when it does not
/// exist.
pub fn stash_sha_at(ctx: &RepositoryContext, index: usize) -> Result<Option<Oid>, GitError> {
    let name = format!("stash@{{{index}}}");
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", &name])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "stash",
                    detail: "rev-parse output truncated".to_string(),
                });
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() {
                Ok(None)
            } else {
                Oid::new(&text).map(Some)
            }
        }
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// All stash commit ids in reflog order (`stash@{0}` first).
fn stash_list_shas(ctx: &RepositoryContext) -> Result<Vec<Oid>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        ["stash", "list", "--no-show-signature", "--format=%H"],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stashes",
            detail: "stash list output truncated".to_string(),
        });
    }
    let mut shas = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        shas.push(Oid::new(trimmed)?);
    }
    Ok(shas)
}

fn stash_present(ctx: &RepositoryContext, sha: &Oid) -> Result<bool, GitError> {
    Ok(stash_list_shas(ctx)?.contains(sha))
}

/// Re-resolve `stash@{index}` under the lock and refuse unless it still
/// points at the confirmed commit.
fn verify_stash_ref(ctx: &RepositoryContext, expected: &StashRef) -> Result<(), GitError> {
    let current = stash_sha_at(ctx, expected.index)?;
    if current.as_ref() == Some(&expected.sha) {
        return Ok(());
    }
    let short = short_oid(&expected.sha);
    match current {
        Some(other) => Err(failed(format!(
            "stash@{{{}}} now points at {}, not {short} — confirm again",
            expected.index,
            short_oid(&other)
        ))),
        None => Err(failed(format!(
            "stash@{{{}}} no longer exists (expected {short}) — confirm again",
            expected.index
        ))),
    }
}

/// Changed files between two tree-ish objects with rename detection and
/// line stats.
fn diff_files(ctx: &RepositoryContext, old: &str, new: &str) -> Result<Vec<FileChange>, GitError> {
    let name_status = GitCommand::read(
        &ctx.root,
        [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "-M",
            "--name-status",
            "-z",
            old,
            new,
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    let numstat = GitCommand::read(
        &ctx.root,
        [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "-M",
            "--numstat",
            "-z",
            old,
            new,
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if name_status.truncated || numstat.truncated {
        return Err(GitError::Parse {
            what: "stash files",
            detail: "diff output truncated".to_string(),
        });
    }
    let mut files = parse_name_status(&name_status.stdout)?;
    let stats = parse_numstat(&numstat.stdout)?;
    apply_stats(&mut files, &stats);
    Ok(files)
}

/// Read-only detail for `stash@{index}`: message, branch, time, base commit,
/// and the staged / unstaged / untracked file parts.
pub fn stash_detail(ctx: &RepositoryContext, index: usize) -> Result<StashDetail, GitError> {
    let sha =
        stash_sha_at(ctx, index)?.ok_or_else(|| failed(format!("stash@{{{index}}} not found")))?;
    let meta = GitCommand::read(
        &ctx.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "--format=%H%x1f%P%x1f%at%x1f%s",
            sha.as_str(),
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if meta.truncated {
        return Err(GitError::Parse {
            what: "stash detail",
            detail: "metadata output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&meta.stdout);
    let line = text.lines().next().unwrap_or("");
    let mut fields = line.splitn(4, '\x1f');
    let _commit = fields.next().unwrap_or("");
    let parents_raw = fields.next().unwrap_or("");
    let time_raw = fields.next().unwrap_or("");
    let subject = fields.next().unwrap_or("");
    let mut parents = Vec::new();
    for parent in parents_raw.split_whitespace() {
        parents.push(Oid::new(parent)?);
    }
    let base = parents.first().cloned().ok_or_else(|| GitError::Parse {
        what: "stash detail",
        detail: "stash commit has no base parent".to_string(),
    })?;
    let index_commit = parents.get(1).cloned().ok_or_else(|| GitError::Parse {
        what: "stash detail",
        detail: "stash commit has no index parent".to_string(),
    })?;
    let untracked_commit = parents.get(2).cloned();
    let author_time = time_raw.parse::<i64>().map_err(|_| GitError::Parse {
        what: "stash detail",
        detail: format!("invalid stash timestamp: {time_raw:?}"),
    })?;
    let (branch, message) = parse_stash_subject(subject);
    let staged = diff_files(ctx, base.as_str(), index_commit.as_str())?;
    let unstaged = diff_files(ctx, index_commit.as_str(), sha.as_str())?;
    let untracked = match &untracked_commit {
        Some(oid) => diff_files(ctx, EMPTY_TREE_OID, oid.as_str())?,
        None => Vec::new(),
    };
    Ok(StashDetail {
        name: format!("stash@{{{index}}}"),
        index,
        sha,
        message,
        branch,
        author_time,
        base,
        index_commit,
        untracked_commit,
        staged,
        unstaged,
        untracked,
    })
}

/// Whether the repository's git supports `git stash push --staged`
/// (Git 2.35 or newer).
pub fn stash_staged_supported(root: &Path) -> bool {
    let Ok(out) = GitCommand::read(root, ["--version"])
        .timeout(TIMEOUT_PROBE)
        .run()
    else {
        return false;
    };
    if out.truncated {
        return false;
    }
    version_supports_staged(&String::from_utf8_lossy(&out.stdout))
}

fn version_supports_staged(version_output: &str) -> bool {
    let Some((_, rest)) = version_output.split_once("version ") else {
        return false;
    };
    let token = rest.split_whitespace().next().unwrap_or("");
    let mut parts = token.split('.');
    let Some(major) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
        return false;
    };
    (major, minor) >= (2, 35)
}

/// Create a stash entry and return its new commit id. Never uses `-a`
/// (ignored files stay untouched). Refuses when nothing would be stashed
/// and while an operation is in progress.
pub fn create_stash(
    ctx: &RepositoryContext,
    kind: StashCreateKind,
    message: &str,
) -> Result<Oid, GitError> {
    in_progress::refuse_in_progress(ctx, "stash")?;
    if kind == StashCreateKind::StagedOnly && !stash_staged_supported(&ctx.root) {
        return Err(failed("--staged requires git 2.35 or newer"));
    }
    let current = status(ctx)?;
    match kind {
        StashCreateKind::Tracked => {
            if current.staged.is_empty() && current.unstaged.is_empty() {
                return Err(failed("nothing to stash"));
            }
        }
        StashCreateKind::IncludeUntracked => {
            if current.staged.is_empty()
                && current.unstaged.is_empty()
                && current.untracked.is_empty()
            {
                return Err(failed("nothing to stash"));
            }
        }
        StashCreateKind::StagedOnly => {
            if current.staged.is_empty() {
                return Err(failed("nothing staged to stash"));
            }
        }
    }
    let before = stash_list_shas(ctx)?.len();
    let mut args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("push"),
        OsString::from("-q"),
    ];
    match kind {
        StashCreateKind::Tracked => {}
        StashCreateKind::IncludeUntracked => args.push(OsString::from("-u")),
        StashCreateKind::StagedOnly => args.push(OsString::from("--staged")),
    }
    if !message.trim().is_empty() {
        args.push(OsString::from("-m"));
        args.push(OsString::from(message));
    }
    stash_write(ctx, args).run()?;
    let after = stash_list_shas(ctx)?;
    if after.len() <= before {
        return Err(failed("nothing to stash"));
    }
    after
        .into_iter()
        .next()
        .ok_or_else(|| failed("stash was not created"))
}

fn apply_verified(
    ctx: &RepositoryContext,
    expected: &StashRef,
    restore_index: bool,
) -> Result<StashApplyOutcome, GitError> {
    verify_stash_ref(ctx, expected)?;
    let mut args: Vec<OsString> = vec![OsString::from("stash"), OsString::from("apply")];
    if restore_index {
        args.push(OsString::from("--index"));
    }
    args.push(OsString::from(expected.name()));
    if let Err(error) = stash_write(ctx, args).run() {
        let conflicts = status(ctx)?.conflicted;
        if conflicts.is_empty() {
            return Err(error);
        }
        let stash_kept = stash_present(ctx, &expected.sha)?;
        return Ok(StashApplyOutcome::Conflicts {
            paths: conflicts,
            stash_kept,
        });
    }
    let conflicts = status(ctx)?.conflicted;
    if conflicts.is_empty() {
        Ok(StashApplyOutcome::Applied)
    } else {
        let stash_kept = stash_present(ctx, &expected.sha)?;
        Ok(StashApplyOutcome::Conflicts {
            paths: conflicts,
            stash_kept,
        })
    }
}

/// Apply a stash, optionally restoring its staged state (`--index`). The
/// stash is always kept; conflicts leave unmerged paths and are reported
/// with the paths and whether the stash is still present.
pub fn apply_stash(
    ctx: &RepositoryContext,
    expected: &StashRef,
    restore_index: bool,
) -> Result<StashApplyOutcome, GitError> {
    in_progress::refuse_in_progress(ctx, "apply stash")?;
    apply_verified(ctx, expected, restore_index)
}

/// Verify and drop one stash entry. Git has no compare-and-swap for stash
/// drop, so the index is verified immediately before the drop and the stash
/// list is compared against the expected list immediately after.
fn drop_verified(ctx: &RepositoryContext, expected: &StashRef) -> Result<(), GitError> {
    verify_stash_ref(ctx, expected)?;
    let before = stash_list_shas(ctx)?;
    let args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("drop"),
        OsString::from(expected.name()),
    ];
    stash_write(ctx, args).run()?;
    let after = stash_list_shas(ctx)?;
    let mut expected_after = before;
    expected_after.retain(|sha| sha != &expected.sha);
    if after != expected_after {
        let short = short_oid(&expected.sha);
        return Err(failed(if after.contains(&expected.sha) {
            format!(
                "stash list changed during drop: {short} is still in the stash list — confirm again"
            )
        } else {
            "stash list changed during drop — confirm again".to_string()
        }));
    }
    Ok(())
}

/// Pop a stash: apply it, then drop it only when the apply was clean. A
/// conflicting apply keeps the stash and reports the unmerged paths.
pub fn pop_stash(
    ctx: &RepositoryContext,
    expected: &StashRef,
    restore_index: bool,
) -> Result<StashPopOutcome, GitError> {
    in_progress::refuse_in_progress(ctx, "pop stash")?;
    match apply_verified(ctx, expected, restore_index)? {
        StashApplyOutcome::Conflicts { paths, stash_kept } => {
            Ok(StashPopOutcome::Conflicts { paths, stash_kept })
        }
        StashApplyOutcome::Applied => {
            if let Err(error) = drop_verified(ctx, expected) {
                return Err(failed(format!("stash applied, but not dropped: {error}")));
            }
            Ok(StashPopOutcome::Popped)
        }
    }
}

/// Drop a stash after re-verifying the confirmed `(index, sha)` pair.
pub fn drop_stash(ctx: &RepositoryContext, expected: &StashRef) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "drop stash")?;
    drop_verified(ctx, expected)
}

/// Create a branch from a stash and apply it (`git stash branch <name>
/// stash@{n}`), validating the branch name like branch creation. Git drops
/// the stash on success.
pub fn branch_from_stash(
    ctx: &RepositoryContext,
    name: &str,
    expected: &StashRef,
) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "branch from stash")?;
    branch::validate_new_branch_name(ctx, name)?;
    verify_stash_ref(ctx, expected)?;
    let args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("branch"),
        OsString::from(name),
        OsString::from(expected.name()),
    ];
    match stash_write(ctx, args).run() {
        Ok(_) => Ok(()),
        Err(error) => {
            let conflicts = status(ctx).map(|st| st.conflicted).unwrap_or_default();
            if conflicts.is_empty() {
                return Err(error);
            }
            let stderr = match error {
                GitError::Failed { stderr, .. } | GitError::Conflict { stderr } => stderr,
                other => other.to_string(),
            };
            Err(GitError::Conflict { stderr })
        }
    }
}
