//! Unmerged-path inspection and resolution helpers.
//!
//! A merge, rebase, cherry-pick, revert, `stash pop` or `checkout -m` can
//! leave conflicted index entries. Reads come from porcelain v2 status and
//! `ls-files -u -z`; every write goes through the bounded [`GitCommand`]
//! executor with the write timeout and paths passed after `--`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use super::error::GitError;
use super::exec::GitCommand;
use super::in_progress::InProgressKind;
use super::repo::{Head, Oid, RepoPath, RepositoryContext};
use super::status;
use super::write::validated_paths;

/// Read cap for conflict-marker scanning (8 MiB).
pub const MAX_MARKER_SCAN_BYTES: usize = 8 * 1024 * 1024;

/// The conflict shape of one unmerged path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    BothModified,
    BothAdded,
    DeletedByUs,
    DeletedByThem,
    AddedByUs,
    AddedByThem,
    BothDeleted,
}

impl ConflictKind {
    fn from_code(code: [u8; 2]) -> Result<Self, GitError> {
        Ok(match code {
            [b'U', b'U'] => ConflictKind::BothModified,
            [b'A', b'A'] => ConflictKind::BothAdded,
            [b'D', b'U'] => ConflictKind::DeletedByUs,
            [b'U', b'D'] => ConflictKind::DeletedByThem,
            [b'A', b'U'] => ConflictKind::AddedByUs,
            [b'U', b'A'] => ConflictKind::AddedByThem,
            [b'D', b'D'] => ConflictKind::BothDeleted,
            _ => {
                return Err(GitError::Parse {
                    what: "conflict",
                    detail: format!(
                        "unknown unmerged status code {}{}",
                        char::from(code[0]),
                        char::from(code[1])
                    ),
                });
            }
        })
    }

    /// Whether the "ours" side has a file entry.
    pub fn has_ours(self) -> bool {
        !matches!(
            self,
            ConflictKind::DeletedByUs | ConflictKind::AddedByThem | ConflictKind::BothDeleted
        )
    }

    /// Whether the "theirs" side has a file entry.
    pub fn has_theirs(self) -> bool {
        !matches!(
            self,
            ConflictKind::DeletedByThem | ConflictKind::AddedByUs | ConflictKind::BothDeleted
        )
    }
}

/// One unmerged path with its porcelain XY code, stage presence, and kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictEntry {
    pub path: RepoPath,
    /// Porcelain v2 XY code, for example `UU` or `DU`.
    pub code: [u8; 2],
    /// Index stages: `[base, ours, theirs]` (stages 1, 2, 3).
    pub stages: [bool; 3],
    pub kind: ConflictKind,
    /// Whether the unmerged path is a gitlink (submodule).
    pub submodule: bool,
}

/// Which side of a conflict to check out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

/// Result of scanning a working-tree file for conflict markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerScan {
    Present,
    Absent,
    Unknown,
}

impl MarkerScan {
    /// Whether the scan cannot rule out conflict markers (present or unknown).
    pub fn markers_possible(self) -> bool {
        self != MarkerScan::Absent
    }
}

/// Human labels for the two conflict sides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideLabels {
    pub ours: String,
    pub theirs: String,
}

impl SideLabels {
    /// Whether the conflict has no operation in progress, so "ours" is HEAD
    /// and "theirs" is the incoming side (`merge --squash`,
    /// `cherry-pick -n`, `stash pop`/`apply`, `checkout -m`).
    pub fn is_no_operation(&self) -> bool {
        self.ours.starts_with("HEAD")
            && (self.theirs == "incoming / local changes" || self.theirs.starts_with("squash: "))
    }
}

