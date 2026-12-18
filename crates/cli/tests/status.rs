//! `status` renderer tests: snapshots (plain + `--color=always`), a fixture
//! project with fake repositories under tempfile, refresh-rewrite bytes, and
//! binary-level exit codes. All expected output must stay free of alt-screen
//! sequences (spec V3 §2: `screen` is never `alternate`).

use std::path::Path;
use std::process::Command;

use rex_explorer_cli::commands;
use rex_explorer_cli::render::{self, RepoLine, StatusModel};
use rex_explorer_core::registry::Registry;
use rex_explorer_core::repository::Repository as CoreRepository;
use rex_explorer_core::Session;
use rex_explorer_plugin_api::{SectionContribution, SectionLine, SectionStatus};
use rex_explorer_storage::store_impl::SqliteStore;
use rex_explorer_storage::Database;

// --- shared helpers --------------------------------------------------------

fn test_registry() -> (Registry, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("t.sqlite")).unwrap();
    db.migrate().unwrap();
    (Registry::new(Box::new(SqliteStore::new(db))), dir)
}

fn git_ok() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must run");
    assert!(out.status.success(), "git {args:?} failed: {out:?}");
}

fn init_repo(dir: &Path, branch: &str) {
    std::fs::create_dir_all(dir).unwrap();
    run_git(dir, &["init"]);
    run_git(dir, &["checkout", "-b", branch]);
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    run_git(dir, &["add", "."]);
    run_git(dir, &["commit", "-m", "init"]);
}

/// A hand-built model mirroring spec §4.3's example output, so snapshots
/// are deterministic (no filesystem, no dynamic paths).
fn fixture_model() -> StatusModel {
    StatusModel {
        name: "sandx".to_string(),
        path: "~/Projects/sandx".to_string(),
        session_label: Some("sandx".to_string()),
        repositories: vec![
            RepoLine {
                name: "control-api".to_string(),
                branch: Some("main".to_string()),
                dirty: Some(2),
                ahead: Some(1),
                behind: Some(0),
                exists: true,
            },
            RepoLine {
                name: "node-agent".to_string(),
                branch: Some("dev".to_string()),
                dirty: Some(0),
                ahead: None,
                behind: None,
                exists: true,
            },
        ],
        sections: Vec::new(),
    }
}

// --- snapshot tests ---------------------------------------------------------

#[test]
fn snapshot_plain() {
    let expected = format!(
        "sandx · ~/Projects/sandx · session: sandx\n\
         {}\n\
         REPOSITORIES\n\
         \x20 control-api  main  2 modified · 1 ahead\n\
         \x20 node-agent   dev   clean",
        "─".repeat(56)
    );
    assert_eq!(render::render(&fixture_model(), false), expected);
}

#[test]
fn snapshot_color_always() {
    let e = "\u{1b}[";
    let expected = format!(
        "{e}1msandx\u{1b}[0m{e}2m · \u{1b}[0m~/Projects/sandx{e}2m · \u{1b}[0m{e}32msession: sandx\u{1b}[0m\n\
         {e}2m{}\u{1b}[0m\n\
         {e}1mREPOSITORIES\u{1b}[0m\n\
         \x20 control-api  {e}36mmain\u{1b}[0m  {e}33m2 modified\u{1b}[0m · {e}35m1 ahead\u{1b}[0m\n\
         \x20 node-agent   {e}36mdev \u{1b}[0m  {e}32mclean\u{1b}[0m",
        "─".repeat(56)
    );
    assert_eq!(render::render(&fixture_model(), true), expected);
}

// --- EXTENSIONS snapshots (V3 §4.3 / §8.1) ----------------------------------

