mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::repo::Oid;
use rex_explorer_core::git::repo::discover;
use rex_explorer_core::git::worktree::{
    IgnoredDigest, NewWorktree, add_worktree, ignored_entries, ignored_entries_with_timeout,
    list_worktrees, parse_ignored_entries, parse_worktree_list, prune_worktrees, remove_worktree,
    remove_worktree_with_timeout, worktree_summary,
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

    let clean = worktree_summary(&clone).unwrap();
    assert_eq!(clean.dirty_count, 0);
    assert_eq!(clean.ahead, Some(1));
    assert_eq!(clean.behind, Some(0));
    assert!(!clean.missing);

    std::fs::write(clone.join("untracked.txt"), "x\n").unwrap();
    std::fs::write(clone.join("a.txt"), "changed\n").unwrap();
    let dirty = worktree_summary(&clone).unwrap();
    assert_eq!(dirty.dirty_count, 2, "{dirty:?}");

    let missing = worktree_summary(&tmp.path().join("gone")).unwrap();
    assert!(missing.missing);
    assert_eq!(missing.dirty_count, 0);
    assert_eq!(missing.ahead, None);
    assert_eq!(missing.behind, None);
}

fn init_repo_with_commit(tmp: &tempfile::TempDir) -> std::path::PathBuf {
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_700_000_000);
    root
}

#[test]
fn add_worktree_supports_new_branch_existing_branch_and_detached() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    let ctx = discover(&root).unwrap();
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let tmp_root = std::fs::canonicalize(tmp.path()).unwrap();

    let new_path = tmp_root.join("wt-new");
    add_worktree(
        &ctx,
        &new_path,
        NewWorktree::NewBranch("feature/new".into()),
    )
    .unwrap();
    assert!(new_path.join("a.txt").is_file());
    let worktrees = list_worktrees(&ctx).unwrap();
    let added = worktrees.iter().find(|w| w.path == new_path).unwrap();
    assert_eq!(added.branch.as_deref(), Some("feature/new"));
    assert!(!added.detached);

    git_ok(&root, &["branch", "existing"]);
    let existing_path = tmp_root.join("wt-existing");
    add_worktree(
        &ctx,
        &existing_path,
        NewWorktree::ExistingBranch("existing".into()),
    )
    .unwrap();
    let worktrees = list_worktrees(&ctx).unwrap();
    assert!(
        worktrees
            .iter()
            .any(|w| w.path == existing_path && w.branch.as_deref() == Some("existing"))
    );

    let detached_path = tmp_root.join("wt-detached");
    add_worktree(
        &ctx,
        &detached_path,
        NewWorktree::Detached(Oid::new(&head).unwrap()),
    )
    .unwrap();
    let worktrees = list_worktrees(&ctx).unwrap();
    let detached = worktrees.iter().find(|w| w.path == detached_path).unwrap();
    assert!(detached.detached);
    assert_eq!(detached.branch, None);
    assert_eq!(detached.head.as_ref().unwrap().as_str(), head);

    // An empty existing directory is accepted.
    let empty_dir = tmp_root.join("empty-dir");
    std::fs::create_dir(&empty_dir).unwrap();
    add_worktree(&ctx, &empty_dir, NewWorktree::NewBranch("in-empty".into())).unwrap();
    assert!(empty_dir.join("a.txt").is_file());
}

