//! Stash detail and stash writes: create, apply, pop, drop, and branch.
//!
//! Stash commits are addressed by a verified `(index, sha)` pair. Every write
//! re-resolves `stash@{n}` under the caller's repository lock and refuses when
//! the index no longer points at the confirmed commit, because creating or
//! dropping any stash shifts every later index. Git has no compare-and-swap
//! for `stash drop`: one `stash list` snapshot is taken immediately before the
//! drop, the dropped SHA is read from git's output (or the before/after
//! difference), and a wrong drop is restored with `git stash store` at the top
//! of the list (`stash@{0}`) so nothing is lost. A drop that follows a
//! successful apply finds the applied SHA at its current position in a fresh
//! snapshot instead of re-verifying the stale confirmed index.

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
use super::status::{
    FileChange, GitStatus, apply_stats, parse_numstat, repo_path_from_bytes, status,
};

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

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn error_text(error: &GitError) -> String {
    match error {
        GitError::Conflict { stderr } | GitError::Failed { stderr, .. } => {
            stderr.trim().to_string()
        }
        other => other.to_string(),
    }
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
    /// Full reflog subject (`%gs`), e.g. `On main: wip one`.
    pub subject: String,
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

/// One entry from a `stash list` snapshot: commit id, reflog selector, and
/// reflog subject.
struct StashListEntry {
    sha: Oid,
    name: String,
    subject: String,
}

/// One `stash list` snapshot in reflog order (`stash@{0}` first).
fn stash_list_entries(ctx: &RepositoryContext) -> Result<Vec<StashListEntry>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "stash",
            "list",
            "--no-show-signature",
            "--format=%H%x00%gd%x00%gs",
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stashes",
            detail: "stash list output truncated".to_string(),
        });
    }
    let mut entries = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(3, '\0');
        let sha = Oid::new(fields.next().unwrap_or(""))?;
        let name = fields.next().unwrap_or("").to_string();
        let subject = fields.next().unwrap_or("").to_string();
        entries.push(StashListEntry { sha, name, subject });
    }
    Ok(entries)
}

/// All stash commit ids in reflog order (`stash@{0}` first).
fn stash_list_shas(ctx: &RepositoryContext) -> Result<Vec<Oid>, GitError> {
    Ok(stash_list_entries(ctx)?
        .into_iter()
        .map(|entry| entry.sha)
        .collect())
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

/// Verify the confirmed `(index, sha)` against one stash list snapshot.
fn verify_in_snapshot(entries: &[StashListEntry], expected: &StashRef) -> Result<(), GitError> {
    let short = short_oid(&expected.sha);
    match entries.get(expected.index) {
        Some(entry) if entry.sha == expected.sha && entry.name == expected.name() => Ok(()),
        Some(entry) => Err(failed(format!(
            "stash@{{{}}} now points at {}, not {short} — confirm again",
            expected.index,
            short_oid(&entry.sha)
        ))),
        None => Err(failed(format!(
            "stash@{{{}}} no longer exists (expected {short}) — confirm again",
            expected.index
        ))),
    }
}

/// Parse the dropped commit from `git stash drop` output
/// (`Dropped stash@{n} (<sha>)`, or `Dropped refs/stash@{n} (<sha>)`).
fn parse_dropped_sha(stdout: &str) -> Option<Oid> {
    for line in stdout.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Dropped ") else {
            continue;
        };
        let Some(open) = rest.rfind('(') else {
            continue;
        };
        let Some(close) = rest.rfind(')') else {
            continue;
        };
        if close <= open + 1 {
            continue;
        }
        if let Ok(oid) = Oid::new(&rest[open + 1..close]) {
            return Some(oid);
        }
    }
    None
}

/// Subject of a stash commit, used when the dropped entry was not in the
/// pre-drop snapshot (for example a stash pushed concurrently).
fn stash_commit_subject(ctx: &RepositoryContext, sha: &Oid) -> Result<String, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "--format=%s",
            sha.as_str(),
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stash subject",
            detail: "subject output truncated".to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim_end()
        .to_string())
}

