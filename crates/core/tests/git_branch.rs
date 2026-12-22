mod git_fixtures;

use std::path::{Path, PathBuf};

use git_fixtures::*;
use rex_explorer_core::git::branch::{
    BranchSource, create_branch, delete_branch, delete_branch_info, remote_branches, rename_branch,
    set_upstream, unset_upstream, upstream_of, validate_new_branch_name,
};
use rex_explorer_core::git::repo::discover;

struct Isolated {
    _lock: std::sync::MutexGuard<'static, ()>,
    _global: EnvGuard,
    _system: EnvGuard,
}

fn isolated() -> Isolated {
    let lock = env_lock();
    let global = EnvGuard::set("GIT_CONFIG_GLOBAL", "/dev/null");
    let system = EnvGuard::set("GIT_CONFIG_NOSYSTEM", "1");
    Isolated {
        _lock: lock,
        _global: global,
        _system: system,
    }
}

fn repo_with_commit(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    root
}

fn bare_remote(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git_ok(path, &["init", "-q", "--bare", "-b", "main"]);
}

fn checkout_branch(dir: &Path, branch: &str) -> String {
    let current = git_ok(dir, &["symbolic-ref", "--short", "HEAD"])
        .trim()
        .to_string();
    assert_eq!(current, branch);
    current
}

fn rev_parse(dir: &Path, rev: &str) -> Option<String> {
    let out = git_raw(dir, &["rev-parse", "--verify", "--quiet", rev]);
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

#[test]
fn create_branch_from_head_commit_and_branches() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    let ctx = discover(&root).unwrap();
    let head = rev_parse(&root, "HEAD").unwrap();

    create_branch(&ctx, "from-head", &BranchSource::Head, false).unwrap();
    assert_eq!(
        rev_parse(&root, "refs/heads/from-head").as_deref(),
        Some(head.as_str())
    );
    assert_eq!(checkout_branch(&root, "main"), "main");

    // From an older commit specifically, not HEAD.
    commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let second = rev_parse(&root, "HEAD").unwrap();
    assert_ne!(head, second);
    let old = rex_explorer_core::git::repo::Oid::new(&head).unwrap();
    create_branch(&ctx, "from-commit", &BranchSource::Commit(old), false).unwrap();
    assert_eq!(
        rev_parse(&root, "refs/heads/from-commit").as_deref(),
        Some(head.as_str())
    );

    create_branch(
        &ctx,
        "from-branch",
        &BranchSource::LocalBranch("from-commit".into()),
        false,
    )
    .unwrap();
    assert_eq!(
        rev_parse(&root, "refs/heads/from-branch").as_deref(),
        Some(head.as_str())
    );

    // Create and check out reuses the safe switch path.
    create_branch(
        &ctx,
        "checked-out",
        &BranchSource::LocalBranch("main".into()),
        true,
    )
    .unwrap();
    assert_eq!(checkout_branch(&root, "checked-out"), "checked-out");
    assert_eq!(
        rev_parse(&root, "refs/heads/checked-out").as_deref(),
        Some(second.as_str())
    );
}

#[test]
fn create_branch_validates_names_and_refuses_existing_and_invalid_sources() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    let ctx = discover(&root).unwrap();

    for bad in ["", "bad name", "a..b", "-leading", "foo.lock", "x/y."] {
        let err = validate_new_branch_name(&ctx, bad)
            .or_else(|_| create_branch(&ctx, bad, &BranchSource::Head, false))
            .expect_err("invalid name must be refused");
        assert!(
            err.to_string().contains("invalid branch name"),
            "{bad:?} -> {err}"
        );
        assert!(rev_parse(&root, &format!("refs/heads/{bad}")).is_none());
    }
    let existing = create_branch(&ctx, "main", &BranchSource::Head, false).unwrap_err();
    assert!(
        existing.to_string().contains("already exists"),
        "{existing}"
    );
    let missing = create_branch(
        &ctx,
        "new",
        &BranchSource::LocalBranch("missing".into()),
        false,
    )
    .unwrap_err();
    assert!(missing.to_string().contains("not found"), "{missing}");
    let missing_remote = create_branch(
        &ctx,
        "new",
        &BranchSource::RemoteBranch("origin/missing".into()),
        false,
    )
    .unwrap_err();
    assert!(
        missing_remote.to_string().contains("not found"),
        "{missing_remote}"
    );
    assert!(rev_parse(&root, "refs/heads/new").is_none());
}

