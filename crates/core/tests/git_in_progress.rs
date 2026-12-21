mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::in_progress::{
    InProgressKind, abort_operation, conflict_count, continue_operation, detect,
    is_empty_operation, skip_operation,
};
use rex_explorer_core::git::repo::{Oid, RepoPath, RepositoryContext, discover};
use rex_explorer_core::git::status::status;
use rex_explorer_core::git::write::{checkout_branch, cherry_pick, revert, stage};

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

#[test]
fn rebase_r_merge_conflict_is_rebase_and_abort_restores() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "s.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "f1.txt", "f1\n", "c1", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "-b", "side"]);
    commit_file(&root, "s.txt", "side\n", "side", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "feature"]);
    commit_file(&root, "s.txt", "feature\n", "c2", 1_704_067_380);
    let merged = git_raw(&root, &["merge", "side", "-m", "merge side"]);
    assert!(!merged.status.success(), "merge must conflict");
    std::fs::write(root.join("s.txt"), "merged\n").unwrap();
    git_ok(&root, &["add", "s.txt"]);
    commit_at(&root, "merge side", 1_704_067_440);
    let feature_head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "m.txt", "main\n", "main", 1_704_067_500);
    git_ok(&root, &["checkout", "-q", "feature"]);

    let rebased = git_raw(&root, &["rebase", "-r", "main"]);
    assert!(!rebased.status.success(), "rebase -r merge must conflict");
    let ctx = discover(&root).unwrap();
    assert!(
        ctx.git_dir.join("MERGE_HEAD").exists(),
        "stopping on a conflicting merge leaves MERGE_HEAD"
    );
    assert!(
        ctx.git_dir.join("rebase-merge").is_dir(),
        "rebase state dir exists alongside MERGE_HEAD"
    );
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::Rebase),
        "rebase wins over MERGE_HEAD"
    );
    assert!(conflict_count(&ctx).unwrap() >= 1);

    abort_operation(&ctx, InProgressKind::Rebase).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        feature_head,
        "rebase abort restores the original branch tip"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("s.txt")).unwrap(),
        "merged\n"
    );
    assert_eq!(git_ok(&root, &["status", "--porcelain"]), "");
}

#[test]
fn am_in_progress_is_am_and_refuses_continue_and_abort() {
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
    let patch = git_raw(&root, &["format-patch", "-1", "--stdout"]);
    assert!(patch.status.success(), "format-patch must succeed");
    let patch_path = tmp.path().join("change.patch");
    std::fs::write(&patch_path, &patch.stdout).unwrap();
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);

    let applied = git_raw(&root, &["am", patch_path.to_str().unwrap()]);
    assert!(!applied.status.success(), "git am must conflict");
    let ctx = discover(&root).unwrap();
    assert!(
        ctx.git_dir.join("rebase-apply/applying").is_file(),
        "git am marks rebase-apply/applying"
    );
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::Am),
        "git am is labeled am"
    );
    assert_eq!(conflict_count(&ctx).unwrap(), 0);

    let err = continue_operation(&ctx, InProgressKind::Am).expect_err("no Continue for am");
    assert!(err.to_string().contains("terminal"), "{err}");
    let err = abort_operation(&ctx, InProgressKind::Am).expect_err("no Abort for am");
    assert!(err.to_string().contains("terminal"), "{err}");
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::Am),
        "refusals leave git am intact"
    );

    git_ok(&root, &["am", "--abort"]);
}

#[test]
fn empty_cherry_pick_reports_empty_and_skip_clears_state() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "b.txt", "b\n", "add b", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();
    let feature = Oid::new(&feature).unwrap();
    cherry_pick(&ctx, &feature, None).unwrap();
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();

    let err = cherry_pick(&ctx, &feature, None).expect_err("already applied");
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Empty { .. }),
        "expected Empty, got {err:?}"
    );
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick)
    );
    assert_eq!(conflict_count(&ctx).unwrap(), 0);
    assert!(
        is_empty_operation(&ctx).unwrap(),
        "state present, zero conflicts, nothing staged vs HEAD"
    );

    skip_operation(&ctx, InProgressKind::CherryPick).unwrap();
    assert!(detect(&ctx).is_none(), "skip clears CHERRY_PICK_HEAD");
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        head,
        "skip leaves HEAD unchanged"
    );
    assert_eq!(git_ok(&root, &["status", "--porcelain"]), "");
}

