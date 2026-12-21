mod git_fixtures;

use std::path::{Path, PathBuf};

use git_fixtures::*;
use rex_explorer_core::git::GitError;
use rex_explorer_core::git::exec::GitCommand;
use rex_explorer_core::git::in_progress::{InProgressKind, abort_operation, detect};
use rex_explorer_core::git::repo::discover;
use rex_explorer_core::git::sync::{
    PullOutcome, PullStrategy, SyncOptions, branch_remote, default_push_remote, fetch, fetch_all,
    preferred_pull_strategy, pull, push, push_with_destination, remotes,
};

fn bare_remote(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git_ok(path, &["init", "-q", "--bare", "-b", "main"]);
}

fn configure_user(repo: &Path) {
    git_ok(repo, &["config", "user.name", "Test"]);
    git_ok(repo, &["config", "user.email", "test@example.com"]);
    git_ok(repo, &["config", "commit.gpgsign", "false"]);
}

fn clone_repo(parent: &Path, bare: &Path, dest: &Path) {
    git_ok(
        parent,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            dest.to_str().unwrap(),
        ],
    );
    configure_user(dest);
}

struct SyncFixture {
    tmp: tempfile::TempDir,
    bare: PathBuf,
    updater: PathBuf,
    worker: PathBuf,
}

impl SyncFixture {
    fn new() -> Option<Self> {
        if !git_available() {
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("origin.git");
        bare_remote(&bare);
        let updater = tmp.path().join("updater");
        init_empty_repo(&updater);
        commit_file(&updater, "a.txt", "a\n", "init", 1_704_067_200);
        git_ok(
            &updater,
            &["remote", "add", "origin", bare.to_str().unwrap()],
        );
        git_ok(&updater, &["push", "-q", "-u", "origin", "main"]);
        let worker = tmp.path().join("worker");
        clone_repo(tmp.path(), &bare, &worker);
        Some(Self {
            tmp,
            bare,
            updater,
            worker,
        })
    }

    fn commit_upstream(&self, file: &str, content: &str, message: &str, timestamp: i64) -> String {
        let oid = commit_file(&self.updater, file, content, message, timestamp);
        git_ok(&self.updater, &["push", "-q", "origin", "main"]);
        oid
    }

    fn commit_local(&self, file: &str, content: &str, message: &str, timestamp: i64) -> String {
        commit_file(&self.worker, file, content, message, timestamp)
    }
}

fn rev_parse(dir: &Path, rev: &str) -> Option<String> {
    let out = GitCommand::read(dir, ["rev-parse", "--verify", "--quiet", rev])
        .run()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn diverged_fixture(same_file: bool) -> Option<SyncFixture> {
    let fixture = SyncFixture::new()?;
    if same_file {
        commit_file(
            &fixture.updater,
            "conflict.txt",
            "remote\n",
            "remote change",
            1_704_067_260,
        );
        git_ok(&fixture.updater, &["push", "-q", "origin", "main"]);
        commit_file(
            &fixture.worker,
            "conflict.txt",
            "local\n",
            "local change",
            1_704_067_320,
        );
    } else {
        fixture.commit_upstream("u.txt", "u\n", "remote change", 1_704_067_260);
        fixture.commit_local("w.txt", "w\n", "local change", 1_704_067_320);
    }
    Some(fixture)
}

#[test]
fn fetch_updates_behind_and_prunes_deleted_remote_branch() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.updater, &["checkout", "-q", "-b", "feature"]);
    commit_file(&fixture.updater, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&fixture.updater, &["push", "-q", "-u", "origin", "feature"]);
    git_ok(&fixture.updater, &["checkout", "-q", "main"]);

    let mut ctx = discover(&fixture.worker).unwrap();
    assert_eq!(ctx.upstream.as_ref().map(|u| u.behind), Some(0));
    fixture.commit_upstream("b.txt", "b\n", "upstream commit", 1_704_067_320);

    fetch(&ctx, Some("origin")).unwrap();
    ctx.refresh().unwrap();
    assert_eq!(ctx.upstream.as_ref().map(|u| u.behind), Some(1));
    assert!(rev_parse(&fixture.worker, "refs/remotes/origin/feature").is_some());

