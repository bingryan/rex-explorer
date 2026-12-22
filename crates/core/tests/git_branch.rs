mod git_fixtures;

use std::path::{Path, PathBuf};

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::branch::{
    BranchSource, MergeStrategy, RebaseOutcome, create_branch, delete_branch, delete_branch_info,
    merge_branch, rebase_onto, rebase_plan, remote_branches, rename_branch, set_upstream,
    unset_upstream, upstream_of, validate_new_branch_name,
};
use rex_explorer_core::git::in_progress::{InProgressKind, abort_operation, detect};
use rex_explorer_core::git::repo::discover;
use rex_explorer_core::git::status::status;

fn real_git_path() -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("sh runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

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
fn rename_delete_and_upstream_accept_dash_prefixed_branch_names() {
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
    let head = rev_parse(&root, "HEAD").unwrap();
    git_ok(&root, &["update-ref", "refs/heads/-M", &head]);
    let ctx = discover(&root).unwrap();

    rename_branch(&ctx, "-M", "renamed-dash").unwrap();
    assert!(rev_parse(&root, "refs/heads/-M").is_none());
    assert!(rev_parse(&root, "refs/heads/renamed-dash").is_some());

    // A dash-prefixed branch can set and unset an upstream, then be deleted.
    git_ok(&root, &["update-ref", "refs/heads/-M", &head]);
    set_upstream(&ctx, "-M", "origin/main").unwrap();
    assert_eq!(
        upstream_of(&ctx, "-M").unwrap().as_deref(),
        Some("refs/remotes/origin/main")
    );
    unset_upstream(&ctx, "-M").unwrap();
    assert_eq!(upstream_of(&ctx, "-M").unwrap(), None);

    let info = delete_branch_info(&ctx, "-M").unwrap();
    delete_branch(&ctx, "-M", &info.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/-M").is_none());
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

    git_ok(
        &root,
        &["config", "--local", "branch.merged.description", "keep"],
    );
    let info = delete_branch_info(&ctx, "merged").unwrap();
    assert!(info.merged, "{info:?}");
    assert_eq!(info.unreachable_count, 0);
    assert!(info.unreachable_subjects.is_empty());
    delete_branch(&ctx, "merged", &info.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/merged").is_none());
    assert!(
        git_raw(
            &root,
            &["config", "--local", "--get", "branch.merged.description"]
        )
        .status
        .code()
            != Some(0),
        "branch config section removed on delete"
    );

    // Merged into HEAD while a stale upstream does not contain it: still a
    // safe delete (git -d alone refuses this case).
    git_ok(&root, &["branch", "pinned", "HEAD~1"]);
    git_ok(&root, &["branch", "stale"]);
    git_ok(&root, &["branch", "--set-upstream-to=pinned", "stale"]);
    let ctx = discover(&root).unwrap();
    let info = delete_branch_info(&ctx, "stale").unwrap();
    assert!(info.merged, "{info:?}");
    assert_eq!(info.upstream.as_deref(), Some("refs/heads/pinned"));
    delete_branch(&ctx, "stale", &info.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/stale").is_none());
    assert!(
        git_raw(
            &root,
            &["config", "--local", "--get", "branch.stale.remote"]
        )
        .status
        .code()
            != Some(0),
        "upstream config removed on delete"
    );

    // A branch with no `branch.<name>` config section deletes cleanly.
    git_ok(&root, &["branch", "plain"]);
    let info = delete_branch_info(&ctx, "plain").unwrap();
    delete_branch(&ctx, "plain", &info.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/plain").is_none());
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
    git_ok(
        &root,
        &["config", "--local", "branch.feature.description", "keep"],
    );
    let fresh = delete_branch_info(&ctx, "feature").unwrap();
    assert!(!fresh.merged);
    assert_eq!(fresh.unreachable_count, 3);
    delete_branch(&ctx, "feature", &fresh.expectation()).unwrap();
    assert!(rev_parse(&root, "refs/heads/feature").is_none());
    assert!(
        git_raw(
            &root,
            &["config", "--local", "--get", "branch.feature.description"]
        )
        .status
        .code()
            != Some(0),
        "branch config section removed on unmerged delete"
    );
}

#[cfg(unix)]
#[test]
fn delete_branch_aborts_when_the_ref_moves_between_check_and_delete() {
    use std::os::unix::fs::PermissionsExt;

    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature_tip = commit_file(&root, "f.txt", "f\n", "feature work", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    git_ok(
        &root,
        &["config", "--local", "branch.feature.description", "keep"],
    );
    let ctx = discover(&root).unwrap();
    let info = delete_branch_info(&ctx, "feature").unwrap();

    let real_git = real_git_path();
    let fake = tmp.path().join("fake-git");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nrepo=$2\ncase \" $* \" in\n  *\" update-ref -d \"*)\n    if [ ! -f \"$repo/race-done\" ]; then\n      : > \"$repo/race-done\"\n      tip=$('{real_git}' -C \"$repo\" rev-parse refs/heads/feature) || exit 1\n      tree=$('{real_git}' -C \"$repo\" rev-parse 'refs/heads/feature^{{tree}}') || exit 1\n      new=$(printf 'racing commit\\n' | '{real_git}' -C \"$repo\" commit-tree \"$tree\" -p \"$tip\") || exit 1\n      '{real_git}' -C \"$repo\" update-ref refs/heads/feature \"$new\" || exit 1\n    fi\n    ;;\nesac\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());

    let err = delete_branch(&ctx, "feature", &info.expectation()).unwrap_err();
    assert!(
        err.to_string().contains("moved") && err.to_string().contains("confirm again"),
        "{err}"
    );
    assert!(root.join("race-done").is_file(), "race must have run");
    let new_tip = rev_parse(&root, "refs/heads/feature").expect("branch survives");
    assert_ne!(new_tip, feature_tip);
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s", "refs/heads/feature"]).trim(),
        "racing commit",
        "racingly committed work stays reachable"
    );
    assert!(
        git_raw(
            &root,
            &["config", "--local", "--get", "branch.feature.description"]
        )
        .status
        .success(),
        "aborted delete leaves branch config intact"
    );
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

#[test]
fn merge_fast_forward_and_no_ff_modes_create_expected_history() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    let base = rev_parse(&root, "HEAD").unwrap();
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();

    merge_branch(&ctx, "feature", MergeStrategy::FastForwardIfPossible).unwrap();
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(feature.as_str()));
    assert_eq!(
        git_ok(&root, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        2,
        "fast-forward must not create a merge commit"
    );
    assert_eq!(rev_parse(&root, "HEAD~1").as_deref(), Some(base.as_str()));
    assert!(root.join("f.txt").is_file());

    // --no-ff creates a merge commit with two parents even when fast-forward
    // is possible.
    git_ok(&root, &["checkout", "-q", "-b", "side"]);
    let side = commit_file(&root, "s.txt", "s\n", "side", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main_tip = commit_file(&root, "m.txt", "m\n", "main", 1_704_067_380);
    let ctx = discover(&root).unwrap();
    merge_branch(&ctx, "side", MergeStrategy::NoFastForward).unwrap();
    let merge_commit = rev_parse(&root, "HEAD").unwrap();
    assert_ne!(merge_commit, main_tip);
    let parents = git_ok(&root, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        parents.len(),
        3,
        "merge commit has two parents: {parents:?}"
    );
    assert!(parents.contains(&main_tip.as_str()));
    assert!(parents.contains(&side.as_str()));
    assert!(root.join("s.txt").is_file());
    assert!(root.join("m.txt").is_file());
}

#[test]
fn merge_uses_local_branch_when_a_tag_has_the_same_name() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    let base = rev_parse(&root, "HEAD").unwrap();
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "f.txt", "f\n", "feature work", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    git_ok(&root, &["tag", "feature", &base]);
    let ctx = discover(&root).unwrap();

    merge_branch(&ctx, "feature", MergeStrategy::NoFastForward).unwrap();
    let merge_commit = rev_parse(&root, "HEAD").unwrap();
    assert_ne!(merge_commit, base, "must merge the branch, not the tag");
    let parents = git_ok(&root, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents.split_whitespace().collect();
    assert!(parents.contains(&base.as_str()), "{parents:?}");
    assert!(parents.contains(&feature.as_str()), "{parents:?}");
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s", "HEAD"]).trim(),
        "Merge branch 'feature'"
    );
    assert!(root.join("f.txt").is_file());
}

#[test]
fn rebase_uses_local_branch_when_a_tag_has_the_same_name() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["branch", "target"]);
    git_ok(&root, &["checkout", "-q", "target"]);
    let target = commit_file(&root, "t.txt", "t\n", "target work", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    git_ok(&root, &["checkout", "-q", "-b", "work"]);
    let work = commit_file(&root, "w.txt", "w\n", "work commit", 1_704_067_320);
    // Tag `target` points at the work tip, far away from the branch tip.
    git_ok(&root, &["tag", "target", "HEAD"]);
    let ctx = discover(&root).unwrap();

    let plan = rebase_plan(&ctx, "target").unwrap();
    assert_eq!(
        plan.rewrite_count, 1,
        "plan must count against refs/heads/target"
    );

    assert_eq!(
        rebase_onto(&ctx, "target", false).unwrap(),
        RebaseOutcome::Rebased
    );
    let new_head = rev_parse(&root, "HEAD").unwrap();
    assert_ne!(new_head, work);
    git_ok(&root, &["merge-base", "--is-ancestor", &target, "HEAD"]);
    assert_eq!(
        git_ok(&root, &["log", "-1", "--format=%s", "HEAD"]).trim(),
        "work commit"
    );
    assert!(root.join("w.txt").is_file());
    assert!(root.join("t.txt").is_file());
}

#[test]
fn merge_ff_only_refuses_diverged_branch_without_merge_state() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main_tip = commit_file(&root, "m.txt", "m\n", "main", 1_704_067_320);
    let ctx = discover(&root).unwrap();

    let err = merge_branch(&ctx, "feature", MergeStrategy::FastForwardOnly).unwrap_err();
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Failed { .. }),
        "{err:?}"
    );
    assert!(
        detect(&ctx).is_none(),
        "ff-only refusal must not start a merge"
    );
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(main_tip.as_str()));
    assert!(!root.join("f.txt").exists());
}

