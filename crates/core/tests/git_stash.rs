mod git_fixtures;

use std::path::Path;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::diff::{DiffPair, DiffSide, load_side};
use rex_explorer_core::git::in_progress::detect;
use rex_explorer_core::git::repo::{RepoPath, discover};
use rex_explorer_core::git::stash::{
    StashApplyOutcome, StashCreateKind, StashPart, StashPopOutcome, StashRef, apply_stash,
    branch_from_stash, create_stash, drop_stash, pop_stash, stash_detail, stash_staged_supported,
};
use rex_explorer_core::git::status::{ChangeKind, status};

fn isolated() -> (std::sync::MutexGuard<'static, ()>, EnvGuard, EnvGuard) {
    let lock = env_lock();
    let global = EnvGuard::set("GIT_CONFIG_GLOBAL", "/dev/null");
    let system = EnvGuard::set("GIT_CONFIG_NOSYSTEM", "1");
    (lock, global, system)
}

fn path(raw: &str) -> RepoPath {
    RepoPath::new(raw).unwrap()
}

fn rev_parse(dir: &Path, rev: &str) -> Option<String> {
    let out = git_raw(dir, &["rev-parse", "--verify", "--quiet", rev]);
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

fn stash_shas(dir: &Path) -> Vec<String> {
    git_ok(dir, &["stash", "list", "--format=%H"])
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn real_git_path() -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("sh runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn stash_subjects(dir: &Path) -> Vec<String> {
    git_ok(dir, &["stash", "list", "--format=%gs"])
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(unix)]
fn git_wrapper_pushing_before_stash_command(
    dir: &Path,
    subcommand: &str,
    message: &str,
) -> std::path::PathBuf {
    git_wrapper_pushing_before_stash_any(dir, &[subcommand], message)
}

#[cfg(unix)]
fn git_wrapper_pushing_before_stash_any(
    dir: &Path,
    subcommands: &[&str],
    message: &str,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let real_git = real_git_path();
    let name = subcommands.join("-");
    let fake = dir.join(format!("fake-git-{name}"));
    let checks = subcommands
        .iter()
        .map(|subcommand| {
            format!(
                "  if [ \"$saw_stash\" = 1 ] && [ \"$a\" = '{subcommand}' ]; then is_target=1; fi\n"
            )
        })
        .collect::<String>();
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nrepo=''\nprev=''\nis_target=0\nsaw_stash=0\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-C\" ]; then repo=\"$a\"; fi\n  if [ \"$a\" = \"stash\" ]; then saw_stash=1; fi\n{checks}  prev=\"$a\"\ndone\nif [ \"$is_target\" = 1 ]; then\n  '{real_git}' -C \"$repo\" stash push -q -m '{message}' >/dev/null 2>&1\nfi\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake
}

#[test]
fn create_stash_tracked_untracked_staged_only_and_nothing() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    git_ok(&root, &["add", ".gitignore"]);
    commit_at(&root, "ignore", 1_704_067_320);
    let ctx = discover(&root).unwrap();
    let head = rev_parse(&root, "HEAD").unwrap();

    // Clean tree: every mode refuses and writes nothing.
    for kind in [
        StashCreateKind::Tracked,
        StashCreateKind::IncludeUntracked,
        StashCreateKind::StagedOnly,
    ] {
        let err = create_stash(&ctx, kind, "msg").unwrap_err();
        assert!(err.to_string().contains("nothing"), "{kind:?}: {err}");
    }
    assert!(stash_shas(&root).is_empty());

    // Untracked only: tracked mode refuses, -u mode stashes it.
    std::fs::write(root.join("u.txt"), "u\n").unwrap();
    let err = create_stash(&ctx, StashCreateKind::Tracked, "msg").unwrap_err();
    assert!(err.to_string().contains("nothing to stash"), "{err}");
    let sha = create_stash(&ctx, StashCreateKind::IncludeUntracked, "with untracked").unwrap();
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
    assert!(!root.join("u.txt").exists());
    let detail = stash_detail(&ctx, 0).unwrap();
    assert_eq!(detail.message, "with untracked");
    assert_eq!(detail.branch.as_deref(), Some("main"));
    assert_eq!(detail.base.as_str(), head);
    assert!(detail.staged.is_empty());
    assert!(detail.unstaged.is_empty());
    assert_eq!(detail.untracked.len(), 1);
    assert_eq!(detail.untracked[0].path, path("u.txt"));
    assert_eq!(
        pop_stash(&ctx, &detail.reference(), false).unwrap(),
        StashPopOutcome::Popped
    );
    assert!(root.join("u.txt").exists());

    // Tracked change with an ignored file: never -a, ignored file stays.
    std::fs::write(root.join("a.txt"), "a2\n").unwrap();
    std::fs::write(root.join("ignored.txt"), "ig\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "my message").unwrap();
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
    assert!(
        root.join("ignored.txt").exists(),
        "ignored file must not be stashed (no -a)"
    );
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "a\n");
    let detail = stash_detail(&ctx, 0).unwrap();
    assert_eq!(detail.message, "my message");
    assert_eq!(detail.branch.as_deref(), Some("main"));
    assert_eq!(detail.base.as_str(), head);
    assert!(detail.author_time > 0);
    assert!(detail.staged.is_empty());
    assert_eq!(detail.unstaged.len(), 1);
    assert_eq!(detail.unstaged[0].path, path("a.txt"));
    assert_eq!(detail.unstaged[0].kind, ChangeKind::Modified);
    assert_eq!(
        (detail.unstaged[0].additions, detail.unstaged[0].deletions),
        (Some(1), Some(1))
    );
    assert!(detail.untracked.is_empty());
    assert_eq!(
        pop_stash(&ctx, &detail.reference(), false).unwrap(),
        StashPopOutcome::Popped
    );
    std::fs::remove_file(root.join("ignored.txt")).ok();

    // Default message: subject prefix is stripped, branch is parsed.
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "").unwrap();
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
    let detail = stash_detail(&ctx, 0).unwrap();
    assert_eq!(detail.branch.as_deref(), Some("main"));
    assert!(
        !detail.message.starts_with("WIP on") && detail.message.contains("ignore"),
        "message: {:?}",
        detail.message
    );
    pop_stash(&ctx, &detail.reference(), false).unwrap();

    // Staged + unstaged: --staged stashes only the staged file (version-gated).
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("b.txt"), "unstaged\n").unwrap();
    if stash_staged_supported(&root) {
        let sha = create_stash(&ctx, StashCreateKind::StagedOnly, "only staged").unwrap();
        assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "a\n",
            "staged change stashed"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "unstaged\n",
            "unstaged change left in the work tree"
        );
        let detail = stash_detail(&ctx, 0).unwrap();
        assert_eq!(detail.staged.len(), 1);
        assert_eq!(detail.staged[0].path, path("a.txt"));
        assert!(detail.unstaged.is_empty());
        assert!(detail.untracked.is_empty());
        pop_stash(&ctx, &detail.reference(), true).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "staged\n"
        );
        let st = status(&ctx).unwrap();
        assert!(st.staged.iter().any(|change| change.path == path("a.txt")));
        assert!(
            st.unstaged
                .iter()
                .any(|change| change.path == path("b.txt"))
        );
    } else {
        let err = create_stash(&ctx, StashCreateKind::StagedOnly, "only staged").unwrap_err();
        assert!(err.to_string().contains("2.35"), "{err}");
    }

    // Staged-only refuses an unstaged-only tree.
    git_ok(&root, &["reset", "-q", "--hard"]);
    std::fs::write(root.join("a.txt"), "unstaged only\n").unwrap();
    if stash_staged_supported(&root) {
        let err = create_stash(&ctx, StashCreateKind::StagedOnly, "").unwrap_err();
        assert!(err.to_string().contains("nothing staged"), "{err}");
        assert!(stash_shas(&root).is_empty());
    }
}

