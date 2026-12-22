mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::patch::{
    LineRef, PatchOp, PatchSource, STALE_MESSAGE, WholeFileReason, apply_selection, build_patch,
    load_patch, parse_diff,
};
use rex_explorer_core::git::repo::{RepoPath, discover};
use rex_explorer_core::git::status::{ChangeKind, status};
use std::path::Path;
use std::process::Command;

struct Isolated {
    _lock: std::sync::MutexGuard<'static, ()>,
    _global: EnvGuard,
    _system: EnvGuard,
}

fn isolate() -> Isolated {
    Isolated {
        _lock: env_lock(),
        _global: EnvGuard::set("GIT_CONFIG_GLOBAL", "/dev/null"),
        _system: EnvGuard::set("GIT_CONFIG_NOSYSTEM", "1"),
    }
}

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn path(raw: &str) -> RepoPath {
    RepoPath::new(raw).unwrap()
}

fn init_repo(dir: &Path) {
    init_empty_repo(dir);
    git_ok(dir, &["config", "core.autocrlf", "false"]);
    git_ok(dir, &["config", "core.safecrlf", "false"]);
}

fn git_cfg(dir: &Path, autocrlf: bool, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            &format!("core.autocrlf={autocrlf}"),
            "-c",
            "core.safecrlf=false",
        ])
        .args(args)
        .output()
        .expect("git spawns");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn index_content(root: &Path, file: &str) -> String {
    git_ok(root, &["show", &format!(":{file}")])
}

fn changed_lines_for_hunk(
    parsed: &rex_explorer_core::git::patch::ParsedDiff,
    hunk: usize,
) -> Vec<LineRef> {
    parsed.hunks[hunk]
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.is_change())
        .map(|(line, _)| LineRef { hunk, line })
        .collect()
}

fn line_ref(
    parsed: &rex_explorer_core::git::patch::ParsedDiff,
    hunk: usize,
    origin: char,
    text: &str,
) -> LineRef {
    let line = parsed.hunks[hunk]
        .lines
        .iter()
        .position(|line| line.origin == origin && line.text_lossy() == text)
        .unwrap_or_else(|| panic!("missing {origin}{text:?} in hunk {hunk}: {parsed:?}"));
    LineRef { hunk, line }
}

fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|n| format!("line{n:02}\n"))
        .collect::<String>()
}

fn replace_line(content: &str, line_no: usize, replacement: &str) -> String {
    content
        .lines()
        .enumerate()
        .map(|(index, line)| {
            if index + 1 == line_no {
                replacement.to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[test]
fn stage_unstage_discard_one_hunk_of_three() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    let base = numbered_lines(30);
    commit_file(&root, "f.txt", &base, "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    let work = replace_line(
        &replace_line(
            &replace_line(&base, 2, "line02 changed"),
            15,
            "line15 changed",
        ),
        28,
        "line28 changed",
    );
    std::fs::write(root.join("f.txt"), &work).unwrap();

    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(unstaged.parsed.hunks.len(), 3, "three separated hunks");
    let hunk1 = changed_lines_for_hunk(&unstaged.parsed, 1);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &hunk1, &unstaged.hash).unwrap();
    let only_middle = replace_line(&base, 15, "line15 changed");
    assert_eq!(
        index_content(&root, "f.txt"),
        only_middle,
        "only hunk 1 staged"
    );
    assert_eq!(std::fs::read_to_string(root.join("f.txt")).unwrap(), work);
    assert_eq!(git_ok(&root, &["show", "HEAD:f.txt"]), base);

    let staged = load_patch(&root, PatchSource::Staged, &path("f.txt")).unwrap();
    assert_eq!(staged.parsed.hunks.len(), 1);
    let staged_hunk = changed_lines_for_hunk(&staged.parsed, 0);
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Unstage,
        &staged_hunk,
        &staged.hash,
    )
    .unwrap();
    assert_eq!(
        index_content(&root, "f.txt"),
        base,
        "hunk unstage restores HEAD"
    );
    assert_eq!(std::fs::read_to_string(root.join("f.txt")).unwrap(), work);

    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let hunk1 = changed_lines_for_hunk(&unstaged.parsed, 1);
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Discard,
        &hunk1,
        &unstaged.hash,
    )
    .unwrap();
    let expected_work = replace_line(
        &replace_line(&base, 2, "line02 changed"),
        28,
        "line28 changed",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        expected_work,
        "discard hunk only removes the middle change"
    );
    assert_eq!(
        index_content(&root, "f.txt"),
        base,
        "discard leaves the index alone"
    );
}

