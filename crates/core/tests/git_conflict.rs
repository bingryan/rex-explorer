mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::conflict::{
    ConflictKind, Side, conflict_entries, has_conflict_markers, resolve_delete, resolve_keep,
    resolve_mark, resolve_side, side_labels,
};
use rex_explorer_core::git::in_progress::{InProgressKind, continue_operation, detect};
use rex_explorer_core::git::repo::{RepoPath, RepositoryContext, discover};
use rex_explorer_core::git::status::status;

fn discover_repo(root: &std::path::Path) -> RepositoryContext {
    discover(root).unwrap()
}

/// main and feature both modify `file`; merge feature into main conflicts.
fn both_modified_repo(path: &str) -> (tempfile::TempDir, RepositoryContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, path, "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, path, "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, path, "main\n", "main change", 1_704_067_320);
    let out = git_raw(&root, &["merge", "feature"]);
    assert!(!out.status.success(), "merge should conflict");
    let ctx = discover_repo(&root);
    (tmp, ctx)
}

fn assert_clean_worktree(ctx: &RepositoryContext) {
    assert!(status(ctx).unwrap().conflicted.is_empty());
}

#[test]
fn merge_both_modified_entries_and_side_labels() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let entries = conflict_entries(&ctx).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, RepoPath::new("a.txt").unwrap());
    assert_eq!(entries[0].code, *b"UU");
    assert_eq!(entries[0].stages, [true, true, true]);
    assert_eq!(entries[0].kind, ConflictKind::BothModified);
    assert!(entries[0].kind.has_ours());
    assert!(entries[0].kind.has_theirs());

    let labels = side_labels(&ctx, detect(&ctx).map(|op| op.kind));
    assert_eq!(labels.ours, "main");
    assert_eq!(labels.theirs, "feature");
}

#[test]
fn merge_take_ours_then_continue() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let path = RepoPath::new("a.txt").unwrap();
    resolve_side(&ctx, &path, Side::Ours).unwrap();
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
        "main\n"
    );
    assert_clean_worktree(&ctx);
    continue_operation(&ctx, InProgressKind::Merge).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");
}

#[test]
fn merge_take_theirs() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let path = RepoPath::new("a.txt").unwrap();
    resolve_side(&ctx, &path, Side::Theirs).unwrap();
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
        "feature\n"
    );
    assert_clean_worktree(&ctx);
}

#[test]
fn merge_mark_resolved_after_manual_edit() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let path = RepoPath::new("a.txt").unwrap();
    assert!(has_conflict_markers(&ctx.root.join("a.txt")));
    std::fs::write(ctx.root.join("a.txt"), "resolved\n").unwrap();
    resolve_mark(&ctx, &path).unwrap();
    assert_clean_worktree(&ctx);
}

#[test]
fn stale_path_resolution_is_refused() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let path = RepoPath::new("a.txt").unwrap();
    resolve_mark(&ctx, &path).unwrap();
    let err = resolve_side(&ctx, &path, Side::Ours).expect_err("no longer conflicted");
    assert!(err.to_string().contains("no longer conflicted"), "{err}");
}

#[test]
fn rebase_conflict_side_labels_are_swapped() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "feature"]);
    let out = git_raw(&root, &["rebase", "main"]);
    assert!(!out.status.success(), "rebase should conflict");
    let ctx = discover_repo(&root);
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Rebase));

    let labels = side_labels(&ctx, Some(InProgressKind::Rebase));
    assert_eq!(
        labels.ours, "main",
        "ours is the upstream being rebased onto"
    );
    assert_eq!(labels.theirs, "feature", "theirs is the replayed branch");

    let entries = conflict_entries(&ctx).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, ConflictKind::BothModified);

    let path = RepoPath::new("a.txt").unwrap();
    resolve_side(&ctx, &path, Side::Ours).unwrap();
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
        "main\n"
    );
    assert_clean_worktree(&ctx);
}

#[test]
fn cherry_pick_labels_include_short_sha_and_subject() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let picked = commit_file(&root, "a.txt", "feature\n", "fix widget", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    let out = git_raw(&root, &["cherry-pick", &picked]);
    assert!(!out.status.success(), "cherry-pick should conflict");
    let ctx = discover_repo(&root);
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick)
    );

    let labels = side_labels(&ctx, Some(InProgressKind::CherryPick));
    assert_eq!(labels.ours, "main");
    assert_eq!(labels.theirs, format!("{} fix widget", &picked[..7]));
}