#[test]
fn add_worktree_refuses_existing_path_invalid_branch_checked_out_and_inside_tree() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    let ctx = discover(&root).unwrap();

    let non_empty = tmp.path().join("non-empty");
    std::fs::create_dir(&non_empty).unwrap();
    std::fs::write(non_empty.join("file"), "x").unwrap();
    assert!(add_worktree(&ctx, &non_empty, NewWorktree::NewBranch("a".into())).is_err());

    let file_path = tmp.path().join("file");
    std::fs::write(&file_path, "x").unwrap();
    assert!(add_worktree(&ctx, &file_path, NewWorktree::NewBranch("a".into())).is_err());

    let relative = std::path::Path::new("relative-wt");
    assert!(add_worktree(&ctx, relative, NewWorktree::NewBranch("a".into())).is_err());

    let invalid = tmp.path().join("wt-invalid");
    let err = add_worktree(&ctx, &invalid, NewWorktree::NewBranch("bad..name".into())).unwrap_err();
    assert!(err.to_string().contains("invalid branch name"), "{err}");
    assert!(!invalid.exists());

    // Branch already checked out in the main worktree.
    let checked_out = tmp.path().join("wt-checked");
    let err = add_worktree(
        &ctx,
        &checked_out,
        NewWorktree::ExistingBranch("main".into()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("already checked out"), "{err}");

    // Inside an existing worktree.
    let nested = root.join("nested-wt");
    let err = add_worktree(&ctx, &nested, NewWorktree::NewBranch("nested".into())).unwrap_err();
    assert!(
        err.to_string().contains("inside existing worktree"),
        "{err}"
    );
}

#[test]
fn remove_worktree_refuses_main_current_dirty_untracked_and_locked() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    let ctx = discover(&root).unwrap();

    let main_err = remove_worktree(&ctx, &root, IgnoredDigest::default()).unwrap_err();
    assert!(main_err.to_string().contains("main worktree"), "{main_err}");

    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("work".into())).unwrap();
    let wt_ctx = discover(&wt).unwrap();
    let current_err = remove_worktree(&wt_ctx, &wt, IgnoredDigest::default()).unwrap_err();
    assert!(
        current_err.to_string().contains("current worktree"),
        "{current_err}"
    );

    // Dirty tracked file.
    std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
    let dirty_err = remove_worktree(&ctx, &wt, IgnoredDigest::default()).unwrap_err();
    assert!(
        dirty_err.to_string().contains("uncommitted changes"),
        "{dirty_err}"
    );
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();

    // Untracked file.
    std::fs::write(wt.join("untracked.txt"), "x\n").unwrap();
    let untracked_err = remove_worktree(&ctx, &wt, IgnoredDigest::default()).unwrap_err();
    assert!(
        untracked_err.to_string().contains("uncommitted changes"),
        "{untracked_err}"
    );
    std::fs::remove_file(wt.join("untracked.txt")).unwrap();

    // Locked.
    git_ok(&root, &["worktree", "lock", wt.to_str().unwrap()]);
    let locked_err = remove_worktree(&ctx, &wt, IgnoredDigest::default()).unwrap_err();
    assert!(locked_err.to_string().contains("locked"), "{locked_err}");
    git_ok(&root, &["worktree", "unlock", wt.to_str().unwrap()]);

    // Clean removal succeeds and keeps the branch.
    let ignored = ignored_entries(&wt).unwrap();
    remove_worktree(&ctx, &wt, ignored.digest).unwrap();
    assert!(!wt.exists());
    let worktrees = list_worktrees(&ctx).unwrap();
    assert_eq!(worktrees.len(), 1);
    let branches = git_ok(&root, &["branch", "--list", "work"]);
    assert!(
        branches.contains("work"),
        "branch must remain: {branches:?}"
    );
}

#[test]
fn prune_worktrees_removes_only_missing_directories() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    let ctx = discover(&root).unwrap();
    let tmp_root = std::fs::canonicalize(tmp.path()).unwrap();
    let gone = tmp_root.join("wt-gone");
    let kept = tmp_root.join("wt-kept");
    add_worktree(&ctx, &gone, NewWorktree::NewBranch("gone".into())).unwrap();
    add_worktree(&ctx, &kept, NewWorktree::NewBranch("kept".into())).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();

    prune_worktrees(&ctx).unwrap();
    let worktrees = list_worktrees(&ctx).unwrap();
    assert_eq!(worktrees.len(), 2, "{worktrees:?}");
    assert!(worktrees.iter().all(|w| w.path != gone));
    assert!(worktrees.iter().any(|w| w.path == kept));
    assert!(kept.join("a.txt").is_file());
}

