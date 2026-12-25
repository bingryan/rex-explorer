//! Reset the current branch (or detached HEAD) to a commit.
//!
//! Preview reads HEAD, the target commit, working-tree counts, and commit
//! reachability without writing. [`reset`] re-checks HEAD under the caller's
//! repository lock, resolves the target to a commit, and runs
//! `git reset --soft|--mixed|--hard <target-sha>` with the full resolved SHA
//! after the options. It never passes `--force` or `--merge`/`--keep`, and
//! never runs `git clean`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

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
/// hard resets also compare the raw status output, the full index listing
/// (which covers unmerged stages that `git write-tree` refuses), and content
/// hashes of modified and conflicted work-tree files (status output keeps the
/// same code when an already-modified file changes again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetFingerprint {
    pub head: Oid,
    pub status: Option<Vec<u8>>,
    pub index: Option<Vec<u8>>,
    pub worktree: Option<Vec<u8>>,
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

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn path_key(bytes: &[u8], ignorecase: bool) -> Vec<u8> {
    if ignorecase {
        bytes.to_ascii_lowercase()
    } else {
        bytes.to_vec()
    }
}

fn config_bool(ctx: &RepositoryContext, key: &str) -> Result<bool, GitError> {
    let (code, out, stderr) = GitCommand::read(&ctx.root, ["config", "--bool", key])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "git config",
                    detail: format!("{key} output truncated"),
                });
            }
            match String::from_utf8_lossy(&out.stdout).trim() {
                "true" => Ok(true),
                "false" => Ok(false),
                other => Err(GitError::Parse {
                    what: "git config",
                    detail: format!("invalid boolean for {key}: {other:?}"),
                }),
            }
        }
        Some(1) => Ok(false),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Paths tracked by the index, keyed for case-insensitive comparisons when
/// `core.ignorecase` is set.
struct IndexPaths {
    ignorecase: bool,
    files: BTreeSet<Vec<u8>>,
    dirs: BTreeSet<Vec<u8>>,
}

impl IndexPaths {
    fn load(ctx: &RepositoryContext, ignorecase: bool) -> Result<Self, GitError> {
        let out = GitCommand::read(&ctx.root, ["ls-files", "-z"])
            .timeout(TIMEOUT_QUERY)
            .run()?;
        let mut index = IndexPaths {
            ignorecase,
            files: BTreeSet::new(),
            dirs: BTreeSet::new(),
        };
        for path in nul_records("ls-files", &out)? {
            let key = path_key(&path, ignorecase);
            for (offset, byte) in key.iter().enumerate() {
                if *byte == b'/' && offset > 0 {
                    index.dirs.insert(key[..offset].to_vec());
                }
            }
            index.files.insert(key);
        }
        Ok(index)
    }

    fn tracks_file(&self, path: &[u8]) -> bool {
        self.files.contains(&path_key(path, self.ignorecase))
    }
}

fn metadata_or_missing(full: &Path) -> Result<Option<std::fs::Metadata>, GitError> {
    match std::fs::symlink_metadata(full) {
        Ok(meta) => Ok(Some(meta)),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(GitError::Io(err)),
    }
}

/// Collect untracked entries below an existing work-tree directory. Any
/// untracked file, symlink, or directory tree without index-tracked entries
/// is recorded at its highest untracked path.
fn collect_untracked_under(
    root: &Path,
    rel_prefix: &[u8],
    index: &IndexPaths,
    out: &mut BTreeSet<Vec<u8>>,
) -> Result<(), GitError> {
    let full = root.join(path_from_bytes(rel_prefix));
    let Some(meta) = metadata_or_missing(&full)? else {
        return Ok(());
    };
    if !meta.is_dir() {
        if !index.tracks_file(rel_prefix) {
            out.insert(rel_prefix.to_vec());
        }
        return Ok(());
    }
    for entry in std::fs::read_dir(&full)? {
        let entry = entry?;
        let name = path_bytes(Path::new(&entry.file_name()));
        let mut child = rel_prefix.to_vec();
        if !child.ends_with(b"/") {
            child.push(b'/');
        }
        child.extend_from_slice(&name);
        let Some(child_meta) = metadata_or_missing(&entry.path())? else {
            continue;
        };
        if child_meta.is_dir() {
            let key = path_key(&child, index.ignorecase);
            if index.dirs.contains(&key) {
                collect_untracked_under(root, &child, index, out)?;
            } else {
                out.insert(child);
            }
        } else if !index.tracks_file(&child) {
            out.insert(child);
        }
    }
    Ok(())
}

