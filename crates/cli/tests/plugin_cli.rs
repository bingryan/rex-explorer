use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
}

/// Data directory that `data_dir()` resolves to in the child, given HOME override.
fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
}

fn plugins_root(home: &Path) -> PathBuf {
    data_root(home).join("plugins")
}

fn db_path(home: &Path) -> PathBuf {
    data_root(home).join("database.sqlite")
}

struct Run {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(home: &Path, args: &[&str]) -> Run {
    run_with_env(home, args, &[])
}

fn run_with_env(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> Run {
    run_in_with_env(home, None, args, envs)
}

fn run_in_with_env(home: &Path, cwd: Option<&Path>, args: &[&str], envs: &[(&str, &str)]) -> Run {
    let mut command = bin();
    command
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .envs(envs.iter().copied())
        .args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let out: Output = command.output().expect("binary must spawn");
    Run {
        success: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn write_plugin(home: &Path, dir: &str, toml: &str) -> PathBuf {
    let dir = plugins_root(home).join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.toml");
    std::fs::write(&path, toml).unwrap();
    path
}

fn valid_manifest(id: &str) -> String {
    format!(
        r#"
[plugin]
id = "{id}"
name = "Docker Integration"
version = "0.1.0"
api_version = "1"
description = "Docker project integration"
author = "Community"

[entrypoint]
command = "rex-explorer-plugin-docker"
args = ["--stdio"]

[capabilities]
project_actions = true
project_metadata = true
ui_contributions = true
lifecycle_hooks = true

[permissions]
filesystem = ["project_root"]
process_execution = true
network = false
"#
    )
}

fn incompatible_manifest(id: &str) -> String {
    format!(
        r#"
[plugin]
id = "{id}"
name = "Broken Integration"
version = "0.1.0"
api_version = "3"

[entrypoint]
command = "rex-explorer-plugin-broken"
"#
    )
}

fn parse_json(run: &Run) -> Value {
    serde_json::from_str(&run.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {:?} / stderr: {:?}",
            run.stdout, run.stderr
        )
    })
}

fn list_json(home: &Path) -> Value {
    let out = run(home, &["plugin", "list", "--format", "json"]);
    assert!(out.success, "list exits 0: {}", out.stderr);
    parse_json(&out)
}

fn find_entry<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .expect("list json must be an array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("missing plugin {id}: {list}"))
}

#[test]
fn list_empty() {
    let home = tempfile::tempdir().unwrap();

    let json = run(home.path(), &["plugin", "list", "--format", "json"]);
    assert!(
        json.success,
        "list must exit 0 when plugins dir missing: {}",
        json.stderr
    );
    assert_eq!(parse_json(&json), Value::Array(vec![]));

    let table = run(home.path(), &["plugin", "list", "--format", "table"]);
    assert!(table.success, "table list must exit 0: {}", table.stderr);
    assert_eq!(table.stdout, "", "empty table list prints nothing");
}

#[test]
fn list_valid_and_invalid_json() {
    let home = tempfile::tempdir().unwrap();
    let valid_path = write_plugin(home.path(), "docker", &valid_manifest("docker"));
    let invalid_path = write_plugin(home.path(), "broken", &incompatible_manifest("broken"));
    // A subdirectory without plugin.toml is skipped.
    std::fs::create_dir_all(plugins_root(home.path()).join("empty")).unwrap();
    // A file where a plugin dir would be is skipped too.
    std::fs::write(plugins_root(home.path()).join("stray.txt"), "x").unwrap();

    let out = run(home.path(), &["plugin", "list", "--format", "json"]);
    assert!(
        out.success,
        "list exits 0 even with invalid manifests: {}",
        out.stderr
    );
    let value = parse_json(&out);
    let entries = value.as_array().expect("list json must be an array");
    assert_eq!(
        entries.len(),
        2,
        "only plugin dirs with plugin.toml listed: {value}"
    );

    // Sorted by directory name: broken before docker.
    let broken = &entries[0];
    assert_eq!(broken["id"], "broken");
    assert_eq!(broken["manifest_path"], invalid_path.display().to_string());
    assert_eq!(broken["status"], "invalid");
    assert_eq!(broken["enabled"], false);
    assert!(broken["name"].is_null());
    assert!(broken["version"].is_null());
    assert!(broken["api_version"].is_null());
    let err = broken["error"]
        .as_str()
        .expect("invalid entry has error string");
    assert!(err.contains("incompatible api_version"), "error: {err}");

    let docker = &entries[1];
    assert_eq!(docker["id"], "docker");
    assert_eq!(docker["manifest_path"], valid_path.display().to_string());
    assert_eq!(docker["status"], "valid");
    assert_eq!(docker["enabled"], true);
    assert_eq!(docker["name"], "Docker Integration");
    assert_eq!(docker["version"], "0.1.0");
    assert_eq!(docker["api_version"], "1");
    assert!(docker["error"].is_null());
}

#[test]
fn info_valid_json() {
    let home = tempfile::tempdir().unwrap();
    let manifest_path = write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let out = run(
        home.path(),
        &["plugin", "info", "docker", "--format", "json"],
    );
    assert!(out.success, "info for valid plugin exits 0: {}", out.stderr);
    let v = parse_json(&out);
    assert_eq!(v["id"], "docker");
    assert_eq!(v["name"], "Docker Integration");
    assert_eq!(v["version"], "0.1.0");
    assert_eq!(v["api_version"], "1");
    assert_eq!(v["description"], "Docker project integration");
    assert_eq!(v["author"], "Community");
    assert_eq!(v["entrypoint"]["command"], "rex-explorer-plugin-docker");
    assert_eq!(v["entrypoint"]["args"], serde_json::json!(["--stdio"]));
    assert_eq!(v["capabilities"]["project_actions"], true);
    assert_eq!(v["capabilities"]["project_metadata"], true);
    assert_eq!(v["capabilities"]["ui_contributions"], true);
    assert_eq!(v["capabilities"]["lifecycle_hooks"], true);
    assert_eq!(
        v["permissions"]["filesystem"],
        serde_json::json!(["project_root"])
    );
    assert_eq!(v["permissions"]["process_execution"], true);
    assert_eq!(v["permissions"]["network"], false);
    assert_eq!(v["manifest_path"], manifest_path.display().to_string());
    assert_eq!(v["enabled"], true);
}

#[test]
fn info_minimal_manifest_nulls_optionals() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(
        home.path(),
        "minimal",
        r#"
[plugin]
id = "minimal"
name = "Minimal"
version = "1.2.3"
api_version = "1"

[entrypoint]
command = "minimal-plugin"
"#,
    );

    let out = run(
        home.path(),
        &["plugin", "info", "minimal", "--format", "json"],
    );
    assert!(out.success, "info minimal exits 0: {}", out.stderr);
    let v = parse_json(&out);
    assert!(v["description"].is_null());
    assert!(v["author"].is_null());
    assert_eq!(v["entrypoint"]["args"], serde_json::json!([]));
    assert_eq!(v["capabilities"]["project_actions"], false);
    assert_eq!(v["permissions"]["filesystem"], serde_json::json!([]));
}

#[test]
fn info_unknown_nonzero() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let out = run(
        home.path(),
        &["plugin", "info", "missing", "--format", "json"],
    );
    assert!(!out.success, "unknown plugin must exit non-zero");
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr.contains("plugin not found: missing"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn info_invalid_manifest_dir_is_not_found() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "broken", &incompatible_manifest("broken"));

