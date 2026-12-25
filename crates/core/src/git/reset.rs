//! Reset the current branch (or detached HEAD) to a commit.
//!
//! Preview reads HEAD, the target commit, working-tree counts, and commit
//! reachability without writing. [`reset`] re-checks HEAD under the caller's
//! repository lock, resolves the target to a commit, and runs
//! `git reset --soft|--mixed|--hard <target-sha>` with the full resolved SHA
//! after the options. It never passes `--force` or `--merge`/`--keep`, and
//! never runs `git clean`.

use std::collections::BTreeSet;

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
    /// Unique non-submodule paths with staged changes.
    pub staged_files: usize,
    /// Unique non-submodule paths with unstaged changes.
    pub unstaged_files: usize,
    /// Unique non-submodule paths with staged or unstaged changes (a file
    /// with both staged and unstaged changes counts once).
    pub lost_files: usize,
    pub untracked_files: usize,
    /// Untracked (including ignored) paths that a hard reset would overwrite
    /// because `target` tracks them.
    pub untracked_overwritten: Vec<String>,
    pub conflicted_files: usize,
    /// Unique submodule pointer changes, counted separately from files lost.
    pub submodule_changes: usize,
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

/// Snapshot of the repository state a reset was confirmed against.
///
/// Soft resets only move HEAD, so the fingerprint is HEAD alone. Mixed and
/// hard resets also compare the raw status output and the full index listing
/// (which covers unmerged stages that `git write-tree` refuses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetFingerprint {
    pub head: Oid,
    pub status: Option<Vec<u8>>,
    pub index: Option<Vec<u8>>,
}