    git_ok(
        &fixture.updater,
        &["push", "-q", "origin", "--delete", "feature"],
    );
    fetch(&ctx, Some("origin")).unwrap();
    assert!(
        rev_parse(&fixture.worker, "refs/remotes/origin/feature").is_none(),
        "deleted remote branch must be pruned"
    );
}

#[test]
fn fetch_all_accepts_file_url_remote() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let url = format!("file://{}", fixture.bare.display());
    git_ok(&fixture.worker, &["remote", "set-url", "origin", &url]);
    fixture.commit_upstream("b.txt", "b\n", "upstream commit", 1_704_067_260);
    let mut ctx = discover(&fixture.worker).unwrap();
    fetch_all(&ctx).unwrap();
    ctx.refresh().unwrap();
    assert_eq!(ctx.upstream.as_ref().map(|u| u.behind), Some(1));
}

#[test]
fn pull_fast_forwards_to_upstream() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let target = fixture.commit_upstream("b.txt", "b\n", "upstream commit", 1_704_067_260);
    let mut ctx = discover(&fixture.worker).unwrap();
    let outcome = pull(&ctx, PullStrategy::FastForward).unwrap();
    assert_eq!(outcome, PullOutcome::FastForward);
    assert_eq!(
        rev_parse(&fixture.worker, "HEAD").as_deref(),
        Some(target.as_str())
    );
    assert!(fixture.worker.join("b.txt").is_file());
    ctx.refresh().unwrap();
    let upstream = ctx.upstream.expect("upstream stays configured");
    assert_eq!((upstream.ahead, upstream.behind), (0, 0));
}

#[test]
fn diverged_pull_reports_counts_and_rebases_cleanly() {
    let Some(fixture) = diverged_fixture(false) else {
        return;
    };
    let ctx = discover(&fixture.worker).unwrap();
    let local_before = rev_parse(&fixture.worker, "HEAD");
    let err = pull(&ctx, PullStrategy::FastForward).expect_err("must diverge");
    assert!(
        matches!(
            err,
            GitError::Diverged {
                ahead: 1,
                behind: 1
            }
        ),
        "expected Diverged, got {err:?}"
    );
    assert_eq!(err.to_string(), "Branch has diverged: 1 ahead, 1 behind");
    assert_eq!(rev_parse(&fixture.worker, "HEAD"), local_before);

    let outcome = pull(&ctx, PullStrategy::Rebase).unwrap();
    assert_eq!(outcome, PullOutcome::Rebase);
    assert!(fixture.worker.join("u.txt").is_file());
    assert!(fixture.worker.join("w.txt").is_file());
    let parents = git_ok(
        &fixture.worker,
        &["rev-list", "--parents", "-n", "1", "HEAD"],
    );
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "linear rebase history"
    );
    let subjects = git_ok(&fixture.worker, &["log", "-2", "--format=%s"]);
    assert_eq!(
        subjects.lines().collect::<Vec<_>>(),
        vec!["local change", "remote change"]
    );
}

#[test]
fn diverged_pull_merges_cleanly() {
    let Some(fixture) = diverged_fixture(false) else {
        return;
    };
    let ctx = discover(&fixture.worker).unwrap();
    let err = pull(&ctx, PullStrategy::FastForward).expect_err("must diverge");
    assert!(matches!(err, GitError::Diverged { .. }), "{err:?}");
    let outcome = pull(&ctx, PullStrategy::Merge).unwrap();
    assert_eq!(outcome, PullOutcome::Merge);
    let parents = git_ok(
        &fixture.worker,
        &["rev-list", "--parents", "-n", "1", "HEAD"],
    );
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "merge commit has two parents"
    );
    assert!(fixture.worker.join("u.txt").is_file());
    assert!(fixture.worker.join("w.txt").is_file());
}