#[test]
fn create_branch_from_remote_sets_upstream() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    bare_remote(&bare);
    let worker = repo_with_commit(tmp.path(), "worker");
    git_ok(
        &worker,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git_ok(&worker, &["push", "-q", "-u", "origin", "main"]);
    git_ok(&worker, &["fetch", "-q", "origin"]);
    let ctx = discover(&worker).unwrap();

    create_branch(
        &ctx,
        "tracked",
        &BranchSource::RemoteBranch("origin/main".into()),
        false,
    )
    .unwrap();
    assert_eq!(
        git_ok(
            &worker,
            &["config", "--local", "--get", "branch.tracked.remote"]
        )
        .trim(),
        "origin"
    );
    assert_eq!(
        git_ok(
            &worker,
            &["config", "--local", "--get", "branch.tracked.merge"]
        )
        .trim(),
        "refs/heads/main"
    );
    assert_eq!(
        rev_parse(&worker, "refs/heads/tracked"),
        rev_parse(&worker, "refs/remotes/origin/main")
    );
}

#[test]
fn rename_branch_moves_current_upstream_and_refuses_collisions() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    bare_remote(&bare);
    let root = repo_with_commit(tmp.path(), "worker");
    git_ok(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git_ok(&root, &["push", "-q", "-u", "origin", "main"]);
    git_ok(&root, &["fetch", "-q", "origin"]);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    git_ok(&root, &["branch", "--set-upstream-to=origin/main", "feat"]);
    let ctx = discover(&root).unwrap();

    rename_branch(&ctx, "feat", "renamed").unwrap();
    assert_eq!(checkout_branch(&root, "renamed"), "renamed");
    assert!(rev_parse(&root, "refs/heads/feat").is_none());
    assert!(rev_parse(&root, "refs/heads/renamed").is_some());
    assert_eq!(
        git_ok(
            &root,
            &["config", "--local", "--get", "branch.renamed.remote"]
        )
        .trim(),
        "origin"
    );
    assert_eq!(
        git_ok(
            &root,
            &["config", "--local", "--get", "branch.renamed.merge"]
        )
        .trim(),
        "refs/heads/main"
    );
    assert!(
        git_raw(&root, &["config", "--local", "--get", "branch.feat.remote"])
            .status
            .code()
            != Some(0)
    );

    // Renaming a non-current branch works and refuses an existing target.
    git_ok(&root, &["branch", "other"]);
    let collision = rename_branch(&ctx, "other", "renamed").unwrap_err();
    assert!(
        collision.to_string().contains("already exists"),
        "{collision}"
    );
    assert!(rev_parse(&root, "refs/heads/other").is_some());
    rename_branch(&ctx, "other", "other2").unwrap();
    assert!(rev_parse(&root, "refs/heads/other").is_none());
    assert!(rev_parse(&root, "refs/heads/other2").is_some());

    let invalid = rename_branch(&ctx, "other2", "bad name").unwrap_err();
    assert!(
        invalid.to_string().contains("invalid branch name"),
        "{invalid}"
    );
    assert!(rev_parse(&root, "refs/heads/other2").is_some());
}

#[test]
fn delete_branch_refuses_current_and_checked_out_worktree_branch() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    let ctx = discover(&root).unwrap();

    let current = delete_branch_info(&ctx, "main").unwrap_err();
    assert!(
        current.to_string().contains("current branch main"),
        "{current}"
    );

    git_ok(&root, &["branch", "widget"]);
    let worktree = tmp.path().join("wt-widget");
    git_ok(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            worktree.to_str().unwrap(),
            "widget",
        ],
    );
    let err = delete_branch_info(&ctx, "widget").unwrap_err();
    assert!(
        err.to_string().contains("checked out in worktree")
            && err.to_string().contains(worktree.to_str().unwrap()),
        "must name the worktree: {err}"
    );
    assert!(rev_parse(&root, "refs/heads/widget").is_some());
}

