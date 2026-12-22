mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::compare::{
    BranchCompareQuery, compare, compare_commit_page, compare_with, resolve_compare_ref,
};
use rex_explorer_core::git::repo::{Oid, RepoPath, discover};
use rex_explorer_core::git::status::ChangeKind;

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn path(root: &std::path::Path, name: &str) -> RepoPath {
    let _ = root;
    RepoPath::new(name).unwrap()
}

#[test]
fn ahead_behind_commit_lists_and_two_diffs_are_separately_labelled() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "feature.txt", "f\n", "feature work", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let main1 = commit_file(&root, "main.txt", "m1\n", "main one", 1_704_067_320);
    let main2 = commit_file(&root, "main.txt", "m2\n", "main two", 1_704_067_380);

    let ctx = discover(&root).unwrap();
    let result = compare(&ctx, "feature", "main").unwrap();
    assert_eq!(
        result.merge_base.as_ref().map(Oid::as_str),
        Some(base.as_str())
    );
    // Target (main) is 2 ahead of feature, 1 behind.
    assert_eq!(result.ahead, 2);
    assert_eq!(result.behind, 1);
    let target_ids: Vec<&str> = result.target_only.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(target_ids, vec![main2.as_str(), main1.as_str()]);
    let base_ids: Vec<&str> = result.base_only.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(base_ids, vec![feature.as_str()]);
    assert!(!result.target_only_has_more);
    assert!(!result.base_only_has_more);

    // Merge-base diff: what target adds relative to the merge base.
    let merge_base_files = result.merge_base_changes.as_ref().unwrap();
    assert_eq!(merge_base_files.len(), 1);
    assert_eq!(merge_base_files[0].path, path(&root, "main.txt"));
    assert_eq!(merge_base_files[0].kind, ChangeKind::Added);
    assert_eq!(merge_base_files[0].additions, Some(1));

    // Direct diff: tip vs tip. feature.txt is deleted and main.txt added.
    assert_eq!(result.direct_changes.len(), 2);
    let by_path = |name: &str| {
        result
            .direct_changes
            .iter()
            .find(|change| change.path == path(&root, name))
            .unwrap_or_else(|| panic!("missing {name} in {:?}", result.direct_changes))
    };
    assert_eq!(by_path("feature.txt").kind, ChangeKind::Deleted);
    assert_eq!(by_path("main.txt").kind, ChangeKind::Added);
    assert_ne!(
        result.merge_base_changes.as_ref().unwrap(),
        &result.direct_changes
    );
}

#[test]
fn fast_forward_merge_base_and_direct_diff_agree() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let feature = commit_file(&root, "f.txt", "f\n", "feature", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    let ctx = discover(&root).unwrap();
    let result = compare(&ctx, "main", "feature").unwrap();
    assert_eq!(
        result.merge_base.as_ref().map(Oid::as_str),
        Some(base.as_str())
    );
    assert_eq!(result.ahead, 1);
    assert_eq!(result.behind, 0);
    assert_eq!(result.target_only.len(), 1);
    assert_eq!(result.target_only[0].id.as_str(), feature);
    assert!(result.base_only.is_empty());
    let merge_base_files = result.merge_base_changes.as_ref().unwrap();
    assert_eq!(merge_base_files.len(), 1);
    assert_eq!(merge_base_files[0].path, path(&root, "f.txt"));
    assert_eq!(merge_base_files, &result.direct_changes);
}

#[test]
fn unrelated_histories_have_no_merge_base_and_only_direct_diff() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "main.txt", "main\n", "main root", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "--orphan", "orphan"]);
    git_ok(&root, &["rm", "-rfq", "--cached", "."]);
    let orphan = commit_file(
        &root,
        "orphan.txt",
        "orphan\n",
        "orphan root",
        1_704_067_260,
    );
    git_ok(&root, &["checkout", "-q", "-f", "main"]);

    let ctx = discover(&root).unwrap();
    let result = compare(&ctx, "main", "orphan").unwrap();
    assert!(result.merge_base.is_none());
    assert!(result.merge_base_changes.is_none());
    assert_eq!(result.ahead, 1);
    assert_eq!(result.behind, 1);
    assert_eq!(result.target_only[0].id.as_str(), orphan);
    assert_eq!(result.base_only.len(), 1);
    let names: Vec<String> = result
        .direct_changes
        .iter()
        .map(|change| change.path.display_lossy())
        .collect();
    assert!(names.contains(&"main.txt".to_string()));
    assert!(names.contains(&"orphan.txt".to_string()));
}

