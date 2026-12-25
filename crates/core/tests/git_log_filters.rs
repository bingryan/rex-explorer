mod git_fixtures;

use std::process::Command;

use git_fixtures::*;
use rex_explorer_core::git::commit::{LogQuery, log_page, validate_filter_date};
use rex_explorer_core::git::repo::{Oid, RepoPath, discover};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn commit_file_as(
    dir: &std::path::Path,
    file: &str,
    content: &str,
    message: &str,
    timestamp: i64,
    author: Option<(&str, &str)>,
) -> String {
    let path = dir.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, content).unwrap();
    git_ok(dir, &["add", "--", file]);
    let date = format!("{timestamp} +0000");
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "commit",
            "-q",
            "-m",
            message,
        ])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date);
    if let Some((name, email)) = author {
        command
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email);
    }
    let out = command.output().expect("git commit must spawn");
    assert!(
        out.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    git_ok(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

fn ids(page: &rex_explorer_core::git::commit::CommitPage) -> Vec<String> {
    page.commits
        .iter()
        .map(|commit| commit.id.as_str().to_string())
        .collect()
}

#[test]
fn author_filter_is_literal_and_case_insensitive() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let a = commit_file_as(
        root,
        "a.txt",
        "a\n",
        "dot author",
        1_704_067_200,
        Some(("a.b", "a.b@example.com")),
    );
    let b = commit_file_as(
        root,
        "b.txt",
        "b\n",
        "wildcard author",
        1_704_067_260,
        Some(("axb", "axb@example.com")),
    );
    let c = commit_file_as(
        root,
        "c.txt",
        "c\n",
        "bracket author",
        1_704_067_320,
        Some(("[x]", "[x]@example.com")),
    );
    let d = commit_file_as(
        root,
        "d.txt",
        "d\n",
        "plain author",
        1_704_067_380,
        Some(("x", "x@example.com")),
    );
    let ctx = discover(root).unwrap();

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("a.b".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![a.clone()], "a.b must not match axb");

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("A.B".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![a], "author matching is case-insensitive");

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("[x]".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![c], "[x] must be a literal string");
    let _ = (b, d);
}

#[test]
fn pickaxe_filter_is_literal() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let literal = commit_file_as(
        root,
        "f.txt",
        "foo.bar\n",
        "add literal",
        1_704_067_200,
        None,
    );
    let _wild = commit_file_as(
        root,
        "f.txt",
        "foo.bar\nfooXbar\n",
        "add wildcard-like",
        1_704_067_260,
        None,
    );
    let ctx = discover(root).unwrap();
    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            pickaxe: Some("foo.bar".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(
        ids(&page),
        vec![literal],
        "-S must treat the pattern literally, not as a regex"
    );
}

#[test]
fn path_filter_is_literal_and_repo_relative() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let spaced = commit_file_as(
        root,
        "with space.txt",
        "spaced\n",
        "space path",
        1_704_067_200,
        None,
    );
    let dash = commit_file_as(
        root,
        "-dash.txt",
        "dash\n",
        "dash path",
        1_704_067_260,
        None,
    );
    let bracket = commit_file_as(
        root,
        "f[1].txt",
        "bracket\n",
        "bracket path",
        1_704_067_320,
        None,
    );
    let _plain = commit_file_as(root, "f1.txt", "plain\n", "plain path", 1_704_067_380, None);
    let ctx = discover(root).unwrap();

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            paths: vec![RepoPath::new("with space.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![spaced]);
    assert!(page.simplified, "path filter marks the page simplified");

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            paths: vec![RepoPath::new("-dash.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![dash]);

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            paths: vec![RepoPath::new("f[1].txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![bracket], "glob chars are literal");

    let page = log_page(&ctx, LogQuery::default()).unwrap();
    assert!(!page.simplified);
}

#[test]
fn date_filters_validate_and_limit() {
    if !require_git() {
        return;
    }
    for valid in [
        "2024-01-02",
        "1 day ago",
        "2 days ago",
        "1 week ago",
        "3 weeks ago",
        "1 month ago",
        "6 months ago",
        "9999 days ago",
    ] {
        assert!(validate_filter_date(valid).is_ok(), "{valid} must be valid");
    }
    for invalid in [
        "",
        "yesterday",
        "2024-1-2",
        "2024-13-01",
        "2024-02-30",
        "2 years ago",
        "1 days",
        "a days ago",
        "2 days ago extra",
        "10000 days ago",
        "12345 weeks ago",
    ] {
        assert!(
            validate_filter_date(invalid).is_err(),
            "{invalid:?} must be rejected"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let jan1 = commit_file_as(
        root,
        "a.txt",
        "one\n",
        "jan1",
        1_704_110_400, // 2024-01-01 12:00 UTC
        None,
    );
    let jan2 = commit_file_as(
        root,
        "b.txt",
        "two\n",
        "jan2",
        1_704_196_800, // 2024-01-02 12:00 UTC
        None,
    );
    let jan3 = commit_file_as(
        root,
        "c.txt",
        "three\n",
        "jan3",
        1_704_283_200, // 2024-01-03 12:00 UTC
        None,
    );
    let ctx = discover(root).unwrap();

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            since: Some("2024-01-02".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    let got = ids(&page);
    assert!(got.contains(&jan2) && got.contains(&jan3), "{got:?}");
    assert!(!got.contains(&jan1), "since excludes jan1: {got:?}");

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            until: Some("2024-01-02".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    let got = ids(&page);
    assert!(got.contains(&jan1), "until includes jan1: {got:?}");
    assert!(got.contains(&jan2), "until includes the whole day: {got:?}");
    assert!(!got.contains(&jan3), "until excludes jan3: {got:?}");

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            since: Some("2024-01-01".into()),
            until: Some("2024-01-03".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    let got = ids(&page);
    assert!(
        got.contains(&jan1) && got.contains(&jan2) && got.contains(&jan3),
        "until includes the whole end date: {got:?}"
    );

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            since: Some("2024-01-01".into()),
            until: Some("2024-01-02".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    let got = ids(&page);
    assert!(got.contains(&jan1) && got.contains(&jan2), "{got:?}");
    assert!(!got.contains(&jan3), "{got:?}");

    let relative = log_page(
        &ctx,
        LogQuery {
            all: true,
            since: Some("1 day ago".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert!(relative.commits.is_empty());

    for field in ["since", "until"] {
        let mut query = LogQuery {
            all: true,
            ..LogQuery::default()
        };
        if field == "since" {
            query.since = Some("yesterday".into());
        } else {
            query.until = Some("2024/01/02".into());
        }
        let err = log_page(&ctx, query).expect_err("invalid date must be rejected");
        assert!(
            matches!(
                err,
                rex_explorer_core::git::GitError::Parse {
                    what: "log filter date",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
    }

    for (field, value) in [("author", "Ada\nBob"), ("pickaxe", "line\r\nbreak")] {
        let mut query = LogQuery {
            all: true,
            ..LogQuery::default()
        };
        if field == "author" {
            query.author = Some(value.into());
        } else {
            query.pickaxe = Some(value.into());
        }
        let err = log_page(&ctx, query).expect_err("control characters must be rejected");
        assert!(
            matches!(
                err,
                rex_explorer_core::git::GitError::Parse {
                    what: "log filter",
                    ..
                }
            ),
            "unexpected error for {field}: {err:?}"
        );
    }
}

#[test]
fn combined_filters_and_paging_stitch_without_gaps() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let mut ada = Vec::new();
    let mut t = 1_704_067_200i64;
    let mut content = String::new();
    for index in 0..6 {
        content.push_str(&format!("value {index}\n"));
        let oid = commit_file_as(
            root,
            "shared.txt",
            &content,
            &format!("ada {index}"),
            t,
            Some(("Ada", "ada@example.com")),
        );
        ada.push(oid);
        t += 60;
    }
    let bob = commit_file_as(
        root,
        "shared.txt",
        "bob change\n",
        "bob change",
        t,
        Some(("Bob", "bob@example.com")),
    );
    let bob_other = commit_file_as(
        root,
        "other.txt",
        "bob other\n",
        "bob other",
        t + 60,
        Some(("Bob", "bob@example.com")),
    );
    let ctx = discover(root).unwrap();

    // Newest-first order: bob_other, bob, then Ada's six commits.
    let combined = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Ada".into()),
            paths: vec![RepoPath::new("shared.txt").unwrap()],
            pickaxe: Some("value".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    let expected_newest_first: Vec<String> = ada.iter().rev().cloned().collect();
    assert_eq!(ids(&combined), expected_newest_first);
    assert!(combined.simplified);

    let author_and_path = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Bob".into()),
            paths: vec![RepoPath::new("shared.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&author_and_path), vec![bob.clone()]);
    let _ = bob_other;

    let author_and_pickaxe = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Bob".into()),
            pickaxe: Some("bob other".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&author_and_pickaxe), vec![bob_other]);

    // Paging with filters stitches exactly like one full run.
    let full = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Ada".into()),
            paths: vec![RepoPath::new("shared.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&full), expected_newest_first);

    let mut stitched = Vec::new();
    let mut skip = 0;
    let mut pages = 0;
    loop {
        let page = log_page(
            &ctx,
            LogQuery {
                all: true,
                limit: 2,
                skip,
                author: Some("Ada".into()),
                paths: vec![RepoPath::new("shared.txt").unwrap()],
                ..LogQuery::default()
            },
        )
        .unwrap();
        pages += 1;
        stitched.extend(ids(&page));
        skip += page.commits.len();
        if !page.has_more {
            break;
        }
        assert!(pages < 10, "filtered pagination must terminate");
    }
    assert_eq!(pages, 3);
    assert_eq!(stitched, expected_newest_first);
}

#[test]
fn filtered_history_rewrites_or_drops_parents_so_lanes_stay_narrow() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let mut f1 = Vec::new();
    let mut t = 1_704_067_200i64;
    for index in 0..6 {
        let file = if index % 2 == 0 { "f1.txt" } else { "f2.txt" };
        let author = if index % 2 == 0 { "Ada" } else { "Bob" };
        let oid = commit_file_as(
            root,
            file,
            &format!("content {index}\n"),
            &format!("commit {index}"),
            t,
            Some((author, &format!("{author}@example.com"))),
        );
        if index % 2 == 0 {
            f1.push(oid);
        }
        t += 60;
    }
    let ctx = discover(root).unwrap();

    let path_page = log_page(
        &ctx,
        LogQuery {
            all: true,
            paths: vec![RepoPath::new("f1.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(
        ids(&path_page),
        f1.iter().rev().cloned().collect::<Vec<_>>()
    );
    assert_eq!(
        path_page.commits[0].parents,
        vec![Oid::new(&f1[1]).unwrap()],
        "path filter must report rewritten parents"
    );
    assert_eq!(
        path_page.commits[1].parents,
        vec![Oid::new(&f1[0]).unwrap()]
    );
    assert!(path_page.commits[2].parents.is_empty());
    let mut path_builder = rex_explorer_core::git::graph::GraphBuilder::new();
    let path_rows = path_builder.rows(&path_page.commits);
    assert!(
        path_rows.iter().all(|row| row.cells.len() <= 1),
        "path-filtered lane must stay a straight chain: {path_rows:?}"
    );
    assert!(path_builder.lane_count() <= 1);

    let author_page = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Ada".into()),
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(author_page.commits.len(), 3);
    assert!(
        author_page
            .commits
            .iter()
            .all(|commit| commit.parents.is_empty()),
        "parents outside the loaded filtered set are dropped"
    );
    let mut author_builder = rex_explorer_core::git::graph::GraphBuilder::new();
    let author_rows = author_builder.rows(&author_page.commits);
    assert!(
        author_rows.iter().all(|row| row.cells.len() <= 1),
        "author-filtered history must not grow lanes: {author_rows:?}"
    );
    assert!(author_builder.lane_count() <= 1);
}

#[test]
fn author_with_path_filter_drops_unloaded_parents_so_lanes_stay_narrow() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let t = 1_704_067_200i64;
    let base = commit_file_as(
        root,
        "f1.txt",
        "base\n",
        "base",
        t,
        Some(("Ada", "ada@example.com")),
    );
    git_ok(root, &["checkout", "-q", "-b", "side"]);
    let side_bob = commit_file_as(
        root,
        "f1.txt",
        "side\n",
        "side bob",
        t + 120,
        Some(("Bob", "bob@example.com")),
    );
    git_ok(root, &["checkout", "-q", "main"]);
    let main_bob = commit_file_as(
        root,
        "f1.txt",
        "main\n",
        "main bob",
        t + 60,
        Some(("Bob", "bob@example.com")),
    );
    assert_ne!(base, side_bob);
    assert_ne!(side_bob, main_bob);
    let ctx = discover(root).unwrap();

    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            author: Some("Bob".into()),
            paths: vec![RepoPath::new("f1.txt").unwrap()],
            ..LogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&page), vec![side_bob, main_bob]);
    assert!(
        page.commits.iter().all(|commit| commit.parents.is_empty()),
        "parents outside the loaded filtered set are dropped even with a path filter"
    );
    let mut builder = rex_explorer_core::git::graph::GraphBuilder::new();
    let rows = builder.rows(&page.commits);
    assert!(
        rows.iter().all(|row| row.cells.len() <= 1),
        "author+path history must not grow lanes: {rows:?}"
    );
    assert!(builder.lane_count() <= 1);
}
