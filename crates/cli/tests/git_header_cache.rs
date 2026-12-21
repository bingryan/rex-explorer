use std::os::unix::fs::PermissionsExt;

/// Write an executable script atomically (temp, sync, chmod, rename). Rename
/// keeps the inode, so a sibling test process forked mid-write that inherited
/// the open write fd can still hit ETXTBSY on Linux; the production spawn
/// retry covers that.
fn write_script(path: &std::path::Path, body: &str) {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use rex_explorer_cli::panel::{GitHeader, GitHeaderCache};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git spawns");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct GitBinGuard {
    previous: Option<std::ffi::OsString>,
}

impl GitBinGuard {
    fn set(path: &Path) -> Self {
        let previous = std::env::var_os("REX_EXPLORER_GIT_BIN");
        // Test-only env mutation; this binary's only test holds ENV_LOCK.
        unsafe { std::env::set_var("REX_EXPLORER_GIT_BIN", path) };
        Self { previous }
    }
}

impl Drop for GitBinGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe { std::env::set_var("REX_EXPLORER_GIT_BIN", value) },
            None => unsafe { std::env::remove_var("REX_EXPLORER_GIT_BIN") },
        }
    }
}

#[test]
fn git_header_cache_runs_no_git_process_when_stamp_is_unchanged() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    if real_git.is_empty() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git_ok(&repo, &["add", "a.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let log = tmp.path().join("git-calls.log");
    let wrapper = tmp.path().join("git-wrapper");
    write_script(
        &wrapper,
        &format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            log.display(),
            real_git
        ),
    );
    let _guard = GitBinGuard::set(&wrapper);

    let mut cache = GitHeaderCache::new();
    let first = cache.refresh(Some(repo.clone()));
    assert!(matches!(first, GitHeader::Repository(_)), "{first:?}");
    let first_calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!first_calls.is_empty(), "first refresh probes git");

    let _ = std::fs::remove_file(&log);
    let second = cache.refresh(Some(repo.clone()));
    assert_eq!(second, first);
    assert!(
        !log.exists(),
        "unchanged stamp must not spawn git: {:?}",
        std::fs::read_to_string(&log).ok()
    );

    // An index change moves the stamp and re-runs the probes.
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    git_ok(&repo, &["add", "b.txt"]);
    let third = cache.refresh(Some(repo.clone()));
    match third {
        GitHeader::Repository(info) => assert!(info.dirty, "staged file is dirty"),
        other => panic!("expected repository header, got {other:?}"),
    }
    assert!(log.exists(), "changed stamp must probe git again");
}

#[test]
fn work_tree_edit_refreshes_dirty_only_when_status_runs() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git_ok(&repo, &["add", "a.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let mut cache = GitHeaderCache::new();
    let clean = cache.refresh(Some(repo.clone()));
    match &clean {
        GitHeader::Repository(info) => assert!(!info.dirty, "clean tree"),
        other => panic!("expected repository, got {other:?}"),
    }

    // Editing a tracked file moves no index/HEAD/refs stamp.
    std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
    let gated = cache.refresh(Some(repo.clone()));
    match &gated {
        GitHeader::Repository(info) => {
            assert!(!info.dirty, "stamp gate delays the dirty marker")
        }
        other => panic!("expected repository, got {other:?}"),
    }

    let forced = cache.refresh_status_now(Some(repo.clone()));
    match forced {
        GitHeader::Repository(info) => assert!(info.dirty, "work-tree edit marks dirty"),
        other => panic!("expected repository, got {other:?}"),
    }
}
