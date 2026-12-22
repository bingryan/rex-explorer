mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::diff::{DiffSide, load_side};
use rex_explorer_core::git::history::{FILE_HISTORY_PAGE_SIZE, file_history};
use rex_explorer_core::git::repo::{RepoPath, discover};
use rex_explorer_core::git::status::ChangeKind;
use std::io::Write;

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[allow(clippy::too_many_arguments)]
fn fast_import_commit(
    stream: &mut String,
    branch: &str,
    mark: u32,
    time: i64,
    message: &str,
    from: Option<u32>,
    merge: Option<u32>,
    file: &str,
    content: &str,
) {
    stream.push_str(&format!("commit refs/heads/{branch}\n"));
    stream.push_str(&format!("mark :{mark}\n"));
    stream.push_str(&format!(
        "author Test Author <test@example.com> {time} +0000\n"
    ));
    stream.push_str(&format!(
        "committer Test Author <test@example.com> {time} +0000\n"
    ));
    stream.push_str(&format!("data {}\n{message}", message.len()));
    if let Some(from) = from {
        stream.push_str(&format!("from :{from}\n"));
    }
    if let Some(merge) = merge {
        stream.push_str(&format!("merge :{merge}\n"));
    }
    stream.push_str(&format!("M 100644 inline {file}\n"));
    stream.push_str(&format!("data {}\n{content}", content.len()));
}

fn run_fast_import(root: &std::path::Path, stream: &str) {
    let mut child = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "fast-import",
            "--quiet",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("git fast-import spawns");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn plain_history_ids(root: &std::path::Path, path: &str) -> Vec<String> {
    git_ok(
        root,
        &[
            "log",
            "--follow",
            "--diff-merges=first-parent",
            "--no-patch",
            "--format=%H",
            "--",
            path,
        ],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

fn history(
    root: &std::path::Path,
    path: &str,
    page: usize,
) -> Vec<(String, String, Option<String>, ChangeKind)> {
    let ctx = discover(root).unwrap();
    let repo_path = RepoPath::new(path).unwrap();
    file_history(&ctx, &repo_path, page)
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| {
            (
                entry.commit.id.as_str().to_string(),
                entry.path.display_lossy(),
                entry.old_path.map(|p| p.display_lossy()),
                entry.kind,
            )
        })
        .collect()
}

#[test]
fn rename_chain_is_followed_and_each_step_uses_its_path() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let a = commit_file(&root, "a.txt", "one\n", "add a", 1_704_067_200);
    git_ok(&root, &["mv", "a.txt", "b.txt"]);
    let b = commit_at(&root, "rename a to b", 1_704_067_260);
    git_ok(&root, &["mv", "b.txt", "c.txt"]);
    let c = commit_at(&root, "rename b to c", 1_704_067_320);

    let ctx = discover(&root).unwrap();
    let entries = file_history(&ctx, &RepoPath::new("c.txt").unwrap(), 0)
        .unwrap()
        .entries;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].commit.id.as_str(), c);
    assert_eq!(entries[0].path, RepoPath::new("c.txt").unwrap());
    assert_eq!(entries[0].old_path, Some(RepoPath::new("b.txt").unwrap()));
    assert_eq!(entries[0].kind, ChangeKind::Renamed);
    assert_eq!(entries[1].commit.id.as_str(), b);
    assert_eq!(entries[1].path, RepoPath::new("b.txt").unwrap());
    assert_eq!(entries[1].old_path, Some(RepoPath::new("a.txt").unwrap()));
    assert_eq!(entries[1].kind, ChangeKind::Renamed);
    assert_eq!(entries[2].commit.id.as_str(), a);
    assert_eq!(entries[2].path, RepoPath::new("a.txt").unwrap());
    assert_eq!(entries[2].kind, ChangeKind::Added);

    // Every step's diff pair loads the right blob on both sides.
    for entry in &entries {
        let pair = entry.diff_pair();
        let new_side = load_side(&root, &pair.new, &entry.path).unwrap();
        assert_eq!(new_side.bytes, b"one\n", "commit {}", entry.commit.id);
        let old_path = entry.old_path.as_ref().unwrap_or(&entry.path);
        match &pair.old {
            DiffSide::Rev(parent) => {
                let old = load_side(&root, &DiffSide::Rev(parent.clone()), old_path).unwrap();
                assert_eq!(old.bytes, b"one\n");
            }
            DiffSide::Empty => {}
            other => panic!("unexpected old side {other:?}"),
        }
    }
}

