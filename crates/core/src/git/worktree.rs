//! Git worktree listing and per-worktree summaries.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use std::ffi::OsString;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepositoryContext};
use super::status::parse_status;

/// How `add_worktree` chooses the new worktree's checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewWorktree {
    NewBranch(String),
    ExistingBranch(String),
    Detached(Oid),
}

/// One worktree record from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<Oid>,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub is_main: bool,
    pub is_current: bool,
}

/// Per-worktree dirty count and upstream divergence. `missing` is true when
/// the worktree directory no longer exists on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeSummary {
    pub dirty_count: u64,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub missing: bool,
}

/// Counts shown in the remove confirmation cap at this value (`200+`).
pub const IGNORED_DISPLAY_CAP: u64 = 200;
/// Example paths included in the remove confirmation.
pub const MAX_IGNORED_EXAMPLES: usize = 3;
/// Entry cap for each ignored directory walked by the snapshot.
pub const IGNORED_WALK_MAX_ENTRIES: usize = 10_000;
/// Overall time cap for the whole ignored-content snapshot.
const IGNORED_WALK_TIMEOUT: Duration = Duration::from_secs(5);

/// Fingerprint of the ignored entries snapshot shown in the remove dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IgnoredDigest {
    pub hash: u64,
    /// True only when the user explicitly confirmed removing a worktree whose
    /// ignored contents exceeded the snapshot budget, were not checked, or
    /// could not be read.
    pub allow_unverifiable: bool,
}

impl IgnoredDigest {
    /// Mark this digest as explicitly confirmed despite capped entries.
    pub fn allowing_unverifiable(self) -> Self {
        Self {
            allow_unverifiable: true,
            ..self
        }
    }
}

/// Label for the per-directory snapshot entry cap used in the unverifiable
/// confirmation.
pub fn ignored_walk_limit_label() -> String {
    format!("{}+", format_count(IGNORED_WALK_MAX_ENTRIES as u64))
}

/// One ignored entry shown as an example in the remove confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IgnoredExample {
    pub path: String,
    pub directory: bool,
    /// Files inside the directory from the bounded walk; 0 for files.
    pub files: u64,
    /// True when the directory walk exceeded its per-directory entry cap.
    pub large: bool,
    /// True when the directory itself could not be read.
    pub unreadable: bool,
    /// True when the overall snapshot deadline passed before this directory
    /// could be walked.
    pub not_checked: bool,
}

impl IgnoredExample {
    /// Dialog label: files stay bare, directories show their bounded count.
    pub fn label(&self) -> String {
        if !self.directory {
            return self.path.clone();
        }
        if self.unreadable {
            format!("{} (directory, cannot be read)", self.path)
        } else if self.large {
            format!(
                "{} (directory, {}+ files)",
                self.path,
                format_count(IGNORED_WALK_MAX_ENTRIES as u64)
            )
        } else if self.not_checked {
            format!("{} (not checked)", self.path)
        } else {
            format!(
                "{} (directory, {} {})",
                self.path,
                format_count(self.files),
                if self.files == 1 { "file" } else { "files" }
            )
        }
    }
}

/// Ignored entries present in a worktree (`! <path>` porcelain v2 records).
/// `count` is the exact total found in the bounded status output; the confirm
/// dialog displays `200+` above [`IGNORED_DISPLAY_CAP`]. `examples` keeps up to
/// [`MAX_IGNORED_EXAMPLES`] entries for the dialog. `digest` fingerprints the
/// sorted entry list plus each ignored entry's metadata snapshot so the
/// locked write can abort on any change. `capped` names directories whose
/// own walk exceeded the per-directory snapshot budget; `not_checked` names
/// directories left unwalked when the overall snapshot deadline passed;
/// `unreadable` names directories whose contents could not be read. Any of
/// them makes the snapshot unverifiable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IgnoredEntries {
    pub count: u64,
    pub examples: Vec<IgnoredExample>,
    pub digest: IgnoredDigest,
    pub capped: Vec<String>,
    pub not_checked: Vec<String>,
    pub unreadable: Vec<String>,
}

