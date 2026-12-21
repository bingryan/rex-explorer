mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::compare::{CompareTarget, compare_changes, head_oid};
use rex_explorer_core::git::repo::{Oid, RepoPath, discover};
use rex_explorer_core::git::status::ChangeKind;

#[test]
fn head_oid_reads_head_and_none_when_unborn() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    // discover succeeds on an unborn branch; head_oid returns None. On git
    // versions where discovery rejects it, still check the born HEAD below.
    if let Ok(ctx) = discover(&root) {
        assert_eq!(head_oid(&ctx).unwrap(), None, "unborn HEAD has no oid");
    }
    let first = commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    assert_eq!(
        head_oid(&ctx).unwrap().as_ref().map(Oid::as_str),
        Some(first.as_str())
    );
}

#[test]
fn compare_commit_with_head_lists_renames_adds_modifications_and_stats() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    std::fs::write(root.join("old.txt"), "same content\n").unwrap();
    git_ok(&root, &["add", "-A"]);
    let base = commit_at(&root, "base", 1_704_067_200);

    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    std::fs::write(root.join("added.txt"), "b\n").unwrap();
    git_ok(&root, &["mv", "old.txt", "new.txt"]);
    git_ok(&root, &["add", "-A"]);
    let head = commit_at(&root, "second", 1_704_067_260);

    let ctx = discover(&root).unwrap();
    let base = Oid::new(&base).unwrap();
    let files = compare_changes(&ctx, &base, CompareTarget::Head).unwrap();
    let by_path = |name: &str| {
        files
            .iter()
            .find(|change| change.path == RepoPath::new(name).unwrap())
            .unwrap_or_else(|| panic!("missing {name} in {files:?}"))
    };
    let modified = by_path("a.txt");
    assert_eq!(modified.kind, ChangeKind::Modified);
    assert_eq!(modified.additions, Some(1));
    assert_eq!(modified.deletions, Some(1));
    let added = by_path("added.txt");
    assert_eq!(added.kind, ChangeKind::Added);
    assert_eq!(added.additions, Some(1));
    let renamed = by_path("new.txt");
    assert_eq!(renamed.kind, ChangeKind::Renamed);
    assert_eq!(renamed.old_path, Some(RepoPath::new("old.txt").unwrap()));
    assert!(
        !files
            .iter()
            .any(|change| change.path == RepoPath::new("old.txt").unwrap())
    );

    // Comparing HEAD with itself is empty.
    let head_oid = Oid::new(&head).unwrap();
    assert!(
        compare_changes(&ctx, &head_oid, CompareTarget::Head)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn compare_commit_with_worktree_lists_tracked_changes_and_ignores_untracked() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "one\n", "base", 1_704_067_200);
    let base = commit_file(&root, "b.txt", "b\n", "add b", 1_704_067_260);

    // Unstaged edit, staged new file, deleted tracked file, untracked file.
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    std::fs::write(root.join("staged.txt"), "s\n").unwrap();
    git_ok(&root, &["add", "staged.txt"]);
    std::fs::remove_file(root.join("b.txt")).unwrap();
    std::fs::write(root.join("untracked.txt"), "u\n").unwrap();

    let ctx = discover(&root).unwrap();
    let base = Oid::new(&base).unwrap();
    let files = compare_changes(&ctx, &base, CompareTarget::WorkTree).unwrap();
    let find = |name: &str| {
        files
            .iter()
            .find(|change| change.path == RepoPath::new(name).unwrap())
    };
    let a = find("a.txt").expect("modified a.txt");
    assert_eq!(a.kind, ChangeKind::Modified);
    assert_eq!((a.additions, a.deletions), (Some(1), Some(1)));
    assert_eq!(
        find("staged.txt").map(|change| change.kind),
        Some(ChangeKind::Added)
    );
    assert_eq!(
        find("b.txt").map(|change| change.kind),
        Some(ChangeKind::Deleted)
    );
    assert!(
        find("untracked.txt").is_none(),
        "untracked files are not tracked worktree changes: {files:?}"
    );
}