#[test]
fn copy_is_reported_and_followed_to_its_source() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "x.txt", "x\n", "add x", 1_704_067_200);
    std::fs::write(root.join("y.txt"), "x\n").unwrap();
    git_ok(&root, &["add", "--", "y.txt"]);
    let copy = commit_at(&root, "copy x to y", 1_704_067_260);
    let modified = commit_file(&root, "y.txt", "y2\n", "modify y", 1_704_067_320);

    let entries = history(&root, "y.txt", 0);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].0, modified);
    assert_eq!(entries[0].3, ChangeKind::Modified);
    assert_eq!(entries[1].0, copy);
    assert_eq!(entries[1].3, ChangeKind::Copied);
    assert_eq!(entries[1].2.as_deref(), Some("x.txt"));
    assert_eq!(entries[2].0, base);
    assert_eq!(entries[2].1, "x.txt");
}

#[test]
fn deleted_then_readded_file_history_continues_past_the_delete() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let first = commit_file(&root, "f.txt", "one\n", "add f", 1_704_067_200);
    let second = commit_file(&root, "f.txt", "two\n", "modify f", 1_704_067_260);
    git_ok(&root, &["rm", "-q", "f.txt"]);
    let deleted = commit_at(&root, "delete f", 1_704_067_320);
    let readded = commit_file(&root, "f.txt", "three\n", "readd f", 1_704_067_380);

    let entries = history(&root, "f.txt", 0);
    let ids: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            readded.as_str(),
            deleted.as_str(),
            second.as_str(),
            first.as_str()
        ]
    );
    assert_eq!(entries[0].3, ChangeKind::Added);
    assert_eq!(entries[1].3, ChangeKind::Deleted);
    assert_eq!(entries[2].3, ChangeKind::Modified);
    assert_eq!(entries[3].3, ChangeKind::Added);
}

#[test]
fn merge_commit_resolution_uses_first_parent_for_its_diff() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "f.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feat"]);
    let feat = commit_file(&root, "f.txt", "feature\n", "feat change", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main = commit_file(&root, "f.txt", "main\n", "main change", 1_704_067_320);
    let out = git_raw(&root, &["merge", "--no-ff", "feat", "-m", "merge feat"]);
    assert!(!out.status.success(), "merge must conflict");
    std::fs::write(root.join("f.txt"), "resolved\n").unwrap();
    git_ok(&root, &["add", "--", "f.txt"]);
    let merge = commit_at(&root, "merge feat", 1_704_067_380);

    let ctx = discover(&root).unwrap();
    let entries = file_history(&ctx, &RepoPath::new("f.txt").unwrap(), 0)
        .unwrap()
        .entries;
    let merge_entry = entries
        .iter()
        .find(|entry| entry.commit.id.as_str() == merge)
        .expect("merge commit present");
    assert_eq!(merge_entry.kind, ChangeKind::Modified);
    assert_eq!(merge_entry.commit.parents[0].as_str(), main);
    let pair = merge_entry.diff_pair();
    assert_eq!(
        pair.old,
        DiffSide::Rev(merge_entry.commit.parents[0].clone())
    );
    assert_eq!(pair.new, DiffSide::Rev(merge_entry.commit.id.clone()));
    assert_eq!(
        load_side(&root, &pair.old, &merge_entry.path)
            .unwrap()
            .bytes,
        b"main\n"
    );
    assert_eq!(
        load_side(&root, &pair.new, &merge_entry.path)
            .unwrap()
            .bytes,
        b"resolved\n"
    );
    assert!(entries.iter().any(|entry| entry.commit.id.as_str() == feat));
}

#[test]
fn history_pages_at_two_hundred_entries() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let total = FILE_HISTORY_PAGE_SIZE + 5;
    let mut ids = Vec::with_capacity(total);
    let mut time = 1_704_067_200i64;
    for index in 0..total {
        let content = format!("line {index}\n");
        std::fs::write(root.join("f.txt"), content).unwrap();
        git_ok(&root, &["add", "--", "f.txt"]);
        ids.push(commit_at(&root, &format!("commit {index}"), time));
        time += 60;
    }
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let page0 = file_history(&ctx, &path, 0).unwrap();
    assert_eq!(page0.entries.len(), FILE_HISTORY_PAGE_SIZE);
    assert!(page0.has_more);
    let page1 = file_history(&ctx, &path, 1).unwrap();
    assert_eq!(page1.entries.len(), 5);
    assert!(!page1.has_more);
    // Newest first, contiguous, no overlap.
    assert_eq!(page0.entries[0].commit.id.as_str(), ids[total - 1]);
    assert_eq!(
        page0.entries[FILE_HISTORY_PAGE_SIZE - 1].commit.id.as_str(),
        ids[5]
    );
    assert_eq!(page1.entries[0].commit.id.as_str(), ids[4]);
    assert_eq!(page1.entries[4].commit.id.as_str(), ids[0]);
}

