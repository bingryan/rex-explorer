use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
}

/// Point the binary at an isolated data dir via HOME override: data_dir()
/// uses dirs::data_dir() which on macOS follows $HOME.
fn run(home: &std::path::Path, args: &[&str]) -> (bool, String) {
    use std::process::Output;
    let out: Output = bin()
        .env("HOME", home)
        .args(args)
        .output()
        .expect("binary must spawn");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out.status.success(), format!("{stdout}{stderr}"))
}

fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
    (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
}

#[test]
fn add_list_json_end_to_end() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();

    let (ok, out) = run(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "add must exit 0: {out}");

    // add twice: still exit 0, idempotent
    let (ok2, out2) = run(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok2, "duplicate add must exit 0 (idempotent): {out2}");

    let (ok3, json) = run(home.path(), &["list", "--format", "json"]);
    assert!(ok3, "list must exit 0: {json}");
    assert!(
        json.contains("sandx"),
        "json list must contain name: {json}"
    );

    // exactly one row for the project
    let hits = json.matches("\"name\": \"sandx\"").count();
    assert_eq!(hits, 1, "duplicate add must not create second row: {json}");
}

#[test]
fn open_updates_last_opened_json() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("openable");
    std::fs::create_dir_all(&proj).unwrap();
    run(home.path(), &["add", proj.to_str().unwrap()]);

    let (ok, out) = run(home.path(), &["open", "openable"]);
    assert!(ok, "open must exit 0: {out}");
    assert!(out.contains("openable"), "open prints path: {out}");

    let (ok2, info) = run(home.path(), &["info", "openable", "--format", "json"]);
    assert!(ok2, "info must exit 0: {info}");
    assert!(
        info.contains("\"last_opened_at\": \"2"),
        "last_opened_at set: {info}"
    );
}

#[test]
fn info_resolves_by_id() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("byid");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, out) = run(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "{out}");
    let id = out
        .split_whitespace()
        .next_back()
        .unwrap()
        .trim_matches(|c| c == '(' || c == ')');

    let (ok2, info) = run(home.path(), &["info", id, "--format", "json"]);
    assert!(ok2, "info by ID must exit 0: {info}");
    assert!(info.contains(id), "info by ID returns project: {info}");
}

#[test]
fn favorite_flow() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("favme");
    std::fs::create_dir_all(&proj).unwrap();
    run(home.path(), &["add", proj.to_str().unwrap()]);

    let (ok, _) = run(home.path(), &["favorite", "favme"]);
    assert!(ok, "favorite must exit 0");
    let (_, json) = run(home.path(), &["list", "--format", "json"]);
    assert!(
        json.contains("\"favorite\": true"),
        "favorite persisted: {json}"
    );

    let (ok2, _) = run(home.path(), &["favorite", "favme"]);
    assert!(ok2);
    let (_, json2) = run(home.path(), &["list", "--format", "json"]);
    assert!(
        json2.contains("\"favorite\": false"),
        "favorite toggles off: {json2}"
    );
}

#[test]
fn remove_then_list_empty_exit_codes() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("tmp");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, out) = run(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "{out}");
    let id = out
        .split_whitespace()
        .next_back()
        .unwrap()
        .trim_matches(|c| c == '(' || c == ')');

    let (ok2, _) = run(home.path(), &["remove", id]);
    assert!(ok2, "remove must exit 0");
    let (_, json) = run(home.path(), &["list", "--format", "json"]);
    assert_eq!(json.trim(), "[]", "list must be empty after remove: {json}");
}

#[test]
fn missing_project_errors_nonzero() {
    let (home, _scratch) = setup();
    let (ok, out) = run(home.path(), &["open", "ghost"]);
    assert!(!ok, "open unknown must fail: {out}");
}

#[test]
fn rename_subcommand_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("before");
    std::fs::create_dir_all(&dir).unwrap();
    let (ok, out) = run(home.path(), &["add", dir.to_str().unwrap()]);
    assert!(ok, "add failed: {out}");

    let (ok, out) = run(home.path(), &["rename", "before", "after"]);
    assert!(ok, "rename failed: {out}");

    let (ok, json) = run(home.path(), &["list", "--format", "json"]);
    assert!(ok, "{json}");
    assert!(json.contains("\"name\": \"after\""), "{json}");
    assert!(!json.contains("\"before\""), "{json}");

    let (ok, out) = run(home.path(), &["rename", "after", ""]);
    assert!(!ok, "empty rename must fail: {out}");
}

// --- V3 Task 0.1: no default TUI launch ---

/// Like `run` but pipes stdio (no tty inheritance) and returns stdout/stderr separately.
fn run_piped(home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    use std::process::Output;
    let out: Output = bin()
        .env("HOME", home)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("binary must spawn");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn bare_invocation_prints_table_no_tui() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("bare-list");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, out, err) = run_piped(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "add failed: {out} {err}");

    // Bare invocation (no subcommand): table output, no alt-screen / cursor-hide bytes.
    let (ok, stdout, stderr) = run_piped(home.path(), &[]);
    assert!(ok, "bare invocation must exit 0: {stdout} {stderr}");
    assert!(
        stdout.contains("bare-list"),
        "bare invocation prints project table: {stdout}"
    );
    assert!(
        !stdout.contains("\x1b[?1049"),
        "no alt-screen enter sequence: {stdout:?}"
    );
    assert!(
        !stdout.contains("\x1b[?25l"),
        "no TUI cursor-hide sequence: {stdout:?}"
    );
}

