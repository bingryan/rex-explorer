mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::diff::{DiffSide, load_side};
use rex_explorer_core::git::repo::RepoPath;

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[cfg(unix)]
#[test]
fn worktree_symlink_side_is_the_link_target_text() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    std::os::unix::fs::symlink("/etc/hosts", root.join("link")).unwrap();
    let path = RepoPath::new("link").unwrap();
    let blob = load_side(root, &DiffSide::WorkTree, &path).expect("symlink side loads");
    assert!(!blob.truncated);
    assert_eq!(blob.bytes, b"/etc/hosts");
}

#[cfg(unix)]
#[test]
fn worktree_side_rejects_symlinked_parent_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let outside = tmp.path().join("outside");
    init_empty_repo(&root);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "outside secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
    let path = RepoPath::new("sub/secret").unwrap();
    let err =
        load_side(&root, &DiffSide::WorkTree, &path).expect_err("symlinked parent must be refused");
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Parse { .. }),
        "expected Parse, got {err:?}"
    );
}

#[test]
fn index_side_reads_paths_that_look_like_stage_specs() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    std::fs::write(root.join("1:a"), "stage-one\n").unwrap();
    git_ok(root, &["add", "--", "1:a"]);
    let path = RepoPath::new("1:a").unwrap();
    let blob = load_side(root, &DiffSide::Index, &path).expect("index side loads");
    assert_eq!(blob.bytes, b"stage-one\n");
    assert!(!blob.truncated);
}
