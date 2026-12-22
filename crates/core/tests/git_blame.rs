mod git_fixtures;

use std::path::Path;
use std::time::{Duration, Instant};

use git_fixtures::*;
use rex_explorer_core::git::blame::{blame, blame_with_timeout};
use rex_explorer_core::git::exec::CancelToken;
use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext, discover};
use rex_explorer_core::git::{GIT_BIN_ENV, GitError};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
}

#[test]
fn run_boundaries_original_lines_summary_and_previous_parent() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let first = commit_file(&root, "f.txt", "one\ntwo\n", "first", 1_704_067_200);
    let second = commit_file(&root, "f.txt", "one\nTWO\nthree\n", "second", 1_704_067_260);

    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let head = Oid::new(&second).unwrap();
    let result = blame(&ctx, &path, Some(&head)).unwrap();
    assert_eq!(result.lines.len(), 3);
    assert_eq!(result.rev.as_ref().map(Oid::as_str), Some(second.as_str()));

    let line1 = &result.lines[0];
    assert_eq!(line1.commit.as_str(), first);
    assert_eq!(line1.original_line, 1);
    assert_eq!(line1.final_line, 1);
    assert_eq!(line1.author, "Test Author");
    assert_eq!(line1.author_time, 1_704_067_200);
    assert_eq!(line1.summary, "first");
    assert!(line1.previous.is_none());
    assert!(!line1.uncommitted);

    let line2 = &result.lines[1];
    assert_eq!(line2.commit.as_str(), second);
    assert_eq!(line2.original_line, 2);
    assert_eq!(line2.final_line, 2);
    assert_eq!(line2.summary, "second");
    assert_eq!(line2.author_time, 1_704_067_260);
    let previous = line2.previous.as_ref().expect("previous parent");
    assert_eq!(previous.commit.as_str(), first);
    assert_eq!(previous.path, path);
    assert_eq!(result.lines[2].commit.as_str(), second);
    assert_eq!(result.lines[2].original_line, 3);

    // `previous` is the blame-parent navigation target.
    let parent_blame = blame(&ctx, &previous.path, Some(&previous.commit)).unwrap();
    assert_eq!(parent_blame.lines.len(), 2);
    assert!(
        parent_blame
            .lines
            .iter()
            .all(|line| line.commit.as_str() == first)
    );
}

#[test]
fn blame_keeps_metadata_for_repeated_commit_groups() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let first = commit_file(&root, "abc.txt", "a\nb\nc\n", "first", 1_704_067_200);
    let second = commit_file(&root, "abc.txt", "a\nB\nc\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("abc.txt").unwrap();
    let head = Oid::new(&second).unwrap();
    let result = blame(&ctx, &path, Some(&head)).unwrap();
    assert_eq!(result.lines.len(), 3);
    for line in &result.lines {
        assert_eq!(
            line.author, "Test Author",
            "line {} lost its author",
            line.final_line
        );
        assert!(
            line.author_time > 0,
            "line {} lost its time",
            line.final_line
        );
        assert!(
            !line.summary.is_empty(),
            "line {} lost its summary",
            line.final_line
        );
    }
    assert_eq!(result.lines[0].commit.as_str(), first);
    assert_eq!(result.lines[0].author_time, 1_704_067_200);
    assert_eq!(result.lines[0].summary, "first");
    assert_eq!(result.lines[2].commit.as_str(), first);
    assert_eq!(result.lines[2].author_time, 1_704_067_200);
    assert_eq!(result.lines[2].summary, "first");
    assert_eq!(result.lines[1].commit.as_str(), second);
    assert_eq!(result.lines[1].summary, "second");
    let previous = result.lines[1]
        .previous
        .as_ref()
        .expect("changed line has previous");
    assert_eq!(previous.commit.as_str(), first);
    assert_eq!(previous.path, path);

    // A file with many alternating runs of the same commit.
    let base_lines: String = (0..40).map(|index| format!("line {index}\n")).collect();
    let first_runs = commit_file(&root, "runs.txt", &base_lines, "runs base", 1_704_067_320);
    let changed_lines: String = (0..40)
        .map(|index| {
            if index % 2 == 0 {
                format!("line {index}\n")
            } else {
                format!("changed {index}\n")
            }
        })
        .collect();
    let second_runs = commit_file(
        &root,
        "runs.txt",
        &changed_lines,
        "runs change",
        1_704_067_380,
    );
    let runs_path = RepoPath::new("runs.txt").unwrap();
    let runs_head = Oid::new(&second_runs).unwrap();
    let runs = blame(&ctx, &runs_path, Some(&runs_head)).unwrap();
    assert_eq!(runs.lines.len(), 40);
    for line in &runs.lines {
        let from_first = (line.final_line - 1) % 2 == 0;
        let expected_commit = if from_first {
            &first_runs
        } else {
            &second_runs
        };
        assert_eq!(
            line.commit.as_str(),
            expected_commit,
            "line {} commit",
            line.final_line
        );
        assert_eq!(
            line.author, "Test Author",
            "line {} lost its author",
            line.final_line
        );
        assert_eq!(
            line.author_time,
            if from_first {
                1_704_067_320
            } else {
                1_704_067_380
            },
            "line {} time",
            line.final_line
        );
        assert_eq!(
            line.summary,
            if from_first {
                "runs base"
            } else {
                "runs change"
            },
            "line {} summary",
            line.final_line
        );
    }
}

