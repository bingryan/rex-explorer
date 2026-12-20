use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;
use std::time::Duration;

use rex_explorer_cli::diff::file_diff;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn run_git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must run");
    assert!(out.status.success(), "git {args:?} failed: {out:?}");
}

#[test]
fn tab2_file_diff_keeps_800ms_git_timeout() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run_git(root, &["init"]);
    std::fs::write(root.join("notes.txt"), "one\n").unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "init"]);
    std::fs::write(root.join("notes.txt"), "two\n").unwrap();
    let fake = tmp.path().join("fake-git");
    std::fs::write(&fake, "#!/bin/sh\nsleep 5\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var_os("REX_EXPLORER_GIT_BIN");
    // Test-only env mutation; this binary holds ENV_LOCK for its only test.
    unsafe { std::env::set_var("REX_EXPLORER_GIT_BIN", &fake) };
    let started = std::time::Instant::now();
    let result = file_diff(&root.join("notes.txt"));
    let elapsed = started.elapsed();
    unsafe {
        match old {
            Some(value) => std::env::set_var("REX_EXPLORER_GIT_BIN", value),
            None => std::env::remove_var("REX_EXPLORER_GIT_BIN"),
        }
    }
    assert!(result.is_none());
    assert!(
        elapsed < Duration::from_millis(2500),
        "Tab2 diff must stay near the 800 ms budget, took {elapsed:?}"
    );
}
