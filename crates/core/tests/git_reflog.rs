mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::reflog::{ReflogAction, reflog_page};
use rex_explorer_core::git::repo::{Oid, discover};

fn repo_with_commits(count: usize) -> (tempfile::TempDir, std::path::PathBuf, Vec<Oid>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let mut oids = Vec::new();
    for i in 0..count {
        let file = format!("f{i}.txt");
        let content = format!("{i}\n");
        let message = format!("commit {i}");
        oids.push(
            Oid::new(&commit_file(
                &root,
                &file,
                &content,
                &message,
                1_704_067_200 + i as i64 * 60,
            ))
            .unwrap(),
        );
    }
    (tmp, root, oids)
}

#[test]
fn head_reflog_covers_commit_amend_reset_checkout_rebase() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let a = commit_file(&root, "a.txt", "A\n", "A", 1_704_067_200);
    let _b = commit_file(&root, "b.txt", "B\n", "B", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    let _c = commit_file(&root, "c.txt", "C\n", "C", 1_704_067_320);
    git_ok(&root, &["checkout", "-q", "main"]);
    git_ok(&root, &["reset", "-q", "--hard", &a]);
    git_ok(
        &root,
        &[
            "commit",
            "-q",
            "--amend",
            "--allow-empty",
            "-m",
            "A amended",
        ],
    );
    git_ok(&root, &["checkout", "-q", "feat"]);
    git_ok(&root, &["rebase", "-q", "main"]);

    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "HEAD", 0, 100).unwrap();
    assert!(page.reason.is_none());
    let actions: Vec<ReflogAction> = page.entries.iter().map(|e| e.action).collect();
    for expected in [
        ReflogAction::Commit,
        ReflogAction::Amend,
        ReflogAction::Reset,
        ReflogAction::Checkout,
        ReflogAction::Rebase,
    ] {
        assert!(
            actions.contains(&expected),
            "missing {expected:?} in {actions:?}"
        );
    }
    for (index, entry) in page.entries.iter().enumerate() {
        assert_eq!(entry.selector, format!("HEAD@{{{index}}}"));
        assert!(entry.exists, "entry {:?} should exist", entry);
        assert!(
            !entry.subject.is_empty(),
            "entry {:?} should have subject",
            entry
        );
        assert!(entry.committed_at > 0);
    }
    assert!(
        page.entries
            .iter()
            .any(|e| e.action == ReflogAction::Rebase && e.message.starts_with("rebase")),
        "entries: {:#?}",
        page.entries
    );
    assert_eq!(
        page.entries.last().unwrap().subject,
        "A",
        "oldest HEAD reflog entry is the initial commit"
    );
}

#[test]
fn branch_reflog_and_ref_validation() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = repo_with_commits(3);
    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "refs/heads/main", 0, 50).unwrap();
    assert!(page.reason.is_none());
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].selector, "main@{0}");
    assert_eq!(page.entries[0].sha, oids[2]);
    assert_eq!(page.entries[0].action, ReflogAction::Commit);
    assert_eq!(page.entries[0].message, "commit: commit 2");
    assert_eq!(page.entries[0].subject, "commit 2");
    assert_eq!(page.entries[0].committed_at, 1_704_067_200 + 120);
    assert_eq!(page.entries[2].selector, "main@{2}");
    assert_eq!(page.entries[2].action, ReflogAction::Commit);
    assert_eq!(page.entries[2].message, "commit (initial): commit 0");

    for bad in [
        "main",
        "refs/tags/main",
        "refs/stash",
        "refs/heads/",
        "refs/heads/bad..name",
        "refs/heads/-",
        "refs/heads/-x",
        "refs/heads/@{-1}",
    ] {
        assert!(
            reflog_page(&ctx, bad, 0, 10).is_err(),
            "expected {bad:?} to be rejected"
        );
    }
}

#[test]
fn paging_skip_limit_and_has_more() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, oids) = repo_with_commits(5);
    let ctx = discover(&root).unwrap();
    let first = reflog_page(&ctx, "HEAD", 0, 2).unwrap();
    assert_eq!(first.entries.len(), 2);
    assert!(first.has_more);
    assert_eq!(first.entries[0].selector, "HEAD@{0}");
    assert_eq!(first.entries[0].sha.as_str(), oids[4].as_str());
    assert_eq!(first.entries[1].selector, "HEAD@{1}");
    assert_eq!(first.entries[1].sha.as_str(), oids[3].as_str());

    let second = reflog_page(&ctx, "HEAD", 2, 2).unwrap();
    assert_eq!(second.entries.len(), 2);
    assert!(second.has_more);
    assert_eq!(second.entries[0].selector, "HEAD@{2}");
    assert_eq!(second.entries[0].sha.as_str(), oids[2].as_str());
    assert_eq!(second.entries[1].selector, "HEAD@{3}");

    let last = reflog_page(&ctx, "HEAD", 4, 2).unwrap();
    assert_eq!(last.entries.len(), 1);
    assert!(!last.has_more);
    assert_eq!(last.entries[0].selector, "HEAD@{4}");
    assert_eq!(last.entries[0].sha.as_str(), oids[0].as_str());

    let past_end = reflog_page(&ctx, "HEAD", 9, 2).unwrap();
    assert!(past_end.entries.is_empty());
    assert!(!past_end.has_more);
    assert!(past_end.reason.is_none());
}