    let out = run(
        home.path(),
        &["plugin", "info", "broken", "--format", "json"],
    );
    assert!(
        !out.success,
        "invalid manifest must not be reported by info"
    );
    assert!(
        out.stderr.contains("plugin not found: broken"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn validate_valid_file_json_and_table() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("custom.toml");
    std::fs::write(&path, valid_manifest("docker")).unwrap();

    let json = run(
        home.path(),
        &[
            "plugin",
            "validate",
            path.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(json.success, "valid file exits 0: {}", json.stderr);
    let v = parse_json(&json);
    assert_eq!(v["valid"], true);
    assert!(v["error"].is_null());
    assert_eq!(v["manifest"]["plugin"]["id"], "docker");
    assert_eq!(v["manifest"]["plugin"]["name"], "Docker Integration");
    assert_eq!(v["manifest"]["plugin"]["version"], "0.1.0");
    assert_eq!(v["manifest"]["plugin"]["api_version"], "1");
    assert_eq!(
        v["manifest"]["entrypoint"]["command"],
        "rex-explorer-plugin-docker"
    );
    assert_eq!(v["manifest"]["capabilities"]["project_actions"], true);
    assert_eq!(
        v["manifest"]["permissions"]["filesystem"],
        serde_json::json!(["project_root"])
    );

    let table = run(home.path(), &["plugin", "validate", path.to_str().unwrap()]);
    assert!(table.success, "valid file table exits 0: {}", table.stderr);
    assert!(
        table.stdout.trim() == "valid: docker 0.1.0",
        "table stdout: {:?}",
        table.stdout
    );
}

#[test]
fn validate_valid_directory() {
    let home = tempfile::tempdir().unwrap();
    let dir = plugins_root(home.path()).join("docker");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.toml"), valid_manifest("docker")).unwrap();

    let out = run(
        home.path(),
        &[
            "plugin",
            "validate",
            dir.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(out.success, "valid directory exits 0: {}", out.stderr);
    let v = parse_json(&out);
    assert_eq!(v["valid"], true);
    assert_eq!(v["manifest"]["plugin"]["id"], "docker");
    assert!(v["error"].is_null());
}

#[test]
fn validate_invalid_file_exits_nonzero_with_json_error() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("plugin.toml");
    std::fs::write(&path, incompatible_manifest("broken")).unwrap();

    let out = run(
        home.path(),
        &[
            "plugin",
            "validate",
            path.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(!out.success, "invalid manifest exits non-zero");
    assert_eq!(out.code, Some(1));
    let v = parse_json(&out);
    assert_eq!(v["valid"], false);
    assert!(v["manifest"].is_null());
    let err = v["error"].as_str().expect("error string");
    assert!(err.contains("incompatible api_version"), "error: {err}");
}

#[test]
fn validate_missing_path_exits_nonzero() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("does-not-exist");
    let out = run(
        home.path(),
        &[
            "plugin",
            "validate",
            missing.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(!out.success, "missing path exits non-zero");
    let v = parse_json(&out);
    assert_eq!(v["valid"], false);
    assert!(v["manifest"].is_null());
    assert!(v["error"].is_string());
}

#[test]
fn table_output_smoke() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));
    write_plugin(home.path(), "broken", &incompatible_manifest("broken"));

    let list = run(home.path(), &["plugin", "list"]);
    assert!(list.success, "table list exits 0: {}", list.stderr);
    let lines: Vec<&str> = list.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "one line per plugin: {:?}", list.stdout);
    assert!(
        lines[0].starts_with("broken  -  invalid  disabled  user")
            && lines[0].contains("incompatible api_version"),
        "invalid line: {:?}",
        lines[0]
    );
    assert_eq!(lines[1], "docker  0.1.0  valid  enabled  user");

    let info = run(home.path(), &["plugin", "info", "docker"]);
    assert!(info.success, "table info exits 0: {}", info.stderr);
    assert!(info.stdout.contains("id:"), "info table: {:?}", info.stdout);
    assert!(
        info.stdout.contains("Docker Integration"),
        "info table: {:?}",
        info.stdout
    );
    assert!(
        info.stdout.contains("rex-explorer-plugin-docker"),
        "info table: {:?}",
        info.stdout
    );

    let scratch = tempfile::tempdir().unwrap();
    let bad = scratch.path().join("plugin.toml");
    std::fs::write(&bad, incompatible_manifest("broken")).unwrap();
    let validate = run(home.path(), &["plugin", "validate", bad.to_str().unwrap()]);
    assert!(!validate.success, "invalid table validate exits non-zero");
    assert!(
        validate.stderr.contains("incompatible api_version"),
        "table error stderr: {}",
        validate.stderr
    );
}
#[test]
fn disable_keeps_plugin_listed_and_persists() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let initial = list_json(home.path());
    let docker = find_entry(&initial, "docker");
    assert_eq!(docker["enabled"], true);
    assert_eq!(docker["status"], "valid");

    {
        let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
        db.plugin_settings_repo()
            .set("docker", "theme", "dark")
            .unwrap();
    }

    let disabled = run(home.path(), &["plugin", "disable", "docker"]);
    assert!(disabled.success, "disable exits 0: {}", disabled.stderr);
    assert_eq!(disabled.stdout.trim(), "disabled: docker");

    let after_disable = list_json(home.path());
    let docker = find_entry(&after_disable, "docker");
    assert_eq!(docker["enabled"], false);
    assert_eq!(docker["status"], "valid");

    {
        let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
        assert_eq!(
            db.plugin_settings_repo()
                .get("docker", "theme")
                .unwrap()
                .as_deref(),
            Some("dark"),
            "disable must not touch plugin settings"
        );
    }

    let enabled = run(home.path(), &["plugin", "enable", "docker"]);
    assert!(enabled.success, "enable exits 0: {}", enabled.stderr);
    assert_eq!(enabled.stdout.trim(), "enabled: docker");

    let after_enable = list_json(home.path());
    assert_eq!(find_entry(&after_enable, "docker")["enabled"], true);
}

#[test]
fn disable_then_info_shows_enabled_false() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let before = run(
        home.path(),
        &["plugin", "info", "docker", "--format", "json"],
    );
    assert!(before.success, "info exits 0: {}", before.stderr);
    assert_eq!(parse_json(&before)["enabled"], true);

    let disabled = run(home.path(), &["plugin", "disable", "docker"]);
    assert!(disabled.success, "disable exits 0: {}", disabled.stderr);

    let out = run(
        home.path(),
        &["plugin", "info", "docker", "--format", "json"],
    );
    assert!(out.success, "info exits 0: {}", out.stderr);
    assert_eq!(parse_json(&out)["enabled"], false);

    let table = run(home.path(), &["plugin", "info", "docker"]);
    assert!(table.success, "table info exits 0: {}", table.stderr);
    assert!(
        table
            .stdout
            .lines()
            .any(|l| l.trim_start().starts_with("enabled:") && l.contains("false")),
        "table info must show enabled false: {:?}",
        table.stdout
    );
}

#[test]
fn enable_unknown_plugin_errors_nonzero() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    for sub in ["enable", "disable"] {
        let out = run(home.path(), &["plugin", sub, "missing"]);
        assert!(!out.success, "{sub} unknown plugin must exit non-zero");
        assert_eq!(out.code, Some(1));
        assert!(
            out.stderr.contains("plugin not found: missing"),
            "{sub} stderr: {}",
            out.stderr
        );
    }
}

#[test]
fn list_creates_db_and_v2_migration_applied() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let out = run(home.path(), &["plugin", "list", "--format", "json"]);
    assert!(out.success, "list exits 0: {}", out.stderr);
    assert!(
        db_path(home.path()).is_file(),
        "plugin list must create {:?}",
        db_path(home.path())
    );

    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 1")
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 2")
            .unwrap(),
        1
    );

    let record = db
        .plugin_repo()
        .get("docker")
        .unwrap()
        .expect("docker synced");
    assert_eq!(record.id, "docker");
    assert_eq!(record.name, "Docker Integration");
    assert_eq!(record.version, "0.1.0");
    assert_eq!(record.api_version, "1");
    assert!(record.enabled);
    assert!(!record.installed_at.is_empty());
    assert!(!record.updated_at.is_empty());
}

