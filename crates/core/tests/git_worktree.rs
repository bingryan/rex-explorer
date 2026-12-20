mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::repo::discover;
use rex_explorer_core::git::worktree::{
    NewWorktree, add_worktree, list_worktrees, parse_worktree_list, prune_worktrees,
    remove_worktree, worktree_summary,
};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[test]
fn parses_main_linked_detached_bare_locked_prunable_and_special_paths() {
    let raw = concat!(
        "worktree /tmp/repo\0",
        "HEAD 0123456789abcdef0123456789abcdef01234567\0",
        "branch refs/heads/main\0",
        "\0",
        "worktree /tmp/with space\0",
        "HEAD 1111111111111111111111111111111111111111\0",
        "detached\0",
        "locked\0",
        "\0",
        "worktree /tmp/with\nnewline\0",
        "HEAD 2222222222222222222222222222222222222222\0",
        "branch refs/heads/feature/x\0",
        "locked reason here\0",
        "prunable missing directory\0",
        "\0",
        "worktree /tmp/bare.git\0",
        "bare\0",
        "unknown-key value\0",
        "\0",
    )
    .as_bytes();
    let worktrees = parse_worktree_list(raw, Some(std::path::Path::new("/tmp/repo"))).unwrap();
    assert_eq!(worktrees.len(), 4);

    let main = &worktrees[0];
    assert_eq!(main.path, std::path::PathBuf::from("/tmp/repo"));
    assert_eq!(
        main.head.as_ref().unwrap().as_str(),
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(main.branch.as_deref(), Some("main"));
    assert!(!main.detached && !main.bare);
    assert_eq!(main.locked, None);
    assert_eq!(main.prunable, None);
    assert!(main.is_main && main.is_current);

    let space = &worktrees[1];
    assert_eq!(space.path, std::path::PathBuf::from("/tmp/with space"));
    assert!(space.detached);
    assert_eq!(space.branch, None);
    assert_eq!(space.locked.as_deref(), Some(""));
    assert!(!space.is_main && !space.is_current);

    let newline = &worktrees[2];
    assert_eq!(newline.path, std::path::PathBuf::from("/tmp/with\nnewline"));
    assert_eq!(newline.branch.as_deref(), Some("feature/x"));
    assert_eq!(newline.locked.as_deref(), Some("reason here"));
    assert_eq!(newline.prunable.as_deref(), Some("missing directory"));

    let bare = &worktrees[3];
    assert!(bare.bare);
    assert_eq!(bare.head, None);
    assert!(!bare.is_main);
}

#[test]
fn lists_real_worktrees_with_current_main_and_prunable() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_700_000_000);

    let wt_branch = tmp.path().join("wt branch");
    let wt_detached = tmp.path().join("wt-detached");
    let wt_space = tmp.path().join("wt with space");
    let root_s = root.to_str().unwrap();
    git_ok(
        tmp.path(),
        &[
            "-C",
            root_s,
            "worktree",
            "add",
            "-q",
            "-b",
            "feature/one",
            wt_branch.to_str().unwrap(),
        ],
    );
    git_ok(
        tmp.path(),
        &[
            "-C",
            root_s,
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_detached.to_str().unwrap(),
        ],
    );
    git_ok(
        tmp.path(),
        &[
            "-C",
            root_s,
            "worktree",
            "add",
            "-q",
            "-b",
            "space",
            wt_space.to_str().unwrap(),
        ],
    );
    git_ok(
        tmp.path(),
        &[
            "-C",
            root_s,
            "worktree",
            "lock",
            "--reason",
            "in use",
            wt_branch.to_str().unwrap(),
        ],
    );
    // Remove one worktree directory so its admin entry is prunable.
    std::fs::remove_dir_all(&wt_detached).unwrap();

    let ctx = discover(&wt_branch).unwrap();
    let worktrees = list_worktrees(&ctx).unwrap();
    assert_eq!(worktrees.len(), 4);
    assert!(worktrees[0].is_main);
    assert!(!worktrees[0].is_current);
    assert_eq!(worktrees[0].branch.as_deref(), Some("main"));
    let current = worktrees.iter().find(|w| w.is_current).unwrap();
    assert_eq!(
        std::fs::canonicalize(&current.path).unwrap(),
        std::fs::canonicalize(&wt_branch).unwrap()
    );
    assert_eq!(current.branch.as_deref(), Some("feature/one"));
    assert_eq!(current.locked.as_deref(), Some("in use"));
    let detached = worktrees
        .iter()
        .find(|w| std::fs::canonicalize(&w.path).ok() == std::fs::canonicalize(&wt_detached).ok())
        .unwrap();
    assert!(detached.detached);
    assert_eq!(detached.branch, None);
    assert!(detached.prunable.is_some());
    assert!(
        worktrees.iter().any(|w| {
            std::fs::canonicalize(&w.path).ok() == std::fs::canonicalize(&wt_space).ok()
        })
    );
}

#[test]
fn summary_reports_clean_dirty_ahead_and_missing() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    init_empty_repo(&origin);
    commit_file(&origin, "a.txt", "a\n", "init", 1_700_000_000);
    let clone = tmp.path().join("clone");
    git_ok(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    // Local commit ahead of origin/main.
    commit_file(&clone, "b.txt", "b\n", "local", 1_700_000_060);

    let clean = worktree_summary(&clone);
    assert_eq!(clean.dirty_count, 0);
    assert_eq!(clean.ahead, Some(1));
    assert_eq!(clean.behind, Some(0));
    assert!(!clean.missing);

    std::fs::write(clone.join("untracked.txt"), "x\n").unwrap();
    std::fs::write(clone.join("a.txt"), "changed\n").unwrap();
    let dirty = worktree_summary(&clone);
    assert_eq!(dirty.dirty_count, 2, "{dirty:?}");

    let missing = worktree_summary(&tmp.path().join("gone"));
    assert!(missing.missing);
    assert_eq!(missing.dirty_count, 0);
    assert_eq!(missing.ahead, None);
    assert_eq!(missing.behind, None);
}
