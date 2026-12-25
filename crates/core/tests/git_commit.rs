mod git_fixtures;

use std::collections::HashMap;

use git_fixtures::*;
use rex_explorer_core::git::commit::{LogQuery, log_page, show};
use rex_explorer_core::git::repo::{Oid, discover};
use rex_explorer_core::git::status::ChangeKind;

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[test]
fn log_page_orders_commits_and_reports_merge_parents() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            limit: 200,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .expect("log page");
    assert_eq!(page.commits.len(), 18, "demo topology commit count");
    assert!(!page.has_more);
    assert_eq!(page.head.as_ref().map(|o| o.as_str()), Some(demo.oid("L")));
    assert!(
        page.refs.iter().any(|r| r.name == "v0.3.0"),
        "refs missing tag: {:?}",
        page.refs
    );

    let by_id: HashMap<&str, &rex_explorer_core::git::commit::GitCommit> =
        page.commits.iter().map(|c| (c.id.as_str(), c)).collect();
    let index: HashMap<&str, usize> = page
        .commits
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();

    // Every parent comes after its child in --date-order.
    for commit in &page.commits {
        let child_index = index[commit.id.as_str()];
        for parent in &commit.parents {
            let parent_index = index
                .get(parent.as_str())
                .unwrap_or_else(|| panic!("parent {parent} missing from page"));
            assert!(
                *parent_index > child_index,
                "parent {parent} appears before child {}",
                commit.id
            );
        }
    }

    let parents_of = |name: &str| -> Vec<String> {
        by_id[demo.oid(name)]
            .parents
            .iter()
            .map(|p| p.as_str().to_string())
            .collect()
    };
    assert_eq!(
        parents_of("M1"),
        vec![demo.oid("E").to_string(), demo.oid("G").to_string()]
    );
    assert_eq!(
        parents_of("M2"),
        vec![demo.oid("H").to_string(), demo.oid("N").to_string()]
    );
    assert_eq!(
        parents_of("BM"),
        vec![demo.oid("I").to_string(), demo.oid("M2").to_string()]
    );
    assert_eq!(
        parents_of("M3"),
        vec![demo.oid("M2").to_string(), demo.oid("K").to_string()]
    );
    assert!(by_id[demo.oid("A")].parents.is_empty());
}

#[test]
fn log_page_pagination_stitches_without_gaps() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let full = log_page(
        &ctx,
        LogQuery {
            all: true,
            limit: 200,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .unwrap();
    let all_ids: Vec<String> = full
        .commits
        .iter()
        .map(|c| c.id.as_str().to_string())
        .collect();

    let mut stitched = Vec::new();
    let mut skip = 0;
    let mut pages = 0;
    loop {
        let page = log_page(
            &ctx,
            LogQuery {
                all: true,
                limit: 7,
                skip,
                ..LogQuery::default()
            },
        )
        .unwrap();
        pages += 1;
        let got: Vec<String> = page
            .commits
            .iter()
            .map(|c| c.id.as_str().to_string())
            .collect();
        stitched.extend(got);
        skip += page.commits.len();
        if !page.has_more {
            break;
        }
        assert!(pages < 10, "pagination did not terminate");
    }
    assert_eq!(pages, 3, "18 commits at 7 per page = 3 pages");
    assert_eq!(stitched, all_ids);

    let truncated = log_page(
        &ctx,
        LogQuery {
            all: true,
            limit: 17,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(truncated.commits.len(), 17);
    assert!(truncated.has_more);
}

#[test]
fn log_page_all_false_only_follows_head() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let head_only = log_page(&ctx, LogQuery::default()).unwrap();
    assert_eq!(head_only.commits.len(), 17);
    assert!(
        !head_only
            .commits
            .iter()
            .any(|c| c.id.as_str() == demo.oid("S")),
        "unmerged feature/stash commit must not appear without --all"
    );
    let all = log_page(
        &ctx,
        LogQuery {
            all: true,
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert!(all.commits.iter().any(|c| c.id.as_str() == demo.oid("S")));
}

#[test]
fn show_returns_body_files_and_merge_diff_against_first_parent() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();

    // Regular commit: one added file with stats.
    let k = Oid::new(demo.oid("K")).unwrap();
    let detail = show(&ctx, &k).expect("show K");
    assert_eq!(detail.commit.id, k);
    assert_eq!(detail.commit.subject, "commit K");
    assert_eq!(detail.commit.body, None);
    assert_eq!(detail.commit.author_name, "Test Author");
    assert_eq!(
        detail.commit.author_email.as_deref(),
        Some("test@example.com")
    );
    assert_eq!(
        detail.commit.parents,
        vec![Oid::new(demo.oid("BM")).unwrap()]
    );
    assert_eq!(detail.files.len(), 1, "{:?}", detail.files);
    let file = &detail.files[0];
    assert_eq!(file.path.as_path(), std::path::Path::new("k.txt"));
    assert_eq!(file.kind, ChangeKind::Added);
    assert_eq!((file.additions, file.deletions), (Some(1), Some(0)));
    assert!(!file.binary);

    // Merge commit: files are the diff against the first parent.
    let m1 = Oid::new(demo.oid("M1")).unwrap();
    let merge_detail = show(&ctx, &m1).expect("show M1");
    assert_eq!(merge_detail.commit.parents.len(), 2);
    let mut paths: Vec<String> = merge_detail
        .files
        .iter()
        .map(|f| f.path.display_lossy())
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["c.txt", "d.txt", "g.txt"]);

    // Root commit: all files added.
    let a = Oid::new(demo.oid("A")).unwrap();
    let root_detail = show(&ctx, &a).expect("show A");
    assert_eq!(root_detail.commit.parents.len(), 0);
    assert_eq!(root_detail.files.len(), 1);
    assert_eq!(
        root_detail.files[0].path.as_path(),
        std::path::Path::new("a.txt")
    );
}

#[test]
fn show_reads_multiline_body_and_rename() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "old.txt", "one\ntwo\n", "first", 1_704_067_200);
    git_ok(root, &["mv", "--", "old.txt", "new.txt"]);
    let date = "1704067260 +0000";
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .args(["commit", "-q", "-m", "subject line\n\nbody one\nbody two"])
        .output()
        .expect("git commit");
    assert!(out.status.success(), "{out:?}");
    let oid = Oid::new(git_ok(root, &["rev-parse", "HEAD"]).trim()).unwrap();
    let ctx = discover(root).unwrap();
    let detail = show(&ctx, &oid).expect("show rename commit");
    assert_eq!(detail.commit.subject, "subject line");
    assert_eq!(detail.commit.body.as_deref(), Some("body one\nbody two"));
    assert_eq!(detail.files.len(), 1);
    let file = &detail.files[0];
    assert_eq!(file.kind, ChangeKind::Renamed);
    assert_eq!(file.path.as_path(), std::path::Path::new("new.txt"));
    assert_eq!(
        file.old_path.as_ref().map(|p| p.as_path()),
        Some(std::path::Path::new("old.txt"))
    );
}

