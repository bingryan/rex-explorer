mod git_fixtures;

use std::path::Path;
use std::time::Duration;

use git_fixtures::*;
use rex_explorer_core::git::diff::{DiffSide, load_side};
use rex_explorer_core::git::exec::{GitAccess, GitCommand, TIMEOUT_PROBE};
use rex_explorer_core::git::repo::RepoPath;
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
            "#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n",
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
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut dead = false;
    while std::time::Instant::now() < deadline {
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
fn executor_returns_within_timeout_when_descendant_holds_stdout() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    // The shell exits 0 immediately while a background child keeps stdout open.
    write_script(&fake, "#!/bin/sh\nsleep 60 &\nexit 0\n");
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = GitCommand::read(tmp.path(), ["status"])
            .access(GitAccess::Read)
            .timeout(Duration::from_millis(500))
            .run();
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|err| {
            panic!("executor must not hang on a descendant holding stdout: {err}")
        });
    let err = result.expect_err("held stdout must expire at the deadline");
    assert!(
        matches!(err, GitError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
}

#[test]
fn executor_capped_output_without_kill_keeps_draining() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    // 1 MiB of output: closing the pipe at the cap would SIGPIPE dd (141).
    write_script(
        &fake,
        "#!/bin/sh\ndd if=/dev/zero bs=1024 count=1024 2>/dev/null\nexit 0\n",
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let out = GitCommand::read(tmp.path(), ["cat-file", "blob", "x"])
        .max_stdout(4096)
        .timeout(Duration::from_secs(5))
        .run()
        .expect("capped read must succeed, not SIGPIPE the writer");
    assert!(out.truncated);
    assert_eq!(out.stdout.len(), 4096);
}

#[test]
fn executor_stdin_writer_is_bounded_by_the_deadline() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    // The child exits 0 while a descendant holds stdin and stdout open. A
    // 1 MiB write blocks in the pipe; the join must respect the deadline.
    write_script(&fake, "#!/bin/sh\nsleep 30 &\nexit 0\n");
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let started = std::time::Instant::now();
    let err = GitCommand::read(tmp.path(), ["status"])
        .stdin(vec![b'x'; 1024 * 1024])
        .timeout(Duration::from_millis(400))
        .run()
        .expect_err("held pipes must expire at the deadline");
    assert!(
        matches!(err, GitError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "stdin join must be bounded: {:?}",
        started.elapsed()
    );
}

#[test]
fn executor_kill_on_cap_returns_truncated_output() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        "#!/bin/sh\ndd if=/dev/zero bs=1024 count=128 2>/dev/null\nsleep 30\n",
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let started = std::time::Instant::now();
    let out = GitCommand::read(tmp.path(), ["cat-file", "blob", "x"])
        .max_stdout(4096)
        .kill_on_cap(true)
        .timeout(Duration::from_secs(15))
        .run()
        .expect("capped read succeeds");
    assert!(out.truncated);
    assert_eq!(out.stdout.len(), 4096);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "capped read must stop long before the 30 s command runtime: {:?}",
        started.elapsed()
    );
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

#[test]
fn blob_read_stops_at_cap_without_waiting_for_timeout() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        "#!/bin/sh\ndd if=/dev/zero bs=1024 count=128 2>/dev/null\nsleep 30\n",
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let path = RepoPath::new("big.bin").unwrap();
    let started = std::time::Instant::now();
    let blob = load_side(
        tmp.path(),
        &DiffSide::Rev(
            rex_explorer_core::git::repo::Oid::new("0123456789012345678901234567890123456789")
                .unwrap(),
        ),
        &path,
    )
    .expect("oversized blob is a truncated result");
    assert!(blob.truncated);
    assert_eq!(
        blob.bytes.len(),
        rex_explorer_core::git::diff::MAX_DIFF_BYTES
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "blob read must stop at the cap: {:?}",
        started.elapsed()
    );
}

#[test]
fn non_network_command_does_not_spawn_ssh_config_probe() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    let log = tmp.path().join("git.log");
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let out = GitCommand::read(tmp.path(), ["status"]).run().unwrap();
    assert!(out.stdout.is_empty());
    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<_> = logged.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "a status call must spawn exactly one git process: {lines:?}"
    );
    assert!(lines[0].contains("status"), "{lines:?}");
    assert!(
        !logged.contains("core.sshCommand"),
        "status must not probe core.sshCommand: {logged}"
    );
}

#[test]
fn network_command_resolves_ssh_config_once_per_repo() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    let log = tmp.path().join("git.log");
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    for _ in 0..5 {
        GitCommand::read(tmp.path(), ["fetch", "origin"])
            .network(true)
            .run()
            .unwrap();
    }
    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<_> = logged.lines().collect();
    assert_eq!(
        lines.iter().filter(|line| line.contains("fetch")).count(),
        5,
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .filter(|line| line.contains("core.sshCommand"))
            .count()
            <= 1,
        "ssh config probe must be resolved at most once per repo: {lines:?}"
    );
    assert!(
        lines.len() <= 6,
        "repeated network commands must not re-probe ssh config: {lines:?}"
    );
}