#[test]
fn invalid_manifest_not_synced_into_db() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));
    write_plugin(home.path(), "broken", &incompatible_manifest("broken"));

    let list = list_json(home.path());
    let broken = find_entry(&list, "broken");
    assert_eq!(broken["status"], "invalid");
    assert_eq!(broken["enabled"], false);

    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    assert!(
        db.plugin_repo().get("broken").unwrap().is_none(),
        "invalid manifest must not be synced"
    );
    assert!(db.plugin_repo().get("docker").unwrap().is_some());
}

#[test]
fn disable_json_output_shape() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));

    let disabled = run(
        home.path(),
        &["plugin", "disable", "docker", "--format", "json"],
    );
    assert!(
        disabled.success,
        "disable json exits 0: {}",
        disabled.stderr
    );
    assert_eq!(
        parse_json(&disabled),
        serde_json::json!({"id": "docker", "enabled": false})
    );

    let enabled = run(
        home.path(),
        &["plugin", "enable", "docker", "--format", "json"],
    );
    assert!(enabled.success, "enable json exits 0: {}", enabled.stderr);
    assert_eq!(
        parse_json(&enabled),
        serde_json::json!({"id": "docker", "enabled": true})
    );
}

fn write_plugin_source(base: &Path, dir: &str, toml: &str) -> PathBuf {
    let dir = base.join(dir);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("plugin.toml"), toml).unwrap();
    std::fs::write(dir.join("assets/help.txt"), "plugin asset").unwrap();
    dir
}

#[test]
fn install_copies_plugin_directory_and_syncs_db() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let src = write_plugin_source(source.path(), "docker-src", &valid_manifest("docker"));

    let out = run(
        home.path(),
        &[
            "plugin",
            "install",
            src.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(out.success, "install exits 0: {}", out.stderr);
    let v = parse_json(&out);
    let dest = plugins_root(home.path()).join("docker");
    assert_eq!(v["id"], "docker");
    assert_eq!(v["name"], "Docker Integration");
    assert_eq!(v["version"], "0.1.0");
    assert_eq!(v["path"], dest.display().to_string());
    assert!(dest.join("plugin.toml").is_file());
    assert_eq!(
        std::fs::read_to_string(dest.join("assets/help.txt")).unwrap(),
        "plugin asset"
    );

    let list = list_json(home.path());
    let docker = find_entry(&list, "docker");
    assert_eq!(docker["status"], "valid");
    assert_eq!(docker["enabled"], true);
    assert_eq!(
        docker["manifest_path"],
        dest.join("plugin.toml").display().to_string()
    );
    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    let record = db
        .plugin_repo()
        .get("docker")
        .unwrap()
        .expect("installed row");
    assert_eq!(record.name, "Docker Integration");
}

#[test]
fn install_bare_filename_that_exists_gets_the_path_hint() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let manifest = scratch.path().join("myplugin.toml");
    std::fs::write(&manifest, valid_manifest("docker")).unwrap();
    let out = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "install", "myplugin.toml"],
        &[],
    );
    assert!(!out.success);
    assert!(
        out.stderr
            .contains("use ./myplugin.toml to install from a path"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("plugin path not found"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn install_and_enable_record_approved_env_passthrough_names() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let manifest = format!(
        "env_passthrough = [\"GH_TOKEN\", \"GITHUB_TOKEN\"]\n{}",
        valid_manifest("docker")
    );
    let src = write_plugin_source(source.path(), "docker-src", &manifest);
    let out = run(home.path(), &["plugin", "install", src.to_str().unwrap()]);
    assert!(out.success, "install exits 0: {}", out.stderr);

    let approved = |home: &Path| -> Vec<String> {
        let db = rex_explorer_storage::Database::open(&db_path(home)).unwrap();
        let raw = db
            .plugin_settings_repo()
            .get("docker", "env_passthrough_approved")
            .unwrap()
            .expect("approved list recorded");
        serde_json::from_str(&raw).unwrap()
    };
    assert_eq!(approved(home.path()), ["GH_TOKEN", "GITHUB_TOKEN"]);

    // A manifest edit adds a new name; it is not approved until enable.
    let installed = plugins_root(home.path()).join("docker/plugin.toml");
    let edited = std::fs::read_to_string(&installed).unwrap().replace(
        "env_passthrough = [\"GH_TOKEN\", \"GITHUB_TOKEN\"]",
        "env_passthrough = [\"GH_TOKEN\", \"NEW_TOKEN\"]",
    );
    std::fs::write(&installed, edited).unwrap();
    assert_eq!(approved(home.path()), ["GH_TOKEN", "GITHUB_TOKEN"]);

    let disabled = run(home.path(), &["plugin", "disable", "docker"]);
    assert!(disabled.success, "disable: {}", disabled.stderr);
    assert_eq!(
        approved(home.path()),
        ["GH_TOKEN", "GITHUB_TOKEN"],
        "disable does not approve changed names"
    );
    let enabled = run(home.path(), &["plugin", "enable", "docker"]);
    assert!(enabled.success, "enable: {}", enabled.stderr);
    assert_eq!(
        approved(home.path()),
        ["GH_TOKEN", "NEW_TOKEN"],
        "re-enable re-approves the manifest's current list"
    );
}

#[test]
fn enable_prints_approved_env_passthrough_names() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let manifest = format!(
        "env_passthrough = [\"GH_TOKEN\", \"GITHUB_TOKEN\"]\n{}",
        valid_manifest("docker")
    );
    let src = write_plugin_source(source.path(), "docker-src", &manifest);
    let installed = run(home.path(), &["plugin", "install", src.to_str().unwrap()]);
    assert!(installed.success, "install: {}", installed.stderr);

    let disabled = run(home.path(), &["plugin", "disable", "docker"]);
    assert!(disabled.success, "disable: {}", disabled.stderr);
    assert!(!disabled.stdout.contains("env_passthrough:"));

    let installed_manifest = plugins_root(home.path()).join("docker/plugin.toml");
    let edited = std::fs::read_to_string(&installed_manifest)
        .unwrap()
        .replace(
            "env_passthrough = [\"GH_TOKEN\", \"GITHUB_TOKEN\"]",
            "env_passthrough = [\"GH_TOKEN\", \"NEW_TOKEN\"]",
        );
    std::fs::write(&installed_manifest, edited).unwrap();

    let enabled = run(home.path(), &["plugin", "enable", "docker"]);
    assert!(enabled.success, "enable: {}", enabled.stderr);
    assert_eq!(
        enabled.stdout.lines().collect::<Vec<_>>(),
        ["enabled: docker", "env_passthrough: GH_TOKEN, NEW_TOKEN"],
        "enable discloses the names it approves: {:?}",
        enabled.stdout
    );
    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    let raw = db
        .plugin_settings_repo()
        .get("docker", "env_passthrough_approved")
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&raw).unwrap(),
        ["GH_TOKEN", "NEW_TOKEN"]
    );
}