/// Restore a wrongly dropped stash with `git stash store`. `Ok(())` means the
/// entry is back at the top of the list; an error carries the full SHA and
/// exact restore command when the restore itself failed.
fn restore_wrongly_dropped_stash(
    ctx: &RepositoryContext,
    before: &[StashListEntry],
    dropped: &Oid,
    expected: &Oid,
) -> Result<(), GitError> {
    let subject = before
        .iter()
        .find(|entry| &entry.sha == dropped)
        .map(|entry| entry.subject.clone())
        .or_else(|| stash_commit_subject(ctx, dropped).ok())
        .filter(|subject| !subject.is_empty())
        .unwrap_or_else(|| "stash".to_string());
    let args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("store"),
        OsString::from("-m"),
        OsString::from(subject.as_str()),
        OsString::from(dropped.as_str()),
    ];
    let store_command = format!(
        "git stash store -m {} {}",
        shell_single_quote(&subject),
        dropped.as_str()
    );
    match stash_write(ctx, args).run() {
        Ok(_) => Ok(()),
        Err(_) => Err(failed(format!(
            "dropped stash {} instead of {} — restore it with: {store_command}",
            dropped.as_str(),
            expected.as_str()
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
    let full_subject = stash_list_entries(ctx)
        .ok()
        .and_then(|entries| {
            entries
                .into_iter()
                .find(|entry| entry.sha == sha)
                .map(|entry| entry.subject)
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| subject.to_string());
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
        subject: full_subject,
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

/// Paths the stash commit touches, including untracked files (`stash^3`).
fn stash_touched_paths(ctx: &RepositoryContext, sha: &Oid) -> Result<BTreeSet<RepoPath>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        ["stash", "show", "--name-only", "-u", "-z", sha.as_str()],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stash paths",
            detail: "stash show output truncated".to_string(),
        });
    }
    let mut paths = BTreeSet::new();
    for raw in out.stdout.split(|byte| *byte == 0) {
        if raw.is_empty() {
            continue;
        }
        paths.insert(repo_path_from_bytes(raw)?);
    }
    Ok(paths)
}

fn dirty_paths(current: &GitStatus) -> BTreeSet<RepoPath> {
    let mut paths = BTreeSet::new();
    for change in current.staged.iter().chain(current.unstaged.iter()) {
        paths.insert(change.path.clone());
        if let Some(old_path) = &change.old_path {
            paths.insert(old_path.clone());
        }
    }
    paths.extend(current.untracked.iter().cloned());
    paths.extend(current.conflicted.iter().cloned());
    paths
}

fn paths_label(paths: &[RepoPath]) -> String {
    let mut label = paths
        .iter()
        .take(3)
        .map(RepoPath::display_lossy)
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > 3 {
        label.push_str(&format!(" (+{} more)", paths.len() - 3));
    }
    label
}

fn plural(count: usize, singular: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {singular}s")
    }
}

/// Refuse before applying when the work tree is dirty on a path the stash
/// touches, naming git's own tracked/untracked refusal reasons.
fn refuse_dirty_touched_paths(
    ctx: &RepositoryContext,
    expected: &StashRef,
    current: &GitStatus,
) -> Result<(), GitError> {
    let touched = stash_touched_paths(ctx, &expected.sha)?;
    if touched.is_empty() {
        return Ok(());
    }
    let dirty = dirty_paths(current);
    let collisions: Vec<RepoPath> = touched.intersection(&dirty).cloned().collect();
    if collisions.is_empty() {
        return Ok(());
    }
    let untracked: BTreeSet<RepoPath> = current.untracked.iter().cloned().collect();
    let mut existing = Vec::new();
    let mut overwritten = Vec::new();
    for path in collisions {
        if untracked.contains(&path) {
            existing.push(path);
        } else {
            overwritten.push(path);
        }
    }
    let mut parts = Vec::new();
    if !overwritten.is_empty() {
        parts.push(format!(
            "local changes would be overwritten: {}",
            paths_label(&overwritten)
        ));
    }
    if !existing.is_empty() {
        parts.push(format!("{} already exists", paths_label(&existing)));
    }
    Err(failed(format!(
        "{} — commit or discard them first",
        parts.join("; ")
    )))
}

/// Describe what a failed apply wrote to the work tree, comparing status
/// before and after.
fn partial_apply_summary(before: &GitStatus, after: &GitStatus) -> Option<String> {
    let before_untracked: BTreeSet<RepoPath> = before.untracked.iter().cloned().collect();
    let restored_untracked = after
        .untracked
        .iter()
        .filter(|path| !before_untracked.contains(*path))
        .count();
    let before_tracked: BTreeSet<RepoPath> = before
        .staged
        .iter()
        .chain(before.unstaged.iter())
        .map(|change| change.path.clone())
        .collect();
    let after_tracked: BTreeSet<RepoPath> = after
        .staged
        .iter()
        .chain(after.unstaged.iter())
        .map(|change| change.path.clone())
        .collect();
    let modified_tracked = after_tracked.difference(&before_tracked).count();
    let mut parts = Vec::new();
    if restored_untracked > 0 {
        parts.push(format!(
            "restored {}",
            plural(restored_untracked, "untracked file")
        ));
    }
    if modified_tracked > 0 {
        parts.push(format!(
            "modified {}",
            plural(modified_tracked, "tracked file")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" and "))
    }
}