#[test]
fn modify_delete_deleted_by_us_keep_and_delete() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    for delete in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_empty_repo(&root);
        commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
        git_ok(&root, &["checkout", "-q", "main"]);
        git_ok(&root, &["rm", "-q", "a.txt"]);
        commit_at(&root, "delete file", 1_704_067_320);
        let out = git_raw(&root, &["merge", "feature"]);
        assert!(!out.status.success(), "merge should conflict");
        let ctx = discover_repo(&root);
        let entries = conflict_entries(&ctx).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].code, *b"DU");
        assert_eq!(entries[0].stages, [true, false, true]);
        assert_eq!(entries[0].kind, ConflictKind::DeletedByUs);
        assert!(!entries[0].kind.has_ours());
        assert!(entries[0].kind.has_theirs());
        let labels = side_labels(&ctx, Some(InProgressKind::Merge));
        assert_eq!(labels.ours, "main");
        assert_eq!(labels.theirs, "feature");

        let path = RepoPath::new("a.txt").unwrap();
        if delete {
            resolve_delete(&ctx, &path).unwrap();
            assert!(!ctx.root.join("a.txt").exists());
        } else {
            resolve_keep(&ctx, &path).unwrap();
            assert_eq!(
                std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
                "feature\n"
            );
        }
        assert_clean_worktree(&ctx);
    }
}

#[test]
fn modify_delete_deleted_by_them_keep_and_delete() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    for delete in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_empty_repo(&root);
        commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        git_ok(&root, &["rm", "-q", "a.txt"]);
        commit_at(&root, "delete file", 1_704_067_260);
        git_ok(&root, &["checkout", "-q", "main"]);
        commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
        let out = git_raw(&root, &["merge", "feature"]);
        assert!(!out.status.success(), "merge should conflict");
        let ctx = discover_repo(&root);
        let entries = conflict_entries(&ctx).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].code, *b"UD");
        assert_eq!(entries[0].stages, [true, true, false]);
        assert_eq!(entries[0].kind, ConflictKind::DeletedByThem);
        assert!(entries[0].kind.has_ours());
        assert!(!entries[0].kind.has_theirs());

        let path = RepoPath::new("a.txt").unwrap();
        if delete {
            resolve_delete(&ctx, &path).unwrap();
            assert!(!ctx.root.join("a.txt").exists());
        } else {
            resolve_keep(&ctx, &path).unwrap();
            assert_eq!(
                std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
                "main\n"
            );
        }
        assert_clean_worktree(&ctx);
    }
}

#[test]
fn both_added_entries_and_take_each_side() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    for side in [Side::Ours, Side::Theirs] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_empty_repo(&root);
        commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        commit_file(&root, "new.txt", "feature\n", "add feature", 1_704_067_260);
        git_ok(&root, &["checkout", "-q", "main"]);
        commit_file(&root, "new.txt", "main\n", "add main", 1_704_067_320);
        let out = git_raw(&root, &["merge", "feature"]);
        assert!(!out.status.success(), "merge should conflict");
        let ctx = discover_repo(&root);
        let entries = conflict_entries(&ctx).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].code, *b"AA");
        assert_eq!(entries[0].stages, [false, true, true]);
        assert_eq!(entries[0].kind, ConflictKind::BothAdded);

        let path = RepoPath::new("new.txt").unwrap();
        resolve_side(&ctx, &path, side).unwrap();
        let expected = match side {
            Side::Ours => "main\n",
            Side::Theirs => "feature\n",
        };
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("new.txt")).unwrap(),
            expected
        );
        assert_clean_worktree(&ctx);
    }
}

#[test]
fn conflict_marker_detection_handles_text_binary_and_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file.txt");
    for content in [
        "<<<<<<< ours\nmine\n=======\ntheirs\n>>>>>>> theirs\n",
        "line\n<<<<<<< HEAD\n",
        "line\n=======\n",
        "line\n>>>>>>> abc\n",
        "<<<<<<< ours\r\n=======\r\n>>>>>>> theirs\r\n",
    ] {
        std::fs::write(&file, content).unwrap();
        assert!(has_conflict_markers(&file), "should detect: {content:?}");
    }
    for content in [
        "plain text\n====== not a marker\n",
        "no markers here\n<<<<<<<\n>>>>>>>\n",
        "binary\0<<<<<<< ours\n",
    ] {
        std::fs::write(&file, content).unwrap();
        assert!(
            !has_conflict_markers(&file),
            "should not detect: {content:?}"
        );
    }
    assert!(!has_conflict_markers(&tmp.path().join("missing.txt")));
}

#[test]
fn paths_with_spaces_and_leading_dash_resolve() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    for name in ["dir with space/file name.txt", "-leading-dash.txt"] {
        let (_tmp, ctx) = both_modified_repo(name);
        let entries = conflict_entries(&ctx).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, RepoPath::new(name).unwrap());
        let path = RepoPath::new(name).unwrap();
        resolve_side(&ctx, &path, Side::Theirs).unwrap();
        assert_eq!(
            std::fs::read_to_string(ctx.root.join(name)).unwrap(),
            "feature\n"
        );
        assert_clean_worktree(&ctx);
    }
}

#[test]
fn side_labels_fall_back_when_no_operation_is_in_progress() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx) = both_modified_repo("a.txt");
    let labels = side_labels(&ctx, None);
    assert_eq!(labels.ours, "ours");
    assert_eq!(labels.theirs, "theirs");
}
