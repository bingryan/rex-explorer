mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::patch::{
    LineRef, PatchDirection, PatchOp, PatchSource, STALE_MESSAGE, WholeFileReason,
    apply_mode_change, apply_selection, build_patch, load_patch, parse_diff,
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

#[cfg(unix)]
fn index_mode(root: &Path, file: &str) -> String {
    git_ok(root, &["ls-files", "--stage", "--", file])
        .split_whitespace()
        .next()
        .expect("ls-files --stage has a mode")
        .to_string()
}

#[cfg(unix)]
fn chmod_worktree(file: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn worktree_is_executable(root: &Path, file: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(root.join(file))
        .unwrap()
        .permissions()
        .mode()
        & 0o111
        != 0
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
    let patch_bytes = build_patch(&patch.parsed, &selected, PatchDirection::Forward).unwrap();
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
    let err = build_patch(
        &binary.parsed,
        &[LineRef { hunk: 0, line: 0 }],
        PatchDirection::Forward,
    )
    .unwrap_err();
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

fn repo_with_file(
    base: &str,
    work: &str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    rex_explorer_core::git::repo::RepositoryContext,
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", base, "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), work).unwrap();
    let ctx = discover(&root).unwrap();
    (tmp, root, ctx)
}

#[cfg(unix)]
fn git_p_edit(root: &Path, args: &[&str], edit_body: &str, input: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    let helper = tempfile::tempdir().unwrap();
    let body_path = helper.path().join("hunk.txt");
    std::fs::write(&body_path, edit_body).unwrap();
    let script = helper.path().join("editor.sh");
    write_script(
        &script,
        &format!("#!/bin/sh\ncp '{}' \"$1\"\n", body_path.display()),
    );
    let mut child = Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_EDITOR", &script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git spawns");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

type EditCase<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);

#[test]
fn partial_stage_matches_git_add_p_for_plus_minus_and_mixed() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nx\ny\nz\nw\nend\n";
    let work = "a\nX\ny\nZ\nw\nNEW\nend\n";
    let cases: [EditCase; 3] = [
        (
            "plus",
            &[("+", "Z")],
            "@@ -1,6 +1,7 @@\n a\n x\n y\n z\n+Z\n w\n end\n",
        ),
        (
            "minus",
            &[("-", "z")],
            "@@ -1,6 +1,5 @@\n a\n x\n y\n-z\n w\n end\n",
        ),
        (
            "mixed",
            &[("-", "x"), ("+", "Z")],
            "@@ -1,6 +1,6 @@\n a\n-x\n y\n z\n+Z\n w\n end\n",
        ),
    ];
    for (label, specs, edit) in cases {
        let (git_tmp, git_root, _) = repo_with_file(base, work);
        git_p_edit(&git_root, &["add", "-p", "--", "f.txt"], edit, "e\n");
        let expected_index = index_content(&git_root, "f.txt");
        drop(git_tmp);

        let (our_tmp, root, ctx) = repo_with_file(base, work);
        let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
        let selected = specs
            .iter()
            .map(|(origin, text)| line_ref(&patch.parsed, 0, origin.chars().next().unwrap(), text))
            .collect::<Vec<_>>();
        apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &selected, &patch.hash).unwrap();
        assert_eq!(
            index_content(&root, "f.txt"),
            expected_index,
            "stage {label}"
        );
        drop(our_tmp);
    }
}