/// Two stubbed section contributions, deliberately supplied in reverse
/// priority order: the renderer preserves the collector's order, so the
/// priority-10 section must come first even though it is listed last.
fn fixture_sections() -> Vec<SectionContribution> {
    vec![
        SectionContribution {
            id: "git.repositories".to_string(),
            title: "Git".to_string(),
            priority: 20,
            lines: vec![
                SectionLine {
                    label: "control-api".to_string(),
                    value: "2 modified".to_string(),
                    status: Some(SectionStatus::Warning),
                },
                SectionLine {
                    label: "node-agent".to_string(),
                    value: "clean".to_string(),
                    status: Some(SectionStatus::Ok),
                },
            ],
        },
        SectionContribution {
            id: "docker.containers".to_string(),
            title: "Docker".to_string(),
            priority: 10,
            lines: vec![SectionLine {
                label: "running".to_string(),
                value: "3".to_string(),
                status: None,
            }],
        },
    ]
}

fn model_with_sections() -> StatusModel {
    let mut model = fixture_model();
    model.sections = fixture_sections();
    model
}

#[test]
fn snapshot_extensions_plain() {
    let expected = format!(
        "sandx · ~/Projects/sandx · session: sandx\n\
         {}\n\
         REPOSITORIES\n\
         \x20 control-api  main  2 modified · 1 ahead\n\
         \x20 node-agent   dev   clean\n\
         EXTENSIONS\n\
         \x20 Git\n\
         \x20   control-api  2 modified\n\
         \x20   node-agent  clean\n\
         \x20 Docker\n\
         \x20   running  3",
        "─".repeat(56)
    );
    assert_eq!(render::render(&model_with_sections(), false), expected);
}

#[test]
fn snapshot_extensions_color_always() {
    let e = "\u{1b}[";
    let expected = format!(
        "{e}1msandx\u{1b}[0m{e}2m · \u{1b}[0m~/Projects/sandx{e}2m · \u{1b}[0m{e}32msession: sandx\u{1b}[0m\n\
         {e}2m{}\u{1b}[0m\n\
         {e}1mREPOSITORIES\u{1b}[0m\n\
         \x20 control-api  {e}36mmain\u{1b}[0m  {e}33m2 modified\u{1b}[0m · {e}35m1 ahead\u{1b}[0m\n\
         \x20 node-agent   {e}36mdev \u{1b}[0m  {e}32mclean\u{1b}[0m\n\
         {e}1mEXTENSIONS\u{1b}[0m\n\
         \x20 {e}1mGit\u{1b}[0m\n\
         \x20   control-api  {e}33m2 modified\u{1b}[0m\n\
         \x20   node-agent  {e}32mclean\u{1b}[0m\n\
         \x20 {e}1mDocker\u{1b}[0m\n\
         \x20   running  3",
        "─".repeat(56)
    );
    assert_eq!(render::render(&model_with_sections(), true), expected);
}

#[test]
fn extensions_block_is_omitted_without_sections() {
    let text = render::render(&fixture_model(), false);
    assert!(!text.contains("EXTENSIONS"), "{text}");
    // The trailing sections must not leave a dangling divider or blank line.
    assert!(!text.ends_with('\n'), "{text:?}");
    assert!(!text.contains("\n\n"), "{text:?}");
}

#[test]
fn error_status_renders_red_and_plain_bytes_stay_ansi_free() {
    let mut model = fixture_model();
    model.sections = vec![SectionContribution {
        id: "docker.containers".into(),
        title: "Docker".into(),
        priority: 1,
        lines: vec![SectionLine {
            label: "dead".into(),
            value: "1".into(),
            status: Some(SectionStatus::Error),
        }],
    }];
    let plain = render::render(&model, false);
    assert!(plain.contains("    dead  1"), "{plain}");
    assert!(!plain.contains('\u{1b}'), "{plain:?}");

    let colored = render::render(&model, true);
    assert!(
        colored.contains("\u{1b}[31m1\u{1b}[0m"),
        "error status must be red: {colored:?}"
    );
}

#[test]
fn extensions_bytes_never_enable_alt_screen() {
    for color in [false, true] {
        let text = render::render(&model_with_sections(), color);
        assert!(!text.contains("\u{1b}[?1049"), "{text:?}");
    }
}

#[test]
fn rendered_bytes_never_enable_alt_screen() {
    for color in [false, true] {
        let text = render::render(&fixture_model(), color);
        assert!(
            !text.contains("\u{1b}[?1049"),
            "alt-screen sequence must not appear (color={color})"
        );
    }
}