#[test]
fn stash_detail_splits_staged_unstaged_and_untracked_parts() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let base = commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "a2\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("b.txt"), "b2\n").unwrap();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(root.join("dir/u.txt"), "u\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::IncludeUntracked, "parts").unwrap();

    let detail = stash_detail(&ctx, 0).unwrap();
    assert_eq!(detail.name, "stash@{0}");
    assert_eq!(detail.index, 0);
    assert_eq!(detail.sha, sha);
    assert_eq!(detail.message, "parts");
    assert_eq!(detail.branch.as_deref(), Some("main"));
    assert_eq!(detail.base.as_str(), base);
    assert!(detail.author_time > 0);

    assert_eq!(detail.staged.len(), 1);
    assert_eq!(detail.staged[0].path, path("a.txt"));
    assert_eq!(detail.staged[0].kind, ChangeKind::Modified);
    assert_eq!(
        (detail.staged[0].additions, detail.staged[0].deletions),
        (Some(1), Some(1))
    );
    assert_eq!(detail.unstaged.len(), 1);
    assert_eq!(detail.unstaged[0].path, path("b.txt"));
    assert_eq!(detail.unstaged[0].kind, ChangeKind::Modified);
    assert_eq!(detail.untracked.len(), 1);
    assert_eq!(detail.untracked[0].path, path("dir/u.txt"));
    assert_eq!(detail.untracked[0].kind, ChangeKind::Added);
    assert_eq!(detail.file_count(), 3);

    let untracked_commit = detail.untracked_commit.clone().expect("stash^3");
    assert_eq!(
        detail.diff_pair(StashPart::Staged),
        Some(DiffPair {
            old: DiffSide::Rev(detail.base.clone()),
            new: DiffSide::Rev(detail.index_commit.clone()),
        })
    );
    assert_eq!(
        detail.diff_pair(StashPart::Unstaged),
        Some(DiffPair {
            old: DiffSide::Rev(detail.index_commit.clone()),
            new: DiffSide::Rev(detail.sha.clone()),
        })
    );
    assert_eq!(
        detail.diff_pair(StashPart::Untracked),
        Some(DiffPair {
            old: DiffSide::Empty,
            new: DiffSide::Rev(untracked_commit),
        })
    );

    let staged = detail.diff_pair(StashPart::Staged).unwrap();
    assert_eq!(
        load_side(&root, &staged.old, &path("a.txt")).unwrap().bytes,
        b"a\n"
    );
    assert_eq!(
        load_side(&root, &staged.new, &path("a.txt")).unwrap().bytes,
        b"a2\n"
    );
    let unstaged = detail.diff_pair(StashPart::Unstaged).unwrap();
    assert_eq!(
        load_side(&root, &unstaged.old, &path("b.txt"))
            .unwrap()
            .bytes,
        b"b\n"
    );
    assert_eq!(
        load_side(&root, &unstaged.new, &path("b.txt"))
            .unwrap()
            .bytes,
        b"b2\n"
    );
    let untracked = detail.diff_pair(StashPart::Untracked).unwrap();
    assert_eq!(
        load_side(&root, &untracked.old, &path("dir/u.txt"))
            .unwrap()
            .bytes,
        b""
    );
    assert_eq!(
        load_side(&root, &untracked.new, &path("dir/u.txt"))
            .unwrap()
            .bytes,
        b"u\n"
    );

    // Unstaged-only stash: staged is empty, untracked absent.
    pop_stash(&ctx, &detail.reference(), true).unwrap();
    git_ok(&root, &["reset", "-q", "--hard"]);
    std::fs::write(root.join("b.txt"), "only unstaged\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "unstaged only").unwrap();
    let detail = stash_detail(&ctx, 0).unwrap();
    assert!(detail.staged.is_empty());
    assert_eq!(detail.unstaged.len(), 1);
    assert!(detail.untracked.is_empty());
    assert_eq!(detail.diff_pair(StashPart::Untracked), None);

    let err = stash_detail(&ctx, 7).unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");
}