#[test]
fn select_two_of_five_mixed_lines_stages_exact_index() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    let base = "anchor\nx\ny\nz\nw\nanchor2\n";
    commit_file(&root, "f.txt", base, "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "anchor\nX\ny\nZ\nw\nNEW\nanchor2\n").unwrap();
    let ctx = discover(&root).unwrap();

    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(patch.parsed.hunks.len(), 1);
    let selected = vec![
        line_ref(&patch.parsed, 0, '-', "x"),
        line_ref(&patch.parsed, 0, '+', "Z"),
    ];
    let patch_bytes = build_patch(&patch.parsed, &selected).unwrap();
    let patch_text = String::from_utf8_lossy(&patch_bytes);
    assert!(patch_text.contains("@@ -1,6 +1,6 @@"), "{patch_text}");
    assert!(
        patch_text.contains(" z\n"),
        "unselected -z becomes context: {patch_text}"
    );
    assert!(patch_text.contains("+Z\n"), "{patch_text}");
    assert!(patch_text.contains("-x\n"), "{patch_text}");
    assert!(!patch_text.contains("-z\n"), "{patch_text}");
    assert!(!patch_text.contains("+X\n"), "{patch_text}");
    assert!(!patch_text.contains("+NEW\n"), "{patch_text}");

    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &selected, &patch.hash).unwrap();
    assert_eq!(
        index_content(&root, "f.txt"),
        "anchor\ny\nz\nZ\nw\nanchor2\n"
    );
    let st = status(&ctx).unwrap();
    assert_eq!(st.staged.len(), 1);
    assert_eq!(st.unstaged.len(), 1, "rest remains unstaged");
}

#[test]
fn no_newline_at_eof_whole_hunk_and_partial_line_selection() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    // Whole-hunk staging of a newline-only change.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "alpha\nbeta", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "alpha\nbeta\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(patch.parsed.hunks.len(), 1);
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "alpha\nbeta\n");

    // Partial selection with a missing-final-newline old side and selected
    // appended lines: the kept old line gains a newline in the new file.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "alpha\nbeta", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "alpha\nbeta\ngamma").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(patch.parsed.hunks.len(), 1);
    let gamma = line_ref(&patch.parsed, 0, '+', "gamma");
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &[gamma], &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "alpha\nbeta\ngamma");

    // Selected removal of a line without a final newline.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "alpha\nbeta", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "alpha\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let removed = line_ref(&patch.parsed, 0, '-', "beta");
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Stage,
        &[removed],
        &patch.hash,
    )
    .unwrap();
    assert_eq!(index_content(&root, "f.txt"), "alpha\n");
}

#[test]
fn crlf_files_with_autocrlf_false_and_true() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    // core.autocrlf=false: blobs keep CRLF as-is.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    git_cfg(&root, false, &["config", "core.autocrlf", "false"]);
    let base = "one\r\ntwo\r\nthree\r\n";
    std::fs::write(root.join("f.txt"), base).unwrap();
    git_cfg(&root, false, &["add", "f.txt"]);
    git_cfg(&root, false, &["commit", "-q", "-m", "init"]);
    let updated = "one\r\nTWO\r\nthree\r\n";
    std::fs::write(root.join("f.txt"), updated).unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(patch.parsed.hunks.len(), 1);
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), updated);

    // core.autocrlf=true: the index keeps LF while the worktree stays CRLF.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    git_cfg(&root, true, &["config", "core.autocrlf", "true"]);
    std::fs::write(root.join("f.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
    git_cfg(&root, true, &["add", "f.txt"]);
    git_cfg(&root, true, &["commit", "-q", "-m", "init"]);
    assert_eq!(index_content(&root, "f.txt"), "one\ntwo\nthree\n");
    std::fs::write(root.join("f.txt"), "one\r\nTWO\r\nthree\r\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "one\nTWO\nthree\n");
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "one\r\nTWO\r\nthree\r\n"
    );
}

#[test]
fn tab_and_space_only_changes_stage_cleanly() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\n    b\nc\n", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "a\n\tb\nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "a\n\tb\nc\n");
}

#[test]
fn stale_diff_hash_aborts_without_changing_anything() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);

    std::fs::write(root.join("f.txt"), "a\nB changed again\nc\n").unwrap();
    let err = apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash)
        .expect_err("stale selection must abort");
    assert!(err.to_string().contains(STALE_MESSAGE), "{err}");
    assert_eq!(index_content(&root, "f.txt"), "a\nb\nc\n");
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "a\nB changed again\nc\n"
    );
}

#[cfg(unix)]
fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

#[cfg(unix)]
#[test]
fn apply_check_failure_surfaces_git_message_and_changes_nothing() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);

    let real_git = {
        let out = Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = --check ]; then\n    printf 'error: patch failed: f.txt:1\\nerror: f.txt: patch does not apply\\n' >&2\n    exit 1\n  fi\ndone\nexec '{real_git}' \"$@\"\n"
        ),
    );
    let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let err = apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash)
        .expect_err("check failure must surface");
    let message = err.to_string();
    assert!(message.contains("patch failed"), "{message}");
    assert_eq!(index_content(&root, "f.txt"), "a\nb\nc\n");
}