#[test]
fn rewrite_frame_rewrites_lines_without_alt_screen() {
    let mut buf: Vec<u8> = Vec::new();
    let printed = render::rewrite_frame(&mut buf, 3, "a\nb").unwrap();
    assert_eq!(printed, 3, "shrinking frames must clear leftover lines");
    let text = String::from_utf8(buf).unwrap();
    assert_eq!(text, "\u{1b}[3Fa\u{1b}[K\nb\u{1b}[K\n\u{1b}[K\n");
    assert!(!text.contains("\u{1b}[?1049"));
}

#[test]
fn paint_plan_first_frame_is_fresh_rest_redraw() {
    assert_eq!(render::paint_plan(0, 0, 51), render::PaintPlan::Fresh);
    // Every later frame is a home-anchored redraw — regardless of width
    // changes, because the pane's reported width can be wrong (live probe:
    // pty said 55, the pane rendered 53), so correctness must not depend
    // on the width at all.
    assert_eq!(render::paint_plan(6, 51, 51), render::PaintPlan::HomeRedraw);
    assert_eq!(render::paint_plan(6, 54, 50), render::PaintPlan::HomeRedraw);
    assert_eq!(render::paint_plan(6, 50, 54), render::PaintPlan::HomeRedraw);
}

#[test]
fn home_rewrite_frame_is_width_agnostic_and_clears_residue() {
    let mut buf: Vec<u8> = Vec::new();
    let printed = render::home_rewrite_frame(&mut buf, "a\nb").unwrap();
    assert_eq!(printed, 2);
    let text = String::from_utf8(buf).unwrap();
    assert_eq!(text, "\u{1b}[Ha\u{1b}[K\nb\u{1b}[K\u{1b}[J");
    assert!(!text.contains("\u{1b}[?1049"), "never alt-screen");
    assert!(
        !text.contains("\u{1b}[2J"),
        "never clear-screen: it pushes the old frame into scrollback"
    );
    // A shrinking frame leaves no residue: ESC[J clears past the frame end.
    let mut buf2: Vec<u8> = Vec::new();
    render::home_rewrite_frame(&mut buf2, "x").unwrap();
    assert_eq!(
        String::from_utf8(buf2).unwrap(),
        "\u{1b}[Hx\u{1b}[K\u{1b}[J"
    );
}

#[test]
fn visible_len_skips_sgr_sequences() {
    assert_eq!(render::visible_len("\u{1b}[1mhello\u{1b}[0m world"), 11);
    assert_eq!(render::visible_len(""), 0);
    assert_eq!(render::visible_len("plain"), 5);
}

// --- fixture project with fake repositories ---------------------------------

#[test]
fn fixture_project_repositories_render() {
    if !git_ok() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (registry, dir) = test_registry();
    let proj = dir.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();
    let project = commands::add(&registry, &proj, None).unwrap();

    // Fake repo A: real git repository on main with one untracked file.
    let repo_a = dir.path().join("control-api");
    init_repo(&repo_a, "main");
    std::fs::write(repo_a.join("dirty.txt"), "x").unwrap();
    registry
        .add_repository(
            project.id,
            &CoreRepository::new(repo_a, None, None).unwrap(),
        )
        .unwrap();

    // Fake repo B: plain directory, not a git repository.
    let repo_b = dir.path().join("node-agent");
    std::fs::create_dir_all(&repo_b).unwrap();
    registry
        .add_repository(
            project.id,
            &CoreRepository::new(repo_b, None, None).unwrap(),
        )
        .unwrap();

    let model = render::build_model(&registry, &project).unwrap();
    let text = render::render(&model, false);
    assert!(text.contains("REPOSITORIES"), "{text}");
    assert!(text.contains("control-api"), "{text}");
    assert!(text.contains("main"), "{text}");
    assert!(text.contains("1 modified"), "{text}");
    assert!(
        text.contains("(not a git repository)"),
        "non-git repo must be annotated: {text}"
    );
    assert!(
        !text.contains('\u{1b}'),
        "plain render must be color-free: {text:?}"
    );
}