#[test]
fn apply_and_pop_refuse_dirty_paths_the_stash_touches() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "dirty").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    std::fs::write(root.join("a.txt"), "local\n").unwrap();
    let before = status(&ctx).unwrap();
    let stash_before = stash_shas(&root);
    for outcome in [
        apply_stash(&ctx, &expected, false).unwrap_err(),
        pop_stash(&ctx, &expected, false).unwrap_err(),
    ] {
        let message = outcome.to_string();
        assert!(
            message.contains("local changes would be overwritten"),
            "{message}"
        );
        assert!(message.contains("a.txt"), "{message}");
    }
    assert_eq!(status(&ctx).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "local\n"
    );
    assert_eq!(stash_shas(&root), stash_before);
}

#[test]
fn apply_and_pop_refuse_untracked_collisions_before_restoring_anything() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("u1.txt"), "stash one\n").unwrap();
    std::fs::write(root.join("u2.txt"), "stash two\n").unwrap();
    create_stash(&ctx, StashCreateKind::IncludeUntracked, "untracked").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    std::fs::write(root.join("u1.txt"), "local\n").unwrap();
    let before = status(&ctx).unwrap();
    let stash_before = stash_shas(&root);
    for outcome in [
        apply_stash(&ctx, &expected, false).unwrap_err(),
        pop_stash(&ctx, &expected, false).unwrap_err(),
    ] {
        let message = outcome.to_string();
        assert!(message.contains("already exists"), "{message}");
        assert!(message.contains("u1.txt"), "{message}");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("u1.txt")).unwrap(),
        "local\n"
    );
    assert!(
        !root.join("u2.txt").exists(),
        "pre-refusal must not restore any untracked file"
    );
    assert_eq!(status(&ctx).unwrap(), before);
    assert_eq!(stash_shas(&root), stash_before);
}