#[test]
fn partial_unstage_matches_git_reset_p_for_plus_minus_and_mixed() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nx\ny\nz\nw\nend\n";
    let work = "a\nX\ny\nZ\nw\nNEW\nend\n";
    let cases: [EditCase; 3] = [
        (
            "plus",
            &[("+", "Z")],
            "@@ -1,6 +1,7 @@\n a\n X\n y\n+Z\n w\n NEW\n end\n",
        ),
        (
            "minus",
            &[("-", "z")],
            "@@ -1,6 +1,7 @@\n a\n X\n y\n-z\n Z\n w\n NEW\n end\n",
        ),
        (
            "mixed",
            &[("-", "x"), ("+", "Z")],
            "@@ -1,6 +1,7 @@\n a\n-x\n X\n y\n+Z\n w\n NEW\n end\n",
        ),
    ];
    for (label, specs, edit) in cases {
        let (git_tmp, git_root, _) = repo_with_file(base, work);
        git_ok(&git_root, &["add", "--", "f.txt"]);
        git_p_edit(&git_root, &["reset", "-p"], edit, "e\n");
        let expected_index = index_content(&git_root, "f.txt");
        drop(git_tmp);

        let (our_tmp, root, ctx) = repo_with_file(base, work);
        git_ok(&root, &["add", "--", "f.txt"]);
        let patch = load_patch(&root, PatchSource::Staged, &path("f.txt")).unwrap();
        let selected = specs
            .iter()
            .map(|(origin, text)| line_ref(&patch.parsed, 0, origin.chars().next().unwrap(), text))
            .collect::<Vec<_>>();
        apply_selection(
            &ctx,
            &path("f.txt"),
            PatchOp::Unstage,
            &selected,
            &patch.hash,
        )
        .unwrap();
        assert_eq!(
            index_content(&root, "f.txt"),
            expected_index,
            "unstage {label}"
        );
        drop(our_tmp);
    }
}

#[test]
fn partial_discard_matches_git_restore_p_for_plus_minus_and_mixed() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nx\ny\nz\nw\nend\n";
    let work = "a\nX\ny\nZ\nw\nNEW\nend\n";
    let cases: [EditCase; 3] = [
        (
            "plus",
            &[("+", "Z")],
            "@@ -1,6 +1,7 @@\n a\n X\n y\n+Z\n w\n NEW\n end\n",
        ),
        (
            "minus",
            &[("-", "z")],
            "@@ -1,6 +1,7 @@\n a\n X\n y\n-z\n Z\n w\n NEW\n end\n",
        ),
        (
            "mixed",
            &[("-", "x"), ("+", "Z")],
            "@@ -1,6 +1,7 @@\n a\n-x\n X\n y\n+Z\n w\n NEW\n end\n",
        ),
    ];
    for (label, specs, edit) in cases {
        let (git_tmp, git_root, _) = repo_with_file(base, work);
        git_p_edit(
            &git_root,
            &["restore", "-p", "--worktree", "--", "f.txt"],
            edit,
            "e\n",
        );
        let expected_work = std::fs::read_to_string(git_root.join("f.txt")).unwrap();
        drop(git_tmp);

        let (our_tmp, root, ctx) = repo_with_file(base, work);
        let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
        let selected = specs
            .iter()
            .map(|(origin, text)| line_ref(&patch.parsed, 0, origin.chars().next().unwrap(), text))
            .collect::<Vec<_>>();
        apply_selection(
            &ctx,
            &path("f.txt"),
            PatchOp::Discard,
            &selected,
            &patch.hash,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            expected_work,
            "discard {label}"
        );
        drop(our_tmp);
    }
}

#[test]
fn discard_eof_addition_keeps_unselected_newline_change() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nb";
    let work = "a\nb\nc\n";
    let edit = "@@ -1,2 +1,3 @@\n a\n b\n+c\n";

    let (git_tmp, git_root, _) = repo_with_file(base, work);
    git_p_edit(
        &git_root,
        &["restore", "-p", "--worktree", "--", "f.txt"],
        edit,
        "e\n",
    );
    let expected = std::fs::read_to_string(git_root.join("f.txt")).unwrap();
    assert_eq!(
        expected, "a\nb\n",
        "git keeps the unselected newline change"
    );
    drop(git_tmp);

    let (our_tmp, root, ctx) = repo_with_file(base, work);
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let selected = vec![line_ref(&patch.parsed, 0, '+', "c")];
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Discard,
        &selected,
        &patch.hash,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        expected,
        "EOF discard leaves a b with newline"
    );
    drop(our_tmp);
}