#[test]
fn status_header_includes_active_session_label() {
    let (registry, dir) = test_registry();
    let proj = dir.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();
    let project = commands::add(&registry, &proj, None).unwrap();
    registry
        .record_session(&Session::new(
            project.id,
            "rex: sandx",
            "rex",
            Some("w1".to_string()),
        ))
        .unwrap();

    let model = render::build_model(&registry, &project).unwrap();
    assert_eq!(model.session_label.as_deref(), Some("rex: sandx"));
    let text = render::render(&model, false);
    assert!(text.contains("session: rex: sandx"), "{text}");
}

#[test]
fn ahead_count_shows_in_repositories_section() {
    if !git_ok() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (registry, dir) = test_registry();
    let proj = dir.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();
    let project = commands::add(&registry, &proj, None).unwrap();

    // origin has one commit; the clone commits locally → 1 ahead of upstream.
    let origin = dir.path().join("origin");
    init_repo(&origin, "main");
    run_git(dir.path(), &["clone", origin.to_str().unwrap(), "clone"]);
    let clone = dir.path().join("clone");
    std::fs::write(clone.join("b.txt"), "b").unwrap();
    run_git(&clone, &["add", "."]);
    run_git(&clone, &["commit", "-m", "local"]);
    registry
        .add_repository(project.id, &CoreRepository::new(clone, None, None).unwrap())
        .unwrap();

    let model = render::build_model(&registry, &project).unwrap();
    let text = render::render(&model, false);
    assert!(text.contains("1 ahead"), "{text}");
    assert!(text.contains("clean"), "{text}");
}

// --- binary-level tests ------------------------------------------------------

fn bin(home: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
        .env("HOME", home)
        .args(args)
        .output()
        .expect("binary must spawn");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn status_unknown_project_exits_nonzero_with_readable_error() {
    let home = tempfile::tempdir().unwrap();
    let (ok, stdout, stderr) = bin(home.path(), &["status", "--project", "ghost"]);
    assert!(!ok, "unknown project must exit nonzero");
    assert!(
        stderr.contains("ghost"),
        "stderr must name the unknown project: {stderr}"
    );
    assert!(stdout.is_empty(), "no stdout on failure: {stdout}");
}

#[test]
fn status_binary_plain_and_color_modes() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let proj = scratch.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, _, err) = bin(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "add failed: {err}");

    // Piped stdout → --color=auto emits no ANSI at all.
    let (ok, out, err) = bin(home.path(), &["status", "--project", "sandx"]);
    assert!(ok, "status failed: {err}");
    assert!(out.contains("sandx"), "{out}");
    assert!(out.contains("REPOSITORIES"), "{out}");
    assert!(out.contains("(no repositories)"), "{out}");
    assert!(
        !out.contains('\u{1b}'),
        "piped output must be color-free by default: {out:?}"
    );
    assert!(
        !out.contains("\u{1b}[?1049"),
        "no alt-screen sequence: {out:?}"
    );

    // --color=always keeps ANSI even when piped.
    let (ok, colored, err) = bin(
        home.path(),
        &["status", "--project", "sandx", "--color", "always"],
    );
    assert!(ok, "{err}");
    assert!(colored.contains("\u{1b}[1m"), "{colored:?}");

    // --color=never strips ANSI.
    let (ok, plain, err) = bin(
        home.path(),
        &["status", "--project", "sandx", "--color", "never"],
    );
    assert!(ok, "{err}");
    assert!(!plain.contains('\u{1b}'), "{plain:?}");
}

#[test]
fn refresh_rule_fits_narrow_panes_without_wrapping() {
    // Regression (live bug, 53-column pane): a 56-column rule wraps, the
    // cursor-up accounting then leaks one line per redraw and headers
    // accumulate. The narrow-width render must keep the rule within width.
    let model = fixture_model();
    for width in [1usize, 10, 52, 80] {
        let text = render::render_with_width(&model, false, width);
        // The rule is the only line the renderer width-controls; headers and
        // repo rows can still wrap on absurdly narrow panes (content, not
        // decoration), so only the divider is asserted here.
        assert!(
            text.lines().nth(1).unwrap().chars().count() <= width,
            "divider clamped to {width}"
        );
    }
}