#[test]
fn failed_apply_reports_partial_untracked_restore() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("u1"), "one\n").unwrap();
    std::fs::write(root.join("u2"), "two\n").unwrap();
    std::fs::write(root.join("u3"), "three\n").unwrap();
    create_stash(&ctx, StashCreateKind::IncludeUntracked, "partial").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // A directory at u1 does not intersect the exact touched path u1, so the
    // pre-check lets git run; git restores u2 and u3 before refusing u1.
    std::fs::create_dir_all(root.join("u1")).unwrap();
    std::fs::write(root.join("u1/local.txt"), "local\n").unwrap();
    let stash_before = stash_shas(&root);
    let err = apply_stash(&ctx, &expected, false).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("restored 2 untracked files before refusing"),
        "{message}"
    );
    assert!(message.contains("already exists"), "{message}");
    assert_eq!(
        std::fs::read_to_string(root.join("u1/local.txt")).unwrap(),
        "local\n"
    );
    assert!(root.join("u2").exists() && root.join("u3").exists());
    assert_eq!(stash_shas(&root), stash_before);
}

#[test]
fn apply_restores_clean_and_index_and_reports_conflicts() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("a.txt"), "worktree\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "index test").unwrap();
    let detail = stash_detail(&ctx, 0).unwrap();
    let expected = detail.reference();
    assert_eq!(
        expected,
        StashRef {
            index: 0,
            sha: sha.clone(),
        }
    );

    // Plain apply: both parts land as unstaged, stash is kept.
    assert_eq!(
        apply_stash(&ctx, &expected, false).unwrap(),
        StashApplyOutcome::Applied
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "worktree\n"
    );
    let st = status(&ctx).unwrap();
    assert!(st.staged.is_empty(), "plain apply leaves no staged state");
    assert!(
        st.unstaged
            .iter()
            .any(|change| change.path == path("a.txt"))
    );
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));

    // --index restores the staged blob and the work-tree change.
    git_ok(&root, &["reset", "-q", "--hard"]);
    assert_eq!(
        apply_stash(&ctx, &expected, true).unwrap(),
        StashApplyOutcome::Applied
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "worktree\n"
    );
    let st = status(&ctx).unwrap();
    assert!(st.staged.iter().any(|change| change.path == path("a.txt")));
    assert!(
        st.unstaged
            .iter()
            .any(|change| change.path == path("a.txt"))
    );
    let staged = git_ok(&root, &["show", ":a.txt"]);
    assert_eq!(staged, "staged\n");
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));

    // Conflict: the branch moved under the stash; unmerged paths are
    // reported and the stash stays in the list.
    git_ok(&root, &["reset", "-q", "--hard"]);
    std::fs::write(root.join("a.txt"), "moved\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "moved", 1_704_067_300);
    let outcome = apply_stash(&ctx, &expected, false).unwrap();
    match outcome {
        StashApplyOutcome::Conflicts { paths, stash_kept } => {
            assert_eq!(paths, vec![path("a.txt")]);
            assert!(stash_kept, "apply conflicts keep the stash");
        }
        other => panic!("expected conflicts, got {other:?}"),
    }
    assert!(status(&ctx).unwrap().conflicted.contains(&path("a.txt")));
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
}

#[cfg(unix)]
#[test]
fn apply_uses_the_expected_sha_when_the_index_shifts_before_applying() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "expected\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "expected").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // Dirty an unrelated path so the wrapper's racing push has something to
    // stash right before `stash apply` runs.
    std::fs::write(root.join("b.txt"), "race\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "apply", "race");
    let outcome = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        apply_stash(&ctx, &expected, false).unwrap()
    };
    assert_eq!(outcome, StashApplyOutcome::Applied);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "expected\n",
        "the confirmed stash must be applied, not the shifted stash@{{0}}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "b\n",
        "the racing stash must not be applied"
    );
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 2, "both stashes stay after apply: {shas:?}");
    assert!(shas.contains(&sha.as_str().to_string()));
}

#[test]
fn apply_and_pop_refuse_when_conflicts_already_exist() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "conflict").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    std::fs::write(root.join("a.txt"), "moved\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "moved", 1_704_067_300);

    let outcome = apply_stash(&ctx, &expected, false).unwrap();
    assert!(
        matches!(
            outcome,
            StashApplyOutcome::Conflicts { ref paths, stash_kept: true }
                if paths.as_slice() == [path("a.txt")]
        ),
        "{outcome:?}"
    );
    let conflicted_status = status(&ctx).unwrap();
    assert!(conflicted_status.conflicted.contains(&path("a.txt")));
    let stash_before = stash_shas(&root);

    let err = apply_stash(&ctx, &expected, false).unwrap_err();
    assert!(
        err.to_string().contains("resolve existing conflicts first"),
        "{err}"
    );
    assert_eq!(
        status(&ctx).unwrap(),
        conflicted_status,
        "refused apply must write nothing"
    );
    assert_eq!(stash_shas(&root), stash_before);

    let err = pop_stash(&ctx, &expected, false).unwrap_err();
    assert!(
        err.to_string().contains("resolve existing conflicts first"),
        "{err}"
    );
    assert_eq!(
        status(&ctx).unwrap(),
        conflicted_status,
        "refused pop must write nothing"
    );
    assert_eq!(stash_shas(&root), stash_before);
}