fn nul_records(what: &'static str, out: &super::exec::GitOutput) -> Result<Vec<Vec<u8>>, GitError> {
    if out.truncated {
        return Err(GitError::Parse {
            what,
            detail: format!("{what} output truncated"),
        });
    }
    Ok(out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

fn parse_nul_records(
    what: &'static str,
    out: &super::exec::GitOutput,
) -> Result<BTreeSet<Vec<u8>>, GitError> {
    Ok(nul_records(what, out)?.into_iter().collect())
}

fn collect_gitlinks(
    what: &'static str,
    out: &super::exec::GitOutput,
) -> Result<BTreeSet<String>, GitError> {
    let mut paths = BTreeSet::new();
    for record in nul_records(what, out)? {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let mode = record[..tab]
            .split(|byte| *byte == b' ')
            .next()
            .unwrap_or(&[]);
        if mode == b"160000" {
            paths.insert(String::from_utf8_lossy(&record[tab + 1..]).into_owned());
        }
    }
    Ok(paths)
}

fn gitlink_paths(ctx: &RepositoryContext, head: &Oid) -> Result<BTreeSet<String>, GitError> {
    let index = GitCommand::read(&ctx.root, ["ls-files", "-s", "-z"])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    let mut paths = collect_gitlinks("ls-files", &index)?;
    let tree = GitCommand::read(&ctx.root, ["ls-tree", "-r", "-z", head.as_str()])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    paths.extend(collect_gitlinks("ls-tree", &tree)?);
    Ok(paths)
}

fn untracked_overwritten(ctx: &RepositoryContext, target: &Oid) -> Result<Vec<String>, GitError> {
    let untracked = GitCommand::read(&ctx.root, ["ls-files", "-o", "-z"])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    let untracked = parse_nul_records("ls-files", &untracked)?;
    if untracked.is_empty() {
        return Ok(Vec::new());
    }
    let tracked = GitCommand::read(
        &ctx.root,
        ["ls-tree", "-r", "-z", "--name-only", target.as_str()],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    let tracked = parse_nul_records("ls-tree", &tracked)?;
    Ok(untracked
        .intersection(&tracked)
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

/// Notice shown when a hard reset would overwrite untracked files.
pub fn untracked_overwrite_notice(paths: &[String]) -> String {
    let shown = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    let suffix = if paths.len() > 5 {
        format!(" and {} more", paths.len() - 5)
    } else {
        String::new()
    };
    format!("these untracked files would be overwritten: {shown}{suffix} — move them first")
}

/// Read fresh facts for resetting HEAD to `target`.
pub fn reset_preview(ctx: &RepositoryContext, target: &Oid) -> Result<ResetPreview, GitError> {
    let head = resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    let target = resolve_commit(ctx, target)?;
    let current = status::status(ctx)?;
    let commits_leaving = rev_list_count(ctx, &format!("{}..{}", target.as_str(), head.as_str()))?;
    let commits_gained = rev_list_count(ctx, &format!("{}..{}", head.as_str(), target.as_str()))?;
    let target_reachable_from_head = is_ancestor(ctx, &target, &head)?;
    let untracked_overwritten = untracked_overwritten(ctx, &target)?;
    let gitlinks = gitlink_paths(ctx, &head)?;
    let staged_paths: BTreeSet<String> = current
        .staged
        .iter()
        .map(|change| change.path.display_lossy())
        .filter(|path| !gitlinks.contains(path))
        .collect();
    let unstaged_paths: BTreeSet<String> = current
        .unstaged
        .iter()
        .map(|change| change.path.display_lossy())
        .filter(|path| !gitlinks.contains(path))
        .collect();
    let submodule_changes = current
        .staged
        .iter()
        .chain(current.unstaged.iter())
        .map(|change| change.path.display_lossy())
        .filter(|path| gitlinks.contains(path))
        .collect::<BTreeSet<_>>()
        .len();
    let lost_files = staged_paths.union(&unstaged_paths).count();
    Ok(ResetPreview {
        head,
        target,
        staged_files: staged_paths.len(),
        unstaged_files: unstaged_paths.len(),
        lost_files,
        untracked_files: current.untracked.len(),
        untracked_overwritten,
        conflicted_files: current.conflicted.len(),
        submodule_changes,
        commits_leaving,
        commits_gained,
        target_reachable_from_head,
    })
}

fn raw_output(what: &'static str, out: super::exec::GitOutput) -> Result<Vec<u8>, GitError> {
    if out.truncated {
        return Err(GitError::Parse {
            what,
            detail: format!("{what} output truncated"),
        });
    }
    Ok(out.stdout)
}

/// Capture the state a reset in `mode` is confirmed against.
pub fn reset_fingerprint(
    ctx: &RepositoryContext,
    mode: ResetMode,
) -> Result<ResetFingerprint, GitError> {
    let head = resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    if mode == ResetMode::Soft {
        return Ok(ResetFingerprint {
            head,
            status: None,
            index: None,
        });
    }
    let status = GitCommand::read(
        &ctx.root,
        ["status", "--porcelain=v2", "-z", "--untracked-files=all"],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    let status = raw_output("status", status)?;
    let index = GitCommand::read(&ctx.root, ["ls-files", "-s", "-z"])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    let index = raw_output("ls-files", index)?;
    Ok(ResetFingerprint {
        head,
        status: Some(status),
        index: Some(index),
    })
}

/// Reset HEAD to `target` in `mode`. Refuses while an operation is in
/// progress, when HEAD is unborn, when HEAD is no longer the expected one,
/// when the working tree or index changed since the fingerprint was taken,
/// when `target` does not resolve to a commit, or when a hard reset would
/// overwrite untracked files. Returns the previous HEAD.
pub fn reset(
    ctx: &RepositoryContext,
    mode: ResetMode,
    target: &Oid,
    expected: &ResetFingerprint,
) -> Result<Oid, GitError> {
    in_progress::refuse_in_progress(ctx, "reset")?;
    let current =
        resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    if current != expected.head {
        return Err(failed("HEAD changed, confirm again"));
    }
    let target = resolve_commit(ctx, target)?;
    if mode == ResetMode::Hard {
        let overwritten = untracked_overwritten(ctx, &target)?;
        if !overwritten.is_empty() {
            return Err(failed(untracked_overwrite_notice(&overwritten)));
        }
    }
    let actual = reset_fingerprint(ctx, mode)?;
    if actual.head != expected.head {
        return Err(failed("HEAD changed, confirm again"));
    }
    if &actual != expected {
        return Err(failed("Working tree changed — confirm again"));
    }
    GitCommand::write(
        &ctx.root,
        [
            "-c",
            "submodule.recurse=false",
            "reset",
            mode.flag(),
            target.as_str(),
            "--",
        ],
    )
    .run()?;
    Ok(current)
}