#[test]
fn paging_follows_renames_across_page_boundaries() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);

    // 448 commits touching a.txt, then a.txt -> "b c.txt" -> "-ü.txt".
    let mut stream = String::new();
    let mut time = 1_704_067_200i64;
    for index in 0..448 {
        let message = format!("commit {index}\n");
        let content = format!("line {index}\n");
        stream.push_str("commit refs/heads/main\n");
        stream.push_str(&format!("mark :{}\n", index + 1));
        stream.push_str(&format!(
            "author Test Author <test@example.com> {time} +0000\n"
        ));
        stream.push_str(&format!(
            "committer Test Author <test@example.com> {time} +0000\n"
        ));
        stream.push_str(&format!("data {}\n{}", message.len(), message));
        stream.push_str("M 100644 inline a.txt\n");
        stream.push_str(&format!("data {}\n{}", content.len(), content));
        time += 60;
    }
    let mut child = std::process::Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "fast-import",
            "--quiet",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("git fast-import spawns");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    git_ok(&root, &["checkout", "-q", "-f", "main"]);
    std::fs::rename(root.join("a.txt"), root.join("b c.txt")).unwrap();
    git_ok(&root, &["add", "-A"]);
    let rename1 = commit_at(&root, "rename to b c", time);
    time += 60;
    std::fs::rename(root.join("b c.txt"), root.join("-ü.txt")).unwrap();
    git_ok(&root, &["add", "-A"]);
    let rename2 = commit_at(&root, "rename to dash u", time);

    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("-ü.txt").unwrap();
    let page0 = file_history(&ctx, &path, 0).unwrap();
    assert_eq!(page0.entries.len(), FILE_HISTORY_PAGE_SIZE);
    assert!(page0.has_more);
    let page1 = file_history(&ctx, &path, 1).unwrap();
    assert_eq!(
        page1.entries.len(),
        FILE_HISTORY_PAGE_SIZE,
        "page 1 must not be empty"
    );
    assert!(page1.has_more);
    let page2 = file_history(&ctx, &path, 2).unwrap();
    assert_eq!(page2.entries.len(), 50);
    assert!(!page2.has_more);

    let all: Vec<_> = page0
        .entries
        .iter()
        .chain(page1.entries.iter())
        .chain(page2.entries.iter())
        .collect();
    assert_eq!(all.len(), 450);
    let mut seen = std::collections::HashSet::new();
    for entry in &all {
        assert!(
            seen.insert(entry.commit.id.clone()),
            "duplicate commit {}",
            entry.commit.id
        );
    }
    assert_eq!(all[0].commit.id.as_str(), rename2);
    assert_eq!(all[0].path, path);
    assert_eq!(all[0].old_path, Some(RepoPath::new("b c.txt").unwrap()));
    assert_eq!(all[0].kind, ChangeKind::Renamed);
    assert_eq!(all[1].commit.id.as_str(), rename1);
    assert_eq!(all[1].path, RepoPath::new("b c.txt").unwrap());
    assert_eq!(all[1].old_path, Some(RepoPath::new("a.txt").unwrap()));
    assert_eq!(all[1].kind, ChangeKind::Renamed);
    for entry in &all[2..] {
        assert_eq!(entry.path, RepoPath::new("a.txt").unwrap());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_path_is_passed_as_os_bytes() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let name = OsStr::from_bytes(b"bad\xff.txt");
    std::fs::write(root.join(name), "one\n").unwrap();
    let out = std::process::Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
        ])
        .arg("add")
        .arg("--")
        .arg(name)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let oid = commit_at(&root, "add non utf8", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    let path = RepoPath::new(std::path::Path::new(name)).unwrap();
    let page = file_history(&ctx, &path, 0).unwrap();
    assert_eq!(page.entries.len(), 1, "non-UTF-8 pathspec must match");
    assert_eq!(page.entries[0].commit.id.as_str(), oid);
    assert_eq!(page.entries[0].path, path);
}

#[test]
fn paths_with_spaces_and_unicode_are_literal() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let path = "dir with space/文件 name.txt";
    let first = commit_file(&root, path, "one\n", "add spaced", 1_704_067_200);
    let second = commit_file(&root, path, "two\n", "edit spaced", 1_704_067_260);
    let entries = history(&root, path, 0);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, second);
    assert_eq!(entries[0].1, path);
    assert_eq!(entries[1].0, first);
    assert_eq!(entries[1].1, path);
}