#[test]
fn conflicting_rebase_and_merge_land_in_progress_state() {
    let Some(fixture) = diverged_fixture(true) else {
        return;
    };
    let ctx = discover(&fixture.worker).unwrap();
    let err = pull(&ctx, PullStrategy::Rebase).expect_err("rebase conflict");
    assert!(
        matches!(err, GitError::Conflict { .. }),
        "expected Conflict, got {err:?}"
    );
    let operation = detect(&ctx).expect("rebase in progress");
    assert_eq!(operation.kind, InProgressKind::Rebase);
    abort_operation(&ctx, InProgressKind::Rebase).unwrap();
    assert!(detect(&ctx).is_none());

    let err = pull(&ctx, PullStrategy::Merge).expect_err("merge conflict");
    assert!(
        matches!(err, GitError::Conflict { .. }),
        "expected Conflict, got {err:?}"
    );
    let operation = detect(&ctx).expect("merge in progress");
    assert_eq!(operation.kind, InProgressKind::Merge);
}

#[test]
fn push_fast_forwards_remote_branch() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let local = fixture.commit_local("w.txt", "w\n", "local commit", 1_704_067_260);
    let ctx = discover(&fixture.worker).unwrap();
    let result = push(&ctx, None, false).unwrap();
    assert_eq!(result.remote, "origin");
    assert_eq!(result.branch, "main");
    assert!(!result.set_upstream);
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main").as_deref(),
        Some(local.as_str())
    );
}

#[test]
fn push_rejected_non_fast_forward_never_forces() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let remote = fixture.commit_upstream("b.txt", "b\n", "remote commit", 1_704_067_260);
    fixture.commit_local("w.txt", "w\n", "local commit", 1_704_067_320);
    let ctx = discover(&fixture.worker).unwrap();
    let err = push(&ctx, None, false).expect_err("remote moved ahead");
    assert!(
        matches!(err, GitError::PushRejected { .. }),
        "expected PushRejected, got {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.to_lowercase().contains("rejected")
            || message.to_lowercase().contains("fetch first")
            || message.to_lowercase().contains("non-fast-forward"),
        "git's rejection message must surface: {message}"
    );
    assert!(message.to_lowercase().contains("pull"), "{message}");
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main").as_deref(),
        Some(remote.as_str()),
        "remote must not be force-updated"
    );
}

#[test]
fn push_without_upstream_requires_set_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    if !git_available() {
        return;
    }
    let bare = tmp.path().join("origin.git");
    bare_remote(&bare);
    let repo = tmp.path().join("repo");
    init_empty_repo(&repo);
    commit_file(&repo, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let ctx = discover(&repo).unwrap();
    let err = push(&ctx, None, false).expect_err("no upstream");
    assert!(matches!(err, GitError::NoUpstream { .. }), "{err:?}");
    assert!(
        rev_parse(&bare, "refs/heads/main").is_none(),
        "refused push writes nothing"
    );

    let result = push(&ctx, Some("origin"), true).unwrap();
    assert!(result.set_upstream);
    assert_eq!(result.remote, "origin");
    assert!(rev_parse(&bare, "refs/heads/main").is_some());
    assert_eq!(
        git_ok(&repo, &["config", "--local", "--get", "branch.main.remote"]).trim(),
        "origin"
    );
    assert_eq!(
        git_ok(&repo, &["config", "--local", "--get", "branch.main.merge"]).trim(),
        "refs/heads/main"
    );
    let refreshed = discover(&repo).unwrap();
    assert!(refreshed.upstream.is_some());
}

#[test]
fn multiple_remotes_are_listed_and_explicit_remote_is_used() {
    let tmp = tempfile::tempdir().unwrap();
    if !git_available() {
        return;
    }
    let first = tmp.path().join("first.git");
    let second = tmp.path().join("second.git");
    bare_remote(&first);
    bare_remote(&second);
    let repo = tmp.path().join("repo");
    init_empty_repo(&repo);
    commit_file(&repo, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(&repo, &["remote", "add", "alpha", first.to_str().unwrap()]);
    git_ok(
        &repo,
        &["remote", "add", "upstream", second.to_str().unwrap()],
    );
    let ctx = discover(&repo).unwrap();
    assert_eq!(remotes(&ctx).unwrap(), vec!["alpha", "upstream"]);
    assert_eq!(branch_remote(&ctx).unwrap(), None);
    let err = push(&ctx, None, true).expect_err("must pick a remote");
    assert!(err.to_string().contains("multiple remotes"), "{err}");
    push(&ctx, Some("upstream"), true).unwrap();
    assert!(rev_parse(&second, "refs/heads/main").is_some());
    assert!(rev_parse(&first, "refs/heads/main").is_none());
}

#[test]
fn detached_head_disables_pull_and_push() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.worker, &["checkout", "-q", "--detach", "HEAD"]);
    let ctx = discover(&fixture.worker).unwrap();
    let err = pull(&ctx, PullStrategy::FastForward).expect_err("detached pull");
    assert!(err.to_string().contains("detached HEAD"), "{err}");
    let err = push(&ctx, None, false).expect_err("detached push");
    assert!(err.to_string().contains("detached HEAD"), "{err}");
}