#[test]
fn install_requires_force_to_replace_and_preserves_disabled_state() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let src = write_plugin_source(source.path(), "docker-src", &valid_manifest("docker"));

    let first = run(home.path(), &["plugin", "install", src.to_str().unwrap()]);
    assert!(first.success, "first install: {}", first.stderr);
    let disabled = run(home.path(), &["plugin", "disable", "docker"]);
    assert!(disabled.success, "disable: {}", disabled.stderr);

    let updated = valid_manifest("docker").replace("version = \"0.1.0\"", "version = \"0.2.0\"");
    std::fs::write(src.join("plugin.toml"), updated).unwrap();
    std::fs::write(src.join("assets/help.txt"), "updated asset").unwrap();

    let refused = run(home.path(), &["plugin", "install", src.to_str().unwrap()]);
    assert!(!refused.success, "existing install must require --force");
    assert_eq!(refused.code, Some(1));
    assert!(
        refused.stderr.contains("already installed: docker"),
        "stderr: {}",
        refused.stderr
    );

    let forced = run(
        home.path(),
        &["plugin", "install", src.to_str().unwrap(), "--force"],
    );
    assert!(forced.success, "force install: {}", forced.stderr);
    let dest = plugins_root(home.path()).join("docker");
    assert!(
        std::fs::read_to_string(dest.join("plugin.toml"))
            .unwrap()
            .contains("0.2.0")
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("assets/help.txt")).unwrap(),
        "updated asset"
    );
    let list = list_json(home.path());
    let docker = find_entry(&list, "docker");
    assert_eq!(docker["version"], "0.2.0");
    assert_eq!(
        docker["enabled"], false,
        "force reinstall must preserve disabled state"
    );
}

#[test]
fn reinstall_and_remove_preserve_plugin_data_outside_the_install_dir() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let src = write_plugin_source(source.path(), "docker-src", &valid_manifest("docker"));
    let installed = run(home.path(), &["plugin", "install", src.to_str().unwrap()]);
    assert!(installed.success, "install: {}", installed.stderr);

    let legacy_data = plugins_root(home.path()).join("docker/data");
    std::fs::create_dir_all(&legacy_data).unwrap();
    std::fs::write(legacy_data.join("settings.json"), "{\"legacy\":true}").unwrap();
    let forced = run(
        home.path(),
        &["plugin", "install", src.to_str().unwrap(), "--force"],
    );
    assert!(forced.success, "force reinstall: {}", forced.stderr);
    let data_dir = data_root(home.path()).join("plugin-data/docker");
    assert_eq!(
        std::fs::read_to_string(data_dir.join("settings.json")).unwrap(),
        "{\"legacy\":true}"
    );
    assert!(!legacy_data.exists(), "legacy data dir must be migrated");

    std::fs::write(data_dir.join("cache.json"), "{}").unwrap();
    let removed = run(home.path(), &["plugin", "remove", "docker"]);
    assert!(removed.success, "remove: {}", removed.stderr);
    assert!(
        data_dir.join("cache.json").is_file(),
        "plugin remove must not touch plugin data"
    );
}

#[test]
fn install_migrates_legacy_data_dir_and_replaces_leftover_directory() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];
    let legacy = plugins_root(home.path()).join("github/data");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("settings.json"), r#"{"kept":true}"#).unwrap();

    let out = run_with_env(
        home.path(),
        &["plugin", "install", "github", "--format", "json"],
        &env,
    );
    assert!(
        out.success,
        "legacy leftover must not block install: {}",
        out.stderr
    );
    let value = parse_json(&out);
    assert_eq!(value["id"], "github");
    let installed = plugins_root(home.path()).join("github");
    assert!(installed.join("plugin.toml").is_file());
    assert!(!installed.join("data").exists(), "legacy data moved out");
    let migrated = data_root(home.path()).join("plugin-data/github");
    assert_eq!(
        std::fs::read_to_string(migrated.join("settings.json")).unwrap(),
        r#"{"kept":true}"#
    );
}

#[test]
fn install_refuses_nonempty_non_plugin_destination_and_keeps_files() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];
    let destination = plugins_root(home.path()).join("github");
    let legacy = destination.join("data");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("settings.json"), r#"{"kept":true}"#).unwrap();
    std::fs::create_dir_all(destination.join("src")).unwrap();
    std::fs::write(destination.join("src/main.rs"), "fn main() {}").unwrap();

    let out = run_with_env(home.path(), &["plugin", "install", "github"], &env);
    assert!(
        !out.success,
        "a nonempty destination without plugin.toml must not be deleted"
    );
    assert!(
        out.stderr.contains(&format!(
            "destination exists without plugin.toml: {} (use --force to replace)",
            destination.display()
        )),
        "stderr: {}",
        out.stderr
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("src/main.rs")).unwrap(),
        "fn main() {}",
        "install must leave user files in place"
    );
    let migrated = data_root(home.path()).join("plugin-data/github/settings.json");
    assert_eq!(
        std::fs::read_to_string(migrated).unwrap(),
        r#"{"kept":true}"#,
        "legacy data migrates before the destination check"
    );
}

#[test]
fn install_warns_and_keeps_both_data_dirs_when_both_exist() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let src = bundled.join("github");
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];
    write_plugin(home.path(), "github", &valid_manifest("github"));
    let legacy_dir = plugins_root(home.path()).join("github/data");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("settings.json"), r#"{"legacy":true}"#).unwrap();
    let new_dir = data_root(home.path()).join("plugin-data/github");
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(new_dir.join("settings.json"), r#"{"new":true}"#).unwrap();

    let out = run_with_env(
        home.path(),
        &["plugin", "install", src.to_str().unwrap()],
        &env,
    );
    assert!(!out.success, "already installed must still refuse");
    let warnings: Vec<&str> = out
        .stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .collect();
    assert_eq!(warnings.len(), 1, "one warning line: {}", out.stderr);
    assert!(
        warnings[0].contains(&legacy_dir.display().to_string()),
        "warning names the legacy path: {}",
        warnings[0]
    );
    assert!(
        warnings[0].contains(&new_dir.display().to_string()),
        "warning names the new path: {}",
        warnings[0]
    );
    assert_eq!(
        std::fs::read_to_string(legacy_dir.join("settings.json")).unwrap(),
        r#"{"legacy":true}"#,
        "legacy data stays in place"
    );
    assert_eq!(
        std::fs::read_to_string(new_dir.join("settings.json")).unwrap(),
        r#"{"new":true}"#,
        "new data stays untouched"
    );
}

#[test]
fn install_moves_legacy_data_aside_when_both_data_dirs_exist() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let src = bundled.join("github");
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];
    let legacy_dir = plugins_root(home.path()).join("github/data");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("settings.json"), r#"{"legacy":true}"#).unwrap();
    let new_dir = data_root(home.path()).join("plugin-data/github");
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(new_dir.join("settings.json"), r#"{"new":true}"#).unwrap();

    let out = run_with_env(
        home.path(),
        &["plugin", "install", src.to_str().unwrap()],
        &env,
    );
    assert!(
        out.success,
        "leftover legacy data must not block install: {}",
        out.stderr
    );
    let installed = plugins_root(home.path()).join("github");
    assert!(installed.join("plugin.toml").is_file());
    assert_eq!(
        std::fs::read_to_string(new_dir.join("settings.json")).unwrap(),
        r#"{"new":true}"#,
        "new data stays untouched"
    );
    let plugin_data = data_root(home.path()).join("plugin-data");
    let backup = std::fs::read_dir(&plugin_data)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("github.legacy-"))
        })
        .expect("legacy data moved aside with timestamped name");
    assert_eq!(
        std::fs::read_to_string(backup.join("settings.json")).unwrap(),
        r#"{"legacy":true}"#,
        "legacy data preserved in moved-aside copy"
    );
    assert!(
        out.stderr.contains(&backup.display().to_string()),
        "stderr names moved data: {}",
        out.stderr
    );
}