#[test]
fn repo_stamp_changes_when_worktree_admin_dir_changes() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    let before = rex_explorer_core::git::repo::RepoStamp::compute(&root);
    let wt = tmp.path().join("wt");
    let ctx = discover(&root).unwrap();
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("stamp".into())).unwrap();
    let after = rex_explorer_core::git::repo::RepoStamp::compute(&root);
    assert_ne!(before, after);
}

#[test]
fn worktree_summary_errors_and_remove_refuses_failed_summary() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let not_repo = tmp.path().join("plain");
    std::fs::create_dir_all(&not_repo).unwrap();
    assert!(
        worktree_summary(&not_repo).is_err(),
        "git failure must not look clean"
    );

    let root = init_repo_with_commit(&tmp);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("broken".into())).unwrap();
    // Break the linked worktree's git link so its summary errors.
    std::fs::remove_file(wt.join(".git")).unwrap();
    assert!(worktree_summary(&wt).is_err());
    let err =
        remove_worktree(&ctx, &wt, ignored_entries(&wt).unwrap_or_default().digest).unwrap_err();
    assert!(
        !err.to_string().is_empty(),
        "remove must propagate the summary error"
    );
    assert!(wt.is_dir(), "failed summary keeps the directory intact");
}

#[test]
fn ignored_entries_are_counted_with_examples_and_capped_display() {
    let parsed =
        parse_ignored_entries(b"? untracked\0! .env\0! target/\0! node_modules/\0! extra.log\0");
    assert_eq!(parsed.count, 4);
    assert_eq!(
        parsed
            .examples
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        vec![".env", "target/", "node_modules/"]
    );
    assert_eq!(parsed.count_label(), "4");

    let many: String = (0..201).map(|_| "! x\0").collect();
    let parsed = parse_ignored_entries(many.as_bytes());
    assert_eq!(parsed.count, 201);
    assert_eq!(parsed.count_label(), "200+");

    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "*.env\nignored/\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ignored".into())).unwrap();
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir(wt.join("ignored")).unwrap();
    std::fs::write(wt.join("ignored/a.txt"), "x\n").unwrap();

    let ignored = ignored_entries(&wt).unwrap();
    assert_eq!(ignored.count, 2, "{ignored:?}");
    assert!(
        ignored.examples.iter().any(|e| e.path == ".env"),
        "{ignored:?}"
    );
    let dir = ignored
        .examples
        .iter()
        .find(|e| e.path == "ignored/")
        .expect("ignored directory example");
    assert!(dir.directory, "{ignored:?}");
    assert_eq!(dir.files, 1, "{ignored:?}");
    assert!(!dir.large, "{ignored:?}");
}

#[test]
fn ignored_directory_examples_show_bounded_file_counts() {
    let small = rex_explorer_core::git::worktree::IgnoredExample {
        path: "target/".into(),
        directory: true,
        files: 1234,
        large: false,
        unreadable: false,
        not_checked: false,
    };
    assert_eq!(small.label(), "target/ (directory, 1 234 files)");
    let large = rex_explorer_core::git::worktree::IgnoredExample {
        path: "target/".into(),
        directory: true,
        files: 10_000,
        large: true,
        unreadable: false,
        not_checked: false,
    };
    assert_eq!(large.label(), "target/ (directory, 10 000+ files)");
    let file = rex_explorer_core::git::worktree::IgnoredExample {
        path: ".env".into(),
        directory: false,
        files: 0,
        large: false,
        unreadable: false,
        not_checked: false,
    };
    assert_eq!(file.label(), ".env");
    let unreadable = rex_explorer_core::git::worktree::IgnoredExample {
        path: "target/locked/".into(),
        directory: true,
        files: 0,
        large: false,
        unreadable: true,
        not_checked: false,
    };
    assert_eq!(
        unreadable.label(),
        "target/locked/ (directory, cannot be read)"
    );
    let not_checked = rex_explorer_core::git::worktree::IgnoredExample {
        path: "zz-cache/".into(),
        directory: true,
        files: 0,
        large: false,
        unreadable: false,
        not_checked: true,
    };
    assert_eq!(not_checked.label(), "zz-cache/ (not checked)");
}