#[test]
fn paging_across_merges_keeps_all_branches_in_order() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);

    // base + 150 interleaved main/side edits + merge + 60 newer commits = 362.
    let mut stream = String::new();
    let mut time = 1_704_067_200i64;
    fast_import_commit(
        &mut stream,
        "main",
        1,
        time,
        "base\n",
        None,
        None,
        "f.txt",
        "base\n",
    );
    time += 60;
    let mut next_mark = 2u32;
    let mut main_tip = 1u32;
    let mut side_tip = 1u32;
    for index in 0..150 {
        let main_mark = next_mark;
        next_mark += 1;
        let content = format!("main {index}\n");
        fast_import_commit(
            &mut stream,
            "main",
            main_mark,
            time,
            &format!("main {index}\n"),
            Some(main_tip),
            None,
            "f.txt",
            &content,
        );
        main_tip = main_mark;
        time += 60;

        let side_mark = next_mark;
        next_mark += 1;
        let content = format!("side {index}\n");
        fast_import_commit(
            &mut stream,
            "side",
            side_mark,
            time,
            &format!("side {index}\n"),
            Some(side_tip),
            None,
            "f.txt",
            &content,
        );
        side_tip = side_mark;
        time += 60;
    }
    let merge_mark = next_mark;
    next_mark += 1;
    fast_import_commit(
        &mut stream,
        "main",
        merge_mark,
        time,
        "merge\n",
        Some(main_tip),
        Some(side_tip),
        "f.txt",
        "merged\n",
    );
    main_tip = merge_mark;
    time += 60;
    for index in 0..60 {
        let mark = next_mark;
        next_mark += 1;
        let content = format!("after {index}\n");
        fast_import_commit(
            &mut stream,
            "main",
            mark,
            time,
            &format!("after {index}\n"),
            Some(main_tip),
            None,
            "f.txt",
            &content,
        );
        main_tip = mark;
        time += 60;
    }
    run_fast_import(&root, &stream);
    git_ok(&root, &["checkout", "-q", "-f", "main"]);

    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let mut ids = Vec::new();
    let mut page_sizes = Vec::new();
    let mut page = 0;
    loop {
        let result = file_history(&ctx, &path, page).unwrap();
        page_sizes.push(result.entries.len());
        for entry in &result.entries {
            assert_eq!(entry.path, path);
            ids.push(entry.commit.id.as_str().to_string());
        }
        if !result.has_more {
            break;
        }
        page += 1;
    }

    assert_eq!(ids.len(), 362);
    assert_eq!(page_sizes, vec![FILE_HISTORY_PAGE_SIZE, 162]);
    assert_eq!(ids, plain_history_ids(&root, "f.txt"));
    let mut seen = std::collections::HashSet::new();
    for id in &ids {
        assert!(seen.insert(id.clone()), "duplicate commit {id}");
    }
}

#[test]
fn merge_at_page_boundary_pages_both_parents() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);

    // 199 commits after the merge place the merge at index 199 (the last
    // entry of page 0); the next page must still include the side branch.
    let mut stream = String::new();
    let mut time = 1_704_067_200i64;
    fast_import_commit(
        &mut stream,
        "main",
        1,
        time,
        "base\n",
        None,
        None,
        "f.txt",
        "base\n",
    );
    time += 60;
    fast_import_commit(
        &mut stream,
        "side",
        2,
        time,
        "side\n",
        Some(1),
        None,
        "f.txt",
        "side\n",
    );
    time += 60;
    fast_import_commit(
        &mut stream,
        "main",
        3,
        time,
        "merge\n",
        Some(1),
        Some(2),
        "f.txt",
        "merged\n",
    );
    let mut main_tip = 3u32;
    time += 60;
    for index in 0..199u32 {
        let mark = 4 + index;
        let content = format!("after {index}\n");
        fast_import_commit(
            &mut stream,
            "main",
            mark,
            time,
            &format!("after {index}\n"),
            Some(main_tip),
            None,
            "f.txt",
            &content,
        );
        main_tip = mark;
        time += 60;
    }
    run_fast_import(&root, &stream);
    git_ok(&root, &["checkout", "-q", "-f", "main"]);

    let ctx = discover(&root).unwrap();
    let path = RepoPath::new("f.txt").unwrap();
    let page0 = file_history(&ctx, &path, 0).unwrap();
    assert_eq!(page0.entries.len(), FILE_HISTORY_PAGE_SIZE);
    assert!(page0.has_more);
    assert_eq!(page0.entries.last().unwrap().commit.subject, "merge");
    let page1 = file_history(&ctx, &path, 1).unwrap();
    assert_eq!(page1.entries.len(), 2);
    assert!(!page1.has_more);
    let subjects: Vec<&str> = page1
        .entries
        .iter()
        .map(|entry| entry.commit.subject.as_str())
        .collect();
    assert_eq!(subjects, vec!["side", "base"]);

    let mut ids: Vec<String> = page0
        .entries
        .iter()
        .chain(page1.entries.iter())
        .map(|entry| entry.commit.id.as_str().to_string())
        .collect();
    assert_eq!(ids.len(), 202);
    assert_eq!(ids, plain_history_ids(&root, "f.txt"));
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 202);
}
