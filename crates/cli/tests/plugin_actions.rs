//! `plugin actions` / `plugin run` (V3 spec §8.1: plugin actions land in the
//! command palette, which is where the Lua adapter registers them).
//!
//! The example plugin binary is copied onto a temp `PATH` and its manifest
//! into a bundled-plugins directory, the same fixture `facts_e2e.rs` uses, so
//! both commands talk to a genuine child process.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn bin(home: &Path, path_dir: &Path, bundled: &Path, args: &[&str]) -> (bool, String, String) {
    let path = format!(
        "{}:{}",
        path_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env("PATH", path)
        .env("REX_EXPLORER_BUNDLED_PLUGINS_DIR", bundled)
        .args(args)
        .output()
        .expect("binary must spawn");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn json(out: &str) -> Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

/// A manifest whose contributions declare one action. `sample` is the
/// example plugin binary, whose `ui.get_contributions` publishes
/// `example.action` and `example.action.dashboard`.
fn manifest(actions: &[&str]) -> String {
    let list = actions
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"[plugin]
id = "example"
name = "Example Plugin"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-example"

[plugin.contributions]
actions = [{list}]

[capabilities]
ui_contributions = true
project_actions = true
"#
    )
}

/// Copy an executable binary into a temp name and rename it into place. Rename
/// keeps the inode, so a sibling test process forked mid-copy that inherited
/// the open write fd can still hit ETXTBSY on Linux; the production spawn
/// retry covers that.
fn install_bin(src: &Path, dst: &Path) {
    let tmp = dst.with_extension("tmp");
    std::fs::copy(src, &tmp).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&tmp).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmp, perms).unwrap();
    }
    std::fs::rename(&tmp, dst).unwrap();
}

struct Fixture {
    home: tempfile::TempDir,
    bin: tempfile::TempDir,
    bundled: tempfile::TempDir,
}

impl Fixture {
    fn new(actions: &[&str]) -> Self {
        let fixture = Self {
            home: tempfile::TempDir::new().unwrap(),
            bin: tempfile::TempDir::new().unwrap(),
            bundled: tempfile::TempDir::new().unwrap(),
        };
        let plugin_dir = fixture.bundled.path().join("example");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("plugin.toml"), manifest(actions)).unwrap();

        let bin_dst = fixture.bin.path().join("rex-explorer-plugin-example");
        install_bin(
            Path::new(env!("CARGO_BIN_EXE_rex-explorer-plugin-example")),
            &bin_dst,
        );
        fixture
    }

    fn run(&self, args: &[&str]) -> (bool, String, String) {
        bin(self.home.path(), self.bin.path(), self.bundled.path(), args)
    }
}

fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
}

#[test]
fn actions_lists_what_active_plugins_declare() {
    let fixture = Fixture::new(&["example.action", "example.action.dashboard"]);
    let (ok, stdout, stderr) = fixture.run(&["plugin", "actions", "--format", "json"]);
    assert!(ok, "actions exits 0: {stderr}");
    let value = json(&stdout);

    let actions = value.as_array().expect("an array");
    assert_eq!(actions.len(), 2, "both declared actions: {value}");
    // Priority 30 for both, so the id breaks the tie.
    assert_eq!(actions[0]["id"], "example.action");
    assert_eq!(actions[0]["title"], "Say Hello");
    assert_eq!(actions[0]["plugin_id"], "example");
    assert_eq!(actions[1]["id"], "example.action.dashboard");
}

#[test]
fn actions_without_plugins_is_an_empty_array() {
    let home = tempfile::TempDir::new().unwrap();
    let empty = tempfile::TempDir::new().unwrap();
    let (ok, stdout, stderr) = bin(
        home.path(),
        &home.path().join("bin"),
        empty.path(),
        &["plugin", "actions", "--format", "json"],
    );
    assert!(ok, "no plugins is not an error: {stderr}");
    assert_eq!(json(&stdout), Value::Array(vec![]));
}

#[test]
fn actions_only_lists_declared_ids() {
    // The example binary publishes two actions; only one is declared.
    let fixture = Fixture::new(&["example.action"]);
    let (ok, stdout, stderr) = fixture.run(&["plugin", "actions", "--format", "json"]);
    assert!(ok, "actions exits 0: {stderr}");
    let value = json(&stdout);
    let actions = value.as_array().unwrap();
    assert_eq!(actions.len(), 1, "undeclared actions are dropped: {value}");
    assert_eq!(actions[0]["id"], "example.action");
}