#[test]
fn whole_file_reasons_for_binary_mode_rename_submodule_and_large() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);

    // Binary.
    std::fs::write(root.join("bin.dat"), b"a\0b\n").unwrap();
    git_ok(&root, &["add", "bin.dat"]);
    commit_at(&root, "init", 1_704_067_200);
    std::fs::write(root.join("bin.dat"), b"a\0c\n").unwrap();
    let binary = load_patch(&root, PatchSource::Unstaged, &path("bin.dat")).unwrap();
    assert_eq!(binary.parsed.whole_file, Some(WholeFileReason::Binary));
    let err = build_patch(&binary.parsed, &[LineRef { hunk: 0, line: 0 }]).unwrap_err();
    assert!(err.to_string().contains("binary file"), "{err}");

    // Mode-only (unix permissions).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(root.join("script.sh"), "#!/bin/sh\n").unwrap();
        git_ok(&root, &["add", "script.sh"]);
        commit_at(&root, "script", 1_704_067_260);
        let mode = std::fs::metadata(root.join("script.sh"))
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(
            root.join("script.sh"),
            std::fs::Permissions::from_mode(mode | 0o111),
        )
        .unwrap();
        let mode_patch = load_patch(&root, PatchSource::Unstaged, &path("script.sh")).unwrap();
        assert_eq!(
            mode_patch.parsed.whole_file,
            Some(WholeFileReason::ModeOnly)
        );
    }

    // Rename/copy.
    std::fs::write(root.join("old.txt"), "same\n").unwrap();
    git_ok(&root, &["add", "old.txt"]);
    commit_at(&root, "rename base", 1_704_067_320);
    git_ok(&root, &["mv", "old.txt", "new.txt"]);
    let ctx = discover(&root).unwrap();
    let st = status(&ctx).unwrap();
    let renamed = st
        .staged
        .iter()
        .find(|change| change.path == path("new.txt"))
        .expect("rename is staged");
    assert_eq!(renamed.kind, ChangeKind::Renamed);
    assert_eq!(renamed.old_path, Some(path("old.txt")));
    let err = apply_selection(
        &ctx,
        &path("new.txt"),
        PatchOp::Unstage,
        &[LineRef { hunk: 0, line: 0 }],
        "hash",
    )
    .expect_err("rename must refuse hunk actions");
    assert!(err.to_string().contains("rename/copy"), "{err}");
    assert!(
        WholeFileReason::RenameOrCopy
            .message()
            .contains("stage the whole file")
    );

    // Submodule headers/body.
    let synthetic = b"diff --git a/sub b/sub\nindex 1111111..2222222 160000\n--- a/sub\n+++ b/sub\n@@ -1 +1 @@\n-Subproject commit 1111111111111111111111111111111111111111\n+Subproject commit 2222222222222222222222222222222222222222\n";
    let parsed = parse_diff(synthetic).unwrap();
    assert_eq!(parsed.whole_file, Some(WholeFileReason::Submodule));

    // Large diff over the 64 KiB cap.
    let big_old = format!("{}\n", "a".repeat(70_000));
    let big_new = format!("{}\n", "b".repeat(70_000));
    std::fs::write(root.join("big.txt"), &big_old).unwrap();
    git_ok(&root, &["add", "big.txt"]);
    commit_at(&root, "big", 1_704_067_380);
    std::fs::write(root.join("big.txt"), &big_new).unwrap();
    let large = load_patch(&root, PatchSource::Unstaged, &path("big.txt")).unwrap();
    assert!(large.truncated);
    assert_eq!(large.parsed.whole_file, Some(WholeFileReason::Large));
}

#[test]
fn untracked_and_conflicted_paths_refuse_hunk_actions() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "c.txt", "base\n", "init", 1_704_067_200);
    let ctx = discover(&root).unwrap();

    std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
    let err = apply_selection(
        &ctx,
        &path("u.txt"),
        PatchOp::Stage,
        &[LineRef { hunk: 0, line: 0 }],
        "hash",
    )
    .expect_err("untracked path must be refused");
    assert!(err.to_string().contains("untracked"), "{err}");

    git_ok(&root, &["checkout", "-q", "-b", "side"]);
    std::fs::write(root.join("c.txt"), "side\n").unwrap();
    git_ok(&root, &["add", "c.txt"]);
    commit_at(&root, "side", 1_704_067_260);
    git_ok(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("c.txt"), "main\n").unwrap();
    git_ok(&root, &["add", "c.txt"]);
    commit_at(&root, "main", 1_704_067_320);
    let merge = git_raw(&root, &["merge", "side"]);
    assert!(!merge.status.success(), "merge must conflict");
    let err = apply_selection(
        &ctx,
        &path("c.txt"),
        PatchOp::Stage,
        &[LineRef { hunk: 0, line: 0 }],
        "hash",
    )
    .expect_err("conflicted path must be refused");
    assert!(err.to_string().contains("conflicted"), "{err}");
}