impl IgnoredEntries {
    /// True when at least one ignored directory exceeded the snapshot budget,
    /// was not checked before the deadline, or could not be read.
    pub fn is_unverifiable(&self) -> bool {
        !self.capped.is_empty() || !self.not_checked.is_empty() || !self.unreadable.is_empty()
    }

    /// Count for the confirmation detail: exact up to 200, else `200+`.
    pub fn count_label(&self) -> String {
        if self.count > IGNORED_DISPLAY_CAP {
            format!("{IGNORED_DISPLAY_CAP}+")
        } else {
            self.count.to_string()
        }
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

fn ignored_paths(raw: &[u8]) -> Vec<String> {
    raw.split(|byte| *byte == 0)
        .filter_map(|token| token.strip_prefix(b"! "))
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotRecord {
    File {
        path: String,
        size: u64,
        mtime_ns: u128,
        ino: u64,
        ctime_secs: i64,
        ctime_nsec: i64,
        dev: u64,
    },
    Symlink {
        path: String,
        target: Vec<u8>,
        ctime_secs: i64,
        ctime_nsec: i64,
        dev: u64,
    },
    Dir {
        path: String,
        mtime_ns: u128,
        ino: u64,
        ctime_secs: i64,
        ctime_nsec: i64,
        dev: u64,
    },
    Unreadable {
        path: String,
        mtime_ns: u128,
        ino: u64,
        ctime_secs: i64,
        ctime_nsec: i64,
        dev: u64,
    },
    Capped {
        path: String,
    },
    NotChecked {
        path: String,
    },
}

impl SnapshotRecord {
    fn path(&self) -> &str {
        match self {
            SnapshotRecord::File { path, .. }
            | SnapshotRecord::Symlink { path, .. }
            | SnapshotRecord::Dir { path, .. }
            | SnapshotRecord::Unreadable { path, .. }
            | SnapshotRecord::Capped { path }
            | SnapshotRecord::NotChecked { path } => path,
        }
    }
}

fn digest_snapshot(records: &[SnapshotRecord]) -> IgnoredDigest {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    fn bytes(hash: &mut u64, data: &[u8]) {
        for byte in data {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(PRIME);
        }
    }
    fn text(hash: &mut u64, value: &str) {
        bytes(hash, &(value.len() as u64).to_le_bytes());
        bytes(hash, value.as_bytes());
    }
    let mut sorted: Vec<&SnapshotRecord> = records.iter().collect();
    sorted.sort_by(|left, right| left.path().cmp(right.path()));
    let mut hash = OFFSET;
    bytes(&mut hash, &(sorted.len() as u64).to_le_bytes());
    for record in sorted {
        match record {
            SnapshotRecord::File {
                path,
                size,
                mtime_ns,
                ino,
                ctime_secs,
                ctime_nsec,
                dev,
            } => {
                bytes(&mut hash, &[0]);
                text(&mut hash, path);
                bytes(&mut hash, &size.to_le_bytes());
                bytes(&mut hash, &mtime_ns.to_le_bytes());
                bytes(&mut hash, &ino.to_le_bytes());
                bytes(&mut hash, &ctime_secs.to_le_bytes());
                bytes(&mut hash, &ctime_nsec.to_le_bytes());
                bytes(&mut hash, &dev.to_le_bytes());
            }
            SnapshotRecord::Symlink {
                path,
                target,
                ctime_secs,
                ctime_nsec,
                dev,
            } => {
                bytes(&mut hash, &[1]);
                text(&mut hash, path);
                bytes(&mut hash, &(target.len() as u64).to_le_bytes());
                bytes(&mut hash, target);
                bytes(&mut hash, &ctime_secs.to_le_bytes());
                bytes(&mut hash, &ctime_nsec.to_le_bytes());
                bytes(&mut hash, &dev.to_le_bytes());
            }
            SnapshotRecord::Dir {
                path,
                mtime_ns,
                ino,
                ctime_secs,
                ctime_nsec,
                dev,
            } => {
                bytes(&mut hash, &[2]);
                text(&mut hash, path);
                bytes(&mut hash, &mtime_ns.to_le_bytes());
                bytes(&mut hash, &ino.to_le_bytes());
                bytes(&mut hash, &ctime_secs.to_le_bytes());
                bytes(&mut hash, &ctime_nsec.to_le_bytes());
                bytes(&mut hash, &dev.to_le_bytes());
            }
            SnapshotRecord::Unreadable {
                path,
                mtime_ns,
                ino,
                ctime_secs,
                ctime_nsec,
                dev,
            } => {
                bytes(&mut hash, &[4]);
                text(&mut hash, path);
                bytes(&mut hash, &mtime_ns.to_le_bytes());
                bytes(&mut hash, &ino.to_le_bytes());
                bytes(&mut hash, &ctime_secs.to_le_bytes());
                bytes(&mut hash, &ctime_nsec.to_le_bytes());
                bytes(&mut hash, &dev.to_le_bytes());
            }
            SnapshotRecord::Capped { path } => {
                bytes(&mut hash, &[3]);
                text(&mut hash, path);
            }
            SnapshotRecord::NotChecked { path } => {
                bytes(&mut hash, &[5]);
                text(&mut hash, path);
            }
        }
    }
    IgnoredDigest {
        hash,
        allow_unverifiable: false,
    }
}

/// Parse `git status --porcelain=v2 --ignored=matching -z` records, counting
/// ignored entries and keeping up to three examples.
pub fn parse_ignored_entries(raw: &[u8]) -> IgnoredEntries {
    let paths = ignored_paths(raw);
    let examples: Vec<IgnoredExample> = paths
        .iter()
        .take(MAX_IGNORED_EXAMPLES)
        .map(|path| IgnoredExample {
            path: path.clone(),
            directory: path.ends_with('/'),
            files: 0,
            large: false,
            unreadable: false,
            not_checked: false,
        })
        .collect();
    let records: Vec<SnapshotRecord> = paths
        .iter()
        .map(|path| {
            if path.ends_with('/') {
                SnapshotRecord::Dir {
                    path: path.clone(),
                    mtime_ns: 0,
                    ino: 0,
                    ctime_secs: 0,
                    ctime_nsec: 0,
                    dev: 0,
                }
            } else {
                SnapshotRecord::File {
                    path: path.clone(),
                    size: 0,
                    mtime_ns: 0,
                    ino: 0,
                    ctime_secs: 0,
                    ctime_nsec: 0,
                    dev: 0,
                }
            }
        })
        .collect();
    IgnoredEntries {
        count: paths.len() as u64,
        examples,
        digest: digest_snapshot(&records),
        capped: Vec::new(),
        not_checked: Vec::new(),
        unreadable: Vec::new(),
    }
}

fn mtime_ns(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn inode(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn ctime_parts(meta: &std::fs::Metadata) -> (i64, i64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime(), meta.ctime_nsec())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

fn device_id(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn os_bytes(value: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        value.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        value.to_string_lossy().into_owned().into_bytes()
    }
}

fn join_rel(parent: &str, name: &OsStr) -> String {
    let name = String::from_utf8_lossy(&os_bytes(name)).into_owned();
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

struct SnapshotBudget {
    deadline: Instant,
}

impl SnapshotBudget {
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

fn file_record(path: String, meta: &std::fs::Metadata) -> SnapshotRecord {
    let (ctime_secs, ctime_nsec) = ctime_parts(meta);
    SnapshotRecord::File {
        path,
        size: meta.len(),
        mtime_ns: mtime_ns(meta),
        ino: inode(meta),
        ctime_secs,
        ctime_nsec,
        dev: device_id(meta),
    }
}

fn symlink_record(path: String, target: &OsStr, meta: &std::fs::Metadata) -> SnapshotRecord {
    let (ctime_secs, ctime_nsec) = ctime_parts(meta);
    SnapshotRecord::Symlink {
        path,
        target: os_bytes(target),
        ctime_secs,
        ctime_nsec,
        dev: device_id(meta),
    }
}

fn dir_record(path: String, meta: &std::fs::Metadata) -> SnapshotRecord {
    let (ctime_secs, ctime_nsec) = ctime_parts(meta);
    SnapshotRecord::Dir {
        path,
        mtime_ns: mtime_ns(meta),
        ino: inode(meta),
        ctime_secs,
        ctime_nsec,
        dev: device_id(meta),
    }
}

fn unreadable_record(path: String, meta: &std::fs::Metadata) -> SnapshotRecord {
    let (ctime_secs, ctime_nsec) = ctime_parts(meta);
    SnapshotRecord::Unreadable {
        path,
        mtime_ns: mtime_ns(meta),
        ino: inode(meta),
        ctime_secs,
        ctime_nsec,
        dev: device_id(meta),
    }
}

enum PreparedTop {
    Ready {
        relative: String,
        record: SnapshotRecord,
    },
    Dir {
        relative: String,
        full: PathBuf,
        meta: std::fs::Metadata,
    },
}

enum DirWalk {
    Complete {
        records: Vec<SnapshotRecord>,
        files: u64,
        unreadable: Vec<String>,
    },
    TopUnreadable(SnapshotRecord),
    Capped,
    NotChecked,
}

fn snapshot_directory(
    full: &Path,
    dir_rel: &str,
    root_meta: &std::fs::Metadata,
    budget: &mut SnapshotBudget,
) -> Result<DirWalk, GitError> {
    let mut records = Vec::new();
    let mut files = 0u64;
    let mut unreadable = Vec::new();
    let mut stack = vec![(
        full.to_path_buf(),
        dir_rel.to_string(),
        Some(root_meta.clone()),
    )];
    let mut first = true;
    let mut entries = 0usize;
    while let Some((full, rel, known_meta)) = stack.pop() {
        let is_root = first;
        first = false;
        if budget.expired() {
            return Ok(DirWalk::NotChecked);
        }
        if entries >= IGNORED_WALK_MAX_ENTRIES {
            return Ok(DirWalk::Capped);
        }
        entries += 1;
        let meta = match known_meta {
            Some(meta) => meta,
            None => std::fs::symlink_metadata(&full)?,
        };
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            let target = std::fs::read_link(&full)?;
            records.push(symlink_record(rel, target.as_os_str(), &meta));
            files += 1;
        } else if file_type.is_dir() {
            let dir_rel = if rel.ends_with('/') {
                rel
            } else {
                format!("{rel}/")
            };
            match std::fs::read_dir(&full) {
                Ok(entries) => {
                    let mut children: Vec<_> = entries.collect::<Result<_, _>>()?;
                    children.sort_by_key(|entry| os_bytes(entry.file_name().as_os_str()));
                    records.push(dir_record(dir_rel.clone(), &meta));
                    for child in children.into_iter().rev() {
                        let child_rel = join_rel(&dir_rel, &child.file_name());
                        stack.push((child.path(), child_rel, None));
                    }
                }
                Err(_) if is_root => {
                    return Ok(DirWalk::TopUnreadable(unreadable_record(dir_rel, &meta)));
                }
                Err(_) => {
                    records.push(unreadable_record(dir_rel.clone(), &meta));
                    unreadable.push(dir_rel);
                }
            }
        } else {
            records.push(file_record(rel, &meta));
            files += 1;
        }
    }
    Ok(DirWalk::Complete {
        records,
        files,
        unreadable,
    })
}

/// Snapshot ignored entries in the worktree at `path` with per-entry metadata
/// (size, mtime, inode, or symlink target). Each ignored directory has its own
/// entry budget; one overall time deadline bounds the whole snapshot. Git
/// failures, timeouts, truncated output, and filesystem errors are errors so
/// callers can fail closed.
pub fn ignored_entries(path: &Path) -> Result<IgnoredEntries, GitError> {
    ignored_entries_with_timeout(path, IGNORED_WALK_TIMEOUT)
}

/// [`ignored_entries`] with an explicit overall deadline, for tests.
#[doc(hidden)]
pub fn ignored_entries_with_timeout(
    path: &Path,
    timeout: Duration,
) -> Result<IgnoredEntries, GitError> {
    if !path.is_dir() {
        return Err(failed(format!(
            "worktree directory is missing: {}",
            path.display()
        )));
    }
    let out = GitCommand::read(
        path,
        [
            "status",
            "--porcelain=v2",
            "--ignored=matching",
            "-z",
            "--untracked-files=all",
        ],
    )
    .run()?;
    if out.truncated {
        return Err(parse_error("ignored entries output truncated"));
    }
    let mut paths = ignored_paths(&out.stdout);
    paths.sort();
    let mut budget = SnapshotBudget {
        deadline: Instant::now() + timeout,
    };
    // Phase 1: stat every top-level ignored entry without walking. Files and
    // symlinks are always recorded in full; only directories are walked below.
    let mut prepared = Vec::with_capacity(paths.len());
    for relative in &paths {
        let fs_relative = relative.trim_end_matches('/');
        let full = path.join(fs_relative);
        let meta = std::fs::symlink_metadata(&full)?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            let target = std::fs::read_link(&full)?;
            prepared.push(PreparedTop::Ready {
                relative: relative.clone(),
                record: symlink_record(relative.clone(), target.as_os_str(), &meta),
            });
        } else if file_type.is_dir() {
            let dir_rel = if relative.ends_with('/') {
                relative.clone()
            } else {
                format!("{relative}/")
            };
            prepared.push(PreparedTop::Dir {
                relative: dir_rel,
                full,
                meta,
            });
        } else {
            prepared.push(PreparedTop::Ready {
                relative: relative.clone(),
                record: file_record(relative.clone(), &meta),
            });
        }
    }
    // Phase 2: walk directories, each under its own entry budget and the
    // shared overall time deadline.
    let mut records = Vec::new();
    let mut examples = Vec::new();
    let mut capped = Vec::new();
    let mut not_checked = Vec::new();
    let mut unreadable = Vec::new();
    for top in prepared {
        match top {
            PreparedTop::Ready { relative, record } => {
                records.push(record);
                examples.push(IgnoredExample {
                    path: relative,
                    directory: false,
                    files: 0,
                    large: false,
                    unreadable: false,
                    not_checked: false,
                });
            }
            PreparedTop::Dir {
                relative,
                full,
                meta,
            } => match snapshot_directory(&full, &relative, &meta, &mut budget)? {
                DirWalk::Complete {
                    records: dir_records,
                    files,
                    unreadable: dir_unreadable,
                } => {
                    records.extend(dir_records);
                    unreadable.extend(dir_unreadable);
                    examples.push(IgnoredExample {
                        path: relative,
                        directory: true,
                        files,
                        large: false,
                        unreadable: false,
                        not_checked: false,
                    });
                }
                DirWalk::TopUnreadable(record) => {
                    records.push(record);
                    unreadable.push(relative.clone());
                    examples.push(IgnoredExample {
                        path: relative,
                        directory: true,
                        files: 0,
                        large: false,
                        unreadable: true,
                        not_checked: false,
                    });
                }
                DirWalk::Capped => {
                    records.push(SnapshotRecord::Capped {
                        path: relative.clone(),
                    });
                    capped.push(relative.clone());
                    examples.push(IgnoredExample {
                        path: relative,
                        directory: true,
                        files: 0,
                        large: true,
                        unreadable: false,
                        not_checked: false,
                    });
                }
                DirWalk::NotChecked => {
                    records.push(SnapshotRecord::NotChecked {
                        path: relative.clone(),
                    });
                    not_checked.push(relative.clone());
                    examples.push(IgnoredExample {
                        path: relative,
                        directory: true,
                        files: 0,
                        large: false,
                        unreadable: false,
                        not_checked: true,
                    });
                }
            },
        }
    }
    examples.truncate(MAX_IGNORED_EXAMPLES);
    Ok(IgnoredEntries {
        count: paths.len() as u64,
        examples,
        digest: digest_snapshot(&records),
        capped,
        not_checked,
        unreadable,
    })
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn parse_error(detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what: "worktrees",
        detail: detail.into(),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => a == b,
    }
}

/// Parse `git worktree list --porcelain -z` output. Fields are NUL-separated;
/// an empty field terminates one worktree record.
pub fn parse_worktree_list(
    raw: &[u8],
    current_root: Option<&Path>,
) -> Result<Vec<Worktree>, GitError> {
    let mut worktrees = Vec::new();
    let fields = raw.split(|byte| *byte == 0);
    let mut path: Option<PathBuf> = None;
    let mut head: Option<Oid> = None;
    let mut branch: Option<String> = None;
    let mut detached = false;
    let mut bare = false;
    let mut locked: Option<String> = None;
    let mut prunable: Option<String> = None;
    let mut is_main = false;

    let finish = |worktrees: &mut Vec<Worktree>,
                  path: &mut Option<PathBuf>,
                  head: &mut Option<Oid>,
                  branch: &mut Option<String>,
                  detached: &mut bool,
                  bare: &mut bool,
                  locked: &mut Option<String>,
                  prunable: &mut Option<String>,
                  is_main: &mut bool| {
        if let Some(record_path) = path.take() {
            let current = current_root.is_some_and(|root| same_path(root, &record_path));
            worktrees.push(Worktree {
                path: record_path,
                head: head.take(),
                branch: branch.take(),
                detached: std::mem::take(detached),
                bare: std::mem::take(bare),
                locked: locked.take(),
                prunable: prunable.take(),
                is_main: std::mem::replace(is_main, false),
                is_current: current,
            });
        }
    };

    for field in fields {
        if field.is_empty() {
            finish(
                &mut worktrees,
                &mut path,
                &mut head,
                &mut branch,
                &mut detached,
                &mut bare,
                &mut locked,
                &mut prunable,
                &mut is_main,
            );
            continue;
        }
        let key_end = field
            .iter()
            .position(|byte| *byte == b' ')
            .unwrap_or(field.len());
        let key = &field[..key_end];
        let rest_bytes = if key_end < field.len() {
            &field[key_end + 1..]
        } else {
            &[][..]
        };
        let rest = String::from_utf8_lossy(rest_bytes);
        match key {
            b"worktree" => {
                if path.is_some() {
                    finish(
                        &mut worktrees,
                        &mut path,
                        &mut head,
                        &mut branch,
                        &mut detached,
                        &mut bare,
                        &mut locked,
                        &mut prunable,
                        &mut is_main,
                    );
                }
                path = Some(path_from_bytes(rest_bytes));
                is_main = worktrees.is_empty();
            }
            b"HEAD" => {
                head = Some(Oid::new(rest.as_ref())?);
            }
            b"branch" => {
                let name = rest.strip_prefix("refs/heads/").unwrap_or(rest.as_ref());
                branch = Some(name.to_string());
                detached = false;
            }
            b"detached" => {
                detached = true;
                branch = None;
            }
            b"bare" => bare = true,
            b"locked" => locked = Some(rest.to_string()),
            b"prunable" => prunable = Some(rest.to_string()),
            _ => {}
        }
    }
    finish(
        &mut worktrees,
        &mut path,
        &mut head,
        &mut branch,
        &mut detached,
        &mut bare,
        &mut locked,
        &mut prunable,
        &mut is_main,
    );
    if worktrees
        .iter()
        .any(|worktree| worktree.path.as_os_str().is_empty())
    {
        return Err(parse_error("empty worktree path"));
    }
    Ok(worktrees)
}

/// List all worktrees of the repository `ctx` points at.
pub fn list_worktrees(ctx: &RepositoryContext) -> Result<Vec<Worktree>, GitError> {
    let out = GitCommand::read(&ctx.root, ["worktree", "list", "--porcelain", "-z"]).run()?;
    if out.truncated {
        return Err(parse_error("worktree list output truncated"));
    }
    parse_worktree_list(&out.stdout, Some(&ctx.root))
}

/// Dirty count and upstream divergence for one worktree, computed with a
/// single `git status --porcelain=v2 --branch -z` run inside that worktree.
/// A missing directory yields `Ok(missing: true)` and never stops a list.
/// Git failures, timeouts, truncation, and parse errors are returned so
/// callers can fail closed instead of showing a clean worktree.
pub fn worktree_summary(path: &Path) -> Result<WorktreeSummary, GitError> {
    if !path.is_dir() {
        return Ok(WorktreeSummary {
            missing: true,
            ..Default::default()
        });
    }
    let out = GitCommand::read(
        path,
        [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )
    .run()?;
    if out.truncated {
        return Err(parse_error("status output truncated"));
    }
    let status = parse_status(&out.stdout)?;
    let mut ahead = None;
    let mut behind = None;
    for token in out.stdout.split(|byte| *byte == 0) {
        if let Some(rest) = token.strip_prefix(b"# branch.ab ") {
            let text = String::from_utf8_lossy(rest);
            let mut parts = text.split_whitespace();
            let a = parts
                .next()
                .and_then(|value| value.strip_prefix('+'))
                .and_then(|value| value.parse::<u32>().ok());
            let b = parts
                .next()
                .and_then(|value| value.strip_prefix('-'))
                .and_then(|value| value.parse::<u32>().ok());
            ahead = a;
            behind = b;
        }
    }
    Ok(WorktreeSummary {
        dirty_count: (status.staged.len()
            + status.unstaged.len()
            + status.untracked.len()
            + status.conflicted.len()) as u64,
        ahead,
        behind,
        missing: false,
    })
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Lexically resolve a path through its deepest existing ancestor so a path
/// that does not exist yet still compares correctly with canonical roots.
fn normalized_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let mut suffix: Vec<OsString> = Vec::new();
    let mut current = path;
    while let Some(parent) = current.parent() {
        if let Some(name) = current.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            let mut out = canonical;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return out;
        }
        current = parent;
    }
    path.to_path_buf()
}

fn validate_branch_name(ctx: &RepositoryContext, branch: &str) -> Result<(), GitError> {
    if branch.trim().is_empty() {
        return Err(failed("branch name is empty"));
    }
    match GitCommand::read(ctx.root.as_path(), ["check-ref-format", "--branch", branch])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(_) => Ok(()),
        Err(GitError::Failed { .. }) => Err(failed(format!("invalid branch name: {branch}"))),
        Err(err) => Err(err),
    }
}

fn checked_out_elsewhere(
    ctx: &RepositoryContext,
    branch: &str,
) -> Result<Option<PathBuf>, GitError> {
    for worktree in list_worktrees(ctx)? {
        if worktree.branch.as_deref() == Some(branch) {
            return Ok(Some(worktree.path));
        }
    }
    Ok(None)
}

/// Add a worktree at `path` (absolute, absent or an empty directory, not
/// inside any existing worktree). `git worktree add` builds the checkout;
/// refusal errors carry the clear reason instead of a raw git message.
pub fn add_worktree(
    ctx: &RepositoryContext,
    path: &Path,
    mode: NewWorktree,
) -> Result<(), GitError> {
    if !path.is_absolute() {
        return Err(failed(format!(
            "worktree path must be absolute: {}",
            path.display()
        )));
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(failed(format!(
                    "worktree path already exists: {}",
                    path.display()
                )));
            }
            let mut entries = std::fs::read_dir(path)?;
            if entries.next().is_some() {
                return Err(failed(format!(
                    "worktree path exists and is not empty: {}",
                    path.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(GitError::Io(err)),
    }

    let target = normalized_path(path);
    for worktree in list_worktrees(ctx)? {
        let root = normalized_path(&worktree.path);
        if target.starts_with(&root) {
            return Err(failed(format!(
                "worktree path is inside existing worktree {}",
                worktree.path.display()
            )));
        }
    }

    let mut args: Vec<OsString> = vec![OsString::from("worktree"), OsString::from("add")];
    let mut commitish: Option<OsString> = None;
    match &mode {
        NewWorktree::NewBranch(branch) => {
            validate_branch_name(ctx, branch)?;
            if let Some(other) = checked_out_elsewhere(ctx, branch)? {
                return Err(failed(format!(
                    "branch {branch} is already checked out at {}",
                    other.display()
                )));
            }
            args.push(OsString::from("-b"));
            args.push(OsString::from(branch));
        }
        NewWorktree::ExistingBranch(branch) => {
            validate_branch_name(ctx, branch)?;
            if let Some(other) = checked_out_elsewhere(ctx, branch)? {
                return Err(failed(format!(
                    "branch {branch} is already checked out at {}",
                    other.display()
                )));
            }
            commitish = Some(OsString::from(branch));
        }
        NewWorktree::Detached(oid) => {
            args.push(OsString::from("--detach"));
            commitish = Some(OsString::from(oid.as_str()));
        }
    }
    args.push(OsString::from("--"));
    args.push(path.as_os_str().to_os_string());
    if let Some(commitish) = commitish {
        args.push(commitish);
    }
    GitCommand::write(&ctx.root, args).run().map(|_| ())
}

/// Remove a clean, unlocked, non-main, non-current worktree without
/// `--force`. The branch is kept. `expected_ignored` is the digest of the
/// ignored-entry snapshot shown in the confirmation dialog: if anything in
/// that snapshot changed before the write, the removal aborts and asks for a
/// new confirmation.
pub fn remove_worktree(
    ctx: &RepositoryContext,
    path: &Path,
    expected_ignored: IgnoredDigest,
) -> Result<(), GitError> {
    remove_worktree_with_timeout(ctx, path, expected_ignored, IGNORED_WALK_TIMEOUT)
}

/// [`remove_worktree`] with an explicit snapshot deadline, for tests.
#[doc(hidden)]
pub fn remove_worktree_with_timeout(
    ctx: &RepositoryContext,
    path: &Path,
    expected_ignored: IgnoredDigest,
    timeout: Duration,
) -> Result<(), GitError> {
    if !path.is_absolute() {
        return Err(failed(format!(
            "worktree path must be absolute: {}",
            path.display()
        )));
    }
    let target = normalized_path(path);
    let worktrees = list_worktrees(ctx)?;
    let Some(worktree) = worktrees
        .iter()
        .find(|worktree| normalized_path(&worktree.path) == target)
    else {
        return Err(failed(format!(
            "not a worktree of this repository: {}",
            path.display()
        )));
    };
    if worktree.is_main {
        return Err(failed("refusing to remove the main worktree"));
    }
    if worktree.is_current {
        return Err(failed("refusing to remove the current worktree"));
    }
    if worktree.locked.is_some() {
        return Err(failed(format!(
            "refusing to remove locked worktree: {}",
            worktree.path.display()
        )));
    }
    if worktree.prunable.is_some() {
        return Err(failed(format!(
            "worktree directory is missing; prune it instead: {}",
            worktree.path.display()
        )));
    }
    let summary = worktree_summary(&worktree.path)?;
    if summary.missing {
        return Err(failed(format!(
            "worktree directory is missing; prune it instead: {}",
            worktree.path.display()
        )));
    }
    if summary.dirty_count > 0 {
        return Err(failed(format!(
            "refusing to remove worktree with uncommitted changes: {}",
            worktree.path.display()
        )));
    }
    let ignored = ignored_entries_with_timeout(&worktree.path, timeout)?;
    if ignored.digest.hash != expected_ignored.hash {
        return Err(failed(format!(
            "ignored entries in worktree changed since confirmation ({} now); confirm removal again: {}",
            ignored.count_label(),
            worktree.path.display()
        )));
    }
    if ignored.is_unverifiable() && !expected_ignored.allow_unverifiable {
        let mut clauses = Vec::new();
        if !ignored.capped.is_empty() {
            clauses.push(format!(
                "are too large to check ({} entries)",
                ignored_walk_limit_label()
            ));
        }
        if !ignored.not_checked.is_empty() {
            clauses.push(format!(
                "were not checked before the snapshot deadline ({})",
                ignored.not_checked.join(", ")
            ));
        }
        if !ignored.unreadable.is_empty() {
            clauses.push(format!(
                "cannot be read ({})",
                ignored.unreadable.join(", ")
            ));
        }
        return Err(failed(format!(
            "ignored entries in worktree {}; confirm removal without checking ignored contents: {}",
            clauses.join(" and "),
            worktree.path.display()
        )));
    }
    GitCommand::write(
        &ctx.root,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--"),
            worktree.path.as_os_str().to_os_string(),
        ],
    )
    .run()
    .map(|_| ())
}

/// Prune administrative entries whose worktree directories are gone.
pub fn prune_worktrees(ctx: &RepositoryContext) -> Result<(), GitError> {
    GitCommand::write(&ctx.root, ["worktree", "prune"])
        .run()
        .map(|_| ())
}