#[test]
fn install_rejects_invalid_and_missing_sources() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();

    let missing = run(
        home.path(),
        &[
            "plugin",
            "install",
            source.path().join("nope").to_str().unwrap(),
        ],
    );
    assert!(!missing.success);
    assert!(
        missing.stderr.contains("plugin path not found"),
        "stderr: {}",
        missing.stderr
    );

    let broken = write_plugin_source(
        source.path(),
        "broken-src",
        &incompatible_manifest("broken"),
    );
    let invalid = run(
        home.path(),
        &["plugin", "install", broken.to_str().unwrap()],
    );
    assert!(!invalid.success);
    assert_eq!(invalid.code, Some(1));
    assert!(
        invalid.stderr.contains("incompatible api_version"),
        "stderr: {}",
        invalid.stderr
    );
    assert!(
        !plugins_root(home.path()).exists(),
        "invalid install must not copy or create the plugin directory"
    );
}

#[test]
fn remove_deletes_plugin_directory_and_cleans_db() {
    let home = tempfile::tempdir().unwrap();
    write_plugin(home.path(), "docker", &valid_manifest("docker"));
    write_plugin(home.path(), "other", &valid_manifest("other"));
    let list = list_json(home.path());
    assert_eq!(list.as_array().unwrap().len(), 2);

    {
        let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
        db.plugin_settings_repo()
            .set("docker", "theme", "dark")
            .unwrap();
        db.plugin_settings_repo()
            .set("other", "theme", "light")
            .unwrap();
        db.contribution_repo()
            .replace_for_plugin(
                "docker",
                &[rex_explorer_storage::StoredContribution {
                    plugin_id: "docker".into(),
                    contribution_id: "docker.panel".into(),
                    kind: "panel".into(),
                    title: "Docker".into(),
                    placement_page: Some("project.detail".into()),
                    placement_region: None,
                    priority: 10,
                    definition: "{}".into(),
                    lifecycle: "active".into(),
                    updated_at: "2026-01-01T00:00:00Z".into(),
                }],
            )
            .unwrap();
    }

    let docker_dir = plugins_root(home.path()).join("docker");
    let out = run(
        home.path(),
        &["plugin", "remove", "docker", "--format", "json"],
    );
    assert!(out.success, "remove exits 0: {}", out.stderr);
    let v = parse_json(&out);
    assert_eq!(v["id"], "docker");
    assert_eq!(v["path"], docker_dir.display().to_string());
    assert!(!docker_dir.exists(), "plugin directory must be removed");

    let list = list_json(home.path());
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], "other");
    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    assert!(db.plugin_repo().get("docker").unwrap().is_none());
    assert!(db.plugin_settings_repo().list("docker").unwrap().is_empty());
    assert!(
        db.contribution_repo()
            .list_for_plugin("docker")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        db.plugin_settings_repo().list("other").unwrap(),
        vec![("theme".to_string(), "light".to_string())]
    );

    let missing = run(home.path(), &["plugin", "remove", "missing"]);
    assert!(!missing.success);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("plugin not found: missing"),
        "stderr: {}",
        missing.stderr
    );
}

#[test]
fn remove_rejects_bundled_plugin() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled_dir = bundled.path().join("shared");
    std::fs::create_dir_all(&bundled_dir).unwrap();
    std::fs::write(bundled_dir.join("plugin.toml"), valid_manifest("shared")).unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "remove", "shared"], &env);
    assert!(!out.success, "bundled plugins cannot be removed");
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .contains("bundled plugin cannot be removed: shared"),
        "stderr: {}",
        out.stderr
    );
    assert!(bundled_dir.is_dir(), "bundled plugin must remain untouched");
}

#[test]
fn bundled_plugins_are_discovered_and_user_install_shadows_them() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled_shared = bundled.path().join("shared");
    std::fs::create_dir_all(&bundled_shared).unwrap();
    std::fs::write(
        bundled_shared.join("plugin.toml"),
        valid_manifest("shared").replace("Docker Integration", "Bundled Shared"),
    )
    .unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let list = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(list.success, "bundled list exits 0: {}", list.stderr);
    let value = parse_json(&list);
    let shared = find_entry(&value, "shared");
    assert_eq!(shared["status"], "valid");
    assert_eq!(shared["enabled"], true);
    assert_eq!(shared["name"], "Bundled Shared");
    assert_eq!(
        shared["manifest_path"],
        bundled_shared.join("plugin.toml").display().to_string()
    );

    let disabled = run_with_env(home.path(), &["plugin", "disable", "shared"], &env);
    assert!(disabled.success, "disable bundled: {}", disabled.stderr);
    let list = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert_eq!(find_entry(&parse_json(&list), "shared")["enabled"], false);

    // Installing a user copy with the same id shadows the bundled manifest,
    // while preserving the plugin's disabled state.
    let user_dir = plugins_root(home.path()).join("shared-user");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(
        user_dir.join("plugin.toml"),
        valid_manifest("shared")
            .replace("version = \"0.1.0\"", "version = \"0.9.0\"")
            .replace("Docker Integration", "User Shared"),
    )
    .unwrap();
    let list = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(list.success, "list with override: {}", list.stderr);
    let value = parse_json(&list);
    assert_eq!(
        value.as_array().unwrap().len(),
        1,
        "user copy shadows bundled entry: {value}"
    );
    let shared = find_entry(&value, "shared");
    assert_eq!(shared["name"], "User Shared");
    assert_eq!(shared["version"], "0.9.0");
    assert_eq!(
        shared["manifest_path"],
        user_dir.join("plugin.toml").display().to_string()
    );
    assert_eq!(shared["enabled"], false);

    // Removing the user copy reveals the bundled plugin again.
    let removed = run_with_env(home.path(), &["plugin", "remove", "shared"], &env);
    assert!(removed.success, "remove override: {}", removed.stderr);
    let list = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    let value = parse_json(&list);
    let shared = find_entry(&value, "shared");
    assert_eq!(shared["name"], "Bundled Shared");
    assert_eq!(shared["status"], "valid");
    assert_eq!(
        shared["enabled"], false,
        "removing a user override preserves the plugin's disabled state for the bundled fallback"
    );
}

fn bundled_github_manifest() -> String {
    r#"env_passthrough = ["GH_TOKEN", "GITHUB_TOKEN"]

[plugin]
id = "github"
name = "GitHub"
version = "0.1.0"
api_version = "2"
description = "Open pull requests and issues from GitHub"
author = "rex-explorer"

[[plugin.views]]
id = "github"
title = "GitHub"
refresh_secs = 120

[entrypoint]
command = "rex-explorer-plugin-github"

[capabilities]
project_actions = true
ui_contributions = true
pane_launch = false

[permissions]
filesystem = ["project_root", "plugin_data"]
process_execution = true
network = true
"#
    .to_string()
}

fn write_bundled_github(base: &Path) -> PathBuf {
    let dir = base.join("github");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.toml"), bundled_github_manifest()).unwrap();
    base.to_path_buf()
}

