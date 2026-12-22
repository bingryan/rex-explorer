mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::GitError;
use rex_explorer_core::git::repo::{Oid, RepoPath, RepoStamp, RepositoryContext, discover};
use rex_explorer_core::git::status::status;
use rex_explorer_core::git::write::{
    AmendExpectation, amend, amend_info, checkout_branch, checkout_detached, cherry_pick, commit,
    discard, revert, stage, unstage,
};

fn expectation(head: Oid) -> AmendExpectation {
    AmendExpectation {
        head,
        detached: false,
        staged_fingerprint: "not-a-real-fingerprint".to_string(),
    }
}

fn path(raw: &str) -> RepoPath {
    RepoPath::new(raw).unwrap()
}

fn init_with_commit(dir: &std::path::Path) {
    init_empty_repo(dir);
    commit_file(dir, "a.txt", "a\n", "init", 1_704_067_200);
}

#[test]
fn stage_unstage_and_unborn_head() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("-dash.txt"), "dash\n").unwrap();
    stage(&ctx, &[path("-dash.txt")]).unwrap();
    let st = status(&ctx).unwrap();
    assert_eq!(st.staged.len(), 1, "file is staged");
    assert!(st.untracked.is_empty());
    // Unborn HEAD: rm --cached, file stays on disk as untracked.
    unstage(&ctx, &[path("-dash.txt")]).unwrap();
    let st = status(&ctx).unwrap();
    assert!(st.staged.is_empty(), "file is unstaged");
    assert_eq!(st.untracked, vec![path("-dash.txt")]);
    assert!(root.join("-dash.txt").exists());
}

#[test]
fn unstage_uses_restore_on_a_born_head() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    assert_eq!(status(&ctx).unwrap().staged.len(), 1);
    unstage(&ctx, &[path("b.txt")]).unwrap();
    let st = status(&ctx).unwrap();
    assert!(st.staged.is_empty());
    assert_eq!(st.untracked, vec![path("b.txt")]);
}

fn real_git_path() -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("sh runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(unix)]
#[test]
fn unstage_fails_when_the_unborn_probe_errors_instead_of_using_rm_cached() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let real_git = real_git_path();
    let cases = [
        (
            "exit 128 with stderr",
            "printf 'fatal: bad object HEAD\\n' >&2; exit 128",
        ),
        ("exit 1 with stdout", "printf 'deadbeef\\n'; exit 1"),
        (
            "exit 1 with stderr",
            "printf 'fatal: bad rev\\n' >&2; exit 1",
        ),
    ];
    for (label, probe_body) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_with_commit(&root);
        let ctx = discover(&root).unwrap();
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        stage(&ctx, &[path("a.txt")]).unwrap();
        assert_eq!(
            status(&ctx).unwrap().staged.len(),
            1,
            "{label}: staged setup"
        );

        let fake = tmp.path().join("fake-git");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = rev-parse ]; then {probe_body}; fi\ndone\nexec '{real_git}' \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = {
            let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
            // Host load can push even an immediate fake-git invocation past
            // the 2 s probe budget; retry so only a persistent wrong result
            // fails the test.
            let mut attempts = 0;
            loop {
                attempts += 1;
                match unstage(&ctx, &[path("a.txt")]) {
                    Err(GitError::Timeout { .. }) if attempts < 3 => continue,
                    other => break other.expect_err("ambiguous HEAD probe must fail"),
                }
            }
        };
        assert!(
            matches!(err, GitError::Failed { .. }),
            "{label}: expected Failed, got {err:?}"
        );
        let st = status(&ctx).unwrap();
        assert_eq!(
            st.staged.len(),
            1,
            "{label}: index must be unchanged after failed unstage: {st:?}"
        );
        assert_eq!(st.unstaged.len(), 0, "{label}: no deletion staged: {st:?}");
    }
}

