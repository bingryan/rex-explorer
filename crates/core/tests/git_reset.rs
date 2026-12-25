mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::repo::{Oid, discover};
use rex_explorer_core::git::reset::{
    ResetFingerprint, ResetMode, reset, reset_fingerprint, reset_preview,
};
use rex_explorer_core::git::status::status;

fn linear_repo() -> (tempfile::TempDir, std::path::PathBuf, Vec<Oid>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let a = Oid::new(&commit_file(&root, "a.txt", "A\n", "A", 1_704_067_200)).unwrap();
    let b = Oid::new(&commit_file(&root, "b.txt", "B\n", "B", 1_704_067_260)).unwrap();
    let c = Oid::new(&commit_file(&root, "c.txt", "C\n", "C", 1_704_067_320)).unwrap();
    (tmp, root, vec![a, b, c])
}

#[test]
fn reset_preview_counts_staged_unstaged_untracked_and_reachability() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "a edited\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("b.txt"), "b edited\n").unwrap();
    std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &oids[0], ResetMode::Mixed).unwrap();
    assert_eq!(preview.head, oids[2]);
    assert_eq!(preview.target, oids[0]);
    assert_eq!(preview.staged_files, 1);
    assert_eq!(preview.unstaged_files, 1);
    assert_eq!(preview.lost_files, 2);
    assert_eq!(preview.untracked_files, 1);
    assert!(preview.untracked_overwritten.is_empty());
    assert_eq!(preview.conflicted_files, 0);
    assert_eq!(preview.submodule_changes, 0);
    assert_eq!(preview.commits_leaving, 2);
    assert_eq!(preview.commits_gained, 0);
    assert!(preview.target_reachable_from_head);

    // Resetting forward to a descendant reports gained commits and that the
    // target is not reachable from HEAD.
    git_ok(&root, &["reset", "--hard", oids[0].as_str()]);
    let ctx = discover(&root).unwrap();
    let forward = reset_preview(&ctx, &oids[2], ResetMode::Mixed).unwrap();
    assert_eq!(forward.head, oids[0]);
    assert_eq!(forward.target, oids[2]);
    assert_eq!(forward.commits_leaving, 0);
    assert_eq!(forward.commits_gained, 2);
    assert!(!forward.target_reachable_from_head);
}

#[test]
fn soft_reset_moves_head_and_keeps_index_and_worktree() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "a edited\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("b.txt"), "b edited\n").unwrap();
    std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let expected = reset_fingerprint(&ctx, ResetMode::Soft).unwrap();
    let previous = reset(&ctx, ResetMode::Soft, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[2]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
    // Index keeps C plus the staged edit, so relative to A all three changes
    // are staged.
    let staged = git_ok(&root, &["diff", "--cached", "--name-only"]);
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert!(staged.lines().any(|line| line == name), "{staged:?}");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "a edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "b edited\n"
    );
    assert!(root.join("c.txt").exists(), "worktree is untouched");
    assert_eq!(
        std::fs::read_to_string(root.join("u.txt")).unwrap(),
        "untracked\n"
    );
}

#[test]
fn mixed_reset_moves_head_and_index_but_keeps_worktree() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "a edited\n").unwrap();
    let ctx = discover(&root).unwrap();

    let expected = reset_fingerprint(&ctx, ResetMode::Mixed).unwrap();
    let previous = reset(&ctx, ResetMode::Mixed, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[2]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
    let st = status(&ctx).unwrap();
    assert!(st.staged.is_empty(), "index matches target: {st:?}");
    assert_eq!(st.unstaged.len(), 1, "a.txt edit stays unstaged: {st:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "a edited\n"
    );
    assert!(root.join("b.txt").exists(), "b.txt is kept as untracked");
    assert!(root.join("c.txt").exists(), "c.txt is kept as untracked");
    assert_eq!(st.untracked.len(), 2, "files absent from target: {st:?}");
}

#[test]
fn hard_reset_restores_target_and_keeps_untracked_files() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "a edited\n").unwrap();
    std::fs::write(root.join("b.txt"), "b edited\n").unwrap();
    git_ok(&root, &["add", "b.txt"]);
    std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let previous = reset(&ctx, ResetMode::Hard, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[2]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "A\n");
    assert!(
        !root.join("b.txt").exists(),
        "tracked file removed by target"
    );
    assert!(
        !root.join("c.txt").exists(),
        "tracked file removed by target"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("u.txt")).unwrap(),
        "untracked\n",
        "hard reset never runs git clean"
    );
    let st = status(&ctx).unwrap();
    assert!(st.staged.is_empty() && st.unstaged.is_empty(), "{st:?}");
    assert_eq!(st.untracked.len(), 1);
}