#[test]
fn actions_in_table_format_are_line_oriented() {
    let fixture = Fixture::new(&["example.action"]);
    let (ok, stdout, stderr) = fixture.run(&["plugin", "actions"]);
    assert!(ok, "actions exits 0: {stderr}");
    assert_eq!(stdout.trim(), "example.action\tSay Hello\texample");
}

#[test]
fn run_dispatches_to_the_declaring_plugin() {
    let fixture = Fixture::new(&["example.action"]);
    let (ok, stdout, stderr) =
        fixture.run(&["plugin", "run", "example.action", "--format", "json"]);
    assert!(ok, "run exits 0: {stderr}");
    let value = json(&stdout);
    assert_eq!(value["result"]["message"], "Hello from example plugin");
}

#[test]
fn run_with_an_unknown_action_fails_with_a_clear_error() {
    let fixture = Fixture::new(&["example.action"]);
    let (ok, _stdout, stderr) = fixture.run(&["plugin", "run", "nope.action"]);
    assert!(!ok, "an unknown action is an error");
    assert!(
        stderr.contains("no plugin declares the action nope.action"),
        "stderr: {stderr}"
    );
}

#[test]
fn run_needs_no_project() {
    // A palette action that does not operate on a project is still runnable.
    let fixture = Fixture::new(&["example.action"]);
    let (ok, stdout, stderr) = fixture.run(&["plugin", "run", "example.action"]);
    assert!(ok, "run exits 0: {stderr}");
    assert_eq!(json(&stdout)["result"]["project_id"], Value::Null);
}

#[test]
fn run_project_resolves_the_root_and_id() {
    let fixture = Fixture::new(&["example.action"]);
    let project = tempfile::TempDir::new().unwrap();
    let (ok, _, stderr) = fixture.run(&[
        "add",
        project.path().to_str().unwrap(),
        "--name",
        "sandx",
        "--format",
        "json",
    ]);
    assert!(ok, "register the project: {stderr}");

    let (ok, stdout, stderr) =
        fixture.run(&["plugin", "run", "example.action", "--project", "sandx"]);
    assert!(ok, "run exits 0: {stderr}");
    let value = json(&stdout);
    assert!(
        value["result"]["project_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the plugin sees the project id: {value}"
    );
}

#[test]
fn run_with_a_typo_project_never_reaches_a_plugin() {
    let fixture = Fixture::new(&["example.action"]);
    let (ok, _stdout, stderr) = fixture.run(&[
        "plugin",
        "run",
        "example.action",
        "--project",
        "no-such-project",
    ]);
    assert!(!ok, "a bad project name is an error");
    assert!(
        stderr.contains("project not found: no-such-project"),
        "stderr: {stderr}"
    );
}

#[test]
fn run_rejects_args_that_are_not_an_object() {
    let fixture = Fixture::new(&["example.action"]);
    let (ok, _stdout, stderr) =
        fixture.run(&["plugin", "run", "example.action", "--args", "[1,2]"]);
    assert!(!ok);
    assert!(
        stderr.contains("--args must be a JSON object"),
        "stderr: {stderr}"
    );

    let (ok, _stdout, stderr) =
        fixture.run(&["plugin", "run", "example.action", "--args", "not json"]);
    assert!(!ok);
    assert!(
        stderr.contains("--args is not a JSON object"),
        "stderr: {stderr}"
    );
}

#[test]
fn the_data_dir_is_where_the_cli_lives_not_the_plugins_dir() {
    // Guards the `plugins_dir.parent()` step: actions must find the same
    // database `plugin list` reads.
    let fixture = Fixture::new(&["example.action"]);
    let (ok, stdout, stderr) = fixture.run(&["plugin", "actions", "--format", "json"]);
    assert!(ok, "actions exits 0: {stderr}");
    assert_eq!(json(&stdout).as_array().unwrap().len(), 1);
    assert!(
        data_root(fixture.home.path())
            .join("database.sqlite")
            .is_file(),
        "the plugin database was created beside the plugins directory"
    );
}