#[test]
fn preferred_pull_strategy_reads_config_for_preselect_only() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let ctx = discover(&fixture.worker).unwrap();
    git_ok(&fixture.worker, &["config", "pull.rebase", "true"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Rebase);
    git_ok(&fixture.worker, &["config", "pull.rebase", "false"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Merge);

    // branch.<name>.rebase wins over pull.rebase; merges and m mean rebase.
    git_ok(&fixture.worker, &["config", "pull.rebase", "false"]);
    git_ok(&fixture.worker, &["config", "branch.main.rebase", "merges"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Rebase);
    git_ok(&fixture.worker, &["config", "branch.main.rebase", "M"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Rebase);
    git_ok(&fixture.worker, &["config", "branch.main.rebase", "false"]);
    git_ok(&fixture.worker, &["config", "pull.rebase", "true"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Merge);
    git_ok(
        &fixture.worker,
        &["config", "--unset", "branch.main.rebase"],
    );
    git_ok(&fixture.worker, &["config", "pull.rebase", "m"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Rebase);
    git_ok(&fixture.worker, &["config", "pull.rebase", "MERGES"]);
    assert_eq!(preferred_pull_strategy(&ctx), PullStrategy::Rebase);
}

#[test]
fn pull_and_push_refuse_while_operation_in_progress() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let ctx = discover(&fixture.worker).unwrap();
    let head = rev_parse(&fixture.worker, "HEAD").unwrap();
    std::fs::write(fixture.worker.join(".git/MERGE_HEAD"), format!("{head}\n")).unwrap();
    let err = pull(&ctx, PullStrategy::FastForward).expect_err("merge in progress");
    assert!(err.to_string().contains("refusing to pull"), "{err}");
    let err = push(&ctx, None, false).expect_err("merge in progress");
    assert!(err.to_string().contains("refusing to push"), "{err}");
    let _ = fixture.tmp;
}

#[test]
fn push_refspec_cannot_be_forced_by_remote_push_config() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(
        &fixture.worker,
        &["config", "remote.origin.push", "+refs/heads/*:refs/heads/*"],
    );
    let remote = fixture.commit_upstream("b.txt", "b\n", "remote commit", 1_704_067_260);
    fixture.commit_local("w.txt", "w\n", "local commit", 1_704_067_320);
    let ctx = discover(&fixture.worker).unwrap();
    let err = push(&ctx, None, false).expect_err("non-fast-forward must be rejected");
    assert!(
        matches!(err, GitError::PushRejected { .. }),
        "expected PushRejected, got {err:?}"
    );
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main").as_deref(),
        Some(remote.as_str()),
        "remote must not be force-updated by push config"
    );
}

#[test]
fn push_succeeds_when_a_tag_shares_the_branch_name() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let local = fixture.commit_local("w.txt", "w\n", "local commit", 1_704_067_260);
    git_ok(&fixture.worker, &["tag", "main"]);
    let ctx = discover(&fixture.worker).unwrap();
    push(&ctx, None, false).expect("explicit branch refspec ignores the tag");
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main").as_deref(),
        Some(local.as_str())
    );
}

