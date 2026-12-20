mod git_fixtures;

use std::path::Path;
use std::time::Duration;

use git_fixtures::*;
use rex_explorer_core::git::exec::{GitAccess, GitCommand, TIMEOUT_PROBE};
use rex_explorer_core::git::{GIT_BIN_ENV, GitError};

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
}

#[test]
fn executor_returns_stdout_on_success() {
    let _lock = env_lock();
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    let out = GitCommand::read(tmp.path(), ["rev-parse", "--is-inside-work-tree"])
        .run()
        .expect("rev-parse succeeds");
    assert!(!out.truncated);
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "true");
}

#[test]
fn executor_nonzero_exit_keeps_stderr() {
    let _lock = env_lock();
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    let err = GitCommand::read(
        tmp.path(),
        ["rev-parse", "--verify", "refs/heads/does-not-exist"],
    )
    .run()
    .expect_err("must fail");
    match err {
        GitError::Failed { code, stderr } => {
            assert_eq!(code, Some(128));
            assert!(!stderr.trim().is_empty(), "stderr must be kept");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn executor_missing_binary_is_git_not_found() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set(GIT_BIN_ENV, "/nonexistent/git");
    let err = GitCommand::read(tmp.path(), ["--version"])
        .timeout(TIMEOUT_PROBE)
        .run()
        .expect_err("missing binary must fail");
    assert!(
        matches!(err, GitError::GitNotFound),
        "expected GitNotFound, got {err:?}"
    );
}

#[test]
fn executor_timeout_kills_process_group() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("child.pid");
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
            pid_file.display()
        ),
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let err = GitCommand::read(tmp.path(), ["status"])
        .access(GitAccess::Read)
        .timeout(Duration::from_millis(1500))
        .run()
        .expect_err("must time out");
    assert!(
        matches!(err, GitError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    let entries: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    eprintln!(
        "entries: {entries:?} marker={:?}",
        std::fs::read_to_string(tmp.path().join("start.marker"))
    );
    let pid = std::fs::read_to_string(&pid_file)
        .expect("child pid recorded")
        .trim()
        .to_string();
    assert!(!pid.is_empty());
    let mut dead = false;
    for _ in 0..200 {
        let status = std::process::Command::new("kill")
            .args(["-0", &pid])
            .status()
            .expect("kill spawns");
        if !status.success() {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(dead, "sleeping child {pid} survived the process-group kill");
}

#[test]
fn executor_caps_stdout_and_reports_truncation() {
    let _lock = env_lock();
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    commit_file(
        tmp.path(),
        "a.txt",
        "a\n",
        "a long commit message",
        1_704_067_200,
    );
    let out = GitCommand::read(tmp.path(), ["log", "--format=%s"])
        .max_stdout(5)
        .run()
        .expect("log succeeds");
    assert!(
        out.truncated,
        "output longer than the cap must be truncated"
    );
    assert_eq!(out.stdout.len(), 5);
    assert_eq!(out.stdout, b"a lon");
}

#[test]
fn executor_index_lock_is_lock_held_on_write() {
    let _lock = env_lock();
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    commit_file(tmp.path(), "a.txt", "a\n", "init", 1_704_067_200);
    std::fs::write(tmp.path().join("a.txt"), "changed\n").unwrap();
    std::fs::write(tmp.path().join(".git/index.lock"), "held").unwrap();
    let err = GitCommand::write(tmp.path(), ["add", "--", "a.txt"])
        .run()
        .expect_err("locked index must fail");
    match err {
        GitError::LockHeld { lock } => {
            assert!(
                lock.to_string_lossy().ends_with("index.lock"),
                "lock path: {}",
                lock.display()
            );
        }
        other => panic!("expected LockHeld, got {other:?}"),
    }
}