#[test]
fn log_page_on_unborn_branch_is_empty() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    let ctx = discover(tmp.path()).unwrap();
    let page = log_page(&ctx, LogQuery::default()).expect("empty page");
    assert!(page.commits.is_empty());
    assert!(page.head.is_none());
    assert!(!page.has_more);
}

#[test]
fn log_and_show_keep_control_separator_bytes_in_metadata() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git_ok(root, &["add", "a.txt"]);
    let date = "1704067200 +0000";
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=placeholder",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .env("GIT_AUTHOR_NAME", "Bad\x1fName")
        .env("GIT_COMMITTER_NAME", "Bad\x1fName")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .args(["commit", "-q", "-m", "subj\x1eect"])
        .output()
        .expect("git commit");
    assert!(out.status.success(), "{out:?}");
    let ctx = discover(root).unwrap();
    let page = log_page(&ctx, LogQuery::default()).expect("log page");
    assert_eq!(page.commits.len(), 1);
    assert_eq!(page.commits[0].subject, "subj\x1eect");
    assert_eq!(page.commits[0].author_name, "Bad\x1fName");
    let detail = show(&ctx, &page.commits[0].id).expect("show");
    assert_eq!(detail.commit.subject, "subj\x1eect");
    assert_eq!(detail.commit.author_name, "Bad\x1fName");
}

#[test]
fn log_and_show_ignore_log_show_signature_config() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "a.txt", "a\n", "subject", 1_704_067_200);
    git_ok(root, &["config", "log.showSignature", "true"]);
    let ctx = discover(root).unwrap();
    let page = log_page(&ctx, LogQuery::default()).expect("log page");
    assert_eq!(page.commits.len(), 1);
    assert_eq!(page.commits[0].subject, "subject");
    let detail = show(&ctx, &page.commits[0].id).expect("show");
    assert_eq!(detail.commit.subject, "subject");
    assert_eq!(detail.files.len(), 1);
}

#[test]
fn show_lists_root_commit_files_when_log_show_root_is_false() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let oid = commit_file(root, "a.txt", "a\n", "root", 1_704_067_200);
    git_ok(root, &["config", "log.showRoot", "false"]);
    let ctx = discover(root).unwrap();
    let detail = show(&ctx, &Oid::new(&oid).unwrap()).expect("show root");
    assert_eq!(detail.commit.parents.len(), 0);
    assert_eq!(detail.files.len(), 1, "{:?}", detail.files);
    assert_eq!(detail.files[0].kind, ChangeKind::Added);
    assert_eq!(
        detail.files[0].path.as_path(),
        std::path::Path::new("a.txt")
    );
    assert_eq!(
        (detail.files[0].additions, detail.files[0].deletions),
        (Some(1), Some(0))
    );
}

#[test]
fn show_peels_tag_objects_and_rejects_tree_and_blob_ids() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    commit_file(root, "a.txt", "hi\n", "root", 1_704_067_200);
    git_ok(root, &["tag", "-a", "v1", "-m", "tag"]);
    let commit_id = Oid::new(git_ok(root, &["rev-parse", "HEAD"]).trim()).unwrap();
    let tag_id = Oid::new(git_ok(root, &["rev-parse", "v1"]).trim()).unwrap();
    let tree_id = Oid::new(git_ok(root, &["rev-parse", "HEAD^{tree}"]).trim()).unwrap();
    let blob_id = Oid::new(git_ok(root, &["rev-parse", "HEAD:a.txt"]).trim()).unwrap();
    let ctx = discover(root).unwrap();

    let detail = show(&ctx, &tag_id).expect("annotated tag peels to its commit");
    assert_eq!(detail.commit.id, commit_id);

    for (label, id) in [("tree", &tree_id), ("blob", &blob_id)] {
        let err = show(&ctx, id).expect_err("non-commit object must fail");
        match err {
            rex_explorer_core::git::GitError::Failed { stderr, .. } => assert!(
                stderr.to_ascii_lowercase().contains("commit"),
                "{label} error should mention commit: {stderr}"
            ),
            other => panic!("expected Failed for {label}, got {other:?}"),
        }
    }
}