#[test]
fn pop_drops_only_on_clean_apply_and_keeps_stash_on_conflict() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    // Clean pop drops the stash.
    std::fs::write(root.join("a.txt"), "clean\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "clean").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();
    assert_eq!(
        pop_stash(&ctx, &expected, false).unwrap(),
        StashPopOutcome::Popped
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "clean\n"
    );
    assert!(stash_shas(&root).is_empty());

    // Clean pop with --index restores staged state too.
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    std::fs::write(root.join("a.txt"), "worktree\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "with index").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();
    assert_eq!(
        pop_stash(&ctx, &expected, true).unwrap(),
        StashPopOutcome::Popped
    );
    let st = status(&ctx).unwrap();
    assert!(st.staged.iter().any(|change| change.path == path("a.txt")));
    assert!(
        st.unstaged
            .iter()
            .any(|change| change.path == path("a.txt"))
    );
    assert!(stash_shas(&root).is_empty());

    // Conflict: pop keeps the stash and reports unmerged paths.
    git_ok(&root, &["reset", "-q", "--hard"]);
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "conflict").unwrap();
    std::fs::write(root.join("a.txt"), "moved\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "moved", 1_704_067_300);
    let expected = StashRef {
        index: 0,
        sha: sha.clone(),
    };
    match pop_stash(&ctx, &expected, false).unwrap() {
        StashPopOutcome::Conflicts { paths, stash_kept } => {
            assert_eq!(paths, vec![path("a.txt")]);
            assert!(stash_kept, "pop conflicts keep the stash");
        }
        other => panic!("expected conflicts, got {other:?}"),
    }
    assert!(status(&ctx).unwrap().conflicted.contains(&path("a.txt")));
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
}

#[test]
fn drop_refuses_when_indices_shift_and_drops_only_the_verified_entry() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let sha_one = create_stash(&ctx, StashCreateKind::Tracked, "one").unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let sha_two = create_stash(&ctx, StashCreateKind::Tracked, "two").unwrap();
    assert_eq!(
        stash_shas(&root),
        vec![sha_two.as_str().to_string(), sha_one.as_str().to_string()]
    );

    // Confirmed entry: stash@{1} = sha_one. A terminal stash shifts indices.
    std::fs::write(root.join("a.txt"), "three\n").unwrap();
    git_ok(&root, &["stash", "push", "-q", "-m", "three"]);
    let sha_three = rev_parse(&root, "stash@{0}").unwrap();
    let confirmed = StashRef {
        index: 1,
        sha: sha_one.clone(),
    };
    let err = drop_stash(&ctx, &confirmed).unwrap_err();
    assert!(err.to_string().contains("confirm again"), "{err}");
    assert_eq!(
        stash_shas(&root),
        vec![
            sha_three.clone(),
            sha_two.as_str().to_string(),
            sha_one.as_str().to_string(),
        ],
        "refused drop must write nothing"
    );

    // Re-resolved reference points at index 2 and drops the right entry.
    let resolved = stash_detail(&ctx, 2).unwrap().reference();
    assert_eq!(
        resolved,
        StashRef {
            index: 2,
            sha: sha_one.clone(),
        }
    );
    drop_stash(&ctx, &resolved).unwrap();
    assert_eq!(
        stash_shas(&root),
        vec![sha_three, sha_two.as_str().to_string()]
    );
}

#[cfg(unix)]
#[test]
fn drop_restores_the_stash_a_race_dropped_and_reports_nothing_lost() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "one").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // A racing terminal stash arrives after the snapshot and before the drop:
    // stash@{0} now points at the racing stash, so drop removes the wrong
    // entry. The drop restores it and reports the race.
    std::fs::write(root.join("a.txt"), "race\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "drop", "race");
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        drop_stash(&ctx, &expected).expect_err("wrong-stash drop must be reported")
    };
    let message = err.to_string();
    assert!(
        message.contains("a new stash arrived while dropping; nothing was lost, confirm again"),
        "{message}"
    );
    assert!(
        message.contains("put it back at the top of the list (stash@{0})"),
        "{message}"
    );
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 2, "both stashes must survive: {shas:?}");
    assert!(
        shas.contains(&sha.as_str().to_string()),
        "the confirmed stash was not dropped: {shas:?}"
    );
    assert!(
        stash_subjects(&root)
            .iter()
            .any(|subject| subject.contains("race")),
        "the racing stash must be restored with its subject: {:?}",
        stash_subjects(&root)
    );
}

