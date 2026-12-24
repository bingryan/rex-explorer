//! Repository discovery, HEAD/upstream, validated git identifiers, and the
//! process-free repository stamp used to detect external changes.

use std::collections::HashMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};

/// A validated 40-hex object id (stored lowercase).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Oid(String);

impl Oid {
    pub fn new(raw: &str) -> Result<Self, GitError> {
        let trimmed = raw.trim();
        if trimmed.len() != 40 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(GitError::Parse {
                what: "oid",
                detail: format!("not a 40-hex object id: {raw:?}"),
            });
        }
        Ok(Self(trimmed.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Oid {
    type Err = GitError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// A repository-relative path, normalized and guaranteed to stay under the
/// repository root: no absolute paths, no `..`, no empty path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoPath(PathBuf);

impl RepoPath {
    pub fn new(path: impl AsRef<Path>) -> Result<Self, GitError> {
        let raw = path.as_ref();
        let mut normalized = PathBuf::new();
        for component in raw.components() {
            match component {
                Component::Normal(part) => normalized.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(GitError::Parse {
                        what: "repo path",
                        detail: format!("path escapes the repository: {}", raw.display()),
                    });
                }
            }
        }
        if normalized.as_os_str().is_empty() {
            return Err(GitError::Parse {
                what: "repo path",
                detail: "empty path".to_string(),
            });
        }
        Ok(Self(normalized))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn display_lossy(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_string_lossy())
    }
}

impl FromStr for RepoPath {
    type Err = GitError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// Resolved repository context for one work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryContext {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub head: Head,
    pub upstream: Option<Upstream>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    Detached(Oid),
    Unborn(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub name: String,
    pub ahead: u32,
    pub behind: u32,
}

impl RepositoryContext {
    /// Re-read HEAD and upstream in place (after a write or an external
    /// stamp change). On error the previous values are kept.
    pub fn refresh(&mut self) -> Result<(), GitError> {
        let head = read_head(&self.root)?;
        let upstream = read_upstream(&self.root)?;
        self.head = head;
        self.upstream = upstream;
        Ok(())
    }
}

/// Whether the repository is a shallow clone.
pub fn is_shallow(root: &Path) -> bool {
    match GitCommand::read(root, ["rev-parse", "--is-shallow-repository"])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(out) if !out.truncated => String::from_utf8_lossy(&out.stdout).trim() == "true",
        _ => false,
    }
}

/// Discover the repository containing `path`.
pub fn discover(path: &Path) -> Result<RepositoryContext, GitError> {
    let out = GitCommand::read(
        path,
        [
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--absolute-git-dir",
        ],
    )
    .timeout(TIMEOUT_PROBE)
    .run()
    .map_err(|err| match err {
        GitError::Failed { ref stderr, .. }
            if stderr
                .to_ascii_lowercase()
                .contains("must be run in a work tree") =>
        {
            GitError::NotARepository {
                path: path.to_path_buf(),
            }
        }
        other => other,
    })?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "discover",
            detail: "rev-parse output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let root = lines.next().ok_or_else(|| GitError::Parse {
        what: "discover",
        detail: "missing toplevel".to_string(),
    })?;
    let _git_dir = lines.next().ok_or_else(|| GitError::Parse {
        what: "discover",
        detail: "missing git dir".to_string(),
    })?;
    let abs_git_dir = lines.next().ok_or_else(|| GitError::Parse {
        what: "discover",
        detail: "missing absolute git dir".to_string(),
    })?;
    let root = PathBuf::from(root);
    let git_dir = PathBuf::from(abs_git_dir);
    check_object_format(&root)?;
    let head = read_head(&root)?;
    let upstream = read_upstream(&root)?;
    Ok(RepositoryContext {
        root,
        git_dir,
        head,
        upstream,
    })
}

/// Only SHA-1 object ids are supported by the domain model (`Oid` is 40 hex).
fn check_object_format(root: &Path) -> Result<(), GitError> {
    let out = match GitCommand::read(root, ["rev-parse", "--show-object-format"])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(out) => out,
        Err(GitError::Failed { .. }) => return Ok(()),
        Err(err) => return Err(err),
    };
    if out.truncated {
        return Err(GitError::Parse {
            what: "discover",
            detail: "rev-parse object format output truncated".to_string(),
        });
    }
    let format = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if format.is_empty() || format == "sha1" {
        Ok(())
    } else {
        Err(GitError::UnsupportedObjectFormat(format))
    }
}

