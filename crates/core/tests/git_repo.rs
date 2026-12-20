mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::repo::{Oid, RepoPath, RepoStamp, RepositoryContext, discover};
use rex_explorer_core::git::status::status;
use rex_explorer_core::git::{GitError, Head};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[test]
fn discover_reads_valid_repo_and_subdirectory() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).expect("discover root");
    assert_eq!(ctx.root, demo.root.canonicalize().unwrap());
    assert_eq!(ctx.head, Head::Branch("main".to_string()));
    assert_eq!(ctx.upstream, None);
    assert!(ctx.git_dir.ends_with(".git"), "git_dir: {:?}", ctx.git_dir);

    let sub = demo.root.join("nested/deeper");
    std::fs::create_dir_all(&sub).unwrap();
    let from_sub = discover(&sub).expect("discover from subdir");
    assert_eq!(from_sub.root, ctx.root);
}

#[test]
fn discover_rejects_non_repo_and_bare_repo() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let err = discover(tmp.path()).expect_err("plain dir must fail");
    assert!(
        matches!(err, GitError::NotARepository { .. }),
        "expected NotARepository, got {err:?}"
    );

    let bare = tmp.path().join("bare.git");
    git_ok(tmp.path(), &["init", "-q", "--bare", "bare.git"]);
    let err = discover(&bare).expect_err("bare repo has no work tree");
    assert!(
        matches!(err, GitError::NotARepository { .. }),
        "expected NotARepository, got {err:?}"
    );
}

#[test]
fn discover_handles_worktree_detached_unborn_and_shallow() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();

    // Worktree.
    let wt_tmp = tempfile::tempdir().unwrap();
    let wt = wt_tmp.path().join("wt");
    git_ok(
        &demo.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
        ],
    );
    let ctx = discover(&wt).expect("worktree discover");
    assert_eq!(ctx.root, wt.canonicalize().unwrap());
    assert_eq!(ctx.head, Head::Branch("wt-branch".to_string()));
    assert!(
        ctx.git_dir.to_string_lossy().contains("worktrees"),
        "worktree git_dir: {:?}",
        ctx.git_dir
    );

    // Detached HEAD.
    let det_tmp = tempfile::tempdir().unwrap();
    let det = det_tmp.path().join("det");
    git_ok(
        det_tmp.path(),
        &[
            "clone",
            "-q",
            demo.root.to_str().unwrap(),
            det.to_str().unwrap(),
        ],
    );
    git_ok(&det, &["checkout", "-q", "--detach", "HEAD"]);
    let expected = git_ok(&det, &["rev-parse", "HEAD"]);
    let ctx = discover(&det).expect("detached discover");
    assert_eq!(ctx.head, Head::Detached(Oid::new(expected.trim()).unwrap()));

    // Unborn branch.
    let unborn_tmp = tempfile::tempdir().unwrap();
    let unborn = unborn_tmp.path().join("unborn");
    init_empty_repo(&unborn);
    let ctx = discover(&unborn).expect("unborn discover");
    assert_eq!(ctx.head, Head::Unborn("main".to_string()));
    assert_eq!(ctx.upstream, None);

    // Shallow clone.
    let shallow_tmp = tempfile::tempdir().unwrap();
    let shallow = shallow_tmp.path().join("shallow");
    git_ok(
        shallow_tmp.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", demo.root.display()),
            shallow.to_str().unwrap(),
        ],
    );
    let ctx = discover(&shallow).expect("shallow discover");
    assert_eq!(ctx.head, Head::Branch("main".to_string()));
}

#[test]
fn discover_reports_upstream_ahead_behind() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    init_empty_repo(&origin);
    commit_file(&origin, "a.txt", "a\n", "init", 1_704_067_200);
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
    let ctx = discover(&clone).unwrap();
    let upstream = ctx.upstream.expect("upstream configured");
    assert_eq!(upstream.name, "origin/main");
    assert_eq!((upstream.ahead, upstream.behind), (0, 0));

    commit_file(&clone, "b.txt", "b\n", "local", 1_704_067_260);
    let ctx = discover(&clone).unwrap();
    let upstream = ctx.upstream.expect("upstream configured");
    assert_eq!((upstream.ahead, upstream.behind), (1, 0));
}