#[test]
fn remove_worktree_aborts_when_ignored_directory_contents_change() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ignored-dir".into())).unwrap();
    std::fs::create_dir(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/a.txt"), "a\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    // Same ignored entry count, new file inside the ignored directory.
    std::fs::write(wt.join("target/c.txt"), "c\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.join("target/c.txt").is_file(), "worktree stays intact");
    assert!(wt.join("target/a.txt").is_file(), "worktree stays intact");
}

#[test]
fn remove_worktree_aborts_when_ignored_entry_set_changes_with_same_count() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "*.env\n*.log\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ignored-swap".into())).unwrap();
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    // Count stays the same: one ignored file is replaced by another.
    std::fs::remove_file(wt.join(".env")).unwrap();
    std::fs::write(wt.join("x.log"), "x\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.join("x.log").is_file(), "worktree stays intact");
}

#[test]
fn remove_worktree_removes_when_ignored_contents_are_unchanged() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "target/\n*.env\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ignored-ok".into())).unwrap();
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/a.txt"), "a\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    remove_worktree(&ctx, &wt, before.digest).unwrap();
    assert!(!wt.exists(), "unchanged ignored contents still remove");
}

#[test]
fn remove_worktree_aborts_when_ignored_files_grew_since_confirmation() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "*.env\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ignored".into())).unwrap();
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    std::fs::write(wt.join("second.env"), "SECRET=2\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(
        wt.join("second.env").is_file(),
        "worktree directory stays intact"
    );

    let ignored = ignored_entries(&wt).unwrap();
    remove_worktree(&ctx, &wt, ignored.digest).unwrap();
    assert!(!wt.exists());
}

fn set_mtime(path: &std::path::Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    file.set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap();
}

#[test]
fn remove_worktree_capped_ignored_directory_requires_explicit_confirm() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("capped".into())).unwrap();
    let target = wt.join("target");
    std::fs::create_dir(&target).unwrap();
    for index in 0..10_050 {
        std::fs::write(target.join(format!("f{index:05}.txt")), "x\n").unwrap();
    }
    let before = ignored_entries(&wt).unwrap();
    assert!(before.is_unverifiable(), "{before:?}");
    assert!(
        before.capped.iter().any(|path| path == "target/"),
        "{before:?}"
    );

    // New file added after confirmation; it falls past the entry budget.
    std::fs::write(target.join("zzz-new-user-file"), "new\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(wt.join("target/zzz-new-user-file").is_file(), "{err}");
    assert!(
        wt.is_dir(),
        "worktree stays intact without explicit confirm"
    );

    // The explicit confirmation may proceed even though the capped dir changed.
    remove_worktree(&ctx, &wt, before.digest.allowing_unverifiable()).unwrap();
    assert!(!wt.exists());
}

#[test]
fn remove_worktree_aborts_when_ignored_file_swapped_with_same_old_mtime() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("swap".into())).unwrap();
    let target = wt.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("a.txt"), "old\n").unwrap();
    set_mtime(&target.join("a.txt"), 1_700_000_000);
    std::fs::write(target.join("b.txt"), "new\n").unwrap();
    set_mtime(&target.join("b.txt"), 1_700_000_100);
    let before = ignored_entries(&wt).unwrap();

    // Replace a.txt with a different inode of the same size and old mtime.
    let replacement = tmp.path().join("replacement");
    std::fs::write(&replacement, "old\n").unwrap();
    set_mtime(&replacement, 1_700_000_000);
    std::fs::remove_file(target.join("a.txt")).unwrap();
    std::fs::rename(&replacement, target.join("a.txt")).unwrap();

    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.is_dir(), "worktree stays intact");
}