fn read_head(root: &Path) -> Result<Head, GitError> {
    let symbolic = GitCommand::read(root, ["symbolic-ref", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run();
    let branch = match symbolic {
        Ok(out) if !out.truncated => String::from_utf8_lossy(&out.stdout)
            .trim()
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_string(),
        Ok(_) => String::new(),
        Err(GitError::Failed { .. }) => String::new(),
        Err(err) => return Err(err),
    };
    let rev = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run();
    match rev {
        Ok(out) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "head",
                    detail: "rev-parse output truncated".to_string(),
                });
            }
            let oid = Oid::new(String::from_utf8_lossy(&out.stdout).trim())?;
            if branch.is_empty() {
                Ok(Head::Detached(oid))
            } else {
                Ok(Head::Branch(branch))
            }
        }
        Err(GitError::Failed { .. }) => {
            if branch.is_empty() {
                Err(GitError::Parse {
                    what: "head",
                    detail: "HEAD is neither a branch nor a commit".to_string(),
                })
            } else {
                Ok(Head::Unborn(branch))
            }
        }
        Err(err) => Err(err),
    }
}

fn read_upstream(root: &Path) -> Result<Option<Upstream>, GitError> {
    let name_out = match GitCommand::read(
        root,
        [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .timeout(TIMEOUT_PROBE)
    .run()
    {
        Ok(out) if !out.truncated => out,
        Ok(_) => return Ok(None),
        Err(GitError::Failed { .. }) => return Ok(None),
        Err(err) => return Err(err),
    };
    let name = String::from_utf8_lossy(&name_out.stdout).trim().to_string();
    if name.is_empty() {
        return Ok(None);
    }
    let counts = match GitCommand::read(
        root,
        ["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    )
    .timeout(TIMEOUT_PROBE)
    .run()
    {
        Ok(out) if !out.truncated => out,
        Ok(_) => return Ok(None),
        Err(GitError::Failed { .. }) => return Ok(None),
        Err(err) => return Err(err),
    };
    let text = String::from_utf8_lossy(&counts.stdout);
    let mut parts = text.split_whitespace();
    let behind = parts.next().and_then(|p| p.parse::<u32>().ok());
    let ahead = parts.next().and_then(|p| p.parse::<u32>().ok());
    match (ahead, behind) {
        (Some(ahead), Some(behind)) => Ok(Some(Upstream {
            name,
            ahead,
            behind,
        })),
        _ => Ok(None),
    }
}

/// Cheap, process-free repository fingerprint: index mtime+size, HEAD
/// content, the refs tree, and packed-refs. Worktree `.git` files are
/// resolved (`gitdir:`) and the common dir's refs are used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStamp {
    index: Option<(SystemTime, u64)>,
    head: Option<Vec<u8>>,
    refs: Option<(SystemTime, u64)>,
    packed_refs: Option<SystemTime>,
    worktrees: Option<SystemTime>,
    /// Presence/mtime/len of the worktree's in-progress operation state
    /// files (`REVERT_HEAD`, `CHERRY_PICK_HEAD`, `MERGE_HEAD`, `rebase-*`).
    operation: Vec<(&'static str, Option<(SystemTime, u64)>)>,
}

fn operation_fingerprint(git_dir: &Path) -> Vec<(&'static str, Option<(SystemTime, u64)>)> {
    [
        "REVERT_HEAD",
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .into_iter()
    .map(|name| {
        let stamp = std::fs::metadata(git_dir.join(name))
            .ok()
            .and_then(|meta| meta.modified().ok().map(|time| (time, meta.len())));
        (name, stamp)
    })
    .collect()
}

impl RepoStamp {
    pub fn compute(path: &Path) -> Self {
        let Some(git_dir) = resolve_git_dir(path) else {
            return Self {
                index: None,
                head: None,
                refs: None,
                packed_refs: None,
                worktrees: None,
                operation: Vec::new(),
            };
        };
        let common = common_dir(&git_dir);
        let index = std::fs::metadata(git_dir.join("index"))
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let head = std::fs::read(git_dir.join("HEAD")).ok();
        let refs = refs_fingerprint(&common.join("refs"));
        let packed_refs = std::fs::metadata(common.join("packed-refs"))
            .ok()
            .and_then(|m| m.modified().ok());
        let worktrees = std::fs::metadata(common.join("worktrees"))
            .ok()
            .and_then(|m| m.modified().ok());
        let operation = operation_fingerprint(&git_dir);
        Self {
            index,
            head,
            refs,
            packed_refs,
            worktrees,
            operation,
        }
    }
}

fn resolve_git_dir(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let entry = ancestor.join(".git");
        if entry.is_dir() {
            return Some(entry);
        }
        if entry.is_file() {
            let raw = std::fs::read_to_string(&entry).ok()?;
            let path = raw.strip_prefix("gitdir:")?.trim();
            if path.is_empty() {
                return None;
            }
            let path = Path::new(path);
            return Some(if path.is_absolute() {
                path.to_path_buf()
            } else {
                ancestor.join(path)
            });
        }
        if ancestor.join("HEAD").is_file() && ancestor.join("objects").is_dir() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

pub(super) fn common_dir(git_dir: &Path) -> PathBuf {
    let Ok(raw) = std::fs::read_to_string(git_dir.join("commondir")) else {
        return git_dir.to_path_buf();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return git_dir.to_path_buf();
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        git_dir.join(path)
    }
}

/// Process-free worktree location for `path` (a file or directory inside a
/// work tree, or the work tree root itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLocation {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Resolve `path` to its worktree root, git dir, and common dir without
/// spawning a process. Returns `None` for non-repository paths and bare
/// repositories.
pub fn locate_worktree(path: &Path) -> Option<WorktreeLocation> {
    let start = canonical_or_normalized(path);
    let start = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start
    };
    for ancestor in start.ancestors() {
        let entry = ancestor.join(".git");
        if entry.is_dir() || entry.is_file() {
            let git_dir = canonical_or_normalized(&resolve_git_dir(ancestor)?);
            let common_dir = canonical_or_normalized(&common_dir(&git_dir));
            return Some(WorktreeLocation {
                root: ancestor.to_path_buf(),
                git_dir,
                common_dir,
            });
        }
        if ancestor.join("HEAD").is_file() && ancestor.join("objects").is_dir() {
            return None;
        }
    }
    None
}

fn refs_fingerprint(refs_dir: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(refs_dir).ok()?;
    let mut max_time = meta.modified().ok();
    let mut count = 0u64;
    let mut stack = vec![refs_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            count += 1;
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if let Ok(modified) = meta.modified() {
                max_time = Some(match max_time {
                    Some(current) if current >= modified => current,
                    _ => modified,
                });
            }
            if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    max_time.map(|time| (time, count))
}

/// Group refs by target commit for decoration lookup.
pub fn decorations(refs: &[super::refs::GitRef]) -> HashMap<Oid, Vec<super::refs::GitRef>> {
    let mut map: HashMap<Oid, Vec<super::refs::GitRef>> = HashMap::new();
    for git_ref in refs {
        map.entry(git_ref.target.clone())
            .or_default()
            .push(git_ref.clone());
    }
    map
}
