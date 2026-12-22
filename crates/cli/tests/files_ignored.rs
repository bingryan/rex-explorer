//! Git-ignored matcher tests for the Files view. Every test holds the file's
//! env lock and points GIT_CONFIG_GLOBAL at a temp config so the user's git
//! configuration cannot leak into the fixtures.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use rex_explorer_cli::panel::{self, IgnoreCache};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn init_repo(root: &Path) {
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .output()
        .expect("git spawns");
    assert!(
        out.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn dir_keys(root: &Path, rels: &[&str]) -> Vec<std::path::PathBuf> {
    let canonical = std::fs::canonicalize(root).unwrap();
    rels.iter().map(|rel| canonical.join(rel)).collect()
}

#[test]
fn nested_gitignore_negation_and_ignored_directories() {
    if !git_available() {
        return;
    }
    let _guard = lock_env();
    let cfg = tempfile::tempdir().unwrap();
    let cfg_file = cfg.path().join("gitconfig");
    std::fs::write(&cfg_file, "").unwrap();
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg_file);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_repo(root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(root.join("ignored")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(".gitignore"), "*.log\n!keep.log\nignored/\n").unwrap();
    std::fs::write(root.join("sub").join(".gitignore"), "!important.log\n").unwrap();
    std::fs::write(root.join("ignored").join(".gitignore"), "!child.txt\n").unwrap();
    std::fs::write(root.join("skip.log"), "x").unwrap();
    std::fs::write(root.join("keep.log"), "x").unwrap();
    std::fs::write(root.join("sub").join("important.log"), "x").unwrap();
    std::fs::write(root.join("sub").join("other.log"), "x").unwrap();
    std::fs::write(root.join("ignored").join("child.txt"), "x").unwrap();
    std::fs::write(root.join("src").join("lib.rs"), "x").unwrap();

    let mut cache = IgnoreCache::new();
    let listed = dir_keys(root, &["src", "sub", "ignored"]);
    let rules = cache.refresh(root, &listed).expect("repository rules");
    let canonical = std::fs::canonicalize(root).unwrap();
    assert!(rules.is_ignored(&canonical.join("skip.log"), false));
    assert!(!rules.is_ignored(&canonical.join("keep.log"), false));
    assert!(
        !rules.is_ignored(&canonical.join("sub").join("important.log"), false),
        "nested ! negation overrides the parent *.log"
    );
    assert!(rules.is_ignored(&canonical.join("sub").join("other.log"), false));
    assert!(rules.is_ignored(&canonical.join("ignored"), true));
    assert!(!rules.is_ignored(&canonical.join("src").join("lib.rs"), false));

    let expanded: std::collections::HashSet<String> = ["src", "sub", "ignored"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut tree = panel::build_file_tree(root.to_path_buf(), &expanded);
    panel::apply_ignored(&mut tree.rows, Some(&rules), &canonical);
    let ignored = |rel: &str| {
        tree.rows
            .iter()
            .find(|row| row.rel == rel)
            .unwrap_or_else(|| panic!("missing row {rel}"))
            .ignored
    };
    assert!(ignored("skip.log"));
    assert!(!ignored("keep.log"));
    assert!(!ignored("sub/important.log"));
    assert!(ignored("sub/other.log"));
    assert!(ignored("ignored"));
    assert!(
        ignored("ignored/child.txt"),
        "descendants of an ignored directory stay ignored without re-matching"
    );
    assert!(!ignored("src/lib.rs"));
}

#[test]
fn info_exclude_and_mtime_gated_rebuilds() {
    if !git_available() {
        return;
    }
    let _guard = lock_env();
    let cfg = tempfile::tempdir().unwrap();
    let cfg_file = cfg.path().join("gitconfig");
    std::fs::write(&cfg_file, "").unwrap();
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg_file);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_repo(root);
    std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
    let exclude = root.join(".git").join("info").join("exclude");
    std::fs::write(&exclude, "secret.txt\n!allowed.txt\n").unwrap();
    std::fs::write(root.join("secret.txt"), "x").unwrap();
    std::fs::write(root.join("allowed.txt"), "x").unwrap();
    std::fs::write(root.join("visible.txt"), "x").unwrap();
    std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();

    let mut cache = IgnoreCache::new();
    let canonical = std::fs::canonicalize(root).unwrap();
    let first = cache.refresh(root, &[]).expect("rules");
    assert_eq!(cache.rebuilds(), 1);
    assert!(first.is_ignored(&canonical.join("secret.txt"), false));
    assert!(!first.is_ignored(&canonical.join("allowed.txt"), false));
    assert!(!first.is_ignored(&canonical.join("visible.txt"), false));
    assert!(first.is_ignored(&canonical.join("x.tmp"), false));

    let second = cache.refresh(root, &[]).expect("cached rules");
    assert_eq!(cache.rebuilds(), 1, "unchanged files reuse the matcher");
    assert!(std::sync::Arc::ptr_eq(&first, &second));

    // A .gitignore mtime change rebuilds; an unchanged refresh does not.
    let ignore_file = root.join(".gitignore");
    let handle = std::fs::File::options()
        .write(true)
        .open(&ignore_file)
        .unwrap();
    handle
        .set_modified(SystemTime::now() + Duration::from_secs(2))
        .unwrap();
    let third = cache.refresh(root, &[]).expect("rebuilt rules");
    assert_eq!(cache.rebuilds(), 2, "mtime change rebuilds once");
    assert!(!std::sync::Arc::ptr_eq(&first, &third));
    let _ = cache.refresh(root, &[]);
    assert_eq!(cache.rebuilds(), 2, "no rebuild without a change");

    // info/exclude is tracked too.
    let handle = std::fs::File::options().write(true).open(&exclude).unwrap();
    handle
        .set_modified(SystemTime::now() + Duration::from_secs(3))
        .unwrap();
    let _ = cache.refresh(root, &[]);
    assert_eq!(cache.rebuilds(), 3, "info/exclude mtime change rebuilds");
}

#[test]
fn global_excludes_file_comes_from_git_config() {
    if !git_available() {
        return;
    }
    let _guard = lock_env();
    let cfg = tempfile::tempdir().unwrap();
    let global_ignore = cfg.path().join("global-ignore");
    std::fs::write(&global_ignore, "*.glob\n!keep.glob\n").unwrap();
    let cfg_file = cfg.path().join("gitconfig");
    std::fs::write(
        &cfg_file,
        format!("[core]\n\texcludesFile = {}\n", global_ignore.display()),
    )
    .unwrap();
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg_file);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_repo(root);
    let canonical = std::fs::canonicalize(root).unwrap();
    let mut cache = IgnoreCache::new();
    let rules = cache.refresh(root, &[]).expect("rules");
    assert!(rules.is_ignored(&canonical.join("thing.glob"), false));
    assert!(!rules.is_ignored(&canonical.join("keep.glob"), false));
    assert!(!rules.is_ignored(&canonical.join("thing.txt"), false));
}