#[test]
fn unstage_after_pane_commit_probes_head_at_write_time() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    // Context captured while the repository still has an unborn HEAD.
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a"), "one\n").unwrap();
    stage(&ctx, &[path("a")]).unwrap();
    commit(&ctx, "first").unwrap();

    std::fs::write(root.join("a"), "two\n").unwrap();
    stage(&ctx, &[path("a")]).unwrap();
    unstage(&ctx, &[path("a")]).unwrap();
    let st = status(&ctx).unwrap();
    assert!(
        st.staged.is_empty(),
        "unstage must not stage a deletion: {st:?}"
    );
    assert_eq!(st.unstaged.len(), 1, "edit stays as unstaged: {st:?}");
    assert!(
        st.untracked.is_empty(),
        "file must not become untracked: {st:?}"
    );
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "two\n");

    // A subsequent commit must not delete the file.
    stage(&ctx, &[path("a")]).unwrap();
    commit(&ctx, "second").unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "two\n");
}

#[test]
fn discard_restores_a_tracked_file_and_refuses_untracked() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    std::fs::write(root.join("untracked.txt"), "keep me\n").unwrap();

    let err = discard(&ctx, &[path("untracked.txt")]).expect_err("untracked must be refused");
    assert!(err.to_string().contains("untracked"), "{err}");
    assert!(
        root.join("untracked.txt").exists(),
        "untracked file must survive a refused discard"
    );

    let err = discard(&ctx, &[path("missing.txt")]).expect_err("unknown path must be refused");
    assert!(err.to_string().contains("unknown"), "{err}");

    discard(&ctx, &[path("a.txt")]).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "a\n");
    assert!(root.join("untracked.txt").exists());
}

#[test]
fn commit_accepts_quotes_newlines_and_non_ascii() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    stage(&ctx, &[path("a.txt")]).unwrap();
    let message = "fix: \"quoted\" subject\n\nline two — café\n";
    commit(&ctx, message).unwrap();
    let body = git_ok(&root, &["log", "-1", "--format=%B"]);
    assert!(body.contains("\"quoted\" subject"), "{body:?}");
    assert!(body.contains("line two — café"), "{body:?}");
}

#[test]
fn commit_rejects_empty_message_and_empty_index() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let err = commit(&ctx, "  \n\t ").expect_err("whitespace message");
    assert!(err.to_string().contains("empty"), "{err}");
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    stage(&ctx, &[path("a.txt")]).unwrap();
    let err = commit(&ctx, "   ").expect_err("whitespace message with staged file");
    assert!(err.to_string().contains("empty"), "{err}");
    unstage(&ctx, &[path("a.txt")]).unwrap();
    let err = commit(&ctx, "nothing here").expect_err("empty index");
    assert!(err.to_string().contains("nothing staged"), "{err}");
}

#[test]
fn commit_failing_hook_surfaces_stderr_and_does_not_commit() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let before = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho 'hook says no' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    stage(&ctx, &[path("a.txt")]).unwrap();
    let err = commit(&ctx, "should fail").expect_err("hook failure must fail");
    let text = err.to_string();
    assert!(text.contains("hook says no"), "{text}");
    let after = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(before, after, "failed hook must not create a commit");
}

#[test]
fn discard_literal_glob_filename_leaves_siblings_untouched() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    std::fs::create_dir_all(root.join("pages")).unwrap();
    for name in ["[id].tsx", "i.tsx", "d.tsx"] {
        std::fs::write(root.join("pages").join(name), format!("original {name}\n")).unwrap();
    }
    git_ok(&root, &["add", "-A"]);
    commit_at(&root, "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    for name in ["[id].tsx", "i.tsx", "d.tsx"] {
        std::fs::write(root.join("pages").join(name), format!("edited {name}\n")).unwrap();
    }

    discard(&ctx, &[path("pages/[id].tsx")]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("pages/[id].tsx")).unwrap(),
        "original [id].tsx\n",
        "literal [id].tsx must be restored"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pages/i.tsx")).unwrap(),
        "edited i.tsx\n",
        "sibling i.tsx must keep its edit"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pages/d.tsx")).unwrap(),
        "edited d.tsx\n",
        "sibling d.tsx must keep its edit"
    );
}