#[cfg(unix)]
#[test]
fn pop_finds_and_drops_the_applied_stash_after_the_index_shifts() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "expected\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "expected").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // A racing push lands just before `stash apply`: the apply by SHA
    // succeeds, but the confirmed stash moved to stash@{1}.
    std::fs::write(root.join("b.txt"), "race\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "apply", "race");
    let outcome = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        pop_stash(&ctx, &expected, false)
    };
    assert_eq!(outcome.unwrap(), StashPopOutcome::Popped);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "expected\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "b\n",
        "the racing stash must not be applied"
    );
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 1, "only the racing stash remains: {shas:?}");
    assert!(!shas.contains(&sha.as_str().to_string()));
    assert!(
        stash_subjects(&root)
            .iter()
            .any(|subject| subject.contains("race")),
        "{:?}",
        stash_subjects(&root)
    );
}

#[cfg(unix)]
#[test]
fn pop_reports_when_the_applied_stash_was_already_removed() {
    use std::os::unix::fs::PermissionsExt;

    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "expected\n").unwrap();
    create_stash(&ctx, StashCreateKind::Tracked, "expected").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    let real_git = real_git_path();
    let fake = tmp.path().join("fake-git-removes-after-apply");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nrepo=''\nprev=''\nis_apply=0\nsaw_stash=0\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-C\" ]; then repo=\"$a\"; fi\n  if [ \"$a\" = \"stash\" ]; then saw_stash=1; fi\n  if [ \"$saw_stash\" = 1 ] && [ \"$a\" = \"apply\" ]; then is_apply=1; fi\n  prev=\"$a\"\ndone\nif [ \"$is_apply\" = 1 ]; then\n  '{real_git}' \"$@\" || exit $?\n  '{real_git}' -C \"$repo\" stash drop -q >/dev/null 2>&1\n  exit 0\nfi\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        pop_stash(&ctx, &expected, false).expect_err("already removed must be reported")
    };
    let message = err.to_string();
    assert!(
        message.contains("changes applied; the stash entry was already removed"),
        "{message}"
    );
    assert!(!message.contains("confirm again"), "{message}");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "expected\n"
    );
    assert!(stash_shas(&root).is_empty());
}

#[cfg(unix)]
#[test]
fn pop_reports_a_drop_race_after_apply_without_confirm_again() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "expected\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "expected").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // The apply succeeds cleanly; a racing push then lands between the fresh
    // snapshot and the drop, so the wrong entry is dropped and restored.
    std::fs::write(root.join("b.txt"), "race\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "drop", "race");
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        pop_stash(&ctx, &expected, false).expect_err("drop race must be reported")
    };
    let message = err.to_string();
    assert!(
        message.contains("changes applied; dropping the stash entry failed:"),
        "{message}"
    );
    assert!(message.contains("nothing was lost"), "{message}");
    assert!(
        message.contains("put it back at the top of the list (stash@{0})"),
        "{message}"
    );
    assert!(!message.contains("confirm again"), "{message}");
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 2, "both stashes must survive: {shas:?}");
    assert!(shas.contains(&sha.as_str().to_string()));
}
#[cfg(unix)]
#[test]
fn drop_restores_the_shifted_neighbour_when_the_index_moves() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let sha_one = create_stash(&ctx, StashCreateKind::Tracked, "one").unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let sha_two = create_stash(&ctx, StashCreateKind::Tracked, "two").unwrap();
    let expected = stash_detail(&ctx, 1).unwrap().reference();

    // The confirmed entry is stash@{1} (one). A racing push shifts the index
    // so the drop removes the neighbour (two); it must be restored too.
    std::fs::write(root.join("a.txt"), "race\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "drop", "race");
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        drop_stash(&ctx, &expected).expect_err("wrong-stash drop must be reported")
    };
    assert!(
        err.to_string()
            .contains("a new stash arrived while dropping; nothing was lost, confirm again"),
        "{err}"
    );
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 3, "all stashes must survive: {shas:?}");
    for sha in [&sha_one, &sha_two] {
        assert!(
            shas.contains(&sha.as_str().to_string()),
            "stash {sha} missing: {shas:?}"
        );
    }
    assert!(
        stash_subjects(&root)
            .iter()
            .any(|subject| subject.contains("race")),
        "racing stash missing: {:?}",
        stash_subjects(&root)
    );
}

