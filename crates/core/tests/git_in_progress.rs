mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::in_progress::{
    InProgressKind, abort_operation, conflict_count, continue_operation, detect,
};
use rex_explorer_core::git::repo::{Oid, RepoPath, RepositoryContext, discover};
use rex_explorer_core::git::status::status;
use rex_explorer_core::git::write::{cherry_pick, revert, stage};

fn conflicting_repo() -> (tempfile::TempDir, RepositoryContext, Oid) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    let ctx = discover(&root).unwrap();
    (tmp, ctx, Oid::new(&feature).unwrap())
}

fn resolve_conflict(ctx: &RepositoryContext, content: &str) {
    std::fs::write(ctx.root.join("a.txt"), content).unwrap();
    stage(ctx, &[RepoPath::new("a.txt").unwrap()]).unwrap();
    assert_eq!(conflict_count(ctx).unwrap(), 0, "conflicts resolved");
}

#[test]
fn revert_conflict_abort_restores_head_and_tree() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    let head_before = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
    let err = revert(&ctx, &feature, None).expect_err("conflict");
    assert!(matches!(
        err,
        rex_explorer_core::git::GitError::Conflict { .. }
    ));
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Revert));
    assert_eq!(conflict_count(&ctx).unwrap(), 1);

    abort_operation(&ctx, InProgressKind::Revert).unwrap();
    assert!(detect(&ctx).is_none(), "abort clears state files");
    assert_eq!(
        git_ok(&ctx.root, &["rev-parse", "HEAD"]),
        head_before,
        "abort restores HEAD"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
        "main\n",
        "abort restores the work tree"
    );
    assert_eq!(
        git_ok(&ctx.root, &["status", "--porcelain"]),
        "",
        "tree clean after abort"
    );
}

#[test]
fn revert_resolve_then_continue_completes_without_editor() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    // A hostile editor would fail the continue if git tried to open it.
    git_ok(&ctx.root, &["config", "core.editor", "false"]);
    let head_before = git_ok(&ctx.root, &["rev-parse", "HEAD"]);

    let err = revert(&ctx, &feature, None).expect_err("conflict");
    assert!(matches!(
        err,
        rex_explorer_core::git::GitError::Conflict { .. }
    ));
    let err = continue_operation(&ctx, InProgressKind::Revert).expect_err("conflicts remain");
    assert!(err.to_string().contains("conflicted"), "{err}");
    assert!(detect(&ctx).is_some(), "failed continue keeps state");

    resolve_conflict(&ctx, "resolved\n");
    continue_operation(&ctx, InProgressKind::Revert).unwrap();
    assert!(detect(&ctx).is_none(), "continue clears state files");
    let head_after = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
    assert_ne!(
        head_before, head_after,
        "continue creates the revert commit"
    );
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
        "resolved\n"
    );
    let subject = git_ok(&ctx.root, &["log", "-1", "--format=%s"]);
    assert!(subject.contains("Revert"), "{subject:?}");
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");
}

#[test]
fn cherry_pick_conflict_abort_and_continue_with_editor_set_and_unset() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    for editor in [Some("false"), None] {
        let (_tmp, ctx, feature) = conflicting_repo();
        match editor {
            Some(value) => {
                git_ok(&ctx.root, &["config", "core.editor", value]);
            }
            None => {
                let _ = git_raw(&ctx.root, &["config", "--unset", "core.editor"]);
            }
        }
        let head_before = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
        let err = cherry_pick(&ctx, &feature, None).expect_err("conflict");
        assert!(matches!(
            err,
            rex_explorer_core::git::GitError::Conflict { .. }
        ));
        assert_eq!(
            detect(&ctx).map(|op| op.kind),
            Some(InProgressKind::CherryPick),
            "editor {editor:?}"
        );
        abort_operation(&ctx, InProgressKind::CherryPick).unwrap();
        assert!(detect(&ctx).is_none());
        assert_eq!(git_ok(&ctx.root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "main\n"
        );
        assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");

        // Conflict again, resolve and continue with the same editor config.
        let err = cherry_pick(&ctx, &feature, None).expect_err("conflict");
        assert!(matches!(
            err,
            rex_explorer_core::git::GitError::Conflict { .. }
        ));
        resolve_conflict(&ctx, "resolved\n");
        continue_operation(&ctx, InProgressKind::CherryPick).unwrap();
        assert!(detect(&ctx).is_none(), "editor {editor:?}");
        assert_ne!(git_ok(&ctx.root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("a.txt")).unwrap(),
            "resolved\n"
        );
        assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");
    }
}