#[test]
fn message_and_subject_preserve_tabs_newlines_and_unicode() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    std::fs::write(root.join("a.txt"), "A\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    git_ok(
        &root,
        &["commit", "-q", "-m", "feat: 日本語\twith tab\nsecond line"],
    );
    // Append a raw reflog entry whose message contains a tab and unicode;
    // git's own reflog subject sanitizes tabs, but the file format allows
    // them after the first tab separator.
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git/logs/HEAD"))
        .unwrap();
    use std::io::Write;
    writeln!(
        log,
        "{head} {head} T <t@e> 1704067300 +0000\tnote:\twith\ttabs 日本語"
    )
    .unwrap();

    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "HEAD", 0, 10).unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].message, "note:\twith\ttabs 日本語");
    assert_eq!(page.entries[0].action, ReflogAction::Other);
    assert_eq!(page.entries[0].reflog_at, 1_704_067_300);
    assert_eq!(page.entries[0].reflog_tz, "+0000");
    assert_eq!(
        page.entries[0].subject,
        "feat: 日本語\twith tab second line"
    );
    let initial = &page.entries[1];
    assert_eq!(initial.message, "commit (initial): feat: 日本語 with tab");
    assert_eq!(initial.subject, "feat: 日本語\twith tab second line");
}

#[test]
fn missing_object_is_marked_not_existing() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, _oids) = repo_with_commits(2);
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let bogus = "1111111111111111111111111111111111111111";
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git/logs/HEAD"))
        .unwrap();
    use std::io::Write;
    writeln!(
        log,
        "{head} {bogus} T <t@e> 1704067300 +0000\treset: moving to deadbeef"
    )
    .unwrap();

    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "HEAD", 0, 10).unwrap();
    assert_eq!(page.entries.len(), 3);
    let gone = &page.entries[0];
    assert_eq!(gone.selector, "HEAD@{0}");
    assert_eq!(gone.sha.as_str(), bogus);
    assert_eq!(gone.action, ReflogAction::Reset);
    assert_eq!(gone.message, "reset: moving to deadbeef");
    assert!(!gone.exists);
    assert!(!gone.present);
    assert_eq!(gone.subject, "");
    assert_eq!(gone.committed_at, 0);
    assert!(page.entries[1].exists);
    assert_eq!(page.entries[1].subject, "commit 1");
}

#[test]
fn empty_reflog_reports_a_reason() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    // New repository with no commits.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("empty");
    init_empty_repo(&root);
    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "HEAD", 0, 20).unwrap();
    assert!(page.entries.is_empty());
    assert!(!page.has_more);
    assert!(
        page.reason.is_some(),
        "expected a reason for missing reflog"
    );

    // Repository with commits but reflogs disabled / removed.
    let tmp2 = tempfile::tempdir().unwrap();
    let root2 = tmp2.path().join("nolog");
    init_empty_repo(&root2);
    commit_file(&root2, "a.txt", "A\n", "A", 1_704_067_200);
    git_ok(&root2, &["config", "core.logAllRefUpdates", "false"]);
    std::fs::remove_dir_all(root2.join(".git/logs")).unwrap();
    let ctx2 = discover(&root2).unwrap();
    let page2 = reflog_page(&ctx2, "HEAD", 0, 20).unwrap();
    assert!(page2.entries.is_empty());
    assert!(page2.reason.is_some());
}

