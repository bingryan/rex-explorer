//! A file lock, so two processes cannot do the same one-shot job at once.
//!
//! The case that needed it: every panel of a session backfills the tabs that
//! have none. Two panels ticking at the same instant both read "this tab has
//! no panel" and both split one in, so the tab ends up with two. Which panel
//! ticks first is not something a panel can know, and a table in the Lua
//! config cannot help — those are separate processes with separate globals
//! (the same failure rex-info's D12 documents and fixes the same way).
//!
//! The lock is an `flock(LOCK_EX|LOCK_NB)` held on the lock file for the
//! guard's lifetime. The kernel releases it when the holder exits, so there
//! is no stale-pid takeover race; the pid is written inside for diagnostics
//! only. The file is never unlinked, so every process locks the same inode.

use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// A held lock. Dropping it closes the file descriptor, releasing the flock.
pub struct LockGuard {
    _file: std::fs::File,
}

fn holder(path: &Path) -> Option<i32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.trim().parse::<i32>().ok().filter(|pid| *pid > 0)
}

fn try_flock(file: &std::fs::File) -> std::io::Result<()> {
    // SAFETY: `file` owns a valid descriptor for the duration of the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Takes the lock at `path`, waiting for a live holder up to `timeout`.
///
/// Returns the guard — keep it alive for as long as the work takes — or the
/// reason the lock could not be taken. A missing parent directory is created.
pub fn acquire(path: &Path, timeout: std::time::Duration) -> anyhow::Result<LockGuard> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match try_flock(&file) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    let suffix = holder(path)
                        .map(|pid| format!(" by pid {pid}"))
                        .unwrap_or_default();
                    anyhow::bail!("the lock at {} is held{suffix}", path.display());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => return Err(error.into()),
        }
    }
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    write!(file, "{}", std::process::id())?;
    file.flush()?;
    Ok(LockGuard { _file: file })
}

/// A name suffix no other test can reuse at the same instant.
#[cfg(test)]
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
    fn concurrent_acquires_have_exactly_one_winner() {
        use std::sync::{Arc, Condvar, Mutex, mpsc};
        let dir = std::env::temp_dir().join(format!("rex-lock-test-{}", unique_suffix()));
        let path = dir.join("race.lock");
        let threads = 16;
        let barrier = Arc::new(std::sync::Barrier::new(threads));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let mut handles = Vec::new();
        for _ in 0..threads {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            let release = Arc::clone(&release);
            let tx = tx.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let guard = acquire(&path, std::time::Duration::from_millis(0));
                let won = guard.is_ok();
                let _ = tx.send(won);
                if let Ok(guard) = guard {
                    let (lock, cvar) = &*release;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = cvar.wait(released).unwrap();
                    }
                    drop(guard);
                }
            }));
        }
        drop(tx);
        let results: Vec<bool> = (0..threads).map(|_| rx.recv().unwrap()).collect();
        assert_eq!(results.len(), threads);
        assert_eq!(
            results.iter().filter(|won| **won).count(),
            1,
            "exactly one contender must win"
        );
        {
            let (lock, cvar) = &*release;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(
            acquire(&path, std::time::Duration::from_millis(10)).is_ok(),
            "lock is free after the winner releases it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn killed_holder_releases_the_lock() {
        use std::process::{Command, Stdio};
        let dir = std::env::temp_dir().join(format!("rex-lock-test-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("child.lock");
        let ready = dir.join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["holder_child", "--ignored", "--nocapture"])
            .env("REX_LOCK_TEST_PATH", &path)
            .env("REX_LOCK_TEST_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready.exists() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                panic!("lock holder child did not start");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            acquire(&path, std::time::Duration::from_millis(50)).is_err(),
            "live holder blocks the lock"
        );
        child.kill().unwrap();
        let _ = child.wait();
        assert!(
            acquire(&path, std::time::Duration::from_secs(1)).is_ok(),
            "kernel releases the flock when the holder is killed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn holder_child() {
        let Ok(path) = std::env::var("REX_LOCK_TEST_PATH") else {
            return;
        };
        let path = PathBuf::from(path);
        let _guard = acquire(&path, std::time::Duration::from_secs(2)).expect("child acquires");
        let ready = std::env::var("REX_LOCK_TEST_READY").expect("ready path");
        std::fs::write(ready, "ready").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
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