#[test]
fn discard_plus_in_second_similar_block_uses_reverse_rule() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base_lines = [
        "top1", "top2", "top3", "h1", "h2", "h3", "A", "Z", "X", "C", "D", "E", "F", "gap1",
        "gap2", "h1", "h2", "h3", "A", "Z", "C", "D", "E", "F",
    ];
    let base = format!("{}\n", base_lines.join("\n"));
    let mut work_lines: Vec<String> = (0..10).map(|i| format!("new{i}")).collect();
    work_lines.extend(base_lines[3..].iter().map(|line| line.to_string()));
    let second_z = work_lines
        .iter()
        .rposition(|line| line == "Z")
        .expect("second block Z");
    work_lines.insert(second_z + 1, "X".to_string());
    let work = format!("{}\n", work_lines.join("\n"));

    let (git_tmp, git_root, _) = repo_with_file(&base, &work);
    let restore = git_p_stdin(
        &git_root,
        &["restore", "-p", "--worktree", "--", "f.txt"],
        "n\ny\n",
    );
    assert!(restore.status.success(), "{restore:?}");
    let expected = std::fs::read_to_string(git_root.join("f.txt")).unwrap();
    assert_eq!(
        expected.matches("\nX\n").count(),
        1,
        "expected keeps the first block X only"
    );
    drop(git_tmp);

    let (our_tmp, root, ctx) = repo_with_file(&base, &work);
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let second = patch
        .parsed
        .hunks
        .iter()
        .position(|hunk| {
            hunk.lines
                .iter()
                .any(|line| line.origin == '+' && line.text_lossy() == "X")
        })
        .expect("second hunk adds X");
    let selected = vec![line_ref(&patch.parsed, second, '+', "X")];
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Discard,
        &selected,
        &patch.hash,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        expected,
        "discard removes only the new X in block 2"
    );
    drop(our_tmp);
}

fn git_p_stdin(root: &Path, args: &[&str], input: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .current_dir(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git spawns");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn load_patch_ignores_textconv() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    git_ok(
        &root,
        &["config", "diff.up.textconv", "sed s/alpha/ALPHA/g"],
    );
    commit_file(
        &root,
        ".gitattributes",
        "*.txt diff=up\n",
        "attrs",
        1_704_067_200,
    );
    commit_file(&root, "f.txt", "alpha\n", "init", 1_704_067_260);
    std::fs::write(root.join("f.txt"), "beta\n").unwrap();
    let ctx = discover(&root).unwrap();

    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let texts = patch.parsed.hunks[0]
        .lines
        .iter()
        .map(|line| line.text_lossy())
        .collect::<Vec<_>>();
    assert!(texts.iter().any(|text| text == "alpha"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "beta"), "{texts:?}");
    assert!(
        texts.iter().all(|text| !text.contains("ALPHA")),
        "{texts:?}"
    );

    let selected = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &selected, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "beta\n");
}

#[test]
fn load_patch_forces_standard_prefixes() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.srcPrefix", "x/"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        git_ok(&root, &["config", key, value]);
        commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
        std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
        let ctx = discover(&root).unwrap();

        let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
        let header = String::from_utf8_lossy(&patch.parsed.header).into_owned();
        assert!(
            header.contains("diff --git a/f.txt b/f.txt\n"),
            "{key}={value}: {header}"
        );
        assert!(header.contains("--- a/f.txt\n"), "{key}={value}: {header}");
        assert!(header.contains("+++ b/f.txt\n"), "{key}={value}: {header}");
        let selected = changed_lines_for_hunk(&patch.parsed, 0);
        apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &selected, &patch.hash).unwrap();
        assert_eq!(index_content(&root, "f.txt"), "a\nB\nc\n");
    }
}