#[test]
fn stage_literal_bracket_filename_does_not_stage_glob_sibling() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("[e].env"), "literal\n").unwrap();
    std::fs::write(root.join("e.env"), "sibling\n").unwrap();

    stage(&ctx, &[path("[e].env")]).unwrap();
    let st = status(&ctx).unwrap();
    assert_eq!(
        st.staged.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
        vec![path("[e].env")]
    );
    assert_eq!(st.untracked, vec![path("e.env")]);
}

#[test]
fn discard_literal_star_filename_leaves_matching_sibling_untouched() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    for name in ["*.rs", "foo.rs"] {
        std::fs::write(root.join(name), format!("original {name}\n")).unwrap();
    }
    git_ok(&root, &["add", "-A"]);
    commit_at(&root, "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    for name in ["*.rs", "foo.rs"] {
        std::fs::write(root.join(name), format!("edited {name}\n")).unwrap();
    }

    discard(&ctx, &[path("*.rs")]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("*.rs")).unwrap(),
        "original *.rs\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("foo.rs")).unwrap(),
        "edited foo.rs\n"
    );
}

#[test]
fn discard_literal_magic_prefix_filename_leaves_other_files_untouched() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    for name in [":(top)", "other.txt"] {
        std::fs::write(root.join(name), format!("original {name}\n")).unwrap();
    }
    git_ok(&root, &["add", "-A"]);
    commit_at(&root, "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    for name in [":(top)", "other.txt"] {
        std::fs::write(root.join(name), format!("edited {name}\n")).unwrap();
    }

    discard(&ctx, &[path(":(top)")]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(":(top)")).unwrap(),
        "original :(top)\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("other.txt")).unwrap(),
        "edited other.txt\n"
    );
}

/// Repository with `base`, then branch `feature` changing `a.txt` to
/// `feature`, then `main` changing `a.txt` to `main`. Reverting or
/// cherry-picking the feature commit onto main conflicts on `a.txt`.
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

#[test]
fn revert_creates_an_inverse_commit_without_an_editor() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let target = commit_file(&root, "b.txt", "b\n", "add b", 1_704_067_260);
    let ctx = discover(&root).unwrap();
    let head_before = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    revert(&ctx, &Oid::new(&target).unwrap(), None).unwrap();
    let head_after = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(head_before, head_after, "revert creates a commit");
    assert!(!root.join("b.txt").exists(), "reverted file is removed");
    let subject = git_ok(&root, &["log", "-1", "--format=%s"]);
    assert!(subject.contains("Revert \"add b\""), "{subject:?}");
    assert!(
        !root.join(".git/REVERT_HEAD").exists(),
        "a clean revert leaves no in-progress state"
    );
    assert_eq!(
        git_ok(&root, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        2,
        "revert commit has one parent"
    );
}

#[test]
fn revert_conflict_is_classified_and_leaves_state_file() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    let head_before = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
    let err = revert(&ctx, &feature, None).expect_err("revert must conflict");
    assert!(matches!(err, GitError::Conflict { .. }), "{err:?}");
    assert!(
        ctx.git_dir.join("REVERT_HEAD").exists(),
        "REVERT_HEAD records the in-progress revert in the worktree git dir"
    );
    let status = status(&ctx).unwrap();
    assert!(
        status.conflicted.contains(&RepoPath::new("a.txt").unwrap()),
        "a.txt is conflicted: {status:?}"
    );
    assert_eq!(
        git_ok(&ctx.root, &["rev-parse", "HEAD"]),
        head_before,
        "conflict leaves HEAD untouched"
    );
}