#[test]
fn invalid_refs_and_option_like_names_are_refused_or_resolved_safely() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    git_ok(&root, &["update-ref", "refs/heads/-weird", &base]);

    let ctx = discover(&root).unwrap();
    assert!(compare(&ctx, "no-such-branch", "main").is_err());
    assert!(compare(&ctx, "main", "HEAD~999").is_err());
    assert!(compare(&ctx, "", "main").is_err());
    assert!(resolve_compare_ref(&ctx, "").is_err());
    // Option-like names are resolved as revisions, never as git flags.
    assert_eq!(
        resolve_compare_ref(&ctx, "-weird").unwrap().as_str(),
        base.as_str()
    );
    let result = compare(&ctx, "-weird", "main").unwrap();
    assert_eq!(result.base.as_str(), base.as_str());
    assert!(compare(&ctx, "--all", "main").is_err());
}

#[test]
fn commit_lists_page_without_overlap() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let mut ids = Vec::new();
    let mut time = 1_704_067_260i64;
    for index in 0..5 {
        ids.push(commit_file(
            &root,
            "f.txt",
            &format!("line {index}\n"),
            &format!("commit {index}"),
            time,
        ));
        time += 60;
    }
    let ctx = discover(&root).unwrap();
    let query = |page| BranchCompareQuery {
        base: "main",
        target: "feature",
        page,
        limit: 2,
    };
    let page0 = compare_with(&ctx, query(0)).unwrap();
    let page1 = compare_with(&ctx, query(1)).unwrap();
    let page2 = compare_with(&ctx, query(2)).unwrap();
    assert_eq!(page0.target_only.len(), 2);
    assert!(page0.target_only_has_more);
    assert_eq!(page1.target_only.len(), 2);
    assert!(page1.target_only_has_more);
    assert_eq!(page2.target_only.len(), 1);
    assert!(!page2.target_only_has_more);
    let all: Vec<String> = page0
        .target_only
        .iter()
        .chain(page1.target_only.iter())
        .chain(page2.target_only.iter())
        .map(|commit| commit.id.as_str().to_string())
        .collect();
    let expected: Vec<String> = ids.iter().rev().cloned().collect();
    assert_eq!(all, expected);
}

#[test]
fn commit_lists_can_be_paged_from_resolved_oids() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "base.txt", "base\n", "base", 1_704_067_200);
    git_ok(&root, &["checkout", "-q", "-b", "feature"]);
    let mut ids = Vec::new();
    let mut time = 1_704_067_260i64;
    for index in 0..5 {
        ids.push(commit_file(
            &root,
            "f.txt",
            &format!("line {index}\n"),
            &format!("commit {index}"),
            time,
        ));
        time += 60;
    }
    let ctx = discover(&root).unwrap();
    let full = compare(&ctx, "main", "feature").unwrap();
    let page0 = compare_commit_page(&ctx, &full.base, &full.target, 0, 2).unwrap();
    let page1 = compare_commit_page(&ctx, &full.base, &full.target, 1, 2).unwrap();
    let page2 = compare_commit_page(&ctx, &full.base, &full.target, 2, 2).unwrap();
    assert_eq!(page0.target_only.len(), 2);
    assert!(page0.target_only_has_more);
    assert_eq!(page1.target_only.len(), 2);
    assert!(page1.target_only_has_more);
    assert_eq!(page2.target_only.len(), 1);
    assert!(!page2.target_only_has_more);
    assert!(page0.base_only.is_empty());
    let all: Vec<String> = page0
        .target_only
        .iter()
        .chain(page1.target_only.iter())
        .chain(page2.target_only.iter())
        .map(|commit| commit.id.as_str().to_string())
        .collect();
    let expected: Vec<String> = ids.iter().rev().cloned().collect();
    assert_eq!(all, expected);
}

#[test]
fn comparing_a_ref_with_itself_is_empty() {
    if !require_git() {
        return;
    }
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let head = commit_file(&root, "a.txt", "a\n", "base", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    let result = compare(&ctx, "main", "HEAD").unwrap();
    assert_eq!(result.ahead, 0);
    assert_eq!(result.behind, 0);
    assert_eq!(
        result.merge_base.as_ref().map(Oid::as_str),
        Some(head.as_str())
    );
    assert_eq!(result.merge_base_changes.as_ref().unwrap().len(), 0);
    assert!(result.direct_changes.is_empty());
    assert!(result.target_only.is_empty());
    assert!(result.base_only.is_empty());
}