fn apply_verified(
    ctx: &RepositoryContext,
    expected: &StashRef,
    restore_index: bool,
) -> Result<StashApplyOutcome, GitError> {
    let before = status(ctx)?;
    if !before.conflicted.is_empty() {
        return Err(failed("resolve existing conflicts first"));
    }
    verify_stash_ref(ctx, expected)?;
    refuse_dirty_touched_paths(ctx, expected, &before)?;
    let mut args: Vec<OsString> = vec![OsString::from("stash"), OsString::from("apply")];
    if restore_index {
        args.push(OsString::from("--index"));
    }
    args.push(OsString::from(expected.sha.as_str()));
    if let Err(error) = stash_write(ctx, args).run() {
        let after = status(ctx)?;
        if after.conflicted.is_empty() {
            if let Some(summary) = partial_apply_summary(&before, &after) {
                let detail = match &error {
                    GitError::Failed { stderr, .. } | GitError::Conflict { stderr } => {
                        stderr.trim().to_string()
                    }
                    other => other.to_string(),
                };
                return Err(failed(if detail.is_empty() {
                    format!("{summary} before refusing")
                } else {
                    format!("{summary} before refusing: {detail}")
                }));
            }
            return Err(error);
        }
        let stash_kept = stash_present(ctx, &expected.sha)?;
        return Ok(StashApplyOutcome::Conflicts {
            paths: after.conflicted,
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
/// drop: one snapshot verifies `stash@{n}` immediately before the drop, the
/// dropped SHA is read from git's output (or the before/after difference),
/// and a wrong drop is restored with `git stash store` so nothing is lost.
fn drop_verified(ctx: &RepositoryContext, expected: &StashRef) -> Result<(), GitError> {
    let before = stash_list_entries(ctx)?;
    verify_in_snapshot(&before, expected)?;
    let args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("drop"),
        OsString::from(expected.name()),
    ];
    let output = stash_write(ctx, args).run()?;
    let after = stash_list_entries(ctx)?;
    let dropped = parse_dropped_sha(&String::from_utf8_lossy(&output.stdout)).or_else(|| {
        before
            .iter()
            .find(|entry| !after.iter().any(|current| current.sha == entry.sha))
            .map(|entry| entry.sha.clone())
    });
    match dropped {
        Some(sha) if sha == expected.sha => Ok(()),
        Some(sha) => match restore_wrongly_dropped_stash(ctx, &before, &sha, &expected.sha) {
            Ok(()) => Err(failed(format!(
                "a new stash arrived while dropping; nothing was lost, confirm again (dropped {} instead of {}); put it back at the top of the list (stash@{{0}})",
                short_oid(&sha),
                short_oid(&expected.sha)
            ))),
            Err(error) => Err(error),
        },
        None => {
            if after.iter().any(|entry| entry.sha == expected.sha) {
                Err(failed(format!(
                    "stash list changed during drop: {} is still in the stash list — confirm again",
                    short_oid(&expected.sha)
                )))
            } else {
                Ok(())
            }
        }
    }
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
        StashApplyOutcome::Applied => match drop_after_apply(ctx, &expected.sha) {
            Ok(PostApplyDropOutcome::Dropped) => Ok(StashPopOutcome::Popped),
            Ok(PostApplyDropOutcome::AlreadyRemoved) => Err(failed(
                "changes applied; the stash entry was already removed",
            )),
            Err(error) => Err(failed(format!(
                "changes applied; dropping the stash entry failed: {}",
                error_text(&error)
            ))),
        },
    }
}

/// Drop a stash after re-verifying the confirmed `(index, sha)` pair.
pub fn drop_stash(ctx: &RepositoryContext, expected: &StashRef) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "drop stash")?;
    drop_verified(ctx, expected)
}

enum PostApplyDropOutcome {
    Dropped,
    AlreadyRemoved,
}

