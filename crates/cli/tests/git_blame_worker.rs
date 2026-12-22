use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rex_explorer_cli::git_workspace::ops::{GitReader, ReadJob, ReadResult};
use rex_explorer_core::git::exec::CancelToken;
use rex_explorer_core::git::repo::{RepoPath, discover};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct GitBinGuard {
    previous: Option<std::ffi::OsString>,
}

impl GitBinGuard {
    fn set(path: &Path) -> Self {
        let previous = std::env::var_os("REX_EXPLORER_GIT_BIN");
        // Test-only env mutation; this binary's tests hold ENV_LOCK.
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

fn write_script(path: &Path, body: &str) {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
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

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn real_git() -> String {
    let out = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("sh runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    check()
}

fn process_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn slow_blame_does_not_delay_status_and_cancel_kills_it() {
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

    let pid_file = tmp.path().join("blame.pid");
    let wrapper = tmp.path().join("fake-git");
    write_script(
        &wrapper,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" blame \"*) sleep 30 & echo $! > '{}'; wait $! ;;\n  *) exec '{}' \"$@\" ;;\nesac\n",
            pid_file.display(),
            real_git()
        ),
    );
    let _guard = GitBinGuard::set(&wrapper);
    let ctx = discover(&repo).unwrap();
    let reader = GitReader::spawn();
    let cancel = CancelToken::new();
    assert!(reader.submit(ReadJob::Blame {
        generation: 1,
        repo: ctx.clone(),
        path: RepoPath::new("a.txt").unwrap(),
        rev: None,
        cancel: cancel.clone(),
    }));
    assert!(
        wait_until(Duration::from_secs(30), || pid_file.is_file()),
        "blame command never started (pid file {})",
        pid_file.display()
    );
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(pid), "fake blame process should be running");

    assert!(reader.submit(ReadJob::Changes {
        generation: 2,
        repo: ctx,
    }));
    let began = Instant::now();
    let result = reader
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|err| panic!("status read must not wait for slow blame: {err}"));
    assert!(
        matches!(result, ReadResult::Changes { .. }),
        "expected status result, got {result:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "status read waited {:?} behind slow blame",
        began.elapsed()
    );

    cancel.cancel();
    let cancelled = reader
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|err| panic!("cancelled blame result arrives: {err}"));
    match cancelled {
        ReadResult::Blame { result, .. } => {
            assert!(
                result
                    .as_ref()
                    .is_err_and(|error| error.contains("cancelled")),
                "expected cancelled blame, got {result:?}"
            );
        }
        other => panic!("expected blame result, got {other:?}"),
    }
    assert!(
        wait_until(Duration::from_secs(30), || !process_alive(pid)),
        "cancelled blame process group {pid} must be gone"
    );
}