#[test]
fn push_uses_upstream_branch_as_destination() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "feature"]);
    git_ok(
        &fixture.worker,
        &["branch", "--set-upstream-to=origin/main", "feature"],
    );
    let local = fixture.commit_local("f.txt", "f\n", "feature commit", 1_704_067_260);
    let ctx = discover(&fixture.worker).unwrap();
    let result = push(&ctx, None, false).unwrap();
    assert_eq!(result.remote, "origin");
    assert_eq!(result.branch, "feature");
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main").as_deref(),
        Some(local.as_str()),
        "feature tracking origin/main pushes to main"
    );
    assert!(
        rev_parse(&fixture.bare, "refs/heads/feature").is_none(),
        "must not create a feature branch on the remote"
    );
}

#[test]
fn pull_rebase_honors_pull_rebase_merges() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "side"]);
    commit_file(
        &fixture.worker,
        "s.txt",
        "s\n",
        "side commit",
        1_704_067_230,
    );
    git_ok(&fixture.worker, &["checkout", "-q", "main"]);
    commit_file(
        &fixture.worker,
        "m.txt",
        "m\n",
        "main commit",
        1_704_067_240,
    );
    git_ok(
        &fixture.worker,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    fixture.commit_upstream("u.txt", "u\n", "upstream commit", 1_704_067_260);
    git_ok(&fixture.worker, &["config", "pull.rebase", "merges"]);
    let ctx = discover(&fixture.worker).unwrap();
    let outcome = pull(&ctx, PullStrategy::Rebase).unwrap();
    assert_eq!(outcome, PullOutcome::Rebase);
    let history = git_ok(&fixture.worker, &["rev-list", "--parents", "HEAD"]);
    assert!(
        history
            .lines()
            .any(|line| line.split_whitespace().count() == 3),
        "pull.rebase=merges must preserve the local merge commit:\n{history}"
    );
}

#[test]
fn fetch_refuses_refspecs_that_write_local_branches() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "local"]);
    let local = fixture.commit_local("l.txt", "l\n", "unpushed", 1_704_067_260);
    git_ok(
        &fixture.worker,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
        ],
    );
    let ctx = discover(&fixture.worker).unwrap();
    let err = fetch(&ctx, Some("origin")).expect_err("mirror refspec must be refused");
    let message = err.to_string();
    assert!(
        message.contains("this remote writes local branches"),
        "{message}"
    );
    assert!(
        message.contains("+refs/heads/*:refs/heads/*"),
        "message must name the refspec: {message}"
    );
    assert_eq!(
        rev_parse(&fixture.worker, "refs/heads/local").as_deref(),
        Some(local.as_str()),
        "fetch must not prune the local branch"
    );
    let err = fetch_all(&ctx).expect_err("fetch all must refuse too");
    assert!(
        err.to_string()
            .contains("this remote writes local branches"),
        "{err}"
    );
}

#[test]
fn fetch_never_prunes_local_only_tags() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let head = rev_parse(&fixture.worker, "HEAD").unwrap();
    git_ok(&fixture.worker, &["tag", "local-only"]);
    git_ok(&fixture.worker, &["config", "fetch.pruneTags", "true"]);
    let ctx = discover(&fixture.worker).unwrap();
    fetch(&ctx, Some("origin")).unwrap();
    assert_eq!(
        rev_parse(&fixture.worker, "refs/tags/local-only").as_deref(),
        Some(head.as_str()),
        "fetch prune must not delete local-only tags"
    );
}

#[test]
fn pull_refuses_mirror_refspec_that_writes_local_branches() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "keep"]);
    let local = fixture.commit_local("l.txt", "l\n", "unpushed", 1_704_067_260);
    git_ok(&fixture.worker, &["checkout", "-q", "main"]);
    git_ok(
        &fixture.worker,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
        ],
    );
    git_ok(&fixture.worker, &["config", "fetch.prune", "true"]);
    let ctx = discover(&fixture.worker).unwrap();
    let err = pull(&ctx, PullStrategy::FastForward).expect_err("pull must refuse mirror refspec");
    let message = err.to_string();
    assert!(
        message.contains("this remote writes local branches"),
        "{message}"
    );
    assert!(
        message.contains("+refs/heads/*:refs/heads/*"),
        "message must name the refspec: {message}"
    );
    assert_eq!(
        rev_parse(&fixture.worker, "refs/heads/keep").as_deref(),
        Some(local.as_str()),
        "pull must not prune the local-only branch"
    );
}