#[test]
fn merge_conflict_lands_in_banner_and_abort_restores_head() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main_tip = commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    let ctx = discover(&root).unwrap();

    let err = merge_branch(&ctx, "feature", MergeStrategy::FastForwardIfPossible).unwrap_err();
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Conflict { .. }),
        "{err:?}"
    );
    let operation = detect(&ctx).expect("merge in progress");
    assert_eq!(operation.kind, InProgressKind::Merge);
    assert!(!status(&ctx).unwrap().conflicted.is_empty());

    abort_operation(&ctx, InProgressKind::Merge).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(main_tip.as_str()));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "main\n"
    );
}

#[test]
fn merge_dirty_tree_is_refused_by_git_with_file_list_and_hooks_run() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "dirty local\n").unwrap();
    let ctx = discover(&root).unwrap();

    let err = merge_branch(&ctx, "feature", MergeStrategy::FastForwardIfPossible).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("a.txt"),
        "git's dirty-tree refusal must list the file: {message}"
    );
    assert!(detect(&ctx).is_none());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "dirty local\n"
    );

    // Clean the work tree and verify merge hooks run.
    git_ok(&root, &["checkout", "--", "a.txt"]);
    let hook = root.join(".git/hooks/pre-merge-commit");
    std::fs::write(&hook, "#!/bin/sh\ntouch \"$PWD/hook-ran\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git_ok(&root, &["checkout", "-q", "-b", "hooktest"]);
    commit_file(&root, "h.txt", "h\n", "hook branch", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "m2.txt", "m2\n", "main 2", 1_704_067_380);
    let ctx = discover(&root).unwrap();
    merge_branch(&ctx, "hooktest", MergeStrategy::NoFastForward).unwrap();
    assert!(root.join("hook-ran").exists(), "merge hook must run");
}