#[test]
fn cherry_pick_clean_and_conflict() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // Clean cherry-pick onto a fresh branch.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "b.txt", "b\n", "add b", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();
    cherry_pick(&ctx, &Oid::new(&feature).unwrap(), None).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b\n");
    let subject = git_ok(&root, &["log", "-1", "--format=%s"]);
    assert_eq!(subject.trim(), "add b", "cherry-pick keeps the message");
    assert!(!root.join(".git/CHERRY_PICK_HEAD").exists());

    // Conflict case.
    let (_tmp2, ctx, feature) = conflicting_repo();
    let head_before = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
    let err = cherry_pick(&ctx, &feature, None).expect_err("cherry-pick must conflict");
    assert!(matches!(err, GitError::Conflict { .. }), "{err:?}");
    assert!(ctx.git_dir.join("CHERRY_PICK_HEAD").exists());
    assert_eq!(git_ok(&ctx.root, &["rev-parse", "HEAD"]), head_before);
}

#[test]
fn revert_merge_requires_mainline_and_honors_parent_choice() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "feature.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "main.txt", "m\n", "main", 1_704_067_320);
    let merge = merge_at(&root, "feature", "merge feature", 1_704_067_380);
    let ctx = discover(&root).unwrap();
    let merge = Oid::new(&merge).unwrap();

    let err = revert(&ctx, &merge, None).expect_err("merge revert needs -m");
    assert!(err.to_string().contains("-m"), "{err}");

    // Mainline 1 (main): the merge added feature.txt, so reverting removes it.
    revert(&ctx, &merge, Some(1)).unwrap();
    assert!(
        !root.join("feature.txt").exists(),
        "mainline 1 reverts feature.txt"
    );
    assert!(root.join("main.txt").exists(), "mainline 1 keeps main.txt");

    // Reset and revert with mainline 2 (feature): the merge added main.txt
    // relative to feature, so reverting removes main.txt and keeps feature.txt.
    git_ok(&root, &["reset", "--hard", merge.as_str()]);
    revert(&ctx, &merge, Some(2)).unwrap();
    assert!(
        !root.join("main.txt").exists(),
        "mainline 2 reverts main.txt"
    );
    assert!(
        root.join("feature.txt").exists(),
        "mainline 2 keeps feature.txt"
    );

    let err = revert(&ctx, &merge, Some(0)).expect_err("mainline 0 is invalid");
    assert!(err.to_string().contains("mainline"), "{err}");
}

#[test]
fn cherry_pick_merge_honors_mainline_choice() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "feature.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "main.txt", "m\n", "main", 1_704_067_320);
    let merge = merge_at(&root, "feature", "merge feature", 1_704_067_380);
    let merge = Oid::new(&merge).unwrap();

    git_ok(&root, &["checkout", "-q", "-b", "pick1", &base]);
    let ctx = discover(&root).unwrap();
    cherry_pick(&ctx, &merge, Some(1)).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("feature.txt")).unwrap(),
        "f\n"
    );
    assert!(
        !root.join("main.txt").exists(),
        "mainline 1 picks only feature"
    );

    git_ok(&root, &["checkout", "-q", "-b", "pick2", &base]);
    let ctx = discover(&root).unwrap();
    cherry_pick(&ctx, &merge, Some(2)).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("main.txt")).unwrap(),
        "m\n"
    );
    assert!(
        !root.join("feature.txt").exists(),
        "mainline 2 picks only main"
    );
}

#[test]
fn checkout_branch_clean_and_compatible_changes_carried() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    commit_file(
        &root,
        "untouched.txt",
        "base\n",
        "add untouched",
        1_704_067_230,
    );
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "feature.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();

    checkout_branch(&ctx, "feature").unwrap();
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "feature"
    );

    // A compatible local edit is carried across the switch.
    std::fs::write(root.join("untouched.txt"), "local edit\n").unwrap();
    checkout_branch(&ctx, "main").unwrap();
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("untouched.txt")).unwrap(),
        "local edit\n",
        "compatible change is carried"
    );
}