#[test]
fn pull_only_fetches_upstream_remote_when_fetch_all_and_prune_are_set() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let target = fixture.commit_upstream("u.txt", "u\n", "upstream commit", 1_704_067_260);
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "keep"]);
    let keep = fixture.commit_local("l.txt", "l\n", "local commit", 1_704_067_320);
    git_ok(&fixture.worker, &["checkout", "-q", "main"]);

    let mirror = fixture.tmp.path().join("mirror.git");
    bare_remote(&mirror);
    git_ok(
        &fixture.worker,
        &["remote", "add", "mir", mirror.to_str().unwrap()],
    );
    git_ok(
        &fixture.worker,
        &["config", "remote.mir.fetch", "+refs/heads/*:refs/heads/*"],
    );
    git_ok(&fixture.worker, &["config", "fetch.prune", "true"]);
    git_ok(&fixture.worker, &["config", "fetch.all", "true"]);

    let ctx = discover(&fixture.worker).unwrap();
    let outcome = pull(&ctx, PullStrategy::FastForward).expect("pull must succeed");
    assert_eq!(outcome, PullOutcome::FastForward);
    assert_eq!(
        rev_parse(&fixture.worker, "refs/heads/keep").as_deref(),
        Some(keep.as_str()),
        "pull must not fetch a mirror remote that prunes local branches"
    );
    assert_eq!(
        rev_parse(&fixture.worker, "HEAD").as_deref(),
        Some(target.as_str())
    );
}

#[test]
fn pull_refuses_when_prune_tags_would_delete_local_tags() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let head = rev_parse(&fixture.worker, "HEAD").unwrap();
    git_ok(&fixture.worker, &["tag", "local-only"]);
    fixture.commit_upstream("u.txt", "u\n", "upstream commit", 1_704_067_260);
    let ctx = discover(&fixture.worker).unwrap();

    for (key, value) in [
        ("fetch.pruneTags", "true"),
        ("remote.origin.pruneTags", "true"),
    ] {
        if key == "remote.origin.pruneTags" {
            git_ok(&fixture.worker, &["config", "--unset", "fetch.pruneTags"]);
        }
        git_ok(&fixture.worker, &["config", key, value]);
        let err = pull(&ctx, PullStrategy::FastForward).expect_err("pruneTags must be refused");
        let message = err.to_string();
        assert!(message.contains("pruneTags"), "{message}");
        assert!(
            message.contains("local-only tags"),
            "must explain the risk: {message}"
        );
        assert_eq!(
            rev_parse(&fixture.worker, "refs/tags/local-only").as_deref(),
            Some(head.as_str()),
            "local-only tag must survive the refused pull"
        );
        assert_eq!(
            rev_parse(&fixture.worker, "HEAD").as_deref(),
            Some(head.as_str()),
            "refused pull must not move HEAD"
        );
    }
}