#[test]
fn remove_worktree_aborts_when_top_level_ignored_file_is_rewritten() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "*.env\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("env".into())).unwrap();
    let env = wt.join(".env");
    std::fs::write(&env, "SECRET=1\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    // Same size rewrite.
    std::fs::write(&env, "SECRET=2\n").unwrap();
    set_mtime(&env, 1_700_000_200);
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(env.is_file(), "worktree stays intact");

    // Different size rewrite.
    let before = ignored_entries(&wt).unwrap();
    std::fs::write(&env, "SECRET=12345\n").unwrap();
    set_mtime(&env, 1_700_000_300);
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(env.is_file(), "worktree stays intact");
}

#[test]
fn ignored_snapshot_gives_each_directory_its_own_entry_budget() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "d*/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("budget".into())).unwrap();
    for dir_index in 0..12 {
        let dir = wt.join(format!("d{dir_index:02}"));
        std::fs::create_dir(&dir).unwrap();
        for file_index in 0..1000 {
            std::fs::write(dir.join(format!("f{file_index:04}.txt")), "x\n").unwrap();
        }
    }
    let before = ignored_entries(&wt).unwrap();
    let again = ignored_entries(&wt).unwrap();
    assert!(!before.is_unverifiable(), "{before:?}");
    assert!(before.capped.is_empty(), "{before:?}");
    assert_eq!(
        before.digest, again.digest,
        "snapshot must be deterministic"
    );
    remove_worktree(&ctx, &wt, before.digest).unwrap();
    assert!(!wt.exists());
}

#[test]
fn capped_directory_does_not_cap_the_next_ignored_directory() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "target/\nzz-cache/\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("per-dir".into())).unwrap();
    let target = wt.join("target");
    std::fs::create_dir(&target).unwrap();
    for index in 0..10_050 {
        std::fs::write(target.join(format!("f{index:05}.txt")), "x\n").unwrap();
    }
    let cache = wt.join("zz-cache");
    std::fs::create_dir(&cache).unwrap();
    for index in 1..=3 {
        std::fs::write(cache.join(format!("f{index}")), "x\n").unwrap();
    }

    let before = ignored_entries(&wt).unwrap();
    assert_eq!(before.capped, vec!["target/".to_string()], "{before:?}");
    assert!(before.not_checked.is_empty(), "{before:?}");
    assert!(before.unreadable.is_empty(), "{before:?}");
    let cache_example = before
        .examples
        .iter()
        .find(|example| example.path == "zz-cache/")
        .expect("zz-cache example");
    assert_eq!(cache_example.files, 3, "{before:?}");
    assert!(!cache_example.large, "{before:?}");
    assert!(!cache_example.not_checked, "{before:?}");

    // Rewriting a fully walked directory after confirmation aborts even with
    // the explicit confirm for the capped directory.
    std::fs::write(cache.join("f1"), "changed\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest.allowing_unverifiable()).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.is_dir(), "worktree stays intact");
}

#[test]
fn directories_below_their_own_budget_are_not_capped() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "aaa/\nbbb/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("below".into())).unwrap();
    let aaa = wt.join("aaa");
    std::fs::create_dir(&aaa).unwrap();
    for index in 0..9_998 {
        std::fs::write(aaa.join(format!("f{index:04}.txt")), "x\n").unwrap();
    }
    let bbb = wt.join("bbb");
    std::fs::create_dir(&bbb).unwrap();
    for index in 0..5 {
        std::fs::write(bbb.join(format!("f{index}.txt")), "x\n").unwrap();
    }

    let ignored = ignored_entries(&wt).unwrap();
    assert!(ignored.capped.is_empty(), "{ignored:?}");
    assert!(ignored.not_checked.is_empty(), "{ignored:?}");
    assert!(!ignored.is_unverifiable(), "{ignored:?}");
    let aaa_example = ignored
        .examples
        .iter()
        .find(|example| example.path == "aaa/")
        .expect("aaa example");
    assert_eq!(aaa_example.files, 9_998, "{ignored:?}");
    let bbb_example = ignored
        .examples
        .iter()
        .find(|example| example.path == "bbb/")
        .expect("bbb example");
    assert_eq!(bbb_example.files, 5, "{ignored:?}");
}