#[test]
fn empty_revert_after_conflict_resolution_is_detected_and_skipped() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    let err = revert(&ctx, &feature, None).expect_err("conflict");
    assert!(matches!(
        err,
        rex_explorer_core::git::GitError::Conflict { .. }
    ));
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Revert));
    // Resolve the conflict to HEAD: the revert becomes empty in place.
    resolve_conflict(&ctx, "main\n");
    assert_eq!(conflict_count(&ctx).unwrap(), 0);
    assert!(
        is_empty_operation(&ctx).unwrap(),
        "REVERT_HEAD with zero conflicts and nothing staged is empty"
    );
    let head = git_ok(&ctx.root, &["rev-parse", "HEAD"]).trim().to_string();
    skip_operation(&ctx, InProgressKind::Revert).unwrap();
    assert!(detect(&ctx).is_none(), "revert --skip clears REVERT_HEAD");
    assert_eq!(git_ok(&ctx.root, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), "");
}

#[test]
fn detect_recognizes_rebase_head_bisect_and_sequencer_states() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    std::fs::write(ctx.git_dir.join("REBASE_HEAD"), "deadbeef\n").unwrap();
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::StaleRebase)
    );
    std::fs::remove_file(ctx.git_dir.join("REBASE_HEAD")).unwrap();

    std::fs::write(ctx.git_dir.join("BISECT_LOG"), "git bisect start\n").unwrap();
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Bisect));
    std::fs::remove_file(ctx.git_dir.join("BISECT_LOG")).unwrap();

    let sequencer = ctx.git_dir.join("sequencer");
    std::fs::create_dir_all(&sequencer).unwrap();
    std::fs::write(sequencer.join("todo"), "revert deadbeef subject\n").unwrap();
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Revert));
    std::fs::write(sequencer.join("todo"), "pick deadbeef subject\n").unwrap();
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick)
    );
    std::fs::remove_dir_all(&sequencer).unwrap();
    assert!(detect(&ctx).is_none());
}

#[test]
fn bisect_is_detected_and_refuses_checkout_and_manual_actions() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "one\n", "one", 1_704_067_200);
    commit_file(&root, "a.txt", "two\n", "two", 1_704_067_260);
    git_ok(&root, &["bisect", "start"]);
    let ctx = discover(&root).unwrap();
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Bisect));

    let err = continue_operation(&ctx, InProgressKind::Bisect).expect_err("no Continue");
    assert!(err.to_string().contains("git bisect reset"), "{err}");
    let err = abort_operation(&ctx, InProgressKind::Bisect).expect_err("no Abort");
    assert!(err.to_string().contains("git bisect reset"), "{err}");
    let err = checkout_branch(&ctx, "main").expect_err("checkout refused during bisect");
    let text = err.to_string();
    assert!(text.contains("bisect in progress"), "{text}");
    assert!(text.contains("git bisect reset"), "{text}");
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Bisect));
    git_ok(&root, &["bisect", "reset"]);
}

#[test]
fn multi_revert_sequencer_without_revert_head_is_detected() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    let y = commit_file(&root, "y.txt", "y\n", "add y", 1_704_067_260);
    git_ok(&root, &["revert", "--no-edit", &y]);
    let out = git_raw(&root, &["revert", "--no-edit", &y, &y]);
    assert!(
        !out.status.success(),
        "reverting the same commit twice conflicts"
    );
    let ctx = discover(&root).unwrap();
    assert!(
        !ctx.git_dir.join("REVERT_HEAD").exists(),
        "sequencer state without REVERT_HEAD"
    );
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Revert));
    assert!(
        !is_empty_operation(&ctx).unwrap(),
        "sequencer-only state without REVERT_HEAD is continuable, not empty"
    );
    git_ok(&root, &["revert", "--abort"]);
}

#[test]
fn range_cherry_pick_after_terminal_commit_stays_continuable() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    commit_file(&root, "a.txt", "feat\n", "c1", 1_704_067_260);
    commit_file(&root, "b.txt", "b\n", "c2", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_380);
    let ctx = discover(&root).unwrap();

    let out = git_raw(&root, &["cherry-pick", "main..feat"]);
    assert!(!out.status.success(), "range cherry-pick must conflict");
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick)
    );
    resolve_conflict(&ctx, "resolved\n");
    git_ok(&root, &["commit", "-q", "-m", "resolved c1"]);
    assert!(ctx.git_dir.join("sequencer").is_dir());
    assert!(
        !ctx.git_dir.join("CHERRY_PICK_HEAD").exists(),
        "terminal commit consumed CHERRY_PICK_HEAD"
    );
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::CherryPick),
        "sequencer-only state is still detected"
    );
    assert!(
        !is_empty_operation(&ctx).unwrap(),
        "sequencer-only state offers Continue, not Skip"
    );

    continue_operation(&ctx, InProgressKind::CherryPick).unwrap();
    assert!(detect(&ctx).is_none(), "Continue clears the sequencer");
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "b\n",
        "Continue applies the next commit in the range"
    );
}