#[test]
fn install_by_bundled_id_records_env_approval_and_prints_disclosure() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];

    let out = run_with_env(
        home.path(),
        &["plugin", "install", "github", "--format", "json"],
        &env,
    );
    assert!(out.success, "bundled install: {}", out.stderr);
    let value = parse_json(&out);
    assert_eq!(value["id"], "github");
    assert_eq!(value["api_version"], "2");
    assert_eq!(
        value["env_passthrough"],
        serde_json::json!(["GH_TOKEN", "GITHUB_TOKEN"])
    );
    assert_eq!(value["views"][0]["id"], "github");
    let installed = plugins_root(home.path()).join("github/plugin.toml");
    assert!(installed.is_file(), "manifest copied into user plugins dir");
    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    let raw = db
        .plugin_settings_repo()
        .get("github", "env_passthrough_approved")
        .unwrap()
        .expect("approval recorded");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&raw).unwrap(),
        ["GH_TOKEN", "GITHUB_TOKEN"]
    );

    // The table form prints the same disclosure.
    let removed = run_with_env(home.path(), &["plugin", "remove", "github"], &env);
    assert!(removed.success, "remove: {}", removed.stderr);
    let table = run_with_env(home.path(), &["plugin", "install", "github"], &env);
    assert!(table.success, "table install: {}", table.stderr);
    assert!(
        table
            .stdout
            .contains("env_passthrough: GH_TOKEN, GITHUB_TOKEN"),
        "disclosure: {}",
        table.stdout
    );
    assert!(table.stdout.contains("views:        github (120s)"));
}

#[test]
fn install_bare_name_prefers_bundled_and_requires_dot_slash_for_a_local_dir() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let scratch = tempfile::tempdir().unwrap();
    let local = scratch.path().join("github");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(
        local.join("plugin.toml"),
        bundled_github_manifest().replace("version = \"0.1.0\"", "version = \"9.9.9\""),
    )
    .unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];

    // A bare name means the bundled id even when ./github exists in cwd.
    let installed = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "install", "github", "--format", "json"],
        &env,
    );
    assert!(installed.success, "bundled install: {}", installed.stderr);
    let value = parse_json(&installed);
    assert_eq!(value["version"], "0.1.0");

    // A path must contain '/', so ./github installs the local directory.
    let removed = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "remove", "github"],
        &env,
    );
    assert!(removed.success, "remove: {}", removed.stderr);
    let local_install = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "install", "./github", "--format", "json"],
        &env,
    );
    assert!(
        local_install.success,
        "local install: {}",
        local_install.stderr
    );
    let value = parse_json(&local_install);
    assert_eq!(value["version"], "9.9.9");

    // A bare name with no bundled match but a local dir refuses clearly.
    let local_only = scratch.path().join("localonly");
    std::fs::create_dir_all(&local_only).unwrap();
    std::fs::write(local_only.join("plugin.toml"), valid_manifest("localonly")).unwrap();
    let refused = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "install", "localonly"],
        &env,
    );
    assert!(!refused.success);
    assert!(
        refused
            .stderr
            .contains("use ./localonly to install from a path"),
        "stderr: {}",
        refused.stderr
    );

    // A bare name that is an existing file gets the same path hint, not
    // "plugin path not found".
    std::fs::write(
        scratch.path().join("plugin.toml"),
        valid_manifest("localonly"),
    )
    .unwrap();
    let file_refused = run_in_with_env(
        home.path(),
        Some(scratch.path()),
        &["plugin", "install", "plugin.toml"],
        &env,
    );
    assert!(!file_refused.success);
    assert!(
        file_refused
            .stderr
            .contains("use ./plugin.toml to install from a path"),
        "stderr: {}",
        file_refused.stderr
    );
    assert!(
        !plugins_root(home.path()).join("localonly").exists(),
        "nothing may be installed from the refused bare name"
    );
}

#[test]
fn info_marks_unapproved_env_names_and_enable_json_includes_approved() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled = write_bundled_github(bundled.path());
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.to_str().unwrap(),
    )];

    let info = run_with_env(
        home.path(),
        &["plugin", "info", "github", "--format", "json"],
        &env,
    );
    assert!(info.success, "info: {}", info.stderr);
    let value = parse_json(&info);
    assert_eq!(
        value["env_passthrough"],
        serde_json::json!(["GH_TOKEN", "GITHUB_TOKEN"])
    );
    assert_eq!(
        value["env_passthrough_unapproved"],
        serde_json::json!(["GH_TOKEN", "GITHUB_TOKEN"])
    );
    let table = run_with_env(home.path(), &["plugin", "info", "github"], &env);
    assert!(table.success, "table info: {}", table.stderr);
    assert!(
        table
            .stdout
            .contains("env_passthrough: GH_TOKEN (not approved), GITHUB_TOKEN (not approved)"),
        "table info must mark unapproved names: {}",
        table.stdout
    );

    // Installing from the bundled id approves the names; info no longer marks them.
    let installed = run_with_env(home.path(), &["plugin", "install", "github"], &env);
    assert!(installed.success, "install: {}", installed.stderr);
    let approved_info = run_with_env(
        home.path(),
        &["plugin", "info", "github", "--format", "json"],
        &env,
    );
    let value = parse_json(&approved_info);
    assert!(value.get("env_passthrough_unapproved").is_none(), "{value}");

    // enable --json reports the approved names it recorded.
    let disabled = run_with_env(home.path(), &["plugin", "disable", "github"], &env);
    assert!(disabled.success, "disable: {}", disabled.stderr);
    let enabled = run_with_env(
        home.path(),
        &["plugin", "enable", "github", "--format", "json"],
        &env,
    );
    assert!(enabled.success, "enable: {}", enabled.stderr);
    let value = parse_json(&enabled);
    assert_eq!(
        value,
        serde_json::json!({
            "id": "github",
            "enabled": true,
            "env_passthrough": ["GH_TOKEN", "GITHUB_TOKEN"]
        })
    );
}

fn write_bundled_plugin(base: &Path, dir: &str, toml: &str) -> PathBuf {
    let dir = base.join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.toml"), toml).unwrap();
    dir
}

fn manifest_with_version(id: &str, version: &str) -> String {
    valid_manifest(id).replace("version = \"0.1.0\"", &format!("version = \"{version}\""))
}

fn manifest_with_env(id: &str, version: &str, envs: &[&str]) -> String {
    let names = envs
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "env_passthrough = [{names}]\n{}",
        manifest_with_version(id, version)
    )
}

fn upgrade_backups(home: &Path, id: &str) -> Vec<PathBuf> {
    let prefix = format!("{id}.upgraded-");
    let Ok(entries) = std::fs::read_dir(plugins_root(home)) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect()
}

fn staging_leftovers(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(plugins_root(home)) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(".upgrading-") || name.starts_with(".installing-")
                })
        })
        .collect()
}

