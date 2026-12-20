//! Fixture repositories built with the real `git` binary in a tempdir.
//!
//! Shared by the core git integration tests (`mod git_fixtures;`).
#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

pub static ENV_LOCK: Mutex<()> = Mutex::new(());

pub fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct EnvGuard {
    key: &'static str,
    old: Option<OsString>,
}

impl EnvGuard {
    pub fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var_os(key);
        // Test-only env mutation; callers hold ENV_LOCK.
        unsafe { std::env::set_var(key, value) };
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // Test-only env mutation; the guard is used under ENV_LOCK.
        unsafe {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

pub fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn base_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir).args([
        "-c",
        "user.name=Test Author",
        "-c",
        "user.email=test@example.com",
        "-c",
        "init.defaultBranch=main",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.autocrlf=false",
    ]);
    command
}

pub fn git_raw(dir: &Path, args: &[&str]) -> std::process::Output {
    base_command(dir)
        .args(args)
        .output()
        .expect("git must spawn")
}

pub fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git_raw(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn init_empty_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git_ok(dir, &["init", "-q", "-b", "main"]);
    git_ok(dir, &["config", "user.name", "Test"]);
    git_ok(dir, &["config", "user.email", "test@example.com"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
}

/// Commit with fixed author/committer identity and timestamp.
pub fn commit_at(dir: &Path, message: &str, timestamp: i64) -> String {
    let date = format!("{timestamp} +0000");
    let out = base_command(dir)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .args(["commit", "-q", "-m", message])
        .output()
        .expect("git commit must spawn");
    assert!(
        out.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    git_ok(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

pub fn merge_at(dir: &Path, branch: &str, message: &str, timestamp: i64) -> String {
    let date = format!("{timestamp} +0000");
    let out = base_command(dir)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .args(["merge", "--no-ff", "-q", "-m", message, branch])
        .output()
        .expect("git merge must spawn");
    assert!(
        out.status.success(),
        "git merge {branch} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    git_ok(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

/// Write `file`, stage it, and commit it with the fixed timestamp.
pub fn commit_file(dir: &Path, file: &str, content: &str, message: &str, timestamp: i64) -> String {
    let path = dir.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, content).unwrap();
    git_ok(dir, &["add", "--", file]);
    commit_at(dir, message, timestamp)
}

/// Base topology used across the git tests. Every commit touches its own
/// file so merges never conflict; dates advance by one minute so ordering is
/// deterministic.
///
/// ```text
/// main: A─B─E─M1─H─M2─BM?─M3─J─L
///          ╲ ╱      ╲  ╱
/// feature/graph C─D─G ╲
/// feature/diff (from M1) F─I─BM─K (BM merges main into feature/diff)
/// hotfix/lock (from H) N (merged into main as M2)
/// feature/stash (from J) S (unmerged)
/// ```
///
/// Tags: `v0.1.0` lightweight on B, `v0.2.0` lightweight on M1, `v0.3.0`
/// annotated on J.
pub struct DemoRepo {
    pub _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub oids: HashMap<&'static str, String>,
}

impl DemoRepo {
    pub fn oid(&self, name: &str) -> &str {
        self.oids
            .get(name)
            .unwrap_or_else(|| panic!("no commit named {name}"))
    }
}

pub fn demo_repo() -> DemoRepo {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("demo");
    init_empty_repo(&root);
    let mut t = 1_704_067_200i64; // 2024-01-01T00:00:00Z
    let mut next = || {
        let now = t;
        t += 60;
        now
    };
    let mut oids = HashMap::new();
    let mut rec = |name: &'static str, oid: String| {
        oids.insert(name, oid);
    };

    // A, B on main.
    rec("A", commit_file(&root, "a.txt", "A\n", "commit A", next()));
    rec("B", commit_file(&root, "b.txt", "B\n", "commit B", next()));
    git_ok(&root, &["tag", "v0.1.0"]);

    // feature/graph from B: C, D, G.
    git_ok(&root, &["checkout", "-q", "-b", "feature/graph"]);
    rec("C", commit_file(&root, "c.txt", "C\n", "commit C", next()));
    rec("D", commit_file(&root, "d.txt", "D\n", "commit D", next()));
    rec("G", commit_file(&root, "g.txt", "G\n", "commit G", next()));

    // main: E, merge feature/graph as M1.
    git_ok(&root, &["checkout", "-q", "main"]);
    rec("E", commit_file(&root, "e.txt", "E\n", "commit E", next()));
    rec(
        "M1",
        merge_at(
            &root,
            "feature/graph",
            "Merge branch 'feature/graph'",
            next(),
        ),
    );
    git_ok(&root, &["tag", "v0.2.0"]);

    // main: H.
    rec("H", commit_file(&root, "h.txt", "H\n", "commit H", next()));

    // hotfix/lock from H: N, merged into main as M2.
    git_ok(&root, &["checkout", "-q", "-b", "hotfix/lock"]);
    rec("N", commit_file(&root, "n.txt", "N\n", "commit N", next()));
    git_ok(&root, &["checkout", "-q", "main"]);
    rec(
        "M2",
        merge_at(&root, "hotfix/lock", "Merge branch 'hotfix/lock'", next()),
    );

    // feature/diff from M1: F, I.
    git_ok(&root, &["checkout", "-q", "-b", "feature/diff", "v0.2.0"]);
    rec("F", commit_file(&root, "f.txt", "F\n", "commit F", next()));
    rec("I", commit_file(&root, "i.txt", "I\n", "commit I", next()));

    // Back-merge main into feature/diff, then K.
    rec(
        "BM",
        merge_at(
            &root,
            "main",
            "Merge branch 'main' into feature/diff",
            next(),
        ),
    );
    rec("K", commit_file(&root, "k.txt", "K\n", "commit K", next()));

    // main merges feature/diff as M3, then J, L.
    git_ok(&root, &["checkout", "-q", "main"]);
    rec(
        "M3",
        merge_at(&root, "feature/diff", "Merge branch 'feature/diff'", next()),
    );
    rec("J", commit_file(&root, "j.txt", "J\n", "commit J", next()));
    git_ok(&root, &["tag", "-a", "v0.3.0", "-m", "Release 0.3.0"]);
    rec("L", commit_file(&root, "l.txt", "L\n", "commit L", next()));

    // feature/stash from J: S, left unmerged.
    git_ok(&root, &["checkout", "-q", "-b", "feature/stash", "v0.3.0"]);
    rec("S", commit_file(&root, "s.txt", "S\n", "commit S", next()));

    git_ok(&root, &["checkout", "-q", "main"]);
    DemoRepo {
        _tmp: tmp,
        root,
        oids,
    }
}