#[test]
fn merge_refuses_while_operation_in_progress() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["branch", "feature"]);
    let head = rev_parse(&root, "HEAD").unwrap();
    std::fs::write(root.join(".git/MERGE_HEAD"), format!("{head}\n")).unwrap();
    let ctx = discover(&root).unwrap();
    let err = merge_branch(&ctx, "feature", MergeStrategy::FastForwardIfPossible).unwrap_err();
    assert!(err.to_string().contains("refusing to merge"), "{err}");
}

#[test]
fn rebase_clean_replays_commits_linearly() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "f1.txt", "f1\n", "feature one", 1_704_067_260);
    let old_tip = commit_file(&root, "f2.txt", "f2\n", "feature two", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main_tip = commit_file(&root, "m.txt", "m\n", "main work", 1_704_067_380);
    git_ok(&root, &["checkout", "-q", "feature"]);
    let ctx = discover(&root).unwrap();

    let plan = rebase_plan(&ctx, "main").unwrap();
    assert_eq!(plan.branch, "feature");
    assert_eq!(plan.onto, "main");
    assert_eq!(plan.rewrite_count, 2);
    assert!(!plan.rewrites_pushed);

    assert_eq!(
        rebase_onto(&ctx, "main", false).unwrap(),
        RebaseOutcome::Rebased
    );
    let new_tip = rev_parse(&root, "HEAD").unwrap();
    assert_ne!(new_tip, old_tip);
    let history = git_ok(&root, &["rev-list", "--parents", "HEAD"]);
    for line in history.lines() {
        assert!(
            line.split_whitespace().count() <= 2,
            "linear history: {line}"
        );
    }
    assert!(
        history.contains(&main_tip)
            || history
                .lines()
                .any(|line| line.starts_with(&format!("{new_tip} {main_tip}")))
    );
    let subjects = git_ok(&root, &["log", "-3", "--format=%s"]);
    assert_eq!(
        subjects.lines().collect::<Vec<_>>(),
        vec!["feature two", "feature one", "main work"]
    );
    assert!(detect(&ctx).is_none());
    assert!(root.join("f1.txt").is_file());
    assert!(root.join("f2.txt").is_file());
    assert!(root.join("m.txt").is_file());
}