#[test]
fn reset_forward_to_a_descendant_restores_its_files() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    let ctx = discover(&root).unwrap();
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    reset(&ctx, ResetMode::Hard, &oids[0], &expected).unwrap();
    let ctx = discover(&root).unwrap();

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let previous = reset(&ctx, ResetMode::Hard, &oids[2], &expected).unwrap();
    assert_eq!(previous, oids[0]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[2].as_str()
    );
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "B\n");
    assert_eq!(std::fs::read_to_string(root.join("c.txt")).unwrap(), "C\n");
}

#[test]
fn reset_refuses_moved_head_unborn_bad_target_and_in_progress_merge() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // HEAD moved since the dialog opened.
    let (_tmp, root, oids) = linear_repo();
    let ctx = discover(&root).unwrap();
    let mut expected = reset_fingerprint(&ctx, ResetMode::Mixed).unwrap();
    expected.head = oids[1].clone();
    let err = reset(&ctx, ResetMode::Mixed, &oids[0], &expected).expect_err("moved head");
    assert!(
        err.to_string().contains("HEAD changed, confirm again"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[2].as_str()
    );

    // Bad target.
    let missing = Oid::new(&"a".repeat(40)).unwrap();
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &missing, &expected).expect_err("bad target");
    assert!(
        err.to_string()
            .contains("target does not resolve to a commit"),
        "{err}"
    );
    let err = reset_preview(&ctx, &missing, ResetMode::Mixed).expect_err("bad preview target");
    assert!(
        err.to_string()
            .contains("target does not resolve to a commit"),
        "{err}"
    );

    // Unborn HEAD.
    let tmp = tempfile::tempdir().unwrap();
    let unborn_root = tmp.path().join("unborn");
    init_empty_repo(&unborn_root);
    let unborn = discover(&unborn_root).unwrap();
    let err = reset_preview(&unborn, &missing, ResetMode::Mixed).expect_err("unborn preview");
    assert!(err.to_string().contains("no commits yet"), "{err}");
    let unborn_expected = ResetFingerprint {
        head: missing.clone(),
        status: None,
        index: None,
        worktree: None,
    };
    let err =
        reset(&unborn, ResetMode::Mixed, &missing, &unborn_expected).expect_err("unborn reset");
    assert!(err.to_string().contains("no commits yet"), "{err}");

    // Merge conflict in progress.
    let tmp = tempfile::tempdir().unwrap();
    let merge = tmp.path().join("merge");
    init_empty_repo(&merge);
    commit_file(&merge, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&merge, &["checkout", "-q", "-b", "feature"]);
    commit_file(&merge, "a.txt", "feature\n", "feature", 1_704_067_260);
    git_ok(&merge, &["checkout", "-q", "main"]);
    commit_file(&merge, "a.txt", "main\n", "main", 1_704_067_320);
    let out = git_raw(&merge, &["merge", "feature"]);
    assert!(!out.status.success(), "merge must conflict");
    let ctx = discover(&merge).unwrap();
    let base = Oid::new(git_ok(&merge, &["rev-list", "--max-parents=0", "HEAD"]).trim()).unwrap();
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &base, &expected).expect_err("in-progress merge");
    let text = err.to_string();
    assert!(text.contains("refusing to reset"), "{text}");
    assert!(text.contains("merge in progress"), "{text}");
}

#[test]
fn reset_works_on_a_detached_head() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    git_ok(&root, &["checkout", "-q", "--detach", oids[1].as_str()]);
    let ctx = discover(&root).unwrap();
    let preview = reset_preview(&ctx, &oids[0], ResetMode::Mixed).unwrap();
    assert_eq!(preview.head, oids[1]);
    assert_eq!(preview.commits_leaving, 1);

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let previous = reset(&ctx, ResetMode::Hard, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[1]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "HEAD",
        "HEAD stays detached"
    );
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "A\n");
}