impl Default for SideLabels {
    fn default() -> Self {
        Self {
            ours: "ours".to_string(),
            theirs: "theirs".to_string(),
        }
    }
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn short(oid: &str) -> String {
    oid.chars().take(7).collect()
}

/// Parse `git ls-files -u -z` output into per-path stage presence.
fn parse_unmerged_stages(raw: &[u8]) -> Result<HashMap<RepoPath, [bool; 3]>, GitError> {
    let mut stages: HashMap<RepoPath, [bool; 3]> = HashMap::new();
    for record in raw.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(GitError::Parse {
                what: "unmerged stages",
                detail: "missing tab in ls-files record".to_string(),
            });
        };
        let meta = &record[..tab];
        let path = status::repo_path_from_bytes(&record[tab + 1..])?;
        let stage = meta
            .split(|byte| *byte == b' ')
            .nth(2)
            .and_then(|field| field.first().copied())
            .and_then(|digit| match digit {
                b'1' => Some(0),
                b'2' => Some(1),
                b'3' => Some(2),
                _ => None,
            })
            .ok_or_else(|| GitError::Parse {
                what: "unmerged stages",
                detail: "malformed stage field".to_string(),
            })?;
        stages.entry(path).or_insert([false; 3])[stage] = true;
    }
    Ok(stages)
}

/// All unmerged paths in `ctx`, ordered as `git status` reports them.
pub fn conflict_entries(ctx: &RepositoryContext) -> Result<Vec<ConflictEntry>, GitError> {
    let status_out = GitCommand::read(
        &ctx.root,
        ["status", "--porcelain=v2", "-z", "--untracked-files=no"],
    )
    .run()?;
    if status_out.truncated {
        return Err(GitError::Parse {
            what: "conflict",
            detail: "status output truncated".to_string(),
        });
    }
    let unmerged = status::parse_unmerged(&status_out.stdout)?;
    if unmerged.is_empty() {
        return Ok(Vec::new());
    }
    let stages_out = GitCommand::read(&ctx.root, ["ls-files", "-u", "-z"]).run()?;
    if stages_out.truncated {
        return Err(GitError::Parse {
            what: "conflict",
            detail: "ls-files output truncated".to_string(),
        });
    }
    let mut stages = parse_unmerged_stages(&stages_out.stdout)?;
    let mut entries = Vec::with_capacity(unmerged.len());
    for (path, code, submodule) in unmerged {
        let kind = ConflictKind::from_code(code)?;
        let present = stages.remove(&path).unwrap_or([false; 3]);
        entries.push(ConflictEntry {
            path,
            code,
            stages: present,
            kind,
            submodule,
        });
    }
    Ok(entries)
}

fn side_arg(side: Side) -> &'static str {
    match side {
        Side::Ours => "--ours",
        Side::Theirs => "--theirs",
    }
}

/// Check out one side of a conflicted path and mark it resolved
/// (`git checkout --ours|--theirs -- <path>`, then `git add -- <path>`).
pub fn take_side(ctx: &RepositoryContext, path: &RepoPath, side: Side) -> Result<(), GitError> {
    let validated = validated_paths(ctx, std::slice::from_ref(path))?;
    let mut checkout: Vec<OsString> = vec![
        OsString::from("checkout"),
        OsString::from(side_arg(side)),
        OsString::from("--"),
    ];
    checkout.extend(validated.iter().cloned());
    GitCommand::write(&ctx.root, checkout).run()?;
    mark_resolved(ctx, path)
}

/// Keep the working-tree file and mark the path resolved (`git add -- <path>`).
pub fn keep_file(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    if !ctx.root.join(path.as_path()).exists() {
        return Err(failed("file is missing — use Delete file"));
    }
    mark_resolved(ctx, path)
}

/// Delete the path and mark it resolved (`git rm -- <path>`). Used for
/// delete/modify conflicts and both-deleted entries.
pub fn delete_file(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    let validated = validated_paths(ctx, std::slice::from_ref(path))?;
    let mut args: Vec<OsString> = vec![OsString::from("rm"), OsString::from("--")];
    args.extend(validated);
    GitCommand::write(&ctx.root, args).run().map(|_| ())
}

/// Mark a path resolved by staging its current working-tree state
/// (`git add -- <path>`).
pub fn mark_resolved(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    let validated = validated_paths(ctx, std::slice::from_ref(path))?;
    let mut args: Vec<OsString> = vec![OsString::from("add"), OsString::from("--")];
    args.extend(validated);
    GitCommand::write(&ctx.root, args).run().map(|_| ())
}