#[test]
fn checkout_refuses_overwrite_and_leaves_the_tree_untouched() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "a.txt", "feature\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "dirty\n").unwrap();

    let err = checkout_branch(&ctx, "feature").expect_err("dirty overwrite must refuse");
    let message = err.to_string();
    assert!(message.contains("would be overwritten"), "{message}");
    assert!(message.contains("a.txt"), "{message}");
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main",
        "branch unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "dirty\n",
        "local change untouched, no force/discard"
    );
    assert_eq!(
        git_ok(&root, &["status", "--porcelain"]),
        " M a.txt\n",
        "tree unchanged"
    );
}

#[test]
fn detached_checkout_switches_to_the_commit() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let target = commit_file(&root, "feature.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();
    let oid = Oid::new(&target).unwrap();
    checkout_detached(&ctx, &oid).unwrap();
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(head, target);
    assert_eq!(
        git_ok(&root, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "HEAD",
        "detached HEAD has no symbolic branch"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("feature.txt")).unwrap(),
        "f\n"
    );
}

#[test]
fn history_actions_and_checkout_refuse_while_an_operation_is_in_progress() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, ctx, feature) = conflicting_repo();
    // Start a real cherry-pick conflict.
    let conflict = cherry_pick(&ctx, &feature, None).expect_err("conflict");
    assert!(matches!(conflict, GitError::Conflict { .. }));
    let head = git_ok(&ctx.root, &["rev-parse", "HEAD"]);
    let tree = git_ok(&ctx.root, &["status", "--porcelain"]);

    let err = revert(&ctx, &feature, None).expect_err("revert refused");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
    let err = cherry_pick(&ctx, &feature, None).expect_err("cherry-pick refused");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
    let err = checkout_branch(&ctx, "main").expect_err("checkout refused");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
    let err = checkout_detached(&ctx, &feature).expect_err("detached refused");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");

    assert_eq!(git_ok(&ctx.root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git_ok(&ctx.root, &["status", "--porcelain"]), tree);
}

#[test]
fn index_lock_maps_to_lock_held() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    let lock = root.join(".git/index.lock");
    std::fs::write(&lock, "locked").unwrap();
    let err = stage(&ctx, &[path("b.txt")]).expect_err("index.lock must fail");
    assert!(
        matches!(err, GitError::LockHeld { .. }),
        "expected LockHeld, got {err:?}"
    );
    let _ = std::fs::remove_file(lock);
}

#[test]
fn amend_info_is_read_only_for_index_mtime_and_repo_stamp() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    let index = root.join(".git/index");
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&index)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let mtime_before = std::fs::metadata(&index).unwrap().modified().unwrap();
    let stamp_before = RepoStamp::compute(&root);
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert_eq!(info.staged, vec![path("b.txt")]);
    assert_eq!(
        std::fs::metadata(&index).unwrap().modified().unwrap(),
        mtime_before,
        "amend_info must not rewrite .git/index"
    );
    assert_eq!(
        RepoStamp::compute(&root),
        stamp_before,
        "amend_info must not change the RepoStamp"
    );
}

#[test]
fn amend_info_ignores_a_held_index_lock() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    let lock = root.join(".git/index.lock");
    std::fs::write(&lock, "locked").unwrap();
    let info = amend_info(&ctx).expect("amend_info must not need index.lock");
    let info = info.expect("HEAD is amendable while the lock is held");
    assert_eq!(info.staged, vec![path("b.txt")]);
    let _ = std::fs::remove_file(lock);
}

#[test]
fn amend_message_only_keeps_author_and_updates_the_commit() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    git_ok(&root, &["config", "user.name", "Changed Committer"]);
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert_eq!(
        info.head.as_str(),
        git_ok(&root, &["rev-parse", "HEAD"]).trim()
    );
    assert_eq!(info.message, "init");
    assert!(!info.detached && !info.merge && !info.pushed);
    assert!(info.tag.is_none() && info.staged.is_empty(), "{info:?}");
    let old = info.head.clone();
    amend(&ctx, "amended subject\n\nbody line\n", &info.expectation()).unwrap();
    let new = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(old.as_str(), new, "amend creates a new commit id");
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%B"]).trim(),
        "amended subject\n\nbody line"
    );
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%an <%ae>"]).trim(),
        "Test Author <test@example.com>",
        "author is kept"
    );
    assert_eq!(
        git_ok(&root, &["rev-list", "--count", "HEAD"]).trim(),
        "1",
        "still one commit"
    );
}