#[test]
fn hard_reset_refuses_untracked_files_tracked_in_target() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    for index in 1..=7 {
        commit_file(
            &root,
            &format!("keep-{index}.txt"),
            &format!("{index}\n"),
            &format!("keep {index}"),
            1_704_067_200 + index as i64 * 60,
        );
    }
    let target = Oid::new(&commit_file(
        &root,
        "ignored.env",
        "tracked then ignored\n",
        "ignored",
        1_704_068_200,
    ))
    .unwrap();
    for index in 1..=7 {
        git_ok(&root, &["rm", "-q", &format!("keep-{index}.txt")]);
    }
    git_ok(&root, &["rm", "-q", "ignored.env"]);
    std::fs::write(root.join(".gitignore"), "ignored.env\n").unwrap();
    git_ok(&root, &["add", "--", ".gitignore"]);
    let head = Oid::new(&commit_at(&root, "remove tracked files", 1_704_068_260)).unwrap();

    for index in 1..=7 {
        std::fs::write(
            root.join(format!("keep-{index}.txt")),
            format!("untracked {index}\n"),
        )
        .unwrap();
    }
    std::fs::write(root.join("ignored.env"), "ignored untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(preview.untracked_overwritten.len(), 8, "{preview:?}");
    assert!(
        preview
            .untracked_overwritten
            .iter()
            .any(|path| path == "ignored.env"),
        "ignored files are included: {preview:?}"
    );

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("hard reset overwrite");
    let text = err.to_string();
    assert!(
        text.contains(
            "these untracked files would be overwritten: ignored.env, keep-1.txt, keep-2.txt, keep-3.txt, keep-4.txt and 3 more — move them first"
        ),
        "{text}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        head.as_str(),
        "refusal leaves HEAD unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("keep-1.txt")).unwrap(),
        "untracked 1\n",
        "refusal leaves untracked files intact"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("ignored.env")).unwrap(),
        "ignored untracked\n"
    );

    // Mixed reset does not touch the work tree, so it remains allowed.
    let expected = reset_fingerprint(&ctx, ResetMode::Mixed).unwrap();
    let previous = reset(&ctx, ResetMode::Mixed, &target, &expected).unwrap();
    assert_eq!(previous, head);
    assert_eq!(
        std::fs::read_to_string(root.join("keep-1.txt")).unwrap(),
        "untracked 1\n"
    );
}

#[test]
fn reset_fingerprint_aborts_on_worktree_or_index_drift_but_not_for_soft() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    let ctx = discover(&root).unwrap();

    // Work-tree edit after the hard confirmation.
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    std::fs::write(root.join("a.txt"), "a edited after confirm\n").unwrap();
    let err = reset(&ctx, ResetMode::Hard, &oids[0], &expected).expect_err("hard drift");
    assert!(
        err.to_string()
            .contains("Working tree changed — confirm again"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[2].as_str()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "a edited after confirm\n"
    );

    // Index change after the mixed confirmation.
    let expected = reset_fingerprint(&ctx, ResetMode::Mixed).unwrap();
    std::fs::write(root.join("staged.txt"), "staged after confirm\n").unwrap();
    git_ok(&root, &["add", "--", "staged.txt"]);
    let err = reset(&ctx, ResetMode::Mixed, &oids[0], &expected).expect_err("mixed drift");
    assert!(
        err.to_string()
            .contains("Working tree changed — confirm again"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[2].as_str()
    );

    // Soft only moves HEAD, so work-tree and index drift after confirm is fine.
    let expected = reset_fingerprint(&ctx, ResetMode::Soft).unwrap();
    assert!(expected.status.is_none() && expected.index.is_none());
    std::fs::write(root.join("a.txt"), "edited once more\n").unwrap();
    let previous = reset(&ctx, ResetMode::Soft, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[2]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
}

#[test]
fn lost_files_counts_unique_paths_for_an_mm_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "staged edit\n").unwrap();
    git_ok(&root, &["add", "--", "a.txt"]);
    std::fs::write(root.join("a.txt"), "then unstaged edit\n").unwrap();
    let ctx = discover(&root).unwrap();
    let preview = reset_preview(&ctx, &oids[0], ResetMode::Mixed).unwrap();
    assert_eq!(preview.staged_files, 1, "{preview:?}");
    assert_eq!(preview.unstaged_files, 1, "{preview:?}");
    assert_eq!(preview.lost_files, 1, "MM path counts once: {preview:?}");
}

#[test]
fn reset_passes_double_dash_so_a_file_named_like_the_sha_is_unambiguous() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    let colliding = root.join(oids[0].as_str());
    std::fs::write(&colliding, "not a revision\n").unwrap();
    let ctx = discover(&root).unwrap();
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let previous = reset(&ctx, ResetMode::Hard, &oids[0], &expected).unwrap();
    assert_eq!(previous, oids[2]);
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[0].as_str()
    );
    assert_eq!(
        std::fs::read_to_string(&colliding).unwrap(),
        "not a revision\n",
        "target resolution does not treat the file as a path"
    );
}