#[test]
fn range_revert_after_terminal_commit_stays_continuable() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base a", 1_704_067_200);
    commit_file(&root, "b.txt", "base\n", "base b", 1_704_067_220);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    commit_file(&root, "a.txt", "feat\n", "c1", 1_704_067_260);
    commit_file(&root, "b.txt", "feat\n", "c2", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "feat\n", "main a", 1_704_067_340);
    commit_file(&root, "b.txt", "main\n", "main b", 1_704_067_380);
    let ctx = discover(&root).unwrap();

    let out = git_raw(&root, &["revert", "--no-edit", "main..feat"]);
    assert!(!out.status.success(), "range revert must conflict");
    assert_eq!(detect(&ctx).map(|op| op.kind), Some(InProgressKind::Revert));
    std::fs::write(root.join("b.txt"), "resolved\n").unwrap();
    git_ok(&root, &["add", "b.txt"]);
    git_ok(&root, &["commit", "-q", "-m", "resolved c2 revert"]);
    assert!(ctx.git_dir.join("sequencer").is_dir());
    assert!(
        !ctx.git_dir.join("REVERT_HEAD").exists(),
        "terminal commit consumed REVERT_HEAD"
    );
    assert_eq!(
        detect(&ctx).map(|op| op.kind),
        Some(InProgressKind::Revert),
        "sequencer-only revert is still detected"
    );
    assert!(
        !is_empty_operation(&ctx).unwrap(),
        "sequencer-only revert offers Continue, not Skip"
    );

    continue_operation(&ctx, InProgressKind::Revert).unwrap();
    assert!(detect(&ctx).is_none(), "Continue clears the sequencer");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "base\n",
        "Continue applies the next revert in the range"
    );
}

#[test]
fn sequencer_continue_skips_an_empty_next_entry() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }

    // Cherry-pick: the next commit in the range is already applied.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    commit_file(&root, "a.txt", "feat\n", "c1", 1_704_067_260);
    commit_file(&root, "c.txt", "same\n", "c2", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_380);
    commit_file(&root, "c.txt", "same\n", "already c2", 1_704_067_400);
    let ctx = discover(&root).unwrap();

    let out = git_raw(&root, &["cherry-pick", "main..feat"]);
    assert!(!out.status.success(), "range cherry-pick must conflict");
    resolve_conflict(&ctx, "resolved\n");
    git_ok(&root, &["commit", "-q", "-m", "resolved c1"]);
    assert!(!is_empty_operation(&ctx).unwrap());
    continue_operation(&ctx, InProgressKind::CherryPick).unwrap();
    assert!(detect(&ctx).is_none(), "empty next pick is skipped");

    // Revert: the next commit in the range is already reverted.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base a", 1_704_067_200);
    commit_file(&root, "b.txt", "base\n", "base b", 1_704_067_220);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    commit_file(&root, "a.txt", "feat\n", "c1", 1_704_067_260);
    commit_file(&root, "b.txt", "feat\n", "c2", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "b.txt", "main\n", "main b", 1_704_067_380);
    let ctx = discover(&root).unwrap();

    let out = git_raw(&root, &["revert", "--no-edit", "main..feat"]);
    assert!(!out.status.success(), "range revert must conflict");
    std::fs::write(root.join("b.txt"), "resolved\n").unwrap();
    git_ok(&root, &["add", "b.txt"]);
    git_ok(&root, &["commit", "-q", "-m", "resolved c2 revert"]);
    assert!(!is_empty_operation(&ctx).unwrap());
    continue_operation(&ctx, InProgressKind::Revert).unwrap();
    assert!(detect(&ctx).is_none(), "empty next revert is skipped");
}

#[test]
fn stale_rebase_head_is_labeled_and_refuses_actions() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(ctx.git_dir.join("REBASE_HEAD"), "deadbeef\n").unwrap();

    let operation = detect(&ctx).expect("stale REBASE_HEAD detected");
    assert_eq!(operation.kind, InProgressKind::StaleRebase);
    assert_eq!(operation.kind.label(), "rebase (stale state)");
    assert!(!operation.kind.continue_available());
    assert!(!operation.kind.abort_available());

    let err = continue_operation(&ctx, InProgressKind::StaleRebase).expect_err("no Continue");
    let text = err.to_string();
    assert!(text.contains("git rebase --abort"), "{text}");
    assert!(text.contains("stale state"), "{text}");
    let err = abort_operation(&ctx, InProgressKind::StaleRebase).expect_err("no Abort");
    let text = err.to_string();
    assert!(text.contains("git rebase --abort"), "{text}");
    assert!(text.contains("terminal"), "{text}");
    let err = skip_operation(&ctx, InProgressKind::StaleRebase).expect_err("no Skip");
    assert!(err.to_string().contains("cannot skip"), "{err}");

    let err = checkout_branch(&ctx, "main").expect_err("checkout refused");
    let text = err.to_string();
    assert!(text.contains("rebase in progress"), "{text}");
    assert!(text.contains("git rebase --abort"), "{text}");
    assert!(
        detect(&ctx).is_some(),
        "refusals leave the stale state alone"
    );
}