#[test]
fn delete_merged_branch_uses_safe_delete() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "merged"]);
    commit_file(&root, "m.txt", "m\n", "merged work", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    git_ok(
        &root,
        &["merge", "-q", "--no-ff", "-m", "merge merged", "merged"],
    );
    let ctx = discover(&root).unwrap();

    let info = delete_branch_info(&ctx, "merged").unwrap();
    assert!(info.merged, "{info:?}");
    assert_eq!(info.unreachable_count, 0);
    assert!(info.unreachable_subjects.is_empty());
    delete_branch(&ctx, "merged", &info.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/merged").is_none());
}

#[test]
fn unmerged_delete_lists_unreachable_commits_and_rechecks_tip() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "f1.txt", "f1\n", "feature one", 1_704_067_260);
    let second = commit_file(&root, "f2.txt", "f2\n", "feature two", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();

    let info = delete_branch_info(&ctx, "feature").unwrap();
    assert!(!info.merged);
    assert_eq!(info.tip.as_str(), second);
    assert_eq!(info.unreachable_count, 2);
    assert_eq!(
        info.unreachable_subjects,
        vec!["feature two".to_string(), "feature one".to_string()]
    );

    // The branch moves between the dialog facts and the write: abort.
    git_ok(&root, &["checkout", "-q", "feature"]);
    commit_file(
        &root,
        "f3.txt",
        "f3\n",
        "moved after confirm",
        1_704_067_380,
    );
    git_ok(&root, &["checkout", "-q", "main"]);
    let err = delete_branch(&ctx, "feature", &info.expectation()).unwrap_err();
    assert!(err.to_string().contains("confirm again"), "{err}");
    assert!(rev_parse(&root, "refs/heads/feature").is_some());

    // Re-confirmed danger-path delete removes the unmerged branch.
    let fresh = delete_branch_info(&ctx, "feature").unwrap();
    assert!(!fresh.merged);
    assert_eq!(fresh.unreachable_count, 3);
    delete_branch(&ctx, "feature", &fresh.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/feature").is_none());
}

#[test]
fn set_and_unset_upstream_uses_remote_branches_only() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    bare_remote(&bare);
    let worker = repo_with_commit(tmp.path(), "worker");
    git_ok(
        &worker,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git_ok(&worker, &["push", "-q", "-u", "origin", "main"]);
    git_ok(&worker, &["checkout", "-q", "-b", "feature"]);
    commit_file(&worker, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&worker, &["push", "-q", "origin", "feature"]);
    git_ok(&worker, &["checkout", "-q", "main"]);
    git_ok(&worker, &["fetch", "-q", "origin"]);
    let ctx = discover(&worker).unwrap();

    assert_eq!(
        remote_branches(&ctx).unwrap(),
        vec!["origin/feature".to_string(), "origin/main".to_string()]
    );
    assert_eq!(upstream_of(&ctx, "feature").unwrap(), None);

    // Non-current local branch, tracking a differently named remote branch.
    set_upstream(&ctx, "feature", "origin/main").unwrap();
    assert_eq!(
        upstream_of(&ctx, "feature").unwrap().as_deref(),
        Some("refs/remotes/origin/main")
    );
    assert_eq!(
        git_ok(
            &worker,
            &["config", "--local", "--get", "branch.feature.remote"]
        )
        .trim(),
        "origin"
    );
    assert_eq!(
        git_ok(
            &worker,
            &["config", "--local", "--get", "branch.feature.merge"]
        )
        .trim(),
        "refs/heads/main"
    );

    // The current branch can be changed too.
    set_upstream(&ctx, "main", "origin/feature").unwrap();
    assert_eq!(
        upstream_of(&ctx, "main").unwrap().as_deref(),
        Some("refs/remotes/origin/feature")
    );

    unset_upstream(&ctx, "feature").unwrap();
    assert_eq!(upstream_of(&ctx, "feature").unwrap(), None);
    assert_eq!(
        git_raw(
            &worker,
            &["config", "--local", "--get", "branch.feature.remote"]
        )
        .status
        .code(),
        Some(1)
    );
    let again = unset_upstream(&ctx, "feature").unwrap_err();
    assert!(again.to_string().contains("no upstream"), "{again}");

    // Local branches, missing refs, and missing branches are refused.
    let local_only = set_upstream(&ctx, "feature", "main").unwrap_err();
    assert!(local_only.to_string().contains("not found"), "{local_only}");
    let remote_missing = set_upstream(&ctx, "feature", "origin/missing").unwrap_err();
    assert!(
        remote_missing.to_string().contains("not found"),
        "{remote_missing}"
    );
    let branch_missing = set_upstream(&ctx, "missing", "origin/main").unwrap_err();
    assert!(
        branch_missing.to_string().contains("not found"),
        "{branch_missing}"
    );
}