#[test]
fn refresh_updates_head_and_upstream_in_place() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    init_empty_repo(&origin);
    commit_file(&origin, "a.txt", "a\n", "init", 1_704_067_200);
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
    let mut ctx = discover(&clone).unwrap();
    commit_file(&clone, "b.txt", "b\n", "local", 1_704_067_260);
    ctx.refresh().unwrap();
    let upstream = ctx.upstream.expect("upstream configured");
    assert_eq!((upstream.ahead, upstream.behind), (1, 0));

    let unborn_tmp = tempfile::tempdir().unwrap();
    let unborn = unborn_tmp.path().join("unborn");
    init_empty_repo(&unborn);
    let mut ctx = discover(&unborn).unwrap();
    assert_eq!(ctx.head, Head::Unborn("main".to_string()));
    commit_file(&unborn, "a.txt", "a\n", "first", 1_704_067_320);
    ctx.refresh().unwrap();
    assert_eq!(ctx.head, Head::Branch("main".to_string()));
}

#[test]
fn stamp_changes_on_worktree_and_ref_mutations_and_not_on_status() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "a.txt", "a\n", "init", 1_704_067_200);

    let s0 = RepoStamp::compute(root);
    // A no-op read-only status (GIT_OPTIONAL_LOCKS=0) must not move the stamp.
    let ctx = discover(root).unwrap();
    let _ = status(&ctx).expect("status");
    assert_eq!(RepoStamp::compute(root), s0, "no-op status changed stamp");

    // git add changes the index.
    std::fs::write(root.join("a.txt"), "a\nb\n").unwrap();
    git_ok(root, &["add", "--", "a.txt"]);
    let s1 = RepoStamp::compute(root);
    assert_ne!(s1, s0, "git add must change the stamp");

    // commit changes refs/index.
    commit_at(root, "second", 1_704_067_260);
    let s2 = RepoStamp::compute(root);
    assert_ne!(s2, s1, "commit must change the stamp");

    // branch create changes the refs tree.
    git_ok(root, &["branch", "topic"]);
    let s3 = RepoStamp::compute(root);
    assert_ne!(s3, s2, "branch create must change the stamp");

    // checkout changes HEAD content.
    git_ok(root, &["checkout", "-q", "topic"]);
    let s4 = RepoStamp::compute(root);
    assert_ne!(s4, s3, "checkout must change the stamp");
}

#[test]
fn stamp_resolves_worktree_git_file() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("main");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let wt = tmp.path().join("wt");
    git_ok(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
        ],
    );
    let before = RepoStamp::compute(&wt);
    std::fs::write(wt.join("a.txt"), "a\nchanged\n").unwrap();
    git_ok(&wt, &["add", "--", "a.txt"]);
    let after = RepoStamp::compute(&wt);
    assert_ne!(before, after, "worktree index change must change stamp");
    assert!(
        wt.join(".git").is_file(),
        "worktree must use a .git file for this test"
    );
}

#[test]
fn oid_and_repo_path_validation() {
    let hex = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(Oid::new(hex).unwrap().as_str(), hex);
    assert!(Oid::new(&hex.to_uppercase()).is_ok());
    assert!(Oid::new("abc").is_err());
    assert!(Oid::new(&"g".repeat(40)).is_err());
    assert!(Oid::new(&format!("{hex}\n")).is_ok());

    assert_eq!(
        RepoPath::new("a/./b").unwrap().as_path(),
        std::path::Path::new("a/b")
    );
    assert!(RepoPath::new("a/../b").is_err());
    assert!(RepoPath::new("/abs").is_err());
    assert!(RepoPath::new("").is_err());
    assert!(RepoPath::new("-x").is_ok());
    assert!(RepoPath::new("dir/café file.txt").is_ok());
    let ctx = RepositoryContext {
        root: std::path::PathBuf::from("/tmp/x"),
        git_dir: std::path::PathBuf::from("/tmp/x/.git"),
        head: Head::Unborn("main".to_string()),
        upstream: None,
    };
    assert_eq!(ctx.root, std::path::PathBuf::from("/tmp/x"));
}

#[test]
fn discover_rejects_sha256_object_format() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("sha256");
    std::fs::create_dir_all(&repo).unwrap();
    let init = git_raw(
        &repo,
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    if !init.status.success() {
        eprintln!("skipping: git lacks --object-format=sha256");
        return;
    }
    let err = discover(&repo).expect_err("sha256 repositories are unsupported");
    match &err {
        GitError::UnsupportedObjectFormat(format) => assert_eq!(format, "sha256"),
        other => panic!("expected UnsupportedObjectFormat, got {other:?}"),
    }
    assert!(
        err.to_string().contains("unsupported object format sha256"),
        "error message: {err}"
    );
}
