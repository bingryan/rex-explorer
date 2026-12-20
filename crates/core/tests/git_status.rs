mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::repo::{RepoPath, discover};
use rex_explorer_core::git::status::{ChangeKind, FileChange, status};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn find<'a>(changes: &'a [FileChange], path: &str) -> &'a FileChange {
    changes
        .iter()
        .find(|change| change.path.as_path() == std::path::Path::new(path))
        .unwrap_or_else(|| panic!("no change for {path:?}: {changes:?}"))
}

fn has_path(paths: &[RepoPath], path: &str) -> bool {
    paths
        .iter()
        .any(|p| p.as_path() == std::path::Path::new(path))
}

#[test]
fn status_reports_all_change_kinds_and_stats() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    for (path, content) in [
        ("staged.txt", "one\n"),
        ("unstaged.txt", "one\n"),
        ("deleted.txt", "one\n"),
        ("old name.txt", "line\n"),
        ("-x", "dash\n"),
        ("café.txt", "non-ascii\n"),
        ("binary.bin", "placeholder\n"),
    ] {
        std::fs::write(root.join(path), content).unwrap();
    }
    let large: String = (0..70_000).map(|n| format!("line {n}\n")).collect();
    std::fs::write(root.join("large.txt"), &large).unwrap();
    git_ok(root, &["add", "-A"]);
    commit_at(root, "base", 1_704_067_200);

    // Binary file with NUL bytes (stored raw after commit).
    std::fs::write(root.join("binary.bin"), b"\x00\x01\x02base").unwrap();
    git_ok(root, &["add", "--", "binary.bin"]);
    commit_at(root, "binary", 1_704_067_260);

    // Staged modification (+1 line).
    std::fs::write(root.join("staged.txt"), "one\ntwo\n").unwrap();
    git_ok(root, &["add", "--", "staged.txt"]);

    // Unstaged modification (+2 lines).
    std::fs::write(root.join("unstaged.txt"), "one\ntwo\nthree\n").unwrap();

    // Unstaged deletion.
    std::fs::remove_file(root.join("deleted.txt")).unwrap();

    // Staged rename (path with spaces).
    git_ok(root, &["mv", "--", "old name.txt", "new name.txt"]);

    // Unstaged modifications with unusual paths.
    std::fs::write(root.join("-x"), "dash\nchanged\n").unwrap();
    std::fs::write(root.join("café.txt"), "non-ascii\nchanged\n").unwrap();

    // Binary modification.
    std::fs::write(root.join("binary.bin"), b"\x00\x01\x03changed").unwrap();

    // Large file modification.
    let large2 = large.replacen("line 69999\n", "line 69999 changed\n", 1);
    std::fs::write(root.join("large.txt"), &large2).unwrap();

    // Untracked files.
    std::fs::write(root.join("new file.txt"), "new\n").unwrap();
    std::fs::write(root.join("untracked-café.txt"), "new\n").unwrap();

    let ctx = discover(root).unwrap();
    let st = status(&ctx).expect("status");

    // Staged.
    let staged = find(&st.staged, "staged.txt");
    assert_eq!(staged.kind, ChangeKind::Modified);
    assert_eq!((staged.additions, staged.deletions), (Some(1), Some(0)));
    assert!(!staged.binary);
    let renamed = find(&st.staged, "new name.txt");
    assert_eq!(renamed.kind, ChangeKind::Renamed);
    assert_eq!(
        renamed.old_path.as_ref().map(|p| p.as_path()),
        Some(std::path::Path::new("old name.txt"))
    );
    assert_eq!(st.staged.len(), 2, "staged: {:?}", st.staged);

    // Unstaged.
    let unstaged = find(&st.unstaged, "unstaged.txt");
    assert_eq!(unstaged.kind, ChangeKind::Modified);
    assert_eq!((unstaged.additions, unstaged.deletions), (Some(2), Some(0)));
    let deleted = find(&st.unstaged, "deleted.txt");
    assert_eq!(deleted.kind, ChangeKind::Deleted);
    assert_eq!((deleted.additions, deleted.deletions), (Some(0), Some(1)));
    let dash = find(&st.unstaged, "-x");
    assert_eq!(dash.kind, ChangeKind::Modified);
    let cafe = find(&st.unstaged, "café.txt");
    assert_eq!(cafe.kind, ChangeKind::Modified);
    let binary = find(&st.unstaged, "binary.bin");
    assert!(binary.binary, "binary flag: {binary:?}");
    assert_eq!((binary.additions, binary.deletions), (None, None));
    let large_change = find(&st.unstaged, "large.txt");
    assert_eq!(
        (large_change.additions, large_change.deletions),
        (Some(1), Some(1))
    );
    assert_eq!(st.unstaged.len(), 6, "unstaged: {:?}", st.unstaged);

    // Untracked.
    assert!(
        has_path(&st.untracked, "new file.txt"),
        "{:?}",
        st.untracked
    );
    assert!(
        has_path(&st.untracked, "untracked-café.txt"),
        "{:?}",
        st.untracked
    );
    assert_eq!(st.untracked.len(), 2);
    assert!(st.conflicted.is_empty());
}

#[test]
fn status_reports_real_merge_conflict() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "conflict.txt", "base\n", "base", 1_704_067_200);
    git_ok(root, &["checkout", "-q", "-b", "other"]);
    commit_file(root, "conflict.txt", "other\n", "other", 1_704_067_260);
    git_ok(root, &["checkout", "-q", "main"]);
    commit_file(root, "conflict.txt", "main\n", "main", 1_704_067_320);
    let merge = git_raw(root, &["merge", "other"]);
    assert!(!merge.status.success(), "merge must conflict");

    let ctx = discover(root).unwrap();
    let st = status(&ctx).expect("status");
    assert_eq!(st.conflicted, vec![RepoPath::new("conflict.txt").unwrap()]);
    assert!(st.staged.is_empty(), "staged: {:?}", st.staged);
    assert!(st.unstaged.is_empty(), "unstaged: {:?}", st.unstaged);
}

#[test]
fn status_is_clean_on_clean_repo() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let st = status(&ctx).expect("status");
    assert!(st.staged.is_empty());
    assert!(st.unstaged.is_empty());
    assert!(st.untracked.is_empty());
    assert!(st.conflicted.is_empty());
}

#[test]
fn status_staged_rename_then_worktree_edit_has_no_unstaged_old_path() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "old.txt", "one\ntwo\n", "init", 1_704_067_200);
    git_ok(root, &["mv", "--", "old.txt", "new.txt"]);
    std::fs::write(root.join("new.txt"), "one\ntwo\nthree\n").unwrap();
    let ctx = discover(root).unwrap();
    let st = status(&ctx).expect("status");
    assert_eq!(st.staged.len(), 1, "{:?}", st.staged);
    assert_eq!(st.staged[0].kind, ChangeKind::Renamed);
    assert_eq!(st.staged[0].path.as_path(), std::path::Path::new("new.txt"));
    assert_eq!(
        st.staged[0].old_path.as_ref().map(|p| p.as_path()),
        Some(std::path::Path::new("old.txt"))
    );
    assert_eq!(st.unstaged.len(), 1, "{:?}", st.unstaged);
    assert_eq!(st.unstaged[0].kind, ChangeKind::Modified);
    assert_eq!(
        st.unstaged[0].path.as_path(),
        std::path::Path::new("new.txt")
    );
    assert_eq!(
        st.unstaged[0].old_path, None,
        "unstaged modification must not carry the staged rename's old path"
    );
}