#[cfg(unix)]
#[test]
fn hunk_actions_never_change_file_mode() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nb\nc\n";
    let work = "a\nB\nc\nd\n";

    // Stage only +d: mode stays 100644.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", base, "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), work).unwrap();
    chmod_worktree(&root.join("f.txt"), 0o755);
    let ctx = discover(&root).unwrap();
    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert!(unstaged.parsed.mode_change.is_some());
    assert_eq!(unstaged.parsed.whole_file, None);
    let added_d = line_ref(&unstaged.parsed, 0, '+', "d");
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Stage,
        &[added_d],
        &unstaged.hash,
    )
    .unwrap();
    assert_eq!(index_content(&root, "f.txt"), "a\nb\nc\nd\n");
    assert_eq!(index_mode(&root, "f.txt"), "100644");
    assert!(worktree_is_executable(&root, "f.txt"));

    // Unstage only +d after staging everything: mode stays 100755.
    git_ok(&root, &["add", "--", "f.txt"]);
    assert_eq!(index_mode(&root, "f.txt"), "100755");
    let staged = load_patch(&root, PatchSource::Staged, &path("f.txt")).unwrap();
    assert!(staged.parsed.mode_change.is_some());
    let staged_d = line_ref(&staged.parsed, 0, '+', "d");
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Unstage,
        &[staged_d],
        &staged.hash,
    )
    .unwrap();
    assert_eq!(index_content(&root, "f.txt"), "a\nB\nc\n");
    assert_eq!(index_mode(&root, "f.txt"), "100755");
    drop(tmp);

    // Discard only +d from the work tree: executable bit stays.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", base, "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), work).unwrap();
    chmod_worktree(&root.join("f.txt"), 0o755);
    let ctx = discover(&root).unwrap();
    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let added_d = line_ref(&unstaged.parsed, 0, '+', "d");
    apply_selection(
        &ctx,
        &path("f.txt"),
        PatchOp::Discard,
        &[added_d],
        &unstaged.hash,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "a\nB\nc\n"
    );
    assert!(worktree_is_executable(&root, "f.txt"));
    assert_eq!(index_mode(&root, "f.txt"), "100644");
}

#[cfg(unix)]
#[test]
fn separate_mode_actions_stage_unstage_and_discard() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let base = "a\nb\nc\n";
    let work = "a\nB\nc\nd\n";
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", base, "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), work).unwrap();
    chmod_worktree(&root.join("f.txt"), 0o755);
    let ctx = discover(&root).unwrap();

    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let mode = unstaged.parsed.mode_change.as_ref().expect("mode change");
    assert_eq!(
        (mode.old_mode.as_str(), mode.new_mode.as_str()),
        ("100644", "100755")
    );
    apply_mode_change(&ctx, &path("f.txt"), PatchOp::Stage, &unstaged.hash).unwrap();
    assert_eq!(index_mode(&root, "f.txt"), "100755");
    assert_eq!(index_content(&root, "f.txt"), base, "text stays unstaged");
    assert!(worktree_is_executable(&root, "f.txt"));

    // The staged diff is now mode-only; unstage restores the HEAD mode.
    let staged = load_patch(&root, PatchSource::Staged, &path("f.txt")).unwrap();
    assert!(staged.parsed.mode_change.is_some());
    apply_mode_change(&ctx, &path("f.txt"), PatchOp::Unstage, &staged.hash).unwrap();
    assert_eq!(index_mode(&root, "f.txt"), "100644");
    assert_eq!(index_content(&root, "f.txt"), base);

    // Discard resets the work-tree bit from the index mode, keeping content.
    let unstaged = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    apply_mode_change(&ctx, &path("f.txt"), PatchOp::Discard, &unstaged.hash).unwrap();
    assert!(!worktree_is_executable(&root, "f.txt"));
    assert_eq!(std::fs::read_to_string(root.join("f.txt")).unwrap(), work);
    assert_eq!(index_mode(&root, "f.txt"), "100644");
    assert_eq!(index_content(&root, "f.txt"), base);
}