#[test]
fn rebase_conflict_then_abort_restores_the_branch() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    commit_file(&root, "a.txt", "feature\n", "feature change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "a.txt", "main\n", "main change", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "feature"]);
    let original_head = rev_parse(&root, "HEAD").unwrap();
    let ctx = discover(&root).unwrap();

    let err = rebase_onto(&ctx, "main", false).unwrap_err();
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Conflict { .. }),
        "{err:?}"
    );
    let operation = detect(&ctx).expect("rebase in progress");
    assert_eq!(operation.kind, InProgressKind::Rebase);
    abort_operation(&ctx, InProgressKind::Rebase).unwrap();
    assert!(detect(&ctx).is_none());
    assert_eq!(rev_parse(&root, "HEAD"), Some(original_head));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "feature\n"
    );
}

#[test]
fn rebase_pushed_commits_require_confirmation_and_never_push() {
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
    let pushed_tip = commit_file(&worker, "f2.txt", "f2\n", "feature two", 1_704_067_320);
    git_ok(&worker, &["push", "-q", "-u", "origin", "feature"]);
    git_ok(&worker, &["checkout", "-q", "main"]);
    commit_file(&worker, "m.txt", "m\n", "main work", 1_704_067_380);
    git_ok(&worker, &["checkout", "-q", "feature"]);
    let ctx = discover(&worker).unwrap();

    let plan = rebase_plan(&ctx, "main").unwrap();
    assert!(plan.rewrites_pushed, "{plan:?}");
    assert_eq!(plan.rewrite_count, 2);
    assert_eq!(plan.pushed_commits, 2);

    let err = rebase_onto(&ctx, "main", false).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("force push") && message.contains("pushed"),
        "{message}"
    );
    assert_eq!(
        rev_parse(&worker, "HEAD").as_deref(),
        Some(pushed_tip.as_str())
    );

    assert_eq!(
        rebase_onto(&ctx, "main", true).unwrap(),
        RebaseOutcome::Rebased
    );
    assert_ne!(
        rev_parse(&worker, "HEAD").as_deref(),
        Some(pushed_tip.as_str())
    );
    assert!(worker.join("f2.txt").is_file());
    assert!(worker.join("m.txt").is_file());
    assert_eq!(
        rev_parse(&bare, "refs/heads/feature").as_deref(),
        Some(pushed_tip.as_str()),
        "the workspace must not push the rewritten branch"
    );
}