#[cfg(unix)]
#[test]
fn drop_reports_the_store_command_when_restore_fails() {
    use std::os::unix::fs::PermissionsExt;

    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "one").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    std::fs::write(root.join("a.txt"), "race\n").unwrap();
    let real_git = real_git_path();
    let fake = tmp.path().join("fake-git-store-fails");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nrepo=''\nprev=''\nis_drop=0\nis_store=0\nsaw_stash=0\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-C\" ]; then repo=\"$a\"; fi\n  if [ \"$a\" = \"stash\" ]; then saw_stash=1; fi\n  if [ \"$saw_stash\" = 1 ] && [ \"$a\" = \"drop\" ]; then is_drop=1; fi\n  if [ \"$saw_stash\" = 1 ] && [ \"$a\" = \"store\" ]; then is_store=1; fi\n  prev=\"$a\"\ndone\nif [ \"$is_store\" = 1 ]; then exit 1; fi\nif [ \"$is_drop\" = 1 ]; then\n  '{real_git}' -C \"$repo\" stash push -q -m race >/dev/null 2>&1\nfi\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        drop_stash(&ctx, &expected).expect_err("failed restore must be reported")
    };
    let message = err.to_string();
    assert!(
        message.contains("git stash store -m 'On main: race' "),
        "{message}"
    );
    let sha_part = message
        .split("git stash store -m 'On main: race' ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("");
    assert_eq!(sha_part.len(), 40, "full dropped SHA expected: {message}");
    assert!(
        sha_part.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{message}"
    );
    assert_eq!(stash_shas(&root), vec![sha.as_str().to_string()]);
}

#[test]
fn branch_from_stash_validates_names_and_creates_the_branch() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let base = commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "branch me").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    let err = branch_from_stash(&ctx, "bad name", &expected).unwrap_err();
    assert!(err.to_string().contains("invalid branch name"), "{err}");
    let err = branch_from_stash(&ctx, "main", &expected).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));

    branch_from_stash(&ctx, "from-stash", &expected).unwrap();
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "from-stash"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "stashed\n"
    );
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(base.as_str()));
    assert!(
        stash_shas(&root).is_empty(),
        "git stash branch drops the stash"
    );
}

#[cfg(unix)]
#[test]
fn branch_from_stash_drops_by_sha_after_the_index_shifts() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let base = commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "branch race").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // A racing push lands just before `stash apply`: the apply by SHA
    // succeeds, and the confirmed stash must still be dropped from its new
    // index while the racing stash survives.
    std::fs::write(root.join("b.txt"), "dirty\n").unwrap();
    let fake = git_wrapper_pushing_before_stash_command(tmp.path(), "apply", "race");
    {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        branch_from_stash(&ctx, "from-stash", &expected).unwrap();
    }
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "from-stash"
    );
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(base.as_str()));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "stashed\n"
    );
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 1, "only the racing stash remains: {shas:?}");
    assert!(!shas.contains(&sha.as_str().to_string()));
    assert!(
        stash_subjects(&root)
            .iter()
            .any(|subject| subject.contains("race")),
        "{:?}",
        stash_subjects(&root)
    );
}
#[cfg(unix)]
#[test]
fn branch_from_stash_switches_applies_and_restores_the_stash_a_race_dropped() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let base = commit_file(&root, "b.txt", "b\n", "second", 1_704_067_260);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "branch race").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();
    // Dirty the work tree so the wrapper's stash push has something to save
    // whether it intercepts the old `stash branch` or the new `stash drop`.
    std::fs::write(root.join("b.txt"), "dirty\n").unwrap();

    let fake = git_wrapper_pushing_before_stash_any(tmp.path(), &["branch", "drop"], "race");
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        branch_from_stash(&ctx, "from-stash", &expected)
            .expect_err("racing drop must be reported, not silently lost")
    };
    let message = err.to_string();
    assert!(
        message.contains("branch `from-stash` was created and checked out; the stash was kept"),
        "{message}"
    );
    assert!(
        message.contains("changes applied; dropping the stash entry failed:"),
        "{message}"
    );
    assert!(
        message.contains("put it back at the top of the list (stash@{0})"),
        "{message}"
    );
    assert!(!message.contains("confirm again"), "{message}");
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "from-stash"
    );
    assert_eq!(rev_parse(&root, "HEAD").as_deref(), Some(base.as_str()));
    let shas = stash_shas(&root);
    assert_eq!(shas.len(), 2, "both stashes must survive: {shas:?}");
    assert!(
        shas.contains(&sha.as_str().to_string()),
        "the confirmed stash must survive: {shas:?}"
    );
    assert!(
        stash_subjects(&root)
            .iter()
            .any(|subject| subject.contains("race")),
        "racing stash missing: {:?}",
        stash_subjects(&root)
    );
}

#[test]
fn branch_from_stash_refuses_dirty_touched_paths_before_switching() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "branch conflict").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // A local change on the stashed path is refused before switch -c, so no
    // branch is created and the stash stays.
    std::fs::write(root.join("a.txt"), "local\n").unwrap();
    let err = branch_from_stash(&ctx, "from-stash", &expected).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("local changes would be overwritten"),
        "{message}"
    );
    assert!(message.contains("a.txt"), "{message}");
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
    assert!(rev_parse(&root, "refs/heads/from-stash").is_none());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "local\n"
    );
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
}