#[test]
fn deadline_marks_unwalked_directories_not_checked_and_requires_confirm() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "aaa/\nzz-cache/\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("deadline".into())).unwrap();
    for dir in ["aaa", "zz-cache"] {
        std::fs::create_dir(wt.join(dir)).unwrap();
        std::fs::write(wt.join(dir).join("f1"), "x\n").unwrap();
    }

    let before = ignored_entries_with_timeout(&wt, std::time::Duration::ZERO).unwrap();
    assert!(before.capped.is_empty(), "{before:?}");
    assert_eq!(
        before.not_checked,
        vec!["aaa/".to_string(), "zz-cache/".to_string()],
        "{before:?}"
    );
    assert!(before.is_unverifiable(), "{before:?}");
    let labels: Vec<String> = before
        .examples
        .iter()
        .map(|example| example.label())
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label == "zz-cache/ (not checked)"),
        "{labels:?}"
    );

    let err = remove_worktree_with_timeout(&ctx, &wt, before.digest, std::time::Duration::ZERO)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("confirm removal without checking ignored contents"),
        "{err}"
    );
    assert!(
        wt.is_dir(),
        "worktree stays intact without explicit confirm"
    );

    remove_worktree_with_timeout(
        &ctx,
        &wt,
        before.digest.allowing_unverifiable(),
        std::time::Duration::ZERO,
    )
    .unwrap();
    assert!(!wt.exists());
}

#[test]
fn not_checked_set_changing_between_dialog_and_recheck_aborts() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "aaa/\nzz-cache/\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("recheck".into())).unwrap();
    for dir in ["aaa", "zz-cache"] {
        std::fs::create_dir(wt.join(dir)).unwrap();
        std::fs::write(wt.join(dir).join("f1"), "x\n").unwrap();
    }

    let dialog = ignored_entries_with_timeout(&wt, std::time::Duration::ZERO).unwrap();
    assert_eq!(dialog.not_checked.len(), 2, "{dialog:?}");
    let recheck = ignored_entries(&wt).unwrap();
    assert!(recheck.not_checked.is_empty(), "{recheck:?}");
    assert_ne!(dialog.digest, recheck.digest);

    let err = remove_worktree(&ctx, &wt, dialog.digest.allowing_unverifiable()).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.is_dir(), "worktree stays intact");
}

#[test]
fn ignored_snapshot_does_not_follow_symlinks_outside_the_worktree() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("symlink".into())).unwrap();
    let external = tmp.path().join("external");
    std::fs::create_dir(&external).unwrap();
    std::fs::write(external.join("outside.txt"), "one\n").unwrap();
    let target = wt.join("target");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&external, target.join("link")).unwrap();
    let before = ignored_entries(&wt).unwrap();

    // Changing the external target must not change the snapshot.
    std::fs::write(external.join("outside.txt"), "two\n").unwrap();
    std::fs::write(external.join("added.txt"), "x\n").unwrap();
    let after = ignored_entries(&wt).unwrap();
    assert_eq!(before.digest, after.digest, "symlinks must not be followed");
    remove_worktree(&ctx, &wt, before.digest).unwrap();
    assert!(
        external.join("outside.txt").is_file(),
        "external target survives"
    );
    assert!(!wt.exists());
}

#[test]
fn remove_worktree_aborts_on_nested_and_modified_ignored_children() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("nested".into())).unwrap();
    let target = wt.join("target");
    std::fs::create_dir_all(target.join("sub")).unwrap();
    std::fs::write(target.join("sub/a.txt"), "a\n").unwrap();
    let before = ignored_entries(&wt).unwrap();

    std::fs::write(target.join("sub/b.txt"), "b\n").unwrap();
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");

    let before = ignored_entries(&wt).unwrap();
    std::fs::write(target.join("sub/a.txt"), "z\n").unwrap();
    set_mtime(&target.join("sub/a.txt"), 1_700_000_400);
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.is_dir(), "worktree stays intact");
}