fn add_local_merge_commit(fixture: &SyncFixture) {
    git_ok(&fixture.worker, &["checkout", "-q", "-b", "side"]);
    commit_file(
        &fixture.worker,
        "s.txt",
        "s\n",
        "side commit",
        1_704_067_230,
    );
    git_ok(&fixture.worker, &["checkout", "-q", "main"]);
    commit_file(
        &fixture.worker,
        "m.txt",
        "m\n",
        "main commit",
        1_704_067_240,
    );
    git_ok(
        &fixture.worker,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
}

#[test]
fn pull_rebase_honors_branch_rebase_config_and_m_shorthand() {
    for (branch_rebase, pull_rebase) in [
        (Some("merges"), Some("false")),
        (None, Some("m")),
        (Some("M"), Some("false")),
    ] {
        let Some(fixture) = SyncFixture::new() else {
            return;
        };
        add_local_merge_commit(&fixture);
        fixture.commit_upstream("u.txt", "u\n", "upstream commit", 1_704_067_260);
        if let Some(value) = branch_rebase {
            git_ok(&fixture.worker, &["config", "branch.main.rebase", value]);
        }
        if let Some(value) = pull_rebase {
            git_ok(&fixture.worker, &["config", "pull.rebase", value]);
        }
        let ctx = discover(&fixture.worker).unwrap();
        let outcome = pull(&ctx, PullStrategy::Rebase).unwrap();
        assert_eq!(outcome, PullOutcome::Rebase);
        let history = git_ok(&fixture.worker, &["rev-list", "--parents", "HEAD"]);
        assert!(
            history
                .lines()
                .any(|line| line.split_whitespace().count() == 3),
            "branch.rebase={branch_rebase:?} pull.rebase={pull_rebase:?} must preserve the local merge commit:\n{history}"
        );
    }
}

#[test]
fn fetch_and_pull_refuse_legacy_remotes_file() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let local = fixture.commit_local("l.txt", "l\n", "local commit", 1_704_067_260);
    let legacy = fixture.worker.join(".git").join("remotes");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(
        legacy.join("leg"),
        format!(
            "URL: {}\nPull: +refs/heads/*:refs/heads/*\n",
            fixture.bare.display()
        ),
    )
    .unwrap();
    git_ok(&fixture.worker, &["config", "branch.main.remote", "leg"]);
    git_ok(
        &fixture.worker,
        &["config", "branch.main.merge", "refs/heads/main"],
    );
    let ctx = discover(&fixture.worker).unwrap();

    let err = fetch(&ctx, Some("leg")).expect_err("legacy remotes file must be refused");
    let message = err.to_string();
    assert!(message.contains("legacy remote definition"), "{message}");
    assert!(message.contains("use a terminal"), "{message}");

    let err = pull(&ctx, PullStrategy::FastForward).expect_err("legacy pull must be refused");
    let message = err.to_string();
    assert!(message.contains("legacy remote definition"), "{message}");
    assert_eq!(
        rev_parse(&fixture.worker, "refs/heads/main").as_deref(),
        Some(local.as_str()),
        "refused legacy pull must not overwrite the local commit"
    );
}

#[test]
fn fetch_and_pull_refuse_legacy_branches_file() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let local = fixture.commit_local("l.txt", "l\n", "local commit", 1_704_067_260);
    let legacy = fixture.worker.join(".git").join("branches");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("leg"), format!("{}\n", fixture.bare.display())).unwrap();
    git_ok(&fixture.worker, &["config", "branch.main.remote", "leg"]);
    git_ok(
        &fixture.worker,
        &["config", "branch.main.merge", "refs/heads/main"],
    );
    let ctx = discover(&fixture.worker).unwrap();

    let err = fetch(&ctx, Some("leg")).expect_err("legacy branches file must be refused");
    let message = err.to_string();
    assert!(message.contains("legacy remote definition"), "{message}");
    assert!(message.contains("use a terminal"), "{message}");

    let err = pull(&ctx, PullStrategy::FastForward).expect_err("legacy pull must be refused");
    let message = err.to_string();
    assert!(message.contains("legacy remote definition"), "{message}");
    assert_eq!(
        rev_parse(&fixture.worker, "refs/heads/main").as_deref(),
        Some(local.as_str()),
        "refused legacy pull must not move HEAD"
    );
}

#[test]
fn push_new_branch_destination_sets_upstream() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let main_before = rev_parse(&fixture.bare, "refs/heads/main");
    git_ok(
        &fixture.worker,
        &["checkout", "-q", "-b", "feat", "origin/main"],
    );
    let local = fixture.commit_local("f.txt", "f\n", "feature commit", 1_704_067_260);
    let ctx = discover(&fixture.worker).unwrap();
    let result =
        push_with_destination(&ctx, None, Some("feat"), true, &SyncOptions::default()).unwrap();
    assert_eq!(result.remote, "origin");
    assert_eq!(result.branch, "feat");
    assert_eq!(result.destination, "feat");
    assert!(result.set_upstream);
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/feat").as_deref(),
        Some(local.as_str())
    );
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main"),
        main_before,
        "new branch push must leave the upstream branch untouched"
    );
    assert_eq!(
        git_ok(
            &fixture.worker,
            &["config", "--local", "--get", "branch.feat.remote"]
        )
        .trim(),
        "origin"
    );
    assert_eq!(
        git_ok(
            &fixture.worker,
            &["config", "--local", "--get", "branch.feat.merge"]
        )
        .trim(),
        "refs/heads/feat"
    );
}