#[test]
fn reftable_reflog_reads_entries_through_reflog_show() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path();
    let init = git_raw(
        parent,
        &["init", "-q", "-b", "main", "--ref-format=reftable", "repo"],
    );
    if !init.status.success() {
        return; // git < 2.45 cannot create reftable repositories
    }
    let root = parent.join("repo");
    git_ok(&root, &["config", "user.name", "Test"]);
    git_ok(&root, &["config", "user.email", "test@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
    let a = commit_file(&root, "a.txt", "A\n", "A", 1_704_067_200);
    let b = commit_file(&root, "b.txt", "B\n", "B", 1_704_067_260);
    let ctx = discover(&root).unwrap();

    let page = reflog_page(&ctx, "HEAD", 0, 100).unwrap();
    assert!(page.reason.is_none());
    assert_eq!(
        page.note.as_deref(),
        Some("pruned entries are not shown (reftable)")
    );
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].selector, "HEAD@{0}");
    assert_eq!(page.entries[0].sha.as_str(), b.as_str());
    assert_eq!(page.entries[0].message, "commit: B");
    assert_eq!(page.entries[0].subject, "B");
    assert_eq!(page.entries[0].committed_at, 1_704_067_260);
    assert!(page.entries[0].reflog_at > 0);
    assert!(!page.entries[0].reflog_tz.is_empty());
    assert!(page.newest.is_some());
    assert!(page.entries[0].exists);
    assert_eq!(page.entries[1].selector, "HEAD@{1}");
    assert_eq!(page.entries[1].sha.as_str(), a.as_str());
    assert_eq!(page.entries[1].message, "commit (initial): A");
    assert_eq!(page.entries[1].subject, "A");
    assert!(page.entries[1].exists);

    let first = reflog_page(&ctx, "HEAD", 0, 1).unwrap();
    assert_eq!(first.entries.len(), 1);
    assert!(first.has_more);
    let second = reflog_page(&ctx, "HEAD", 1, 1).unwrap();
    assert_eq!(second.entries.len(), 1);
    assert!(!second.has_more);
    assert_eq!(second.entries[0].selector, "HEAD@{1}");
    assert_eq!(second.entries[0].sha.as_str(), a.as_str());
    assert_eq!(
        second.newest, first.newest,
        "pages share the newest identity"
    );

    let branch = reflog_page(&ctx, "refs/heads/main", 0, 10).unwrap();
    assert_eq!(branch.entries.len(), 2);
    assert_eq!(branch.entries[0].selector, "main@{0}");
    assert_eq!(branch.entries[0].sha.as_str(), b.as_str());

    let missing = reflog_page(&ctx, "refs/heads/nope", 0, 10).unwrap();
    assert!(missing.entries.is_empty());
    assert!(!missing.has_more);
    assert!(
        missing
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("no such ref")),
        "missing reftable ref reason: {:?}",
        missing.reason
    );

    let empty = git_raw(
        parent,
        &["init", "-q", "-b", "main", "--ref-format=reftable", "empty"],
    );
    if empty.status.success() {
        let empty_ctx = discover(&parent.join("empty")).unwrap();
        let page = reflog_page(&empty_ctx, "HEAD", 0, 10).unwrap();
        assert!(page.entries.is_empty());
        assert!(
            page.reason
                .as_deref()
                .is_some_and(|reason| reason.contains("no such ref")),
            "unborn reftable HEAD reason: {:?}",
            page.reason
        );
        assert!(page.note.is_some());
    }
}

#[test]
fn repeated_identical_resets_are_preserved_across_pages() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let head = commit_file(&root, "a.txt", "A\n", "A", 1_704_067_200);
    let log_path = root.join(".git/logs/HEAD");
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .unwrap();
    use std::io::Write;
    for _ in 0..300 {
        writeln!(
            log,
            "{head} {head} T <t@e> 1704067300 +0000\treset: moving to HEAD"
        )
        .unwrap();
    }
    drop(log);

    let ctx = discover(&root).unwrap();
    let mut all = Vec::new();
    let mut skip = 0usize;
    let mut pages = 0usize;
    loop {
        let page = reflog_page(&ctx, "HEAD", skip, 100).unwrap();
        assert!(page.reason.is_none());
        let newest = page.newest.expect("newest reflog identity");
        assert_eq!(newest.sha.as_str(), head);
        let count = page.entries.len();
        if count == 0 {
            assert!(!page.has_more);
            break;
        }
        let has_more = page.has_more;
        all.extend(page.entries);
        skip += count;
        pages += 1;
        assert!(pages < 10, "paging did not terminate");
        if !has_more {
            break;
        }
    }

    assert_eq!(
        all.len(),
        301,
        "300 identical resets plus the initial commit"
    );
    for (index, entry) in all.iter().enumerate() {
        assert_eq!(entry.selector, format!("HEAD@{{{index}}}"));
        assert_eq!(entry.sha.as_str(), head);
        assert!(entry.exists);
        if index < 300 {
            assert_eq!(entry.message, "reset: moving to HEAD");
            assert_eq!(entry.reflog_at, 1_704_067_300);
            assert_eq!(entry.reflog_tz, "+0000");
        }
    }
    assert_eq!(all[300].message, "commit (initial): A");
}

#[test]
fn non_commit_present_object_is_not_existing() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let (_tmp, root, _oids) = repo_with_commits(2);
    let head = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let tree = git_ok(&root, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git/logs/HEAD"))
        .unwrap();
    use std::io::Write;
    writeln!(
        log,
        "{head} {tree} T <t@e> 1704067300 +0000	reset: moving to a tree"
    )
    .unwrap();

    let ctx = discover(&root).unwrap();
    let page = reflog_page(&ctx, "HEAD", 0, 10).unwrap();
    assert_eq!(page.entries.len(), 3);
    let entry = &page.entries[0];
    assert_eq!(entry.selector, "HEAD@{0}");
    assert_eq!(entry.sha.as_str(), tree.as_str());
    assert_eq!(entry.action, ReflogAction::Reset);
    assert_eq!(entry.message, "reset: moving to a tree");
    assert!(!entry.exists);
    assert!(entry.present);
    assert_eq!(entry.subject, "");
    assert_eq!(entry.committed_at, 0);
    assert!(page.entries[1].exists);
    assert!(page.entries[1].present);
}