#[test]
fn amend_with_staged_changes_includes_them() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let old = amend_info(&ctx).unwrap().unwrap().head;
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    assert_eq!(expected.head, old);
    amend(&ctx, "with staged file", &expected).unwrap();
    let files = git_ok(&root, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(files.contains("b.txt"), "{files}");
    assert_eq!(
        git_ok(&root, &["status", "--porcelain"]).trim(),
        "",
        "index is clean after amend"
    );
}

#[test]
fn amend_aborts_when_staged_content_changes_without_path_change() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    stage(&ctx, &[path("a.txt")]).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    let before = git_ok(&root, &["rev-parse", "HEAD"]);

    // Same path, different staged hunks: the dialog-time tree oid no longer
    // matches even though the staged path list is unchanged.
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    stage(&ctx, &[path("a.txt")]).unwrap();
    let err = amend(&ctx, "stale staged content", &expected).expect_err("hunks changed");
    assert!(
        err.to_string()
            .contains("staged changes changed, confirm again"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]),
        before,
        "HEAD unchanged"
    );
}

#[test]
fn amend_message_only_on_empty_head_commits_succeeds() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // Root commit with an empty tree.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root-empty");
    init_empty_repo(&root);
    git_ok(
        &root,
        &["commit", "--allow-empty", "-q", "-m", "empty root"],
    );
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    amend(&ctx, "empty root amended", &info.expectation()).unwrap();
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s"]).trim(),
        "empty root amended"
    );
    assert_eq!(git_ok(&root, &["rev-list", "--count", "HEAD"]).trim(), "1");

    // Non-root commit whose tree equals its parent's tree.
    let root = tmp.path().join("child-empty");
    init_with_commit(&root);
    git_ok(
        &root,
        &["commit", "--allow-empty", "-q", "-m", "empty child"],
    );
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    amend(&ctx, "empty child amended", &info.expectation()).unwrap();
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s"]).trim(),
        "empty child amended"
    );
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD^{tree}", "HEAD^^{tree}"])
            .split_whitespace()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        1,
        "still an empty commit"
    );

    // An empty HEAD with staged changes is not a message-only amend.
    let root = tmp.path().join("root-empty-staged");
    init_empty_repo(&root);
    git_ok(
        &root,
        &["commit", "--allow-empty", "-q", "-m", "empty root"],
    );
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    amend(&ctx, "with staged file", &info.expectation()).unwrap();
    let files = git_ok(&root, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(files.contains("b.txt"), "{files}");
}