#[test]
fn outside_a_repository_nothing_is_ignored() {
    let _guard = lock_env();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitignore"), "*.txt\n").unwrap();
    std::fs::write(dir.path().join("a.txt"), "x").unwrap();
    let mut cache = IgnoreCache::new();
    assert!(cache.refresh(dir.path(), &[]).is_none());
    assert_eq!(cache.rebuilds(), 0, "no matcher built outside a repo");
    let mut tree = panel::build_file_tree(dir.path().to_path_buf(), &Default::default());
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    panel::apply_ignored(&mut tree.rows, None, &canonical);
    assert!(tree.rows.iter().all(|row| !row.ignored));
}

#[test]
fn tree_root_inside_an_ignored_directory_dims_every_row() {
    if !git_available() {
        return;
    }
    let _guard = lock_env();
    let cfg = tempfile::tempdir().unwrap();
    let cfg_file = cfg.path().join("gitconfig");
    std::fs::write(&cfg_file, "").unwrap();
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg_file);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init_repo(repo);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    let root = repo.join("target").join("debug");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("out.txt"), "x").unwrap();
    std::fs::write(root.join("sub").join("file.txt"), "x").unwrap();

    let canonical = std::fs::canonicalize(&root).unwrap();
    let mut cache = IgnoreCache::new();
    let rules = cache
        .refresh(&root, &[canonical.join("sub")])
        .expect("repository rules");
    let expanded: std::collections::HashSet<String> =
        ["sub"].into_iter().map(str::to_string).collect();
    let mut tree = panel::build_file_tree(root.clone(), &expanded);
    panel::apply_ignored(&mut tree.rows, Some(&rules), &canonical);
    assert!(!tree.rows.is_empty());
    for row in &tree.rows {
        assert!(
            row.ignored,
            "row {} under an ignored root must be dimmed",
            row.rel
        );
    }

    let check = std::process::Command::new("git")
        .current_dir(repo)
        .args(["check-ignore", "-q", "target/debug/out.txt"])
        .status()
        .expect("git check-ignore runs");
    assert!(check.success(), "git agrees the path is ignored");
}

#[test]
fn repo_local_excludes_file_is_honoured() {
    if !git_available() {
        return;
    }
    let _guard = lock_env();
    let cfg = tempfile::tempdir().unwrap();
    let cfg_file = cfg.path().join("gitconfig");
    std::fs::write(&cfg_file, "").unwrap();
    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg_file);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init_repo(repo);
    let local_ignore = dir.path().join("local-ignore");
    std::fs::write(&local_ignore, "*.localign\n").unwrap();
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args([
            "config",
            "core.excludesFile",
            local_ignore.to_str().unwrap(),
        ])
        .output()
        .expect("git config runs");
    assert!(out.status.success());
    let canonical = std::fs::canonicalize(repo).unwrap();
    let mut cache = IgnoreCache::new();
    let rules = cache.refresh(repo, &[]).expect("rules");
    assert!(rules.is_ignored(&canonical.join("thing.localign"), false));
    assert!(!rules.is_ignored(&canonical.join("thing.txt"), false));
}