#[test]
fn push_refuses_remote_configured_as_mirror() {
    let Some(fixture) = SyncFixture::new() else {
        return;
    };
    let remote_before = rev_parse(&fixture.bare, "refs/heads/main");
    fixture.commit_local("w.txt", "w\n", "local commit", 1_704_067_260);
    git_ok(&fixture.worker, &["config", "remote.origin.mirror", "true"]);
    let ctx = discover(&fixture.worker).unwrap();
    let err = push(&ctx, None, false).expect_err("mirror remote must be refused");
    let message = err.to_string();
    assert!(message.contains("refusing to push"), "{message}");
    assert!(message.contains("mirror"), "{message}");
    assert!(
        !message.contains("--mirror can't be combined"),
        "must not surface git's raw mirror/refspec error: {message}"
    );
    assert_eq!(
        rev_parse(&fixture.bare, "refs/heads/main"),
        remote_before,
        "refused push writes nothing"
    );
}

#[test]
fn push_remote_resolves_push_remote_then_push_default_then_branch_remote_then_origin() {
    let tmp = tempfile::tempdir().unwrap();
    if !git_available() {
        return;
    }
    let origin_bare = tmp.path().join("origin.git");
    let other_bare = tmp.path().join("other.git");
    let upstream_bare = tmp.path().join("upstream.git");
    bare_remote(&origin_bare);
    bare_remote(&other_bare);
    bare_remote(&upstream_bare);
    let repo = tmp.path().join("repo");
    init_empty_repo(&repo);
    commit_file(&repo, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(
        &repo,
        &["remote", "add", "origin", origin_bare.to_str().unwrap()],
    );
    git_ok(
        &repo,
        &["remote", "add", "other", other_bare.to_str().unwrap()],
    );
    git_ok(
        &repo,
        &["remote", "add", "upstream", upstream_bare.to_str().unwrap()],
    );
    git_ok(&repo, &["config", "branch.main.remote", "origin"]);
    git_ok(&repo, &["config", "branch.main.merge", "refs/heads/main"]);
    git_ok(&repo, &["config", "remote.pushDefault", "other"]);
    git_ok(&repo, &["config", "branch.main.pushRemote", "upstream"]);

    let ctx = discover(&repo).unwrap();
    assert_eq!(
        default_push_remote(&ctx, "main").unwrap().as_deref(),
        Some("upstream"),
        "branch.<name>.pushRemote wins"
    );
    push(&ctx, None, false).unwrap();
    assert!(rev_parse(&upstream_bare, "refs/heads/main").is_some());
    assert!(rev_parse(&other_bare, "refs/heads/main").is_none());
    assert!(rev_parse(&origin_bare, "refs/heads/main").is_none());

    git_ok(&repo, &["config", "--unset", "branch.main.pushRemote"]);
    let ctx = discover(&repo).unwrap();
    assert_eq!(
        default_push_remote(&ctx, "main").unwrap().as_deref(),
        Some("other"),
        "remote.pushDefault beats branch.<name>.remote"
    );
    push(&ctx, None, false).unwrap();
    assert!(rev_parse(&other_bare, "refs/heads/main").is_some());

    git_ok(&repo, &["config", "--unset", "remote.pushDefault"]);
    git_ok(&repo, &["config", "branch.main.remote", "other"]);
    let ctx = discover(&repo).unwrap();
    assert_eq!(
        default_push_remote(&ctx, "main").unwrap().as_deref(),
        Some("other"),
        "branch.<name>.remote is used when no push-specific remote is set"
    );

    git_ok(&repo, &["config", "--unset", "branch.main.remote"]);
    git_ok(&repo, &["config", "--unset", "branch.main.merge"]);
    let ctx = discover(&repo).unwrap();
    assert_eq!(
        default_push_remote(&ctx, "main").unwrap().as_deref(),
        Some("origin"),
        "origin is the final push default"
    );
    push(&ctx, None, true).unwrap();
    assert!(rev_parse(&origin_bare, "refs/heads/main").is_some());
}