#[test]
fn ignored_snapshot_never_caps_top_level_files_after_large_directory() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(
        &root,
        ".gitignore",
        "target/\n*.env\n",
        "ignore",
        1_700_000_060,
    );
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("small-after-big".into())).unwrap();
    let target = wt.join("target");
    std::fs::create_dir(&target).unwrap();
    for index in 0..10_050 {
        std::fs::write(target.join(format!("f{index:05}.txt")), "x\n").unwrap();
    }
    let env = wt.join("zz.env");
    std::fs::write(&env, "SECRET=1\n").unwrap();
    set_mtime(&env, 1_700_000_000);
    let before = ignored_entries(&wt).unwrap();
    assert_eq!(before.capped, vec!["target/".to_string()], "{before:?}");
    assert!(
        !before.capped.iter().any(|path| path == "zz.env"),
        "small top-level files must never be capped: {before:?}"
    );

    // Rewrite the small file after confirmation with the explicit confirm.
    std::fs::write(&env, "SECRET=2\n").unwrap();
    set_mtime(&env, 1_700_000_000);
    let err = remove_worktree(&ctx, &wt, before.digest.allowing_unverifiable()).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(wt.is_dir(), "worktree stays intact");
    assert!(env.is_file(), "small ignored file stays intact");
}

#[test]
fn remove_worktree_aborts_on_same_size_rewrite_with_restored_mtime() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "*.env\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("ctime-rewrite".into())).unwrap();
    let env = wt.join(".env");
    std::fs::write(&env, "SECRET=1\n").unwrap();
    set_mtime(&env, 1_700_000_000);
    let before = ignored_entries(&wt).unwrap();

    std::fs::write(&env, "SECRET=2\n").unwrap();
    set_mtime(&env, 1_700_000_000);
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(env.is_file(), "worktree stays intact");
}

#[test]
fn remove_worktree_aborts_on_rm_cp_p_swap_with_preserved_mtime() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "*.env\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("cp-swap".into())).unwrap();
    let env = wt.join(".env");
    std::fs::write(&env, "SECRET=1\n").unwrap();
    set_mtime(&env, 1_700_000_000);
    let before = ignored_entries(&wt).unwrap();

    // Equivalent to `rm .env && cp -p replacement .env`: fresh inode,
    // preserved mtime, same size.
    let replacement = tmp.path().join("replacement");
    std::fs::write(&replacement, "SECRET=9\n").unwrap();
    std::fs::remove_file(&env).unwrap();
    std::fs::copy(&replacement, &env).unwrap();
    set_mtime(&env, 1_700_000_000);
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(err.to_string().contains("confirm removal again"), "{err}");
    assert!(env.is_file(), "worktree stays intact");
}

#[test]
fn unreadable_ignored_directory_is_recorded_and_requires_explicit_confirm() {
    use std::os::unix::fs::PermissionsExt;
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = init_repo_with_commit(&tmp);
    commit_file(&root, ".gitignore", "target/\n", "ignore", 1_700_000_060);
    let ctx = discover(&root).unwrap();
    let wt = tmp.path().join("wt");
    add_worktree(&ctx, &wt, NewWorktree::NewBranch("unreadable".into())).unwrap();
    let locked = wt.join("target").join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("a.txt"), "a\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let before = ignored_entries(&wt).unwrap();
    assert!(before.is_unverifiable(), "{before:?}");
    assert!(
        before
            .unreadable
            .iter()
            .any(|path| path == "target/locked/"),
        "{before:?}"
    );
    let err = remove_worktree(&ctx, &wt, before.digest).unwrap_err();
    assert!(
        err.to_string()
            .contains("confirm removal without checking ignored contents"),
        "{err}"
    );
    assert!(
        wt.is_dir(),
        "worktree stays intact without explicit confirm"
    );

    let result = remove_worktree(&ctx, &wt, before.digest.allowing_unverifiable());
    match result {
        Ok(()) => assert!(!wt.exists()),
        Err(err) => {
            assert!(!err.to_string().is_empty(), "git error must be surfaced");
            assert!(wt.is_dir(), "failed git remove keeps the directory");
        }
    }
    if locked.exists() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}