#[test]
fn list_upgrades_bundled_plugin_over_stale_user_copy() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    let bundled_dir = write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    std::fs::write(bundled_dir.join("new-file.txt"), "from 0.2.0").unwrap();
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let user_dir = plugins_root(home.path()).join("github");
    std::fs::write(user_dir.join("user-note.txt"), "keep me").unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    // Seed the database at the stale version without upgrading.
    let seeded = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &env,
    );
    assert!(seeded.success, "seeded list: {}", seeded.stderr);
    let seeded_json = parse_json(&seeded);
    let entry = find_entry(&seeded_json, "github");
    assert_eq!(entry["version"], "0.1.0");
    assert_eq!(entry["origin"], "user");
    assert!(upgrade_backups(home.path(), "github").is_empty());

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.2.0");
    assert_eq!(entry["origin"], "bundled-over-user");
    assert_eq!(
        entry["manifest_path"],
        user_dir.join("plugin.toml").display().to_string()
    );
    assert!(
        out.stderr.contains("upgraded plugin github 0.1.0 -> 0.2.0"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        std::fs::read_to_string(user_dir.join("plugin.toml"))
            .unwrap()
            .contains("version = \"0.2.0\"")
    );
    assert_eq!(
        std::fs::read_to_string(user_dir.join("new-file.txt")).unwrap(),
        "from 0.2.0"
    );

    let backups = upgrade_backups(home.path(), "github");
    assert_eq!(backups.len(), 1, "one rollback copy: {backups:?}");
    assert_eq!(
        std::fs::read_to_string(backups[0].join("user-note.txt")).unwrap(),
        "keep me"
    );
    assert!(
        std::fs::read_to_string(backups[0].join("plugin.toml"))
            .unwrap()
            .contains("version = \"0.1.0\"")
    );
    assert!(staging_leftovers(home.path()).is_empty());

    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    let record = db.plugin_repo().get("github").unwrap().expect("record");
    assert_eq!(record.version, "0.2.0");

    // A second run is a no-op: no new backup and no upgrade notice.
    let again = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(again.success, "second list: {}", again.stderr);
    let again_json = parse_json(&again);
    let entry = find_entry(&again_json, "github");
    assert_eq!(entry["version"], "0.2.0");
    assert_eq!(entry["origin"], "bundled-over-user");
    assert!(
        !again.stderr.contains("upgraded plugin"),
        "{}",
        again.stderr
    );
    assert_eq!(upgrade_backups(home.path(), "github").len(), 1);
}

#[test]
fn list_upgrade_reapproves_changed_env_passthrough() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_env("github", "0.2.0", &["NEW_TOKEN"]),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_env("github", "0.1.0", &["OLD_TOKEN"]),
    );
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];
    let seeded = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &env,
    );
    assert!(seeded.success, "seeded list: {}", seeded.stderr);
    {
        let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
        db.plugin_settings_repo()
            .set("github", "env_passthrough_approved", r#"["OLD_TOKEN"]"#)
            .unwrap();
    }

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(
        out.stderr.contains("env_passthrough changed"),
        "stderr: {}",
        out.stderr
    );
    assert!(out.stderr.contains("NEW_TOKEN"), "stderr: {}", out.stderr);
    let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
    let raw = db
        .plugin_settings_repo()
        .get("github", "env_passthrough_approved")
        .unwrap()
        .expect("approved recorded");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&raw).unwrap(),
        ["NEW_TOKEN"]
    );
}

#[test]
fn list_upgrade_with_unchanged_env_passthrough_has_no_env_notice() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_env("github", "0.2.0", &["GH_TOKEN"]),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_env("github", "0.1.0", &["GH_TOKEN"]),
    );
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];
    let seeded = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &env,
    );
    assert!(seeded.success, "seeded list: {}", seeded.stderr);
    {
        let db = rex_explorer_storage::Database::open(&db_path(home.path())).unwrap();
        db.plugin_settings_repo()
            .set("github", "env_passthrough_approved", r#"["GH_TOKEN"]"#)
            .unwrap();
    }

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(
        out.stderr.contains("upgraded plugin github"),
        "{}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("env_passthrough"),
        "unchanged env must not produce a notice: {}",
        out.stderr
    );
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.2.0");
}

#[test]
fn list_leaves_equal_version_user_copy_untouched() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let user_dir = plugins_root(home.path()).join("github");
    std::fs::write(user_dir.join("user-note.txt"), "keep me").unwrap();
    let manifest_path = user_dir.join("plugin.toml");
    let before = std::fs::metadata(&manifest_path)
        .unwrap()
        .modified()
        .unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.1.0");
    assert_eq!(entry["origin"], "user");
    assert_eq!(
        std::fs::metadata(&manifest_path)
            .unwrap()
            .modified()
            .unwrap(),
        before,
        "equal version must not rewrite the manifest"
    );
    assert_eq!(
        std::fs::read_to_string(user_dir.join("user-note.txt")).unwrap(),
        "keep me"
    );
    assert!(upgrade_backups(home.path(), "github").is_empty());
    assert!(staging_leftovers(home.path()).is_empty());
    assert!(!out.stderr.contains("upgraded plugin"), "{}", out.stderr);
}

#[test]
fn list_leaves_newer_user_copy_untouched() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.3.0"),
    );
    let user_dir = plugins_root(home.path()).join("github");
    std::fs::write(user_dir.join("user-note.txt"), "keep me").unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.3.0");
    assert_eq!(entry["origin"], "user");
    assert_eq!(
        std::fs::read_to_string(user_dir.join("user-note.txt")).unwrap(),
        "keep me"
    );
    assert!(upgrade_backups(home.path(), "github").is_empty());
    assert!(!out.stderr.contains("upgraded plugin"), "{}", out.stderr);
}

#[test]
fn list_leaves_invalid_user_manifest_untouched_with_note() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    let manifest_path = write_plugin(home.path(), "github", &incompatible_manifest("github"));
    let before = std::fs::read_to_string(&manifest_path).unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(
        out.stderr
            .contains("skipped plugin github: user manifest is invalid"),
        "stderr: {}",
        out.stderr
    );
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["status"], "invalid");
    assert_eq!(std::fs::read_to_string(&manifest_path).unwrap(), before);
    assert!(upgrade_backups(home.path(), "github").is_empty());
    assert!(staging_leftovers(home.path()).is_empty());
}

#[test]
fn list_leaves_third_party_user_plugin_untouched() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(home.path(), "docker", &valid_manifest("docker"));
    let docker_dir = plugins_root(home.path()).join("docker");
    std::fs::write(docker_dir.join("user-note.txt"), "keep me").unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    let list = parse_json(&out);
    let docker = find_entry(&list, "docker");
    assert_eq!(docker["version"], "0.1.0");
    assert_eq!(docker["origin"], "user");
    assert_eq!(
        std::fs::read_to_string(docker_dir.join("user-note.txt")).unwrap(),
        "keep me"
    );
    assert!(upgrade_backups(home.path(), "docker").is_empty());
    assert_eq!(find_entry(&list, "github")["origin"], "bundled");
}

#[test]
fn plugin_list_no_sync_flag_and_env_skip_upgrade() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let no_sync = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &env,
    );
    assert!(no_sync.success, "no-sync list: {}", no_sync.stderr);
    let no_sync_json = parse_json(&no_sync);
    let entry = find_entry(&no_sync_json, "github");
    assert_eq!(entry["version"], "0.1.0");
    assert_eq!(entry["origin"], "user");
    assert!(!no_sync.stderr.contains("upgraded plugin"));
    assert!(upgrade_backups(home.path(), "github").is_empty());

    let env_skip = run_with_env(
        home.path(),
        &["plugin", "list", "--format", "json"],
        &[
            (
                "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
                bundled.path().to_str().unwrap(),
            ),
            ("REX_EXPLORER_PLUGIN_NO_SYNC", "1"),
        ],
    );
    assert!(env_skip.success, "env-skip list: {}", env_skip.stderr);
    let env_skip_json = parse_json(&env_skip);
    let entry = find_entry(&env_skip_json, "github");
    assert_eq!(entry["version"], "0.1.0");
    assert!(!env_skip.stderr.contains("upgraded plugin"));
    assert!(upgrade_backups(home.path(), "github").is_empty());

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "normal list: {}", out.stderr);
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.2.0");
    assert_eq!(entry["origin"], "bundled-over-user");
    assert_eq!(upgrade_backups(home.path(), "github").len(), 1);
}