fn untracked_overwritten(ctx: &RepositoryContext, target: &Oid) -> Result<Vec<String>, GitError> {
    let ignorecase = config_bool(ctx, "core.ignorecase")?;
    // `git diff --cached <target>` compares the target tree to the index:
    // D paths are tracked by the target but absent from the index (the reset
    // creates them), T paths change type at the same path.
    let diff = GitCommand::read(
        &ctx.root,
        [
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=DT",
            target.as_str(),
            "--",
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    let candidates = nul_records("diff --cached", &diff)?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let index = IndexPaths::load(ctx, ignorecase)?;
    let mut overwritten: BTreeSet<Vec<u8>> = BTreeSet::new();
    for candidate in candidates {
        let mut blocked_parent = false;
        for (offset, byte) in candidate.iter().enumerate() {
            if *byte != b'/' || offset == 0 {
                continue;
            }
            let parent = &candidate[..offset];
            let full = ctx.root.join(path_from_bytes(parent));
            let Some(meta) = metadata_or_missing(&full)? else {
                continue;
            };
            if !meta.is_dir() {
                if !index.tracks_file(parent) {
                    overwritten.insert(parent.to_vec());
                }
                blocked_parent = true;
                break;
            }
        }
        if blocked_parent {
            continue;
        }
        let full = ctx.root.join(path_from_bytes(&candidate));
        let Some(meta) = metadata_or_missing(&full)? else {
            continue;
        };
        if meta.is_dir() {
            collect_untracked_under(&ctx.root, &candidate, &index, &mut overwritten)?;
        } else if !index.tracks_file(&candidate) {
            overwritten.insert(candidate);
        }
    }
    Ok(overwritten
        .into_iter()
        .map(|path| String::from_utf8_lossy(&path).into_owned())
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
///
/// Soft and mixed previews read only status, commit reachability, and
/// `rev-list` counts. Hard previews also run the work-tree overwrite check.
pub fn reset_preview(
    ctx: &RepositoryContext,
    target: &Oid,
    mode: ResetMode,
) -> Result<ResetPreview, GitError> {
    let head = resolve_head(ctx)?.ok_or_else(|| failed("cannot reset: HEAD has no commits yet"))?;
    let target = resolve_commit(ctx, target)?;
    let current = status::status(ctx)?;
    let commits_leaving = rev_list_count(ctx, &format!("{}..{}", target.as_str(), head.as_str()))?;
    let commits_gained = rev_list_count(ctx, &format!("{}..{}", head.as_str(), target.as_str()))?;
    let target_reachable_from_head = is_ancestor(ctx, &target, &head)?;
    let untracked_overwritten = if mode == ResetMode::Hard {
        untracked_overwritten(ctx, &target)?
    } else {
        Vec::new()
    };
    let staged_paths: BTreeSet<String> = current
        .staged
        .iter()
        .filter(|change| !change.submodule)
        .map(|change| change.path.display_lossy())
        .collect();
    let unstaged_paths: BTreeSet<String> = current
        .unstaged
        .iter()
        .filter(|change| !change.submodule)
        .map(|change| change.path.display_lossy())
        .collect();
    let mut submodule_paths: BTreeSet<String> = current
        .staged
        .iter()
        .filter(|change| change.submodule)
        .map(|change| change.path.display_lossy())
        .collect();
    for change in &current.unstaged {
        if change.submodule && change.submodule_commit_changed {
            submodule_paths.insert(change.path.display_lossy());
        }
    }
    let submodule_changes = submodule_paths.len();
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

fn hash_worktree_paths(ctx: &RepositoryContext, paths: &[PathBuf]) -> Result<Vec<u8>, GitError> {
    const HASH_CHUNK: usize = 256;
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(paths.len());
    let mut regular: Vec<(usize, PathBuf)> = Vec::new();
    for path in paths {
        let rel = path_bytes(path.as_path());
        let full = ctx.root.join(path);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_file() => {
                regular.push((entries.len(), full));
                entries.push((rel, b"f".to_vec()));
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&full)?;
                let mut body = b"l".to_vec();
                body.extend_from_slice(&path_bytes(&target));
                entries.push((rel, body));
            }
            Ok(meta) if meta.is_dir() => entries.push((rel, b"d".to_vec())),
            Ok(_) => entries.push((rel, b"o".to_vec())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                entries.push((rel, b"m".to_vec()));
            }
            Err(err) => return Err(GitError::Io(err)),
        }
    }
    for chunk in regular.chunks(HASH_CHUNK) {
        let mut args: Vec<OsString> = vec![OsString::from("hash-object"), OsString::from("--")];
        for (_, full) in chunk {
            args.push(full.clone().into_os_string());
        }
        let out = GitCommand::read(&ctx.root, args)
            .timeout(TIMEOUT_QUERY)
            .run()?;
        if out.truncated {
            return Err(GitError::Parse {
                what: "hash-object",
                detail: "hash-object output truncated".to_string(),
            });
        }
        let hashes: Vec<&[u8]> = out
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect();
        if hashes.len() != chunk.len() {
            return Err(GitError::Parse {
                what: "hash-object",
                detail: format!("expected {} hashes, got {}", chunk.len(), hashes.len()),
            });
        }
        for ((entry, _), hash) in chunk.iter().zip(hashes) {
            entries[*entry].1.extend_from_slice(hash);
        }
    }
    let mut fingerprint = Vec::new();
    for (rel, body) in entries {
        fingerprint.extend_from_slice(&rel);
        fingerprint.push(0);
        fingerprint.extend_from_slice(&body);
        fingerprint.push(0);
    }
    Ok(fingerprint)
}

fn worktree_fingerprint(ctx: &RepositoryContext, raw_status: &[u8]) -> Result<Vec<u8>, GitError> {
    let parsed = status::parse_status(raw_status)?;
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
    for change in &parsed.unstaged {
        paths.insert(change.path.as_path().to_path_buf());
    }
    for path in &parsed.conflicted {
        paths.insert(path.as_path().to_path_buf());
    }
    let paths: Vec<PathBuf> = paths.into_iter().collect();
    hash_worktree_paths(ctx, &paths)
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
            worktree: None,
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
    let worktree = worktree_fingerprint(ctx, &status)?;
    Ok(ResetFingerprint {
        head,
        status: Some(status),
        index: Some(index),
        worktree: Some(worktree),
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