#[test]
fn blame_unquotes_c_quoted_paths_in_filename_and_previous() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let names = ["-ü.txt", "a\"b.txt", "tab\tname"];
    let mut time = 1_704_067_200i64;
    for name in names {
        std::fs::write(root.join(name), "one\ntwo\n").unwrap();
        git_ok(&root, &["add", "--", name]);
        commit_at(&root, "add special", time);
        time += 60;
    }
    for name in names {
        std::fs::write(root.join(name), "one\nTWO\n").unwrap();
        git_ok(&root, &["add", "--", name]);
        commit_at(&root, "change special", time);
        time += 60;
    }
    let ctx = discover(&root).unwrap();
    for name in names {
        let path = RepoPath::new(name).unwrap();
        let result = blame(&ctx, &path, None).unwrap();
        assert_eq!(result.path, path);
        assert_eq!(result.lines.len(), 2, "lines for {name:?}");
        assert_eq!(
            result.lines[0].path, path,
            "first line filename for {name:?}"
        );
        assert_eq!(
            result.lines[1].path, path,
            "second line filename for {name:?}"
        );
        let previous = result.lines[1]
            .previous
            .as_ref()
            .unwrap_or_else(|| panic!("previous for {name:?}"));
        assert_eq!(previous.path, path, "previous path for {name:?}");
    }
}

#[test]
fn uncommitted_worktree_lines_are_marked() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let first = commit_file(&root, "f.txt", "one\n", "first", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "one\ntwo\n").unwrap();
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let result = blame(&ctx, &path, None).unwrap();
    assert_eq!(result.lines.len(), 2);
    assert_eq!(result.lines[0].commit.as_str(), first);
    assert!(!result.lines[0].uncommitted);
    let uncommitted = &result.lines[1];
    assert!(uncommitted.uncommitted);
    assert_eq!(uncommitted.author, "Not Committed Yet");
    assert_eq!(uncommitted.final_line, 2);
    assert!(uncommitted.previous.is_some());
}

#[test]
fn moved_lines_are_attributed_to_the_move_commit_without_move_detection() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    // Chosen flags are `--porcelain` only (no -M/-C/-w): exact attribution.
    let first = commit_file(&root, "f.txt", "A\nB\nC\nD\nE\n", "first", 1_704_067_200);
    let second = commit_file(
        &root,
        "f.txt",
        "B\nC\nD\nE\nA\n",
        "move A to end",
        1_704_067_260,
    );
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let head = Oid::new(&second).unwrap();
    let result = blame(&ctx, &path, Some(&head)).unwrap();
    // The line moved to the end belongs to the commit that moved it.
    let moved_line = result
        .lines
        .iter()
        .find(|line| line.final_line == 5)
        .expect("line 5");
    assert_eq!(moved_line.commit.as_str(), second);
    assert_eq!(moved_line.summary, "move A to end");
    // Unmoved lines keep their original attribution.
    for line in result.lines.iter().filter(|line| line.final_line <= 4) {
        assert_eq!(line.commit.as_str(), first);
    }
}

#[test]
fn binary_file_is_refused() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let path = root.join("bin.dat");
    std::fs::write(&path, b"a\0b\n").unwrap();
    git_ok(&root, &["add", "--", "bin.dat"]);
    let oid = commit_at(&root, "binary", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    let repo_path = RepoPath::new("bin.dat").unwrap();
    let head = Oid::new(&oid).unwrap();
    let err = blame(&ctx, &repo_path, Some(&head)).expect_err("binary refused");
    assert!(
        matches!(err, GitError::Binary { .. }),
        "expected Binary, got {err:?}"
    );
    let err = blame(&ctx, &repo_path, None).expect_err("worktree binary refused");
    assert!(
        matches!(err, GitError::Binary { .. }),
        "expected Binary, got {err:?}"
    );
}

#[test]
fn file_over_viewer_cap_is_refused_with_a_reason() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let content = "a\n".repeat(40_000); // 80 KiB > 64 KiB cap
    let first = commit_file(&root, "big.txt", &content, "big", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("big.txt").unwrap();
    let head = Oid::new(&first).unwrap();
    let err = blame(&ctx, &path, Some(&head)).expect_err("oversize refused");
    match &err {
        GitError::TooLarge { size, limit, .. } => {
            assert_eq!(*limit, 64 * 1024);
            assert!(*size > 64 * 1024);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
    assert!(err.to_string().contains("65536"));
}

#[test]
fn blame_timeout_and_cancel_kill_the_command() {
    if !git_available() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("f.txt"), "one\n").unwrap();
    let ctx = RepositoryContext {
        root: root.clone(),
        git_dir: root.join(".git"),
        head: Head::Branch("main".to_string()),
        upstream: None,
    };
    let fake = tmp.path().join("fake-git");
    write_script(&fake, "#!/bin/sh\nsleep 30\n");
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let path = RepoPath::new("f.txt").unwrap();

    let started = Instant::now();
    let err = blame_with_timeout(&ctx, &path, None, Duration::from_millis(200), None)
        .expect_err("must time out");
    assert!(
        matches!(err, GitError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "blame timeout took {:?}",
        started.elapsed()
    );

    let token = CancelToken::default();
    let cancel = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        cancel.cancel();
    });
    let started = Instant::now();
    let err = blame_with_timeout(&ctx, &path, None, Duration::from_secs(5), Some(token))
        .expect_err("must cancel");
    canceller.join().unwrap();
    assert!(
        matches!(err, GitError::Cancelled { .. }),
        "expected Cancelled, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "blame cancel took {:?}",
        started.elapsed()
    );
}