#[test]
fn plugin_info_triggers_bundled_upgrade() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(
        home.path(),
        &["plugin", "info", "github", "--format", "json"],
        &env,
    );
    assert!(out.success, "info: {}", out.stderr);
    let value = parse_json(&out);
    assert_eq!(value["version"], "0.2.0");
    assert!(out.stderr.contains("upgraded plugin github 0.1.0 -> 0.2.0"));
    assert_eq!(upgrade_backups(home.path(), "github").len(), 1);
}

#[test]
fn concurrent_syncs_wait_and_only_upgrade_once() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let bundled_env = bundled.path().to_str().unwrap().to_string();
    // Seed the database first so the only shared work left is the sync.
    let seeded = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &[("REX_EXPLORER_BUNDLED_PLUGINS_DIR", bundled_env.as_str())],
    );
    assert!(seeded.success, "seeded list: {}", seeded.stderr);
    let lock_path = plugins_root(home.path()).join(".sync.lock");
    let guard =
        rex_explorer_cli::lock::acquire(&lock_path, std::time::Duration::from_secs(2)).unwrap();

    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
            .env("HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env("REX_EXPLORER_BUNDLED_PLUGINS_DIR", &bundled_env)
            .args(["plugin", "list", "--format", "json"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("binary must spawn")
    };
    let mut first = spawn();
    let mut second = spawn();
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(
        first.try_wait().unwrap().is_none(),
        "first sync must wait for the lock"
    );
    assert!(
        second.try_wait().unwrap().is_none(),
        "second sync must wait for the lock"
    );
    drop(guard);

    for out in [
        first.wait_with_output().expect("first output"),
        second.wait_with_output().expect("second output"),
    ] {
        assert!(
            out.status.success(),
            "stdout: {:?} stderr: {:?}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let value: Value = serde_json::from_slice(&out.stdout).expect("list json");
        assert_eq!(find_entry(&value, "github")["version"], "0.2.0");
    }
    assert_eq!(
        upgrade_backups(home.path(), "github").len(),
        1,
        "only one concurrent sync may upgrade"
    );
    assert!(staging_leftovers(home.path()).is_empty());
}

#[test]
fn sync_migrates_legacy_plugin_data_before_upgrading() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let legacy_data = plugins_root(home.path()).join("github/data");
    std::fs::create_dir_all(&legacy_data).unwrap();
    std::fs::write(legacy_data.join("settings.json"), "{\"keep\":true}").unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let seeded = run_with_env(
        home.path(),
        &["plugin", "list", "--no-sync", "--format", "json"],
        &env,
    );
    assert!(seeded.success, "seeded list: {}", seeded.stderr);

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(
        out.stderr.contains("upgraded plugin github 0.1.0 -> 0.2.0"),
        "stderr: {}",
        out.stderr
    );
    let list = parse_json(&out);
    assert_eq!(find_entry(&list, "github")["version"], "0.2.0");
    let data_dir = data_root(home.path()).join("plugin-data/github");
    assert_eq!(
        std::fs::read_to_string(data_dir.join("settings.json")).unwrap(),
        "{\"keep\":true}"
    );
    assert!(
        !legacy_data.exists(),
        "legacy data must move out before the swap"
    );
    let backups = upgrade_backups(home.path(), "github");
    assert_eq!(backups.len(), 1);
    assert!(
        !backups[0].join("data").exists(),
        "backup must not carry the migrated legacy data"
    );
}

#[test]
fn sync_repairs_stranded_backup_before_deciding_upgrade() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    let stranded = plugins_root(home.path()).join("github.upgraded-100");
    std::fs::create_dir_all(&stranded).unwrap();
    std::fs::write(
        stranded.join("plugin.toml"),
        manifest_with_version("github", "0.1.0"),
    )
    .unwrap();
    std::fs::write(stranded.join("user-note.txt"), "keep me").unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(
        out.stderr.contains("upgraded plugin github 0.1.0 -> 0.2.0"),
        "restored copy must then follow version rules: {}",
        out.stderr
    );
    let list = parse_json(&out);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.2.0");
    assert_eq!(entry["origin"], "bundled-over-user");
    assert!(
        plugins_root(home.path())
            .join("github/plugin.toml")
            .is_file(),
        "stranded backup must be restored into place"
    );
    let backups = upgrade_backups(home.path(), "github");
    assert_eq!(backups.len(), 1, "the repaired copy is the new backup");
    assert_eq!(
        std::fs::read_to_string(backups[0].join("user-note.txt")).unwrap(),
        "keep me"
    );
}

#[test]
fn sync_keeps_only_two_newest_upgrade_backups() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let root = plugins_root(home.path());
    for timestamp in ["100", "200", "300"] {
        let backup = root.join(format!("github.upgraded-{timestamp}"));
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("marker.txt"), timestamp).unwrap();
    }
    std::fs::create_dir_all(root.join("docker")).unwrap();
    let other_backup = root.join("docker.upgraded-50");
    std::fs::create_dir_all(&other_backup).unwrap();
    std::fs::write(other_backup.join("marker.txt"), "docker").unwrap();
    let unrelated = root.join("keep-me");
    std::fs::create_dir_all(&unrelated).unwrap();
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let out = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(out.success, "list: {}", out.stderr);
    assert!(!root.join("github.upgraded-100").exists(), "oldest removed");
    assert!(root.join("github.upgraded-200").exists());
    assert!(root.join("github.upgraded-300").exists());
    assert_eq!(upgrade_backups(home.path(), "github").len(), 2);
    assert!(
        other_backup.exists(),
        "only the two-newest rule applies per id"
    );
    assert!(unrelated.exists(), "non-backup entries are untouched");
}

#[test]
fn force_reinstall_removes_upgrade_backups_and_restores_user_origin() {
    let home = tempfile::tempdir().unwrap();
    let bundled = tempfile::tempdir().unwrap();
    write_bundled_plugin(
        bundled.path(),
        "github",
        &manifest_with_version("github", "0.2.0"),
    );
    write_plugin(
        home.path(),
        "github",
        &manifest_with_version("github", "0.1.0"),
    );
    let source = tempfile::tempdir().unwrap();
    let src = write_plugin_source(
        source.path(),
        "github-src",
        &manifest_with_version("github", "0.2.0"),
    );
    let env = [(
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        bundled.path().to_str().unwrap(),
    )];

    let upgraded = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(upgraded.success, "list: {}", upgraded.stderr);
    let list = parse_json(&upgraded);
    assert_eq!(find_entry(&list, "github")["origin"], "bundled-over-user");
    assert_eq!(upgrade_backups(home.path(), "github").len(), 1);

    let forced = run_with_env(
        home.path(),
        &["plugin", "install", src.to_str().unwrap(), "--force"],
        &env,
    );
    assert!(forced.success, "force install: {}", forced.stderr);
    assert!(
        upgrade_backups(home.path(), "github").is_empty(),
        "force reinstall must clear stale upgrade backups"
    );

    let after = run_with_env(home.path(), &["plugin", "list", "--format", "json"], &env);
    assert!(after.success, "list after: {}", after.stderr);
    let list = parse_json(&after);
    let entry = find_entry(&list, "github");
    assert_eq!(entry["version"], "0.2.0");
    assert_eq!(entry["origin"], "user");
}