#[cfg(unix)]
#[test]
fn amend_passes_allow_empty_only_for_message_only_empty_head_commits() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();

    // Root empty commit, message-only.
    let root_empty = tmp.path().join("root-empty");
    init_empty_repo(&root_empty);
    git_ok(
        &root_empty,
        &["commit", "--allow-empty", "-q", "-m", "root empty"],
    );
    let ctx_root_empty = discover(&root_empty).unwrap();

    // Child empty commit, message-only.
    let child_empty = tmp.path().join("child-empty");
    init_with_commit(&child_empty);
    git_ok(
        &child_empty,
        &["commit", "--allow-empty", "-q", "-m", "child empty"],
    );
    let ctx_child_empty = discover(&child_empty).unwrap();

    // Empty HEAD with staged changes is not message-only.
    let staged = tmp.path().join("staged");
    init_empty_repo(&staged);
    git_ok(&staged, &["commit", "--allow-empty", "-q", "-m", "empty"]);
    let ctx_staged = discover(&staged).unwrap();
    std::fs::write(staged.join("b.txt"), "b\n").unwrap();
    stage(&ctx_staged, &[path("b.txt")]).unwrap();

    // Normal non-empty commit, message-only.
    let normal = tmp.path().join("normal");
    init_with_commit(&normal);
    let ctx_normal = discover(&normal).unwrap();

    // Install the fake git only after discovery so the wrapper never sits in
    // front of the tight probe timeouts during repository setup.
    let real_git = real_git_path();
    let log = tmp.path().join("amend.args");
    let fake = tmp.path().join("fake-git");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" commit \"*) printf '%s\\n' \"$*\" >> {log:?} ;;\nesac\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());

    let amend_args = |ctx: &RepositoryContext, message: &str| -> String {
        let _ = std::fs::remove_file(&log);
        let info = amend_info(ctx).unwrap().unwrap();
        amend(ctx, message, &info.expectation()).unwrap();
        std::fs::read_to_string(&log).unwrap_or_default()
    };

    let args = amend_args(&ctx_root_empty, "root amended");
    assert!(args.contains("--allow-empty"), "{args}");

    let args = amend_args(&ctx_child_empty, "child amended");
    assert!(args.contains("--allow-empty"), "{args}");

    let args = amend_args(&ctx_staged, "with staged file");
    assert!(!args.contains("--allow-empty"), "{args}");

    let args = amend_args(&ctx_normal, "normal amended");
    assert!(!args.contains("--allow-empty"), "{args}");
}

#[test]
fn amend_info_reports_unborn_merge_pushed_and_detached() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // Unborn HEAD.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("unborn");
    init_empty_repo(&root);
    let ctx = discover(&root).unwrap();
    assert!(amend_info(&ctx).unwrap().is_none());
    let bogus = Oid::new(&"a".repeat(40)).unwrap();
    let err = amend(&ctx, "msg", &expectation(bogus)).expect_err("unborn refused");
    assert!(err.to_string().contains("no commits yet"), "{err}");

    // Merge HEAD.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("merge");
    init_with_commit(&root);
    git_ok(&root, &["switch", "-q", "-c", "feature"]);
    commit_file(&root, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["switch", "-q", "main"]);
    commit_file(&root, "m.txt", "m\n", "main", 1_704_067_320);
    git_ok(&root, &["merge", "--no-ff", "-q", "-m", "merge", "feature"]);
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert!(info.merge, "{info:?}");
    let err = amend(&ctx, "msg", &info.expectation()).expect_err("merge refused");
    assert!(err.to_string().contains("merge"), "{err}");

    // Pushed HEAD via a remote-tracking ref.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pushed");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let head = amend_info(&ctx).unwrap().unwrap().head;
    git_ok(
        &root,
        &["update-ref", "refs/remotes/origin/main", head.as_str()],
    );
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert!(info.pushed, "{info:?}");
    let err = amend(&ctx, "msg", &info.expectation()).expect_err("pushed refused");
    assert!(
        err.to_string()
            .contains("already pushed — amending would require a force push"),
        "{err}"
    );

    // Detached HEAD is still amendable; the UI warns.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("detached");
    init_with_commit(&root);
    git_ok(&root, &["switch", "-q", "--detach", "HEAD"]);
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert!(info.detached, "{info:?}");
    amend(&ctx, "detached amend", &info.expectation()).unwrap();
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s"]).trim(),
        "detached amend"
    );
}

#[test]
fn amend_aborts_when_head_moved_or_was_pushed_or_operation_in_progress() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // HEAD moved between dialog and write.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("moved");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    commit_file(&root, "b.txt", "b\n", "moved on", 1_704_067_260);
    let err = amend(&ctx, "msg", &expected).expect_err("moved HEAD");
    assert!(
        err.to_string().contains("HEAD changed, confirm again"),
        "{err}"
    );

    // HEAD pushed between dialog and write.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pushed-late");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    git_ok(
        &root,
        &[
            "update-ref",
            "refs/remotes/origin/main",
            expected.head.as_str(),
        ],
    );
    let err = amend(&ctx, "msg", &expected).expect_err("pushed late");
    assert!(err.to_string().contains("already pushed"), "{err}");

    // In-progress operation.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("in-progress");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    std::fs::write(root.join(".git/CHERRY_PICK_HEAD"), expected.head.as_str()).unwrap();
    let err = amend(&ctx, "msg", &expected).expect_err("in-progress");
    assert!(err.to_string().contains("cherry-pick in progress"), "{err}");
}