#[test]
fn revert_clean_does_not_open_an_editor_with_core_editor_set() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    let target = commit_file(&root, "b.txt", "b\n", "add b", 1_704_067_260);
    git_ok(&root, &["config", "core.editor", "false"]);
    let ctx = discover(&root).unwrap();
    revert(&ctx, &Oid::new(&target).unwrap(), None).unwrap();
    assert!(!root.join("b.txt").exists());
    assert!(detect(&ctx).is_none());
}

#[test]
fn detect_recognizes_state_files_and_reports_operation_kind() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    assert!(detect(&ctx).is_none());
    for (kind, create) in [
        (InProgressKind::Revert, "REVERT_HEAD"),
        (InProgressKind::CherryPick, "CHERRY_PICK_HEAD"),
        (InProgressKind::Merge, "MERGE_HEAD"),
        (InProgressKind::Rebase, "rebase-merge"),
        (InProgressKind::Rebase, "rebase-apply"),
    ] {
        let path = ctx.git_dir.join(create);
        if create.starts_with("rebase-") {
            std::fs::create_dir_all(&path).unwrap();
        } else {
            std::fs::write(&path, "deadbeef\n").unwrap();
        }
        assert_eq!(
            detect(&ctx).map(|op| op.kind),
            Some(kind),
            "state file {create}"
        );
        if create.starts_with("rebase-") {
            std::fs::remove_dir_all(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        assert!(detect(&ctx).is_none(), "cleared {create}");
    }
}

#[test]
fn merge_and_rebase_operations_are_detected_and_abortable() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // Merge conflict.
    let (_tmp, ctx, _) = conflicting_repo();
    git_ok(&ctx.root, &["checkout", "-q", "feature"]);
    let merged = git_raw(&ctx.root, &["merge", "--no-edit", "main"]);
    assert!(!merged.status.success(), "merge must conflict");
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Merge));
    assert_eq!(conflict_count(&ctx).unwrap(), 1);
    abort_operation(&ctx, InProgressKind::Merge).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");

    // Rebase conflict.
    let rebased = git_raw(&ctx.root, &["rebase", "main"]);
    assert!(!rebased.status.success(), "rebase must conflict");
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Rebase));
    assert_eq!(conflict_count(&ctx).unwrap(), 1);
    abort_operation(&ctx, InProgressKind::Rebase).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");
}

#[test]
fn worktree_detects_state_in_its_own_git_dir_not_the_common_dir() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    let linked = tmp.path().join("linked");
    git_ok(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            linked.to_str().unwrap(),
        ],
    );
    let linked_ctx = discover(&linked).unwrap();
    let main_ctx = discover(&root).unwrap();
    assert_ne!(
        linked_ctx.git_dir, main_ctx.git_dir,
        "linked worktree has its own git dir"
    );

    // Commit a conflict on both sides.
    commit_file(&linked, "a.txt", "wt\n", "wt change", 1_704_067_260);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    let main_head = git_ok(&root, &["rev-parse", "HEAD"]);
    let main_head = Oid::new(main_head.trim()).unwrap();
    let err = cherry_pick(&linked_ctx, &main_head, None).expect_err("conflict");
    assert!(matches!(
        err,
        rex_explorer_core::git::GitError::Conflict { .. }
    ));

    assert_eq!(
        detect(&linked_ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick),
        "worktree sees its own CHERRY_PICK_HEAD"
    );
    assert!(
        linked_ctx.git_dir.join("CHERRY_PICK_HEAD").exists(),
        "state file lives in the worktree git dir"
    );
    assert!(
        !main_ctx.git_dir.join("CHERRY_PICK_HEAD").exists(),
        "common dir has no state file"
    );
    assert!(
        detect(&main_ctx).is_none(),
        "main worktree is not in an operation"
    );

    abort_operation(&linked_ctx, InProgressKind::CherryPick).unwrap();
    assert!(detect(&linked_ctx).is_none());
    assert_eq!(
        git_ok(&linked, &["status", "--porcelain"]),
        "",
        "abort restores the linked worktree"
    );
    let st = status(&linked_ctx).unwrap();
    assert!(st.conflicted.is_empty());
}

#[test]
fn mismatched_operation_kind_is_refused() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    let _ = cherry_pick(&ctx, &feature, None).expect_err("conflict");
    let err = abort_operation(&ctx, InProgressKind::Revert).expect_err("mismatch");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
    let err = continue_operation(&ctx, InProgressKind::Revert).expect_err("mismatch");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
    assert!(
        detect(&ctx).is_some(),
        "mismatch leaves the operation intact"
    );
    abort_operation(&ctx, InProgressKind::CherryPick).unwrap();
    let err = abort_operation(&ctx, InProgressKind::CherryPick).expect_err("none");
    assert!(err.to_string().contains("no git operation"), "{err}");
}
