mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::GitError;
use rex_explorer_core::git::repo::{RepoPath, discover};
use rex_explorer_core::git::status::status;
use rex_explorer_core::git::write::{commit, discard, stage, unstage};

fn path(raw: &str) -> RepoPath {
    RepoPath::new(raw).unwrap()
}

fn init_with_commit(dir: &std::path::Path) {
    init_empty_repo(dir);
    git_ok(dir, &["config", "user.name", "Test Author"]);
    git_ok(dir, &["config", "user.email", "test@example.com"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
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
            unstage(&ctx, &[path("a.txt")]).expect_err("ambiguous HEAD probe must fail")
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
    git_ok(&root, &["config", "user.name", "Test Author"]);
    git_ok(&root, &["config", "user.email", "test@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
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
    git_ok(&root, &["config", "user.name", "Test Author"]);
    git_ok(&root, &["config", "user.email", "test@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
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
    git_ok(&root, &["config", "user.name", "Test Author"]);
    git_ok(&root, &["config", "user.email", "test@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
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
    git_ok(&root, &["config", "user.name", "Test Author"]);
    git_ok(&root, &["config", "user.email", "test@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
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