/// Drop the stash a successful apply consumed, wherever it now sits in a
/// fresh snapshot (`before[k].sha == sha`). The same before/after detection
/// restores a raced drop; a missing entry means someone already removed it.
fn drop_after_apply(ctx: &RepositoryContext, sha: &Oid) -> Result<PostApplyDropOutcome, GitError> {
    let before = stash_list_entries(ctx)?;
    let Some(position) = before.iter().position(|entry| &entry.sha == sha) else {
        return Ok(PostApplyDropOutcome::AlreadyRemoved);
    };
    let args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("drop"),
        OsString::from(before[position].name.clone()),
    ];
    let output = stash_write(ctx, args).run()?;
    let after = stash_list_entries(ctx)?;
    let dropped = parse_dropped_sha(&String::from_utf8_lossy(&output.stdout)).or_else(|| {
        before
            .iter()
            .find(|entry| !after.iter().any(|current| current.sha == entry.sha))
            .map(|entry| entry.sha.clone())
    });
    match dropped {
        Some(dropped) if dropped == *sha => Ok(PostApplyDropOutcome::Dropped),
        Some(dropped) => match restore_wrongly_dropped_stash(ctx, &before, &dropped, sha) {
            Ok(()) => Err(failed(format!(
                "a new stash arrived while dropping; nothing was lost (dropped {} instead of {}); put it back at the top of the list (stash@{{0}})",
                short_oid(&dropped),
                short_oid(sha)
            ))),
            Err(error) => Err(error),
        },
        None => {
            if after.iter().any(|entry| &entry.sha == sha) {
                Err(failed(format!(
                    "stash list changed during drop: {} is still in the stash list",
                    short_oid(sha)
                )))
            } else {
                Ok(PostApplyDropOutcome::Dropped)
            }
        }
    }
}

/// Resolve a stash commit's first parent (`stash^1`), the commit the stash
/// was created on.
fn stash_base_commit(ctx: &RepositoryContext, sha: &Oid) -> Result<Oid, GitError> {
    let spec = format!("{}^1", sha.as_str());
    let out = GitCommand::read(&ctx.root, ["rev-parse", "--verify", &spec])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stash base",
            detail: "rev-parse output truncated".to_string(),
        });
    }
    Oid::new(&String::from_utf8_lossy(&out.stdout))
}

fn conflict_with_paths(error: Option<GitError>, paths: &[RepoPath]) -> GitError {
    let stderr = match error {
        Some(GitError::Conflict { stderr }) | Some(GitError::Failed { stderr, .. }) => stderr,
        _ => {
            let names: Vec<String> = paths.iter().map(RepoPath::display_lossy).collect();
            format!("conflict in {}", names.join(", "))
        }
    };
    GitError::Conflict { stderr }
}

fn wrap_branch_error(name: &str, error: GitError) -> GitError {
    let detail = error_text(&error);
    let message =
        format!("branch `{name}` was created and checked out; the stash was kept: {detail}");
    match error {
        GitError::Conflict { .. } => GitError::Conflict { stderr: message },
        _ => failed(message),
    }
}

/// Create a branch from a stash and apply it: pre-check conflicts and dirty
/// touched paths, `switch -c <name> <stash^1>`, `stash apply --index
/// <expected sha>`, then drop the applied stash by SHA. Pre-check failures
/// leave no branch; failures after the switch say the branch exists and the
/// stash was kept.
pub fn branch_from_stash(
    ctx: &RepositoryContext,
    name: &str,
    expected: &StashRef,
) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "branch from stash")?;
    branch::validate_new_branch_name(ctx, name)?;
    verify_stash_ref(ctx, expected)?;
    let before = status(ctx)?;
    if !before.conflicted.is_empty() {
        return Err(failed("resolve existing conflicts first"));
    }
    refuse_dirty_touched_paths(ctx, expected, &before)?;
    let base = stash_base_commit(ctx, &expected.sha)?;
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("switch"),
            OsString::from("-c"),
            OsString::from(name),
            OsString::from(base.as_str()),
        ],
    )
    .run()?;
    let apply_args: Vec<OsString> = vec![
        OsString::from("stash"),
        OsString::from("apply"),
        OsString::from("--index"),
        OsString::from(expected.sha.as_str()),
    ];
    match stash_write(ctx, apply_args).run() {
        Ok(_) => {
            let conflicts = status(ctx)
                .map_err(|error| wrap_branch_error(name, error))?
                .conflicted;
            if conflicts.is_empty() {
                match drop_after_apply(ctx, &expected.sha) {
                    Ok(PostApplyDropOutcome::Dropped) => Ok(()),
                    Ok(PostApplyDropOutcome::AlreadyRemoved) => Err(failed(format!(
                        "branch `{name}` was created and checked out; changes applied; the stash entry was already removed"
                    ))),
                    Err(error) => Err(failed(format!(
                        "branch `{name}` was created and checked out; the stash was kept; changes applied; dropping the stash entry failed: {}",
                        error_text(&error)
                    ))),
                }
            } else {
                Err(wrap_branch_error(
                    name,
                    conflict_with_paths(None, &conflicts),
                ))
            }
        }
        Err(error) => {
            let conflicts = status(ctx).map(|st| st.conflicted).unwrap_or_default();
            let error = if conflicts.is_empty() {
                error
            } else {
                conflict_with_paths(Some(error), &conflicts)
            };
            Err(wrap_branch_error(name, error))
        }
    }
}