#[test]
fn tui_subcommand_removed_in_v32() {
    // V3.2: the TUI is gone; the subcommand is a hard error with a clear message.
    let home = tempfile::tempdir().unwrap();
    let out = bin()
        .env("HOME", home.path())
        .arg("tui")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("binary must spawn");
    assert!(
        !out.status.success(),
        "tui subcommand must exit nonzero after removal"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("'rex-explorer tui' was removed in V3.2"),
        "removal message on stderr: {stderr}"
    );
    assert!(
        stderr.contains("headless"),
        "message points at the headless model: {stderr}"
    );
}

#[test]
fn no_tui_flag_noop_parses() {
    let (home, scratch) = setup();
    let proj = scratch.path().join("notui");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, out, err) = run_piped(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "add failed: {out} {err}");

    // --no-tui still parses and is a no-op: same bare-list output plus warning on stderr.
    let (ok, stdout, stderr) = run_piped(home.path(), &["--no-tui"]);
    assert!(ok, "--no-tui must exit 0: {stdout} {stderr}");
    assert!(
        stdout.contains("notui"),
        "--no-tui bare list unchanged: {stdout}"
    );
    assert!(
        stderr.contains("warning: --no-tui is deprecated"),
        "one-time deprecation note on stderr: {stderr}"
    );
}

#[test]
fn skill_prints_the_embedded_agent_guide() {
    let (home, _scratch) = setup();
    let (ok, out) = run(home.path(), &["skill"]);
    assert!(ok, "skill must exit 0: {out}");
    assert!(out.contains("name: rex-explorer"), "{out}");
    assert!(out.contains("panel --snapshot"), "{out}");
    assert!(out.contains("raw Program Status"), "{out}");
}

#[test]
fn panel_snapshot_prints_json_with_live_sessions_and_projects() {
    use std::os::unix::fs::PermissionsExt;

    let (home, scratch) = setup();
    let proj = scratch.path().join("snapdemo");
    std::fs::create_dir_all(&proj).unwrap();
    let (ok, out) = run(home.path(), &["add", proj.to_str().unwrap()]);
    assert!(ok, "add must succeed: {out}");

    let fake = scratch.path().join("fake-rex");
    let fake_tmp = scratch.path().join("fake-rex.tmp");
    let mut file = std::fs::File::create(&fake_tmp).unwrap();
    std::io::Write::write_all(
        &mut file,
        br#"#!/bin/sh
case "$1 $2" in
  "ls --json")
    printf '%s\n' '{"sessions":[{"session_id":"session:a","label":"alpha"}]}'
    ;;
  "window ls")
    printf '%s\n' '{"active_window_id":"window:1","windows":[{"window_id":"window:1","focused_block_id":"block:1","layers":[{"blocks":[{"block_id":"block:1","label":"shell"}]}]}]}'
    ;;
  *)
    exit 1
    ;;
esac
"#,
    )
    .unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&fake_tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&fake_tmp, &fake).unwrap();

    let output = bin()
        .env("HOME", home.path())
        .env("REX_EXPLORER_REX_BIN", &fake)
        .args([
            "panel",
            "--snapshot",
            "--session",
            "session:a",
            "--color",
            "never",
        ])
        .output()
        .expect("binary must spawn");
    assert!(
        output.status.success(),
        "snapshot must exit 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("snapshot is JSON");
    assert_eq!(value["version"], 1);
    assert_eq!(value["session_id"], "session:a");
    assert_eq!(value["sessions"][0]["label"], "alpha");
    assert_eq!(value["sessions"][0]["current"], true);
    assert_eq!(value["sessions"][0]["tabs"][0]["window_id"], "window:1");
    assert!(value["agents"].is_array(), "snapshot lists agents: {value}");
    assert_eq!(value["projects"][0]["name"], "snapdemo");
    assert_eq!(value["selected_project"], "snapdemo");
    assert_eq!(value["selected"]["name"], "snapdemo");
}

#[test]
fn history_lists_local_claude_and_codex_transcripts_as_json() {
    let (home, scratch) = setup();
    let claude_dir = scratch.path().join("claude");
    let codex_home = scratch.path().join("codex");
    std::fs::create_dir_all(claude_dir.join("projects").join("p")).unwrap();
    std::fs::create_dir_all(codex_home.join("sessions")).unwrap();
    std::fs::write(
        claude_dir.join("projects").join("p").join("claude-1.jsonl"),
        "{\"type\":\"user\",\"cwd\":\"/work/a\",\"message\":{\"content\":\"fix the parser\"}}\n",
    )
    .unwrap();
    std::fs::write(
        codex_home
            .join("sessions")
            .join("rollout-1.jsonl"),
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-1\",\"cwd\":\"/work/b\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"write release notes\"}]}}\n"
        ),
    )
    .unwrap();
    let output = bin()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", &claude_dir)
        .env("CODEX_HOME", &codex_home)
        .args(["history", "--format", "json"])
        .output()
        .expect("binary must spawn");
    assert!(
        output.status.success(),
        "history must exit 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("history is JSON");
    let rows = value.as_array().expect("history is an array");
    assert_eq!(rows.len(), 2, "{value}");
    assert!(
        rows.iter()
            .any(|row| row["agent"] == "claude" && row["title"] == "fix the parser")
    );
    assert!(
        rows.iter()
            .any(|row| row["agent"] == "codex" && row["title"] == "write release notes")
    );
    let table = bin()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", &claude_dir)
        .env("CODEX_HOME", &codex_home)
        .arg("history")
        .output()
        .expect("binary must spawn");
    assert!(
        table.status.success(),
        "{}",
        String::from_utf8_lossy(&table.stderr)
    );
    let out = String::from_utf8_lossy(&table.stdout);
    assert!(out.contains("claude") && out.contains("codex"), "{out}");
}