/// Scan `path` for conflict marker lines (`<<<<<<< `, `=======`,
/// `>>>>>>> `). Reads at most [`MAX_MARKER_SCAN_BYTES`]. Files larger than
/// the cap, files with a NUL byte, and unreadable files return
/// [`MarkerScan::Unknown`] (callers treat unknown as "markers possible").
pub fn scan_conflict_markers(path: &Path) -> MarkerScan {
    let Ok(file) = File::open(path) else {
        return MarkerScan::Unknown;
    };
    let too_long = file
        .metadata()
        .map(|metadata| metadata.len() > MAX_MARKER_SCAN_BYTES as u64)
        .unwrap_or(true);
    let mut reader = BufReader::new(file.take(MAX_MARKER_SCAN_BYTES as u64));
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {
                return if too_long {
                    MarkerScan::Unknown
                } else {
                    MarkerScan::Absent
                };
            }
            Ok(_) => {}
            Err(_) => return MarkerScan::Unknown,
        }
        if line.contains(&0) {
            return MarkerScan::Unknown;
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"<<<<<<< ")
            || line.starts_with(b"=======")
            || line.starts_with(b">>>>>>> ")
        {
            return MarkerScan::Present;
        }
    }
}

/// Whether `path` definitely contains conflict marker lines. Unknown scans
/// (binary, oversized, unreadable) return false; use [`scan_conflict_markers`]
/// when deciding whether to confirm.
pub fn has_conflict_markers(path: &Path) -> bool {
    scan_conflict_markers(path) == MarkerScan::Present
}

/// The current branch (or short SHA / unborn branch name) for "ours".
fn current_side_label(ctx: &RepositoryContext) -> Option<String> {
    match &ctx.head {
        Head::Branch(name) | Head::Unborn(name) if !name.is_empty() => Some(name.clone()),
        Head::Detached(oid) => Some(short(oid.as_str())),
        _ => None,
    }
}

/// First ref in `namespace` whose tip is exactly `oid`
/// (`for-each-ref --points-at`), skipping symbolic `HEAD` entries.
fn ref_at(ctx: &RepositoryContext, oid: &Oid, namespace: &str) -> Option<String> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "for-each-ref",
            "--points-at",
            oid.as_str(),
            "--format=%(refname)",
            namespace,
        ],
    )
    .run()
    .ok()?;
    if out.truncated {
        return None;
    }
    let prefix = format!("{namespace}/");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.ends_with("/HEAD"))
        .filter_map(|line| line.strip_prefix(&prefix).or(Some(line)))
        .map(str::to_string)
        .next()
}

/// First local branch whose tip is exactly `oid`.
fn branch_at(ctx: &RepositoryContext, oid: &Oid) -> Option<String> {
    ref_at(ctx, oid, "refs/heads")
}

/// First remote-tracking ref whose tip is exactly `oid`.
fn remote_branch_at(ctx: &RepositoryContext, oid: &Oid) -> Option<String> {
    ref_at(ctx, oid, "refs/remotes")
}

/// Resolve a ref name to its commit id.
fn ref_oid(ctx: &RepositoryContext, spec: &str) -> Option<Oid> {
    let out = GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", spec])
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    Oid::new(String::from_utf8_lossy(&out.stdout).trim()).ok()
}