#[cfg(unix)]
#[test]
fn verification_rolls_back_injected_chmod() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let real_git = {
        let out = Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    // Stage content; fake git chmods the index after the real apply.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nis_apply=0\nis_check=0\nfor a in \"$@\"; do\n  if [ \"$a\" = apply ]; then is_apply=1; fi\n  if [ \"$a\" = --check ]; then is_check=1; fi\ndone\n'{real_git}' \"$@\"\nst=$?\nif [ \"$is_apply\" -eq 1 ] && [ \"$is_check\" -eq 0 ] && [ \"$st\" -eq 0 ]; then\n  '{real_git}' -C '{}' update-index --chmod=+x -- f.txt\nfi\nexit $st\n",
            root.display()
        ),
    );
    {
        let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        let err = apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash)
            .expect_err("injected chmod must be caught");
        assert!(err.to_string().contains("restored"), "{err}");
        assert_eq!(index_content(&root, "f.txt"), "a\nb\nc\n");
        assert_eq!(index_mode(&root, "f.txt"), "100644");
    }
    drop(tmp);

    // Discard content; fake git makes the work tree executable after apply.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
    std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nis_apply=0\nis_check=0\nfor a in \"$@\"; do\n  if [ \"$a\" = apply ]; then is_apply=1; fi\n  if [ \"$a\" = --check ]; then is_check=1; fi\ndone\n'{real_git}' \"$@\"\nst=$?\nif [ \"$is_apply\" -eq 1 ] && [ \"$is_check\" -eq 0 ] && [ \"$st\" -eq 0 ]; then\n  chmod 755 '{}'\nfi\nexit $st\n",
            root.join("f.txt").display()
        ),
    );
    {
        let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        let err = apply_selection(&ctx, &path("f.txt"), PatchOp::Discard, &all, &patch.hash)
            .expect_err("injected chmod must be caught");
        assert!(err.to_string().contains("restored"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "a\nB\nc\n"
        );
        assert!(!worktree_is_executable(&root, "f.txt"));
    }
}

#[test]
fn apply_whitespace_fix_does_not_rewrite_staged_lines() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    commit_file(&root, "f.txt", "a\nb\nc\n", "init", 1_704_067_200);
    git_ok(&root, &["config", "apply.whitespace", "fix"]);
    std::fs::write(root.join("f.txt"), "a\nb   \nc\n").unwrap();
    let ctx = discover(&root).unwrap();
    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    let all = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &all, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), "a\nb   \nc\n");
}

#[test]
fn blank_context_lines_parse_and_stage_with_suppress_blank_empty() {
    let _iso = isolate();
    if !require_git() {
        return;
    }
    let raw = b"diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,3 @@\n a\n\n-b\n+B\n c\n";
    let parsed = parse_diff(raw).unwrap();
    assert_eq!(parsed.hunks[0].lines.len(), 5);
    assert!(
        parsed.hunks[0]
            .lines
            .iter()
            .any(|line| line.origin == ' ' && line.content.is_empty())
    );

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    git_ok(&root, &["config", "diff.suppressBlankEmpty", "true"]);
    commit_file(
        &root,
        "f.txt",
        "a\n\nb\nc\nd\ne\nf\n",
        "init",
        1_704_067_200,
    );
    let work = "a\n\nB\nc\nd\ne\nf\n";
    std::fs::write(root.join("f.txt"), work).unwrap();
    let ctx = discover(&root).unwrap();

    let patch = load_patch(&root, PatchSource::Unstaged, &path("f.txt")).unwrap();
    assert_eq!(patch.parsed.hunks.len(), 1);
    assert!(
        patch.parsed.hunks[0]
            .lines
            .iter()
            .any(|line| line.origin == ' ' && line.content.is_empty()),
        "{:?}",
        patch.parsed.hunks[0]
    );
    let selected = changed_lines_for_hunk(&patch.parsed, 0);
    apply_selection(&ctx, &path("f.txt"), PatchOp::Stage, &selected, &patch.hash).unwrap();
    assert_eq!(index_content(&root, "f.txt"), work);
}