#[test]
fn reset_preview_counts_conflicted_files_after_a_stash_pop_conflict() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "a.txt",
        "base\n",
        "base",
        1_704_067_200,
    ))
    .unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git_ok(&root, &["stash", "push", "-q", "-m", "conflict"]);
    std::fs::write(root.join("a.txt"), "main\n").unwrap();
    git_ok(&root, &["add", "--", "a.txt"]);
    let head = Oid::new(&commit_at(&root, "main change", 1_704_067_320)).unwrap();
    let out = git_raw(&root, &["stash", "pop"]);
    assert!(!out.status.success(), "stash pop must conflict");
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(preview.conflicted_files, 1, "{preview:?}");
    assert_eq!(preview.target, target);

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let previous = reset(&ctx, ResetMode::Hard, &target, &expected).unwrap();
    assert_eq!(previous, head);
    let after = status(&ctx).unwrap();
    assert!(after.conflicted.is_empty(), "{after:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "base\n"
    );
}

#[test]
fn reset_preview_counts_submodule_pointer_changes_separately() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("subrepo");
    init_empty_repo(&sub);
    commit_file(&sub, "sub.txt", "one\n", "sub one", 1_704_067_200);
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "A\n", "base", 1_704_067_260);
    git_ok(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub.to_str().unwrap(),
            "sub",
        ],
    );
    let target = Oid::new(&commit_at(&root, "add submodule", 1_704_067_320)).unwrap();
    let sub_worktree = root.join("sub");
    git_ok(&sub_worktree, &["checkout", "-q", "-b", "update"]);
    std::fs::write(sub_worktree.join("sub.txt"), "dirty\n").unwrap();
    let ctx = discover(&root).unwrap();
    let dirty = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        dirty.submodule_changes, 0,
        "uncommitted work inside the submodule is not a recorded commit change: {dirty:?}"
    );

    commit_file(&sub_worktree, "sub.txt", "two\n", "sub two", 1_704_067_380);
    let ctx = discover(&root).unwrap();
    let checked_out = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        checked_out.submodule_changes, 1,
        "checked-out commit differs from the index (C flag): {checked_out:?}"
    );

    git_ok(&root, &["add", "--", "sub"]);
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(preview.submodule_changes, 1, "{preview:?}");
    assert_eq!(preview.staged_files, 0, "{preview:?}");
    assert_eq!(preview.unstaged_files, 0, "{preview:?}");
    assert_eq!(preview.lost_files, 0, "{preview:?}");

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    reset(&ctx, ResetMode::Hard, &target, &expected).unwrap();
    assert_eq!(
        std::fs::read_to_string(sub_worktree.join("sub.txt")).unwrap(),
        "two\n",
        "hard reset must not touch the submodule work tree"
    );
}

#[test]
fn hard_reset_replaces_tracked_file_with_target_directory() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "d/x",
        "target\n",
        "target tracks d/x",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "d/x"]);
    std::fs::write(root.join("d"), "head file\n").unwrap();
    git_ok(&root, &["add", "--", "d"]);
    commit_at(&root, "head tracks file d", 1_704_067_260);
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert!(
        preview.untracked_overwritten.is_empty(),
        "tracked file d is replaced, no untracked content lost: {preview:?}"
    );
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    reset(&ctx, ResetMode::Hard, &target, &expected).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("d/x")).unwrap(),
        "target\n"
    );
}

#[test]
fn hard_reset_refuses_untracked_entry_under_directory_replacing_target_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "d",
        "tracked\n",
        "tracked file d",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "d"]);
    let head = Oid::new(&commit_at(&root, "remove d", 1_704_067_260)).unwrap();
    std::fs::create_dir(root.join("d")).unwrap();
    std::fs::write(root.join("d").join("x"), "untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let soft = reset_preview(&ctx, &target, ResetMode::Soft).unwrap();
    assert!(soft.untracked_overwritten.is_empty(), "{soft:?}");
    let mixed = reset_preview(&ctx, &target, ResetMode::Mixed).unwrap();
    assert!(mixed.untracked_overwritten.is_empty(), "{mixed:?}");
    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["d/x".to_string()],
        "{preview:?}"
    );

    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("untracked d/x");
    assert!(
        err.to_string()
            .contains("these untracked files would be overwritten: d/x"),
        "{err}"
    );
    assert_eq!(git_ok(&root, &["rev-parse", "HEAD"]).trim(), head.as_str());
}

#[test]
fn hard_reset_refuses_untracked_file_replacing_target_directory() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "d/x",
        "tracked\n",
        "tracked d/x",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "d/x"]);
    commit_at(&root, "remove d/x", 1_704_067_260);
    std::fs::write(root.join("d"), "untracked\n").unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["d".to_string()],
        "{preview:?}"
    );
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("untracked d");
    assert!(
        err.to_string()
            .contains("these untracked files would be overwritten: d —"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("d")).unwrap(),
        "untracked\n"
    );
}