#[test]
fn branch_from_stash_refuses_existing_conflicts_before_switching() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "conflict").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();
    std::fs::write(root.join("a.txt"), "moved\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "moved", 1_704_067_300);
    let outcome = apply_stash(&ctx, &expected, false).unwrap();
    assert!(matches!(outcome, StashApplyOutcome::Conflicts { .. }));

    let err = branch_from_stash(&ctx, "from-stash", &expected).unwrap_err();
    assert!(
        err.to_string().contains("resolve existing conflicts first"),
        "{err}"
    );
    assert!(rev_parse(&root, "refs/heads/from-stash").is_none());
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
}

#[cfg(unix)]
#[test]
fn branch_from_stash_wraps_post_switch_apply_failures() {
    use std::os::unix::fs::PermissionsExt;

    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "branch fail").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    let real_git = real_git_path();
    let fake = tmp.path().join("fake-git-apply-fails");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nis_apply=0\nsaw_stash=0\nfor a in \"$@\"; do\n  if [ \"$a\" = \"stash\" ]; then saw_stash=1; fi\n  if [ \"$saw_stash\" = 1 ] && [ \"$a\" = \"apply\" ]; then is_apply=1; fi\ndone\nif [ \"$is_apply\" = 1 ]; then\n  echo 'apply boom' >&2\n  exit 1\nfi\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = {
        let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        branch_from_stash(&ctx, "from-stash", &expected).expect_err("apply failure must surface")
    };
    let message = err.to_string();
    assert!(
        message.contains("branch `from-stash` was created and checked out; the stash was kept"),
        "{message}"
    );
    assert!(message.contains("apply boom"), "{message}");
    assert_eq!(
        git_ok(&root, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "from-stash"
    );
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
}

#[test]
fn stash_writes_refuse_during_an_in_progress_operation() {
    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    let sha = create_stash(&ctx, StashCreateKind::Tracked, "stash").unwrap();
    let expected = stash_detail(&ctx, 0).unwrap().reference();

    // Leave a real merge conflict in the repository.
    git_ok(&root, &["checkout", "-q", "-b", "other"]);
    std::fs::write(root.join("a.txt"), "other\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "other", 1_704_067_300);
    git_ok(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "main\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    commit_at(&root, "main", 1_704_067_360);
    let out = git_raw(&root, &["merge", "--no-edit", "other"]);
    assert!(!out.status.success());
    assert!(detect(&ctx).is_some(), "merge conflict state expected");

    for (label, err) in [
        (
            "create",
            create_stash(&ctx, StashCreateKind::Tracked, "x").unwrap_err(),
        ),
        ("apply", apply_stash(&ctx, &expected, false).unwrap_err()),
        ("pop", pop_stash(&ctx, &expected, false).unwrap_err()),
        ("drop", drop_stash(&ctx, &expected).unwrap_err()),
        (
            "branch",
            branch_from_stash(&ctx, "from-stash", &expected).unwrap_err(),
        ),
    ] {
        assert!(err.to_string().contains("in progress"), "{label}: {err}");
    }
    assert_eq!(rev_parse(&root, "stash@{0}").as_deref(), Some(sha.as_str()));
    assert!(rev_parse(&root, "refs/heads/from-stash").is_none());
}

#[cfg(unix)]
#[test]
fn staged_only_is_hidden_below_git_2_35() {
    use std::os::unix::fs::PermissionsExt;

    if !git_available() {
        return;
    }
    let _isolated = isolated();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);

    let real_git = real_git_path();
    let old = tmp.path().join("git-old");
    std::fs::write(
        &old,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--version\" ]; then echo 'git version 2.34.1'; exit 0; fi\ndone\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    let new = tmp.path().join("git-new");
    std::fs::write(
        &new,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--version\" ]; then echo 'git version 2.35.1 (Apple Git-150)'; exit 0; fi\ndone\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();

    {
        let _env = EnvGuard::set(GIT_BIN_ENV, old.to_str().unwrap());
        assert!(!stash_staged_supported(&root));
        let err = create_stash(&ctx, StashCreateKind::StagedOnly, "staged").unwrap_err();
        assert!(err.to_string().contains("2.35"), "{err}");
        assert!(stash_shas(&root).is_empty(), "refusal writes nothing");
        assert!(
            status(&ctx)
                .unwrap()
                .staged
                .iter()
                .any(|c| c.path == path("a.txt"))
        );
    }
    {
        let _env = EnvGuard::set(GIT_BIN_ENV, new.to_str().unwrap());
        assert!(stash_staged_supported(&root));
    }
}
