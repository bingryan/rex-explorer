//! Diff sources: revision/index/work-tree/empty sides and capped blob loading.

use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_QUERY};
use super::repo::{Oid, RepoPath};

/// Same 64 KiB cap as the CLI file viewer (`MAX_FILE_BYTES`).
pub const MAX_DIFF_BYTES: usize = 64 * 1024;

/// One side of a file diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSide {
    WorkTree,
    Index,
    Rev(Oid),
    Empty,
}

/// Which two sides a diff compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPair {
    pub old: DiffSide,
    pub new: DiffSide,
}

/// Bytes loaded for one side; `truncated` means the source exceeded the cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedBlob {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

impl LoadedBlob {
    fn empty() -> Self {
        Self {
            bytes: Vec::new(),
            truncated: false,
        }
    }
}

/// Load one side of a diff at `path`. Missing paths/blobs load as empty
/// (untracked, deleted, or absent-in-revision files).
pub fn load_side(root: &Path, side: &DiffSide, path: &RepoPath) -> Result<LoadedBlob, GitError> {
    load_side_with_timeout(root, side, path, TIMEOUT_QUERY)
}

/// Like [`load_side`] with an explicit timeout for the Git blob reads.
pub fn load_side_with_timeout(
    root: &Path,
    side: &DiffSide,
    path: &RepoPath,
    timeout: Duration,
) -> Result<LoadedBlob, GitError> {
    match side {
        DiffSide::Empty => Ok(LoadedBlob::empty()),
        DiffSide::WorkTree => load_worktree(root, path),
        DiffSide::Index => {
            let mut spec = OsString::from(":0:");
            spec.push(path.as_path().as_os_str());
            load_git_blob(root, spec, timeout)
        }
        DiffSide::Rev(oid) => {
            let mut spec = OsString::from(oid.as_str());
            spec.push(":");
            spec.push(path.as_path().as_os_str());
            load_git_blob(root, spec, timeout)
        }
    }
}

fn load_git_blob(root: &Path, spec: OsString, timeout: Duration) -> Result<LoadedBlob, GitError> {
    let out = GitCommand::new(root)
        .arg("cat-file")
        .arg("blob")
        .arg(spec)
        .max_stdout(MAX_DIFF_BYTES)
        .kill_on_cap(true)
        .timeout(timeout)
        .run();
    match out {
        Ok(out) => Ok(LoadedBlob {
            bytes: out.stdout,
            truncated: out.truncated,
        }),
        // Missing in the revision/index is an empty side, not an error.
        Err(GitError::Failed { .. }) => Ok(LoadedBlob::empty()),
        Err(err) => Err(err),
    }
}

fn load_worktree(root: &Path, path: &RepoPath) -> Result<LoadedBlob, GitError> {
    reject_symlink_parents(root, path)?;
    let full = root.join(path.as_path());
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(LoadedBlob::empty()),
        Err(err) => return Err(GitError::Io(err)),
    };
    if meta.file_type().is_symlink() {
        // Git stores the link target text, never the target's contents.
        let target = std::fs::read_link(&full)?;
        let mut bytes = path_bytes(&target);
        let truncated = bytes.len() > MAX_DIFF_BYTES;
        bytes.truncate(MAX_DIFF_BYTES);
        return Ok(LoadedBlob { bytes, truncated });
    }
    if !meta.is_file() {
        return Ok(LoadedBlob::empty());
    }
    let truncated = meta.len() > MAX_DIFF_BYTES as u64;
    // O_NOFOLLOW closes the swap race between the parent check / metadata
    // and the open: a file swapped for a symlink fails instead of following.
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&full)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(&full)?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_DIFF_BYTES as u64) as usize);
    file.take(MAX_DIFF_BYTES as u64).read_to_end(&mut bytes)?;
    Ok(LoadedBlob { bytes, truncated })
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

/// Reject a path whose parent directories under `root` contain a symlink, so
/// a working-tree read can never escape the repository.
pub(super) fn reject_symlink_parents(root: &Path, path: &RepoPath) -> Result<(), GitError> {
    let mut current = root.to_path_buf();
    let components: Vec<_> = path.as_path().components().collect();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(GitError::Parse {
                    what: "repo path",
                    detail: format!(
                        "path traverses a symlinked directory: {}",
                        path.display_lossy()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(GitError::Io(err)),
        }
    }
    Ok(())
}
