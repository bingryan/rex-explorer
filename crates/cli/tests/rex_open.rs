use rex_explorer_cli::rex_bridge;
use rex_explorer_core::Project;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_var(key: &str, value: impl AsRef<std::ffi::OsStr>) {
    // Test-only env mutation; callers hold ENV_LOCK.
    unsafe { std::env::set_var(key, value) };
}

fn remove_var(key: &str) {
    // Test-only env mutation; callers hold ENV_LOCK.
    unsafe { std::env::remove_var(key) };
}

fn project(dir: &Path, name: &str) -> Project {
    let root = dir.join(name);
    std::fs::create_dir_all(&root).unwrap();
    Project::new(root, Some(name.to_string())).unwrap()
}

fn fake_rex(dir: &Path, body: &str) -> std::path::PathBuf {
    let path = dir.join("fake-rex");
    let tmp = dir.join("fake-rex.tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    path
}

fn expected_args(project: &Project) -> Vec<String> {
    vec![
        "window".into(),
        "new".into(),
        project.name.clone(),
        "--cwd".into(),
        project.root_path.to_str().unwrap().to_string(),
        "--json".into(),
    ]
}

#[test]
fn build_command_passes_window_new_name_cwd_json() {
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let cmd = rex_bridge::build_command("rex", &project);
    assert_eq!(cmd.get_program().to_string_lossy(), "rex");
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    assert_eq!(args, expected_args(&project));
}

#[test]
fn open_in_rex_runs_fake_rex_and_parses_window_id() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let argv_file = dir.path().join("argv.txt");
    let rex = fake_rex(
        dir.path(),
        r#"printf '%s\n' "$@" > "$REX_ARGV_FILE"
printf '{"window_id":"window:42"}\n'"#,
    );
    set_var("REX_EXPLORER_REX_BIN", &rex);
    set_var("REX_ARGV_FILE", &argv_file);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    remove_var("REX_ARGV_FILE");

    let id = result.expect("open_in_rex must succeed with fake rex");
    assert_eq!(id, "window:42");
    let recorded: Vec<String> = std::fs::read_to_string(&argv_file)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(recorded, expected_args(&project));
}

#[test]
fn open_in_rex_falls_back_to_trimmed_stdout() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let rex = fake_rex(dir.path(), "printf 'plain-window\\n'");
    set_var("REX_EXPLORER_REX_BIN", &rex);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    assert_eq!(result.unwrap(), "plain-window");
}

#[test]
fn open_in_rex_rejects_empty_stdout() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let rex = fake_rex(dir.path(), "true");
    set_var("REX_EXPLORER_REX_BIN", &rex);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    let err = result.expect_err("empty stdout must error");
    assert!(err.to_string().contains("no output"), "error: {err}");
}

#[test]
fn open_in_rex_rejects_json_without_window_id() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let rex = fake_rex(dir.path(), r#"printf '{"ok":true}\n'"#);
    set_var("REX_EXPLORER_REX_BIN", &rex);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    let err = result.expect_err("JSON without window_id must error");
    assert!(err.to_string().contains("window_id"), "error: {err}");
}

#[test]
fn open_in_rex_reports_stderr_on_nonzero_exit() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let rex = fake_rex(dir.path(), "echo 'rex failed: no server' >&2; exit 1");
    set_var("REX_EXPLORER_REX_BIN", &rex);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    let err = result.expect_err("nonzero exit must error");
    let msg = err.to_string();
    assert!(
        msg.contains("rex failed: no server"),
        "error should include stderr: {msg}"
    );
    assert!(
        msg.to_lowercase().contains("rex"),
        "error should mention rex: {msg}"
    );
}

#[test]
fn open_in_rex_missing_binary_errors_mentioning_rex() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let project = project(dir.path(), "sandx");
    let missing = dir.path().join("definitely-missing-rex");
    set_var("REX_EXPLORER_REX_BIN", &missing);
    let result = rex_bridge::open_in_rex(&project);
    remove_var("REX_EXPLORER_REX_BIN");
    let err = result.expect_err("missing binary must error");
    let msg = err.to_string().to_lowercase();
    assert!(msg.contains("rex"), "error should mention rex: {msg}");
}