#[test]
fn rebase_autostash_conflict_is_reported_like_pull() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["branch", "upstream"]);
    git_ok(&root, &["checkout", "-q", "upstream"]);
    commit_file(
        &root,
        "a.txt",
        "upstream\n",
        "upstream change",
        1_704_067_260,
    );
    git_ok(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "local edit\n").unwrap();
    git_ok(&root, &["config", "rebase.autoStash", "true"]);
    let ctx = discover(&root).unwrap();

    assert_eq!(
        rebase_onto(&ctx, "upstream", false).unwrap(),
        RebaseOutcome::AutostashConflicts
    );
    assert!(detect(&ctx).is_none(), "the rebase itself finished");
    assert!(
        !status(&ctx).unwrap().conflicted.is_empty(),
        "autostash conflict paths are visible"
    );
    assert_eq!(
        rev_parse(&root, "HEAD"),
        rev_parse(&root, "refs/heads/upstream")
    );
}

#[test]
fn rebase_honors_rebase_merges_config() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["checkout", "-q", "-b", "side"]);
    commit_file(&root, "s.txt", "s\n", "side commit", 1_704_067_230);
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "m.txt", "m\n", "main commit", 1_704_067_240);
    git_ok(&root, &["checkout", "-q", "side"]);
    git_ok(
        &root,
        &["merge", "-q", "--no-ff", "-m", "merge main", "main"],
    );
    git_ok(&root, &["checkout", "-q", "main"]);
    commit_file(&root, "m2.txt", "m2\n", "main 2", 1_704_067_300);
    git_ok(&root, &["checkout", "-q", "side"]);
    git_ok(&root, &["config", "rebase.rebaseMerges", "true"]);
    let ctx = discover(&root).unwrap();

    assert_eq!(
        rebase_onto(&ctx, "main", false).unwrap(),
        RebaseOutcome::Rebased
    );
    let history = git_ok(&root, &["rev-list", "--parents", "HEAD"]);
    assert!(
        history
            .lines()
            .any(|line| line.split_whitespace().count() == 3),
        "rebase.rebaseMerges must keep the merge commit:\n{history}"
    );
    assert!(root.join("s.txt").is_file());
    assert!(root.join("m2.txt").is_file());
}

#[test]
fn rebase_refuses_detached_and_in_progress() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = repo_with_commit(tmp.path(), "repo");
    git_ok(&root, &["branch", "target"]);
    let head = rev_parse(&root, "HEAD").unwrap();
    std::fs::write(root.join(".git/MERGE_HEAD"), format!("{head}\n")).unwrap();
    let ctx = discover(&root).unwrap();
    let err = rebase_plan(&ctx, "target").unwrap_err();
    assert!(err.to_string().contains("refusing to rebase"), "{err}");

    std::fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();
    git_ok(&root, &["checkout", "-q", "--detach", "HEAD"]);
    let ctx = discover(&root).unwrap();
    let err = rebase_plan(&ctx, "target").unwrap_err();
    assert!(err.to_string().contains("detached HEAD"), "{err}");
}