/// Configured upstream ref of `full_ref` (for example
/// `refs/remotes/origin/main`).
fn upstream_ref(ctx: &RepositoryContext, full_ref: &str) -> Option<String> {
    let out = GitCommand::read(
        &ctx.root,
        ["for-each-ref", "--format=%(upstream)", full_ref],
    )
    .run()
    .ok()?;
    if out.truncated {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// Short display name of a full ref (`refs/heads/x` -> `x`,
/// `refs/remotes/origin/main` -> `origin/main`).
fn short_ref_name(full_ref: &str) -> &str {
    full_ref
        .strip_prefix("refs/heads/")
        .or_else(|| full_ref.strip_prefix("refs/remotes/"))
        .or_else(|| full_ref.strip_prefix("refs/"))
        .unwrap_or(full_ref)
}

/// Best-effort branch name for a commit via `git name-rev`.
fn name_rev(ctx: &RepositoryContext, oid: &Oid) -> Option<String> {
    let out = GitCommand::read(&ctx.root, ["name-rev", "--name-only", oid.as_str()])
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!name.is_empty() && name != "undefined").then_some(name)
}

fn commit_subject(ctx: &RepositoryContext, oid: &Oid) -> Option<String> {
    let out = GitCommand::read(
        &ctx.root,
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

fn oid_from_file(path: &Path) -> Option<Oid> {
    let raw = read_trimmed(path)?;
    Oid::new(raw.split_whitespace().next().unwrap_or("")).ok()
}

/// Commit OID from the first `commit <sha>` line of `SQUASH_MSG`.
fn squash_commit_oid(path: &Path) -> Option<Oid> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .filter_map(|line| line.strip_prefix("commit "))
        .find_map(|sha| Oid::new(sha.trim()).ok())
}

/// Branch name quoted in the first line of `MERGE_MSG` and whether the
/// message came from a remote URL (`Merge branch 'main' of <url>`).
struct MergeMsgBranch {
    name: String,
    from_remote: bool,
}

fn merge_msg_branch(git_dir: &Path) -> Option<MergeMsgBranch> {
    let text = std::fs::read_to_string(git_dir.join("MERGE_MSG")).ok()?;
    let first = text.lines().next()?.trim();
    if !first.starts_with("Merge ") {
        return None;
    }
    let start = first.find('\'')? + 1;
    let rest = &first[start..];
    let end = rest.find('\'')?;
    let name = rest[..end].trim();
    if name.is_empty() {
        return None;
    }
    let tail = rest[end + 1..].trim_start();
    Some(MergeMsgBranch {
        name: name.to_string(),
        from_remote: tail.starts_with("of "),
    })
}

fn merge_labels(ctx: &RepositoryContext) -> SideLabels {
    let ours = current_side_label(ctx).unwrap_or_else(|| "ours".to_string());
    let theirs = oid_from_file(&ctx.git_dir.join("MERGE_HEAD"))
        .map(|oid| {
            let msg = merge_msg_branch(&ctx.git_dir);
            let name = msg.as_ref().map(|msg| msg.name.as_str());
            let from_remote = msg.as_ref().is_some_and(|msg| msg.from_remote);
            if from_remote || name == Some(ours.as_str()) {
                if let Some(remote) = remote_branch_at(ctx, &oid) {
                    return remote;
                }
                return match name {
                    Some(name) => format!("{name} ({})", short(oid.as_str())),
                    None => short(oid.as_str()),
                };
            }
            msg.map(|msg| msg.name)
                .or_else(|| name_rev(ctx, &oid))
                .unwrap_or_else(|| short(oid.as_str()))
        })
        .unwrap_or_else(|| "theirs".to_string());
    SideLabels { ours, theirs }
}

fn rebase_labels(ctx: &RepositoryContext) -> SideLabels {
    let dir = if ctx.git_dir.join("rebase-merge").is_dir() {
        ctx.git_dir.join("rebase-merge")
    } else if ctx.git_dir.join("rebase-apply").is_dir() {
        ctx.git_dir.join("rebase-apply")
    } else {
        return SideLabels::default();
    };
    let head_ref = read_trimmed(&dir.join("head-name")).map(|raw| {
        if raw.starts_with("refs/") {
            raw
        } else {
            format!("refs/heads/{raw}")
        }
    });
    let upstream = head_ref.as_deref().and_then(|full| upstream_ref(ctx, full));
    let ours = oid_from_file(&dir.join("onto"))
        .map(|oid| {
            if let Some(upstream) = upstream.as_deref()
                && ref_oid(ctx, upstream) == Some(oid.clone())
            {
                return short_ref_name(upstream).to_string();
            }
            branch_at(ctx, &oid)
                .or_else(|| remote_branch_at(ctx, &oid))
                .unwrap_or_else(|| short(oid.as_str()))
        })
        .unwrap_or_else(|| "ours".to_string());
    let theirs = read_trimmed(&dir.join("head-name"))
        .and_then(|raw| {
            let name = raw
                .strip_prefix("refs/heads/")
                .or_else(|| raw.strip_prefix("refs/"))
                .unwrap_or(&raw)
                .trim()
                .to_string();
            if name.is_empty() || name == "detached HEAD" {
                None
            } else if let Ok(oid) = Oid::new(&name) {
                Some(short(oid.as_str()))
            } else {
                Some(name)
            }
        })
        .unwrap_or_else(|| "theirs".to_string());
    SideLabels { ours, theirs }
}

fn sequencer_labels(ctx: &RepositoryContext, head_file: &str, prefix: Option<&str>) -> SideLabels {
    let ours = current_side_label(ctx).unwrap_or_else(|| "ours".to_string());
    let theirs = oid_from_file(&ctx.git_dir.join(head_file))
        .map(|oid| {
            let rev = match prefix {
                Some(prefix) => format!("{prefix} {}", short(oid.as_str())),
                None => short(oid.as_str()),
            };
            match commit_subject(ctx, &oid) {
                Some(subject) => format!("{rev} {subject}"),
                None => rev,
            }
        })
        .unwrap_or_else(|| "theirs".to_string());
    SideLabels { ours, theirs }
}

/// Label for the incoming side when no operation state file is present
/// (`merge --squash`, `cherry-pick -n`, `stash pop`/`apply`,
/// `checkout -m`). A squash merge leaves `SQUASH_MSG` naming the squashed
/// commit; otherwise the origin is unknown.
fn no_operation_theirs(ctx: &RepositoryContext) -> String {
    let squash = ctx.git_dir.join("SQUASH_MSG");
    if squash.is_file()
        && let Some(oid) = squash_commit_oid(&squash)
    {
        let label = branch_at(ctx, &oid)
            .or_else(|| remote_branch_at(ctx, &oid))
            .unwrap_or_else(|| short(oid.as_str()));
        return format!("squash: {label}");
    }
    "incoming / local changes".to_string()
}

/// OIDs backing the two labels, for the final distinctness guard.
fn side_oids(
    ctx: &RepositoryContext,
    in_progress_kind: Option<InProgressKind>,
) -> (Option<Oid>, Option<Oid>) {
    let head = conflict_head_oid(ctx).ok().flatten();
    match in_progress_kind {
        Some(InProgressKind::Merge) => (head, oid_from_file(&ctx.git_dir.join("MERGE_HEAD"))),
        Some(InProgressKind::Rebase) => {
            let dir = if ctx.git_dir.join("rebase-merge").is_dir() {
                ctx.git_dir.join("rebase-merge")
            } else {
                ctx.git_dir.join("rebase-apply")
            };
            (oid_from_file(&dir.join("onto")), head)
        }
        Some(InProgressKind::CherryPick) => {
            (head, oid_from_file(&ctx.git_dir.join("CHERRY_PICK_HEAD")))
        }
        Some(InProgressKind::Revert) => (head, oid_from_file(&ctx.git_dir.join("REVERT_HEAD"))),
        _ => (head, None),
    }
}

fn distinct_labels(
    ctx: &RepositoryContext,
    in_progress_kind: Option<InProgressKind>,
    mut labels: SideLabels,
) -> SideLabels {
    if labels.ours != labels.theirs {
        return labels;
    }
    let (ours_oid, theirs_oid) = side_oids(ctx, in_progress_kind);
    match ours_oid {
        Some(oid) => labels.ours.push_str(&format!(" ({})", short(oid.as_str()))),
        None => labels.ours.push_str(" (ours)"),
    }
    match theirs_oid {
        Some(oid) => labels
            .theirs
            .push_str(&format!(" ({})", short(oid.as_str()))),
        None => labels.theirs.push_str(" (theirs)"),
    }
    if labels.ours == labels.theirs {
        labels.ours.push_str(" (ours)");
        labels.theirs.push_str(" (theirs)");
    }
    labels
}

/// Human labels for the "ours" and "theirs" conflict stages of the current
/// operation. Without an operation in progress (`merge --squash`,
/// `cherry-pick -n`, `stash pop`/`apply`, `checkout -m`), "ours" is HEAD and
/// "theirs" is the incoming side (`squash: <branch>` when `SQUASH_MSG`
/// exists, otherwise `incoming / local changes`).
pub fn side_labels(
    ctx: &RepositoryContext,
    in_progress_kind: Option<InProgressKind>,
) -> SideLabels {
    let labels = match in_progress_kind {
        Some(InProgressKind::Merge) => merge_labels(ctx),
        Some(InProgressKind::Rebase) => rebase_labels(ctx),
        Some(InProgressKind::CherryPick) => sequencer_labels(ctx, "CHERRY_PICK_HEAD", None),
        Some(InProgressKind::Revert) => sequencer_labels(ctx, "REVERT_HEAD", Some("revert")),
        Some(InProgressKind::Am) => SideLabels {
            ours: "upstream".to_string(),
            theirs: "patch".to_string(),
        },
        Some(InProgressKind::Bisect | InProgressKind::StaleRebase) => SideLabels::default(),
        None => {
            let ours = current_side_label(ctx)
                .map(|branch| format!("HEAD ({branch})"))
                .unwrap_or_else(|| "HEAD".to_string());
            SideLabels {
                ours,
                theirs: no_operation_theirs(ctx),
            }
        }
    };
    distinct_labels(ctx, in_progress_kind, labels)
}

/// Refuse a conflict write when `path` is not currently unmerged. Guards
/// against acting on stale UI state after the index moved.
fn ensure_conflicted(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    let current = status::status(ctx)?;
    if current.conflicted.iter().any(|conflict| conflict == path) {
        Ok(())
    } else {
        Err(failed(format!(
            "path is no longer conflicted: {}",
            path.display_lossy()
        )))
    }
}

/// HEAD and unmerged-index facts captured when a conflict dialog opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictExpectation {
    /// HEAD commit, or `None` on an unborn branch.
    pub head: Option<Oid>,
    pub entry: ConflictEntry,
    /// FNV-1a fingerprint of `git ls-files -u -z` output.
    pub index_fingerprint: String,
}

/// Resolve HEAD's commit id, or `None` on an unborn branch.
pub fn conflict_head_oid(ctx: &RepositoryContext) -> Result<Option<Oid>, GitError> {
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", "HEAD"])
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "head",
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

fn unmerged_fingerprint(ctx: &RepositoryContext) -> Result<String, GitError> {
    let out = GitCommand::read(&ctx.root, ["ls-files", "-u", "-z"]).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "conflict",
            detail: "ls-files output truncated".to_string(),
        });
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &out.stdout {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Ok(format!("{hash:016x}"))
}

/// Capture the conflicting entry for `path` plus HEAD and the unmerged-index
/// fingerprint, or `None` when `path` is not conflicted.
pub fn expectation(
    ctx: &RepositoryContext,
    path: &RepoPath,
) -> Result<Option<ConflictExpectation>, GitError> {
    let entries = conflict_entries(ctx)?;
    let Some(entry) = entries.into_iter().find(|entry| entry.path == *path) else {
        return Ok(None);
    };
    Ok(Some(ConflictExpectation {
        head: conflict_head_oid(ctx)?,
        entry,
        index_fingerprint: unmerged_fingerprint(ctx)?,
    }))
}

/// Re-check a dialog-time expectation under the repository lock. Aborts when
/// HEAD moved or the unmerged index changed since the dialog opened.
pub fn check_expectation(
    ctx: &RepositoryContext,
    expected: &ConflictExpectation,
) -> Result<(), GitError> {
    if conflict_head_oid(ctx)? != expected.head {
        return Err(failed("HEAD changed, confirm again"));
    }
    if unmerged_fingerprint(ctx)? != expected.index_fingerprint {
        return Err(failed("conflicts changed, refresh and try again"));
    }
    ensure_conflicted(ctx, &expected.entry.path)
}

/// Check out one side and stage it, refusing paths that are no longer
/// unmerged.
pub fn resolve_side(ctx: &RepositoryContext, path: &RepoPath, side: Side) -> Result<(), GitError> {
    ensure_conflicted(ctx, path)?;
    take_side(ctx, path, side)
}

/// Keep the working-tree file for a conflicted path and stage it.
pub fn resolve_keep(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    ensure_conflicted(ctx, path)?;
    keep_file(ctx, path)
}

/// Delete a conflicted path (`git rm -- <path>`) and stage the deletion.
pub fn resolve_delete(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    ensure_conflicted(ctx, path)?;
    delete_file(ctx, path)
}

/// Stage the working-tree file of a conflicted path (after manual edits).
pub fn resolve_mark(ctx: &RepositoryContext, path: &RepoPath) -> Result<(), GitError> {
    ensure_conflicted(ctx, path)?;
    mark_resolved(ctx, path)
}
