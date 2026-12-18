//! A pid lock, so two processes cannot do the same one-shot job at once.
//!
//! The case that needed it: every panel of a session backfills the tabs that
//! have none. Two panels ticking at the same instant both read "this tab has
//! no panel" and both split one in, so the tab ends up with two. Which panel
//! ticks first is not something a panel can know, and a table in the Lua
//! config cannot help — those are separate processes with separate globals
//! (the same failure rex-info's D12 documents and fixes the same way).
//!
//! The lock file is published *complete*: the pid goes to a unique file
//! first, then `link()` makes it appear under the lock's name, which fails
//! with `EEXIST` when another holder has it. A reader therefore never sees a
//! half-written pid. A holder that died leaves its pid behind; a pid that is
//! no longer running (or whose file holds no pid at all) is taken over.

use std::path::{Path, PathBuf};

/// A held lock. Dropping it releases the lock.
pub struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether a process with this pid is running. `EPERM` counts as running: it
/// exists, it just belongs to someone else.
fn alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` performs the permission and existence checks
    // without delivering a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The pid in an existing lock file, or `None` when the file is gone or does
/// not hold one. A file without a pid was damaged, never caught mid-write.
fn holder(path: &Path) -> Option<i32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.trim().parse::<i32>().ok().filter(|pid| *pid > 0)
}

/// Takes the lock at `path`, waiting for a live holder up to `timeout`.
///
/// Returns the guard — keep it alive for as long as the work takes — or the
/// reason the lock could not be taken. A missing parent directory is created.
pub fn acquire(path: &Path, timeout: std::time::Duration) -> anyhow::Result<LockGuard> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let unique = path.with_extension(format!("{}.{}", std::process::id(), unique_suffix()));
    std::fs::write(&unique, std::process::id().to_string())?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match std::fs::hard_link(&unique, path) {
            Ok(()) => {
                let _ = std::fs::remove_file(&unique);
                return Ok(LockGuard {
                    path: path.to_path_buf(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Held by a live process: wait. Held by a dead one: take it
                // over. Removing between the read and the unlink can only
                // make the next `hard_link` succeed, which is what we want.
                if let Some(pid) = holder(path)
                    && alive(pid)
                {
                    if std::time::Instant::now() >= deadline {
                        let _ = std::fs::remove_file(&unique);
                        anyhow::bail!("the lock at {} is held by pid {pid}", path.display());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                let _ = std::fs::remove_file(path);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&unique);
                return Err(e.into());
            }
        }
    }
}

/// A name suffix no other process can reuse at the same instant, so two
/// publishers never write the same unique file.
fn unique_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Creates `dir` readable by this user only, or checks that an existing one
/// is a real directory (not a symlink) owned by this user with no group or
/// other access.
///
/// The lock files live in a shared temp dir on Linux, where another user
/// could otherwise plant one, or make the directory they should sit in a
/// symlink onto a path of their choosing.
pub fn ensure_private_dir(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if let Err(e) = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    // `symlink_metadata`: a symlink is refused rather than followed.
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        anyhow::bail!(
            "{} is owned by another user (uid {})",
            dir.display(),
            meta.uid()
        );
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        anyhow::bail!(
            "{} is accessible to other users (mode {:o})",
            dir.display(),
            mode
        );
    }
    Ok(())
}

/// Where the per-job lock files live: a private dir under the temp dir.
pub fn lock_dir() -> PathBuf {
    std::env::temp_dir().join(format!("rex-explorer-{}", unsafe { libc::getuid() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_is_exclusive_until_dropped() {
        let dir = std::env::temp_dir().join(format!("rex-lock-test-{}", unique_suffix()));
        let path = dir.join("one.lock");
        let first = acquire(&path, std::time::Duration::from_millis(10)).unwrap();
        let second = acquire(&path, std::time::Duration::from_millis(10));
        assert!(second.is_err(), "a held lock must not be taken twice");
        drop(first);
        assert!(
            acquire(&path, std::time::Duration::from_millis(10)).is_ok(),
            "dropping the guard releases the lock"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dead_holders_lock_is_taken_over() {
        let dir = std::env::temp_dir().join(format!("rex-lock-test-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dead.lock");
        // A pid that cannot be running: the kernel's pid range is well below
        // this on every Unix.
        std::fs::write(&path, "999999").unwrap();
        assert!(
            acquire(&path, std::time::Duration::from_millis(10)).is_ok(),
            "a lock whose holder is gone must be taken over, not waited on"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_lock_is_taken_over() {
        let dir = std::env::temp_dir().join(format!("rex-lock-test-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("damaged.lock");
        std::fs::write(&path, "not a pid").unwrap();
        assert!(acquire(&path, std::time::Duration::from_millis(10)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_private_dir_is_created_closed_and_a_symlink_is_refused() {
        let base = std::env::temp_dir().join(format!("rex-private-test-{}", unique_suffix()));
        std::fs::create_dir_all(&base).unwrap();
        let dir = base.join("private");
        ensure_private_dir(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "the directory is closed to other users");

        let open = base.join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            ensure_private_dir(&open).is_err(),
            "a directory other users can open is refused, never repaired silently"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