#[test]
fn amend_rejects_empty_message_and_failing_hooks_without_moving_head() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    let before = git_ok(&root, &["rev-parse", "HEAD"]);
    let err = amend(&ctx, "  \n\t ", &expected).expect_err("empty message");
    assert!(err.to_string().contains("empty"), "{err}");
    let hook = root.join(".git/hooks/commit-msg");
    std::fs::write(&hook, "#!/bin/sh\necho 'commit-msg says no' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let err = amend(&ctx, "should fail", &expected).expect_err("hook fails");
    assert!(err.to_string().contains("commit-msg says no"), "{err}");
    assert_eq!(
        git_ok(&root, &["rev-parse", "HEAD"]),
        before,
        "HEAD unchanged"
    );
}

#[test]
fn amend_aborts_when_staged_set_detached_state_or_tag_changed_since_dialog() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // Staged set changed after the dialog.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("staged-changed");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    let err = amend(&ctx, "msg", &expected).expect_err("staged set changed");
    assert!(
        err.to_string()
            .contains("staged changes changed, confirm again"),
        "{err}"
    );

    // Detached state changed at the same HEAD oid.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("detached-changed");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    assert!(!expected.detached);
    git_ok(&root, &["switch", "-q", "--detach", "HEAD"]);
    let err = amend(&ctx, "msg", &expected).expect_err("detached state changed");
    assert!(
        err.to_string()
            .contains("HEAD detached state changed, confirm again"),
        "{err}"
    );

    // Tagged after the dialog.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tagged-late");
    init_with_commit(&root);
    let ctx = discover(&root).unwrap();
    let expected = amend_info(&ctx).unwrap().unwrap().expectation();
    git_ok(&root, &["tag", "v9"]);
    let err = amend(&ctx, "msg", &expected).expect_err("tagged late");
    assert!(
        err.to_string()
            .contains("HEAD is tagged (v9) — amending would leave the tag on the old commit"),
        "{err}"
    );
}

#[test]
fn amend_refuses_head_tagged_even_when_only_the_tag_was_pushed() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    let bare = tmp.path().join("origin.git");
    git_ok(
        tmp.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    git_ok(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git_ok(&root, &["tag", "v4"]);
    git_ok(&root, &["push", "-q", "origin", "v4"]);
    let ctx = discover(&root).unwrap();
    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    assert!(info.pushed, "a tag makes HEAD published: {info:?}");
    assert_eq!(info.tag.as_deref(), Some("v4"), "{info:?}");
    let err = amend(&ctx, "msg", &info.expectation()).expect_err("tagged HEAD refused");
    assert!(
        err.to_string()
            .contains("HEAD is tagged (v4) — amending would leave the tag on the old commit"),
        "{err}"
    );
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s"]).trim(),
        "init",
        "HEAD is unchanged"
    );
}

#[test]
fn commit_and_amend_cleanup_keep_hash_lines_with_strip_config() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_with_commit(&root);
    git_ok(&root, &["config", "commit.cleanup", "strip"]);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    stage(&ctx, &[path("b.txt")]).unwrap();
    commit(&ctx, "subject\n\n# keep this line\n").unwrap();
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%B"]).trim(),
        "subject\n\n# keep this line",
        "normal commit keeps hash lines"
    );

    let info = amend_info(&ctx).unwrap().expect("born HEAD");
    amend(&ctx, "amended\n\n# keep amend line\n", &info.expectation()).unwrap();
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%B"]).trim(),
        "amended\n\n# keep amend line",
        "amend keeps hash lines"
    );
}