fn bin(home: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rex-explorer"));
    cmd.env("HOME", home).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("binary must spawn")
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn register(home: &Path, scratch: &Path) -> (std::path::PathBuf, String) {
    let name = "sandx";
    let proj = scratch.join(name);
    std::fs::create_dir_all(&proj).unwrap();
    let out = bin(home, &[], &["add", proj.to_str().unwrap()]);
    assert!(out.status.success(), "add must exit 0: {}", combined(&out));
    (std::fs::canonicalize(&proj).unwrap(), name.to_string())
}

#[test]
fn bin_open_rex_prints_window_id_and_forwards_args() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (proj_path, name) = register(home.path(), scratch.path());
    let argv_file = scratch.path().join("argv.txt");
    let rex = fake_rex(
        scratch.path(),
        r#"printf '%s\n' "$@" > "$REX_ARGV_FILE"
printf '{"window_id":"window:42"}\n'"#,
    );
    let out = bin(
        home.path(),
        &[
            ("REX_EXPLORER_REX_BIN", rex.to_str().unwrap()),
            ("REX_ARGV_FILE", argv_file.to_str().unwrap()),
        ],
        &["open", &name, "--rex"],
    );
    assert!(
        out.status.success(),
        "open --rex must exit 0: {}",
        combined(&out)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&proj_path.display().to_string()),
        "stdout should keep path line: {stdout}"
    );
    assert!(
        stdout.contains("opened Rex window: window:42"),
        "stdout should include window id: {stdout}"
    );
    let recorded: Vec<String> = std::fs::read_to_string(&argv_file)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        recorded,
        vec![
            "window".to_string(),
            "new".to_string(),
            name.clone(),
            "--cwd".to_string(),
            proj_path.to_str().unwrap().to_string(),
            "--json".to_string(),
        ]
    );
}

#[test]
fn bin_open_rex_failing_script_exits_nonzero_with_stderr() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, name) = register(home.path(), scratch.path());
    let rex = fake_rex(scratch.path(), "echo 'rex boom' >&2; exit 1");
    let out = bin(
        home.path(),
        &[("REX_EXPLORER_REX_BIN", rex.to_str().unwrap())],
        &["open", &name, "--rex"],
    );
    assert!(!out.status.success(), "failing rex must fail CLI");
    let msg = combined(&out);
    assert!(
        msg.contains("rex boom"),
        "error should include rex stderr: {msg}"
    );
    assert!(
        out.stdout.is_empty(),
        "path must not print before rex failure: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn bin_open_rex_missing_binary_exits_nonzero_and_mentions_rex() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, name) = register(home.path(), scratch.path());
    let missing = scratch.path().join("no-such-rex");
    let out = bin(
        home.path(),
        &[("REX_EXPLORER_REX_BIN", missing.to_str().unwrap())],
        &["open", &name, "--rex"],
    );
    assert!(!out.status.success(), "missing rex must fail CLI");
    let msg = combined(&out).to_lowercase();
    assert!(msg.contains("rex"), "error should mention rex: {msg}");
}

#[test]
fn bin_open_without_rex_unchanged_and_does_not_invoke_rex() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (proj_path, name) = register(home.path(), scratch.path());
    let marker = scratch.path().join("rex-was-called");
    let rex = fake_rex(
        scratch.path(),
        &format!("touch '{}'; exit 1", marker.display()),
    );
    let out = bin(
        home.path(),
        &[("REX_EXPLORER_REX_BIN", rex.to_str().unwrap())],
        &["open", &name],
    );
    assert!(
        out.status.success(),
        "plain open must exit 0: {}",
        combined(&out)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), proj_path.display().to_string());
    assert!(
        !stdout.contains("opened Rex window"),
        "no rex line without flag: {stdout}"
    );
    assert!(!marker.exists(), "rex must not be invoked without --rex");
}