#[test]
fn hard_reset_overwrite_check_honors_core_ignorecase() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    git_ok(&root, &["config", "core.ignorecase", "true"]);
    let target = Oid::new(&commit_file(
        &root,
        "X.txt",
        "target\n",
        "target tracks X.txt",
        1_704_067_200,
    ))
    .unwrap();
    std::fs::write(root.join("index-content"), "index\n").unwrap();
    let blob = git_ok(&root, &["hash-object", "-w", "index-content"])
        .trim()
        .to_string();
    std::fs::remove_file(root.join("index-content")).unwrap();
    git_ok(&root, &["update-index", "--force-remove", "X.txt"]);
    git_ok(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &blob,
            "x.txt",
        ],
    );
    std::fs::write(root.join("x.txt"), "index\n").unwrap();

    // With core.ignorecase, index-tracked x.txt covers the target's X.txt
    // candidate even when lstat(X.txt) finds x.txt.
    let ctx = discover(&root).unwrap();
    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert!(
        preview.untracked_overwritten.is_empty(),
        "case-insensitive index match must be tracked: {preview:?}"
    );

    git_ok(&root, &["config", "core.ignorecase", "false"]);
    let ctx = discover(&root).unwrap();
    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["X.txt".to_string()],
        "case-sensitive index lookup must refuse the differing-case path: {preview:?}"
    );
}

#[test]
fn hard_reset_refuses_exact_untracked_copy_of_target_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "same.txt",
        "same content\n",
        "target same.txt",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "same.txt"]);
    commit_at(&root, "remove same.txt", 1_704_067_260);
    std::fs::write(root.join("same.txt"), "same content\n").unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["same.txt".to_string()],
        "{preview:?}"
    );
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("exact match");
    assert!(
        err.to_string()
            .contains("these untracked files would be overwritten: same.txt"),
        "{err}"
    );
}

#[test]
fn hard_reset_refuses_ignored_file_tracked_in_target() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "ignored.env",
        "tracked\n",
        "target ignored.env",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "ignored.env"]);
    std::fs::write(root.join(".gitignore"), "ignored.env\n").unwrap();
    git_ok(&root, &["add", "--", ".gitignore"]);
    commit_at(&root, "ignore ignored.env", 1_704_067_260);
    std::fs::write(root.join("ignored.env"), "secret\n").unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["ignored.env".to_string()],
        "{preview:?}"
    );
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("ignored file");
    assert!(
        err.to_string()
            .contains("these untracked files would be overwritten: ignored.env"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn hard_reset_refuses_symlink_where_target_tracks_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let target = Oid::new(&commit_file(
        &root,
        "link",
        "regular\n",
        "target link",
        1_704_067_200,
    ))
    .unwrap();
    git_ok(&root, &["rm", "-q", "link"]);
    commit_at(&root, "remove link", 1_704_067_260);
    std::os::unix::fs::symlink("elsewhere", root.join("link")).unwrap();
    let ctx = discover(&root).unwrap();

    let preview = reset_preview(&ctx, &target, ResetMode::Hard).unwrap();
    assert_eq!(
        preview.untracked_overwritten,
        vec!["link".to_string()],
        "{preview:?}"
    );
    let expected = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    let err = reset(&ctx, ResetMode::Hard, &target, &expected).expect_err("symlink");
    assert!(
        err.to_string()
            .contains("these untracked files would be overwritten: link"),
        "{err}"
    );
    assert!(
        std::fs::symlink_metadata(root.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn reset_fingerprint_detects_edits_to_already_modified_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = linear_repo();
    std::fs::write(root.join("a.txt"), "first edit\n").unwrap();
    let ctx = discover(&root).unwrap();
    let hard = reset_fingerprint(&ctx, ResetMode::Hard).unwrap();
    assert!(hard.worktree.is_some(), "{hard:?}");
    let mixed = reset_fingerprint(&ctx, ResetMode::Mixed).unwrap();
    std::fs::write(root.join("a.txt"), "other edit\n").unwrap();

    let err = reset(&ctx, ResetMode::Hard, &oids[0], &hard).expect_err("hard modified drift");
    assert!(
        err.to_string()
            .contains("Working tree changed — confirm again"),
        "{err}"
    );
    let err = reset(&ctx, ResetMode::Mixed, &oids[0], &mixed).expect_err("mixed modified drift");
    assert!(
        err.to_string()
            .contains("Working tree changed — confirm again"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]).trim(),
        oids[2].as_str()
    );
}
