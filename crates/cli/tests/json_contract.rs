//! JSON contract tests (plan Task 0.2, spec §6.2).
//!
//! Every JSON-emitting subcommand is run end-to-end against the real binary:
//! once against an empty registry and once with a fixture project (tempfile).
//! Output is parsed with serde_json and the SHAPE is asserted — field names
//! and JSON types — not the values. This file is the lock for the contract
//! documented in `docs/cli-json.md`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
}

/// Data directory that `data_dir()` resolves to in the child, given the
/// HOME override (mirrors `plugin_cli.rs`).
fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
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
    let out: Output = bin()
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .args(args)
        .output()
        .expect("binary must spawn");
    Run {
        success: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn parse(run: &Run) -> Value {
    serde_json::from_str(&run.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not a single JSON document ({e})\nstdout: {:?}\nstderr: {:?}",
            run.stdout, run.stderr
        )
    })
}

fn run_json(home: &Path, args: &[&str]) -> Value {
    let out = run(home, args);
    assert!(
        out.success,
        "`{}` must exit 0: stdout: {:?} stderr: {:?}",
        args.join(" "),
        out.stdout,
        out.stderr
    );
    parse(&out)
}

/// Create a fixture project directory and register it. The project lives
/// under `home/projects/<name>` so both tempdirs stay alive for the test.
/// Returns (home, project dir, project json).
fn fixture(name: &str) -> (tempfile::TempDir, PathBuf, Value) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("projects").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let project = run_json(
        home.path(),
        &["add", dir.to_str().unwrap(), "--format", "json"],
    );
    (home, dir, project)
}

/// Snapshot of the `Project` record shape (docs/cli-json.md §"Project record").
fn assert_project_shape(v: &Value) {
    let obj = v
        .as_object()
        .unwrap_or_else(|| panic!("project record must be a JSON object: {v}"));
    let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "available",
            "created_at",
            "description",
            "favorite",
            "id",
            "last_opened_at",
            "metadata",
            "name",
            "root_path",
            "updated_at",
        ],
        "project record key set must stay stable: {v}"
    );
    assert!(v["id"].is_string(), "id: string uuid, got {v}");
    assert!(v["name"].is_string(), "name: string, got {v}");
    assert!(
        v["description"].is_string() || v["description"].is_null(),
        "description: string|null, got {v}"
    );
    assert!(v["root_path"].is_string(), "root_path: string, got {v}");
    assert!(v["created_at"].is_string(), "created_at: string, got {v}");
    assert!(v["updated_at"].is_string(), "updated_at: string, got {v}");
    assert!(
        v["last_opened_at"].is_string() || v["last_opened_at"].is_null(),
        "last_opened_at: string|null, got {v}"
    );
    assert!(v["favorite"].is_boolean(), "favorite: bool, got {v}");
    assert!(v["available"].is_boolean(), "available: bool, got {v}");
    assert!(
        v["metadata"].is_object() || v["metadata"].is_null(),
        "metadata: object|null, got {v}"
    );
}

/// Snapshot of the `Repository` record shape (docs/cli-json.md §"Repository record").
fn assert_repository_shape(v: &Value) {
    let obj = v
        .as_object()
        .unwrap_or_else(|| panic!("repository record must be a JSON object: {v}"));
    let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "created_at",
            "default_branch",
            "id",
            "remote_url",
            "root_path",
            "updated_at"
        ],
        "repository record key set must stay stable: {v}"
    );
    assert!(v["id"].is_string(), "id: string uuid, got {v}");
    assert!(v["root_path"].is_string(), "root_path: string, got {v}");
    assert!(
        v["remote_url"].is_string() || v["remote_url"].is_null(),
        "remote_url: string|null, got {v}"
    );
    assert!(
        v["default_branch"].is_string() || v["default_branch"].is_null(),
        "default_branch: string|null, got {v}"
    );
    assert!(v["created_at"].is_string(), "created_at: string, got {v}");
    assert!(v["updated_at"].is_string(), "updated_at: string, got {v}");
}

/// Snapshot of the generic mutation record (docs/cli-json.md §"Mutation record").
fn assert_mutation_shape(v: &Value, action: &str, id: &Value) {
    let obj = v
        .as_object()
        .unwrap_or_else(|| panic!("mutation record must be a JSON object: {v}"));
    let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["action", "id", "ok"],
        "mutation key set must stay stable: {v}"
    );
    assert_eq!(v["ok"], true, "ok is always true on success: {v}");
    assert_eq!(v["action"], action, "action: {v}");
    assert_eq!(&v["id"], id, "id: {v}");
}

fn assert_array_shape<'a>(v: &'a Value, mut f: impl FnMut(&'a Value)) {
    let items = v
        .as_array()
        .unwrap_or_else(|| panic!("expected a JSON array: {v}"));
    for item in items {
        f(item);
    }
}

// ---------------------------------------------------------------- add

#[test]
fn add_json_shape_on_empty_registry() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("sandx");
    std::fs::create_dir_all(&dir).unwrap();

    let v = run_json(
        home.path(),
        &["add", dir.to_str().unwrap(), "--format", "json"],
    );
    assert_project_shape(&v);
    assert_eq!(v["name"], "sandx");
    assert_eq!(v["favorite"], false);
    assert!(
        v["last_opened_at"].is_null(),
        "fresh project never opened: {v}"
    );

    // Duplicate add is idempotent: same id, still one record.
    let again = run_json(
        home.path(),
        &["add", dir.to_str().unwrap(), "--format", "json"],
    );
    assert_eq!(
        again["id"], v["id"],
        "duplicate add returns existing record"
    );
}

// ---------------------------------------------------------------- rename

#[test]
fn rename_json_shape() {
    let (home, _dir, project) = fixture("old-name");
    let v = run_json(
        home.path(),
        &["rename", "old-name", "new-name", "--format", "json"],
    );
    assert_project_shape(&v);
    assert_eq!(v["name"], "new-name");
    assert_eq!(v["id"], project["id"], "rename keeps id stable");
}

// ---------------------------------------------------------------- remove

#[test]
fn remove_json_shape() {
    let (home, _dir, project) = fixture("temp");
    let id = project["id"].as_str().unwrap().to_string();

    let v = run_json(home.path(), &["remove", &id, "--format", "json"]);
    assert_mutation_shape(&v, "remove", &Value::String(id));

    // Registry is empty again and still valid JSON.
    let list = run_json(home.path(), &["list", "--format", "json"]);
    assert_eq!(list, Value::Array(vec![]));
}

// ---------------------------------------------------------------- open

#[test]
fn open_json_shape_marks_opened() {
    let (home, dir, _project) = fixture("openable");

    let v = run_json(home.path(), &["open", "openable", "--format", "json"]);
    assert_project_shape(&v);
    assert!(
        v["last_opened_at"].is_string(),
        "open must mark the project opened: {v}"
    );
    // root_path is the machine-usable project path (table mode prints it bare).
    assert_eq!(
        v["root_path"],
        dir.canonicalize().unwrap().display().to_string()
    );
}

#[test]
fn open_json_does_not_invoke_rex_by_default() {
    // spec §10: plain `open` only prints the path and marks opened — it must
    // never touch Rex. A `rex` binary on PATH that fails loudly if invoked.
    let (home, _dir, _project) = fixture("no-rex");
    let scratch = tempfile::tempdir().unwrap();
    let rex = scratch.path().join("rex");
    write_script(&rex, "#!/bin/sh\necho 'REX WAS INVOKED' >&2\nexit 1\n");

    let out = run(home.path(), &["open", "no-rex", "--format", "json"]);
    assert!(out.success, "open --format json exits 0: {}", out.stderr);
    let v = parse(&out);
    assert_project_shape(&v);
    assert!(
        !out.stderr.contains("REX WAS INVOKED"),
        "open must not invoke rex: {:?}",
        out.stderr
    );
}

// ---------------------------------------------------------------- favorite

#[test]
fn favorite_json_shape_toggles() {
    let (home, _dir, project) = fixture("favme");

    let v = run_json(home.path(), &["favorite", "favme", "--format", "json"]);
    assert_project_shape(&v);
    assert_eq!(v["id"], project["id"]);
    assert_eq!(
        v["favorite"], true,
        "first favorite call sets favorite: {v}"
    );

    let v = run_json(home.path(), &["favorite", "favme", "--format", "json"]);
    assert_eq!(
        v["favorite"], false,
        "second favorite call toggles off: {v}"
    );
}

// ---------------------------------------------------------------- refresh

#[test]
fn refresh_json_shape_on_empty_registry() {
    let home = tempfile::tempdir().unwrap();
    let v = run_json(home.path(), &["refresh", "--format", "json"]);
    assert_refresh_shape(&v, 0);
}

#[test]
fn refresh_json_shape_with_project() {
    let (home, _dir, _project) = fixture("stale");
    let v = run_json(home.path(), &["refresh", "--format", "json"]);
    assert_refresh_shape(&v, 0);
    // A project whose directory vanishes becomes unavailable but survives.
    let _ = std::fs::remove_dir_all(home.path().join("projects").join("stale"));
    let v = run_json(home.path(), &["refresh", "--format", "json"]);
    assert_refresh_shape(&v, 1);
}

/// `refresh` carries the mutation fields plus the unavailable count the Lua
/// adapter surfaces in its confirm line.
fn assert_refresh_shape(v: &Value, unavailable: u64) {
    assert!(v["ok"] == true, "ok: {v}");
    assert_eq!(v["action"], "refresh", "action: {v}");
    assert!(v["id"].is_null(), "id: null, got {v}");
    assert!(v["unavailable"].is_u64(), "unavailable: number, got {v}");
    assert_eq!(v["unavailable"], unavailable, "unavailable count: {v}");
}

// ---------------------------------------------------------------- list / search / info / discover

#[test]
fn list_json_shape_empty_and_populated() {
    let home = tempfile::tempdir().unwrap();
    let empty = run_json(home.path(), &["list", "--format", "json"]);
    assert_eq!(empty, Value::Array(vec![]));

    let (home, _dir, _project) = fixture("sandx");
    let v = run_json(home.path(), &["list", "--format", "json"]);
    assert_listed_project_shape(&v);
    assert_eq!(v.as_array().unwrap().len(), 1);
}

/// `list` rows carry the `open` session-label snapshot (spec §6.2/§6.1):
/// null until bookkeeping writes one, populated after `open --rex`.
#[test]
fn list_json_open_field_reflects_bookkeeping() {
    let (home, dir, project) = fixture("sandx");

    // Before: not open.
    let v = run_json(home.path(), &["list", "--format", "json"]);
    let row = &v[0];
    assert!(
        row.get("open").is_some(),
        "list row must carry an explicit open key (null), got {row}"
    );
    assert!(row["open"].is_null(), "open: null when not open, got {row}");

    // open --rex against a fake rex binary that prints a window_id.
    let fake_rex = home.path().join("fake-rex");
    write_script(
        &fake_rex,
        "#!/bin/sh\necho '{\"window_id\":\"window:fake-1\"}'\n",
    );
    let name = project["name"].as_str().unwrap().to_string();
    let out = bin()
        .env("HOME", home.path())
        .env_remove("XDG_DATA_HOME")
        .env("REX_EXPLORER_REX_BIN", &fake_rex)
        .args(["open", &name, "--rex", "--format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "open --rex failed");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("\"id\""),
        "open --rex json prints the project record"
    );

    // After: open carries the session-label snapshot (project name).
    let v = run_json(home.path(), &["list", "--format", "json"]);
    let row = &v[0];
    assert!(
        row["open"]["session_label"].is_string(),
        "open.session_label: string after open --rex, got {row}"
    );
    assert_eq!(row["open"]["session_label"], name);
    let _ = dir;
}

/// Write an executable script atomically (temp, sync, chmod, rename). Rename
/// keeps the inode, so a sibling test process forked mid-write that inherited
/// the open write fd can still hit ETXTBSY on Linux; the production spawn
/// retry covers that.
#[cfg(unix)]
fn write_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

#[cfg(not(unix))]
fn write_script(path: &std::path::Path, body: &str) {
    std::fs::write(path, body).unwrap();
}

/// Snapshot of a `list --format json` row: project fields + `open`.
fn assert_listed_project_shape(v: &Value) {
    assert_array_shape(v, |row| {
        assert!(
            row.get("open").is_some(),
            "list row must carry an explicit open key, got {row}"
        );
        assert!(
            row["open"].is_null() || row["open"]["session_label"].is_string(),
            "open: null | {{session_label: string}}, got {row}"
        );
        let mut obj = row.clone();
        obj.as_object_mut().unwrap().remove("open");
        assert_project_shape(&obj);
    });
}

// ---------------------------------------------------------------- list --facts

/// Snapshot of a `list --facts --format json` row: project fields + `open`
/// + `facts` + `repositories` (V3 spec §6.2).
fn assert_facts_row_shape(row: &Value) {
    let mut sorted_keys: Vec<&str> = row
        .as_object()
        .unwrap_or_else(|| panic!("listing row must be an object: {row}"))
        .keys()
        .map(String::as_str)
        .collect();
    sorted_keys.sort_unstable();
    assert_eq!(
        sorted_keys,
        [
            "available",
            "created_at",
            "description",
            "facts",
            "favorite",
            "id",
            "last_opened_at",
            "metadata",
            "name",
            "open",
            "repositories",
            "root_path",
            "updated_at",
        ],
        "--facts row key set must stay stable: {row}"
    );
    assert!(row["facts"]["subtitle_parts"].is_array(), "{row}");
    assert!(row["facts"]["detail_parts"].is_array(), "{row}");
    for part in row["facts"]["subtitle_parts"]
        .as_array()
        .unwrap()
        .iter()
        .chain(row["facts"]["detail_parts"].as_array().unwrap())
    {
        assert!(part.is_string(), "fact parts are strings: {row}");
    }
    assert!(row["repositories"].is_array(), "{row}");
    for repository in row["repositories"].as_array().unwrap() {
        let mut keys: Vec<&str> = repository
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["ahead", "behind", "branch", "dirty", "name"],
            "repository fact key set: {repository}"
        );
        assert!(repository["name"].is_string(), "{repository}");
        for field in ["branch", "dirty", "ahead", "behind"] {
            assert!(
                repository[field].is_null()
                    || repository[field].is_string()
                    || repository[field].is_u64(),
                "{field}: null | string | number, got {repository}"
            );
        }
    }
}

/// `list --format json` without `--facts` must stay byte-identical: no `facts`
/// and no `repositories` key may appear on any row.
#[test]
fn list_json_without_facts_is_unchanged() {
    let (home, _dir, _project) = fixture("plain");
    let listed = run(home.path(), &["list", "--format", "json"]);
    let v = parse(&listed);
    assert_listed_project_shape(&v);
    for row in v.as_array().unwrap() {
        assert!(
            row.get("facts").is_none(),
            "facts key must be absent: {row}"
        );
        assert!(
            row.get("repositories").is_none(),
            "repositories key must be absent: {row}"
        );
        let mut keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "available",
                "created_at",
                "description",
                "favorite",
                "id",
                "last_opened_at",
                "metadata",
                "name",
                "open",
                "root_path",
                "updated_at",
            ],
            "non-facts row key set must not grow: {row}"
        );
    }
}

/// With no plugins installed, `--facts` still emits the fixed key set with
/// empty parts — the Lua side never has to branch on key presence.
#[test]
fn list_facts_without_plugins_emits_empty_parts() {
    let (home, _dir, _project) = fixture("no-plugins");
    let v = run_json(home.path(), &["list", "--format", "json", "--facts"]);
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_facts_row_shape(&v[0]);
    assert_eq!(v[0]["facts"]["subtitle_parts"], Value::Array(vec![]));
    assert_eq!(v[0]["facts"]["detail_parts"], Value::Array(vec![]));
    assert_eq!(v[0]["repositories"], Value::Array(vec![]));
}

/// `facts` merge ordering + `repositories` presence are locked at the JSON
/// boundary using the pure merge helper (the plugin host path is covered by
/// `crates/plugin-runtime/tests/facts_sections.rs`).
#[test]
fn facts_merge_order_is_priority_then_id() {
    use rex_explorer_plugin_api::FactContribution;

    let fact = |id: &str, priority: i64, subtitle: &[&str], detail: &[&str]| FactContribution {
        id: id.to_string(),
        subtitle_parts: subtitle.iter().map(|s| s.to_string()).collect(),
        detail_parts: detail.iter().map(|s| s.to_string()).collect(),
        priority,
    };
    let merged = rex_explorer_cli::commands::merge_facts(&[
        fact("z.late", 30, &["z1", "z2"], &["dz"]),
        fact("a.first", 10, &["a1"], &[]),
        fact("m.tie", 10, &["m1"], &["dm"]),
    ]);
    assert_eq!(merged.subtitle_parts, ["a1", "m1", "z1", "z2"]);
    assert_eq!(merged.detail_parts, ["dm", "dz"]);

    // Empty input merges to empty parts, never null.
    let empty = rex_explorer_cli::commands::merge_facts(&[]);
    assert!(empty.subtitle_parts.is_empty() && empty.detail_parts.is_empty());
}

/// A repository registered on a project shows up in `repositories`; the
/// registry-only source leaves the git fields null.
#[test]
fn list_facts_repositories_comes_from_registry() {
    let (home, _dir, _project) = fixture("host");
    let scratch = tempfile::tempdir().unwrap();
    let repo_dir = scratch.path().join("control-api");
    std::fs::create_dir_all(&repo_dir).unwrap();
    run_json(
        home.path(),
        &[
            "repo",
            "add",
            "host",
            repo_dir.to_str().unwrap(),
            "--format",
            "json",
        ],
    );

    let v = run_json(home.path(), &["list", "--format", "json", "--facts"]);
    let row = &v[0];
    assert_facts_row_shape(row);
    let repositories = row["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0]["name"], "control-api");
    assert!(repositories[0]["branch"].is_null(), "{repositories:?}");
}

/// The structured git fact fills `repositories` entries (matched by name) and
/// never leaks into the merged row fragments.
#[test]
fn merge_repositories_fills_and_appends_from_git_fact() {
    use rex_explorer_cli::output::RepositoryFact;
    use rex_explorer_plugin_api::FactContribution;

    let registry = vec![
        RepositoryFact::new("control-api".into(), None, None, None, None),
        RepositoryFact::new("unprobed".into(), None, None, None, None),
    ];
    let record = |name: &str, branch: &str, dirty: u64, ahead: Option<u64>| {
        serde_json::json!({
            "name": name,
            "branch": branch,
            "dirty": dirty,
            "ahead": ahead,
            "behind": null
        })
        .to_string()
    };
    let fact = FactContribution {
        id: rex_explorer_cli::commands::REPOSITORIES_FACT_ID.to_string(),
        subtitle_parts: Vec::new(),
        detail_parts: vec![
            record("control-api", "main", 2, Some(1)),
            record("extra", "dev", 0, None),
        ],
        priority: 21,
    };

    let merged =
        rex_explorer_cli::commands::merge_repositories(registry, std::slice::from_ref(&fact));
    assert_eq!(merged.len(), 3, "{merged:?}");
    assert_eq!(merged[0].name, "control-api");
    assert_eq!(merged[0].branch.as_deref(), Some("main"));
    assert_eq!(merged[0].dirty, Some(2));
    assert_eq!(merged[0].ahead, Some(1));
    assert_eq!(merged[1].name, "unprobed");
    assert!(merged[1].branch.is_none());
    assert_eq!(merged[2].name, "extra");

    // The structured fact contributes no display fragments.
    let row = rex_explorer_cli::commands::merge_facts(&[fact]);
    assert!(row.subtitle_parts.is_empty());
    assert!(row.detail_parts.is_empty());

    // Malformed details are ignored, and no facts means the registry copy.
    let broken = FactContribution {
        id: rex_explorer_cli::commands::REPOSITORIES_FACT_ID.to_string(),
        subtitle_parts: Vec::new(),
        detail_parts: vec!["not json".into(), r#"{"no_name":true}"#.into()],
        priority: 21,
    };
    let untouched = rex_explorer_cli::commands::merge_repositories(
        vec![RepositoryFact::new("one".into(), None, None, None, None)],
        &[broken],
    );
    assert_eq!(untouched.len(), 1);
    assert!(untouched[0].branch.is_none());
}

#[test]
fn search_json_shape_empty_and_populated() {
    let home = tempfile::tempdir().unwrap();
    let empty = run_json(home.path(), &["search", "nope", "--format", "json"]);
    assert_eq!(empty, Value::Array(vec![]));

    let (home, _dir, _project) = fixture("alpha-app");
    let v = run_json(home.path(), &["search", "alpha", "--format", "json"]);
    assert_array_shape(&v, assert_project_shape);
}

#[test]
fn files_json_shape_query_and_missing_selection() {
    let (home, dir, project) = fixture("file-host");
    std::fs::create_dir(dir.join("src")).unwrap();
    std::fs::write(dir.join("zeta.txt"), "z\n").unwrap();
    std::fs::write(dir.join("alpha.rs"), "a\n").unwrap();
    std::fs::write(dir.join("src").join("lib.rs"), "l\n").unwrap();
    std::fs::write(dir.join(".hidden"), "h\n").unwrap();
    let id = project["id"].as_str().unwrap();

    let v = run_json(home.path(), &["files", "--project", id, "--format", "json"]);
    let obj = v.as_object().expect("files JSON must be an object");
    let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "files",
            "project_id",
            "project_name",
            "query",
            "root_path",
            "total",
            "truncated",
        ],
        "files JSON key set must stay stable: {v}"
    );
    assert_eq!(v["project_id"], project["id"]);
    assert_eq!(v["project_name"], project["name"]);
    assert_eq!(v["root_path"], project["root_path"]);
    assert_eq!(
        v["files"],
        serde_json::json!(["alpha.rs", "src/lib.rs", "zeta.txt"])
    );
    assert!(v["query"].is_null());
    assert_eq!(v["total"], 3);
    assert_eq!(v["truncated"], false);

    let filtered = run_json(
        home.path(),
        &[
            "files",
            "--project",
            id,
            "--query",
            "LIB",
            "--format",
            "json",
        ],
    );
    assert_eq!(filtered["files"], serde_json::json!(["src/lib.rs"]));
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["query"], "LIB");

    let empty_home = tempfile::tempdir().unwrap();
    let none = run_json(
        empty_home.path(),
        &["files", "--session", "session:missing", "--format", "json"],
    );
    assert!(none["project_id"].is_null());
    assert!(none["project_name"].is_null());
    assert!(none["root_path"].is_null());
    assert!(none["query"].is_null());
    assert_eq!(none["files"], serde_json::json!([]));
    assert_eq!(none["total"], 0);
    assert_eq!(none["truncated"], false);
}

#[test]
fn info_json_shape() {
    let (home, _dir, _project) = fixture("byid");
    let v = run_json(home.path(), &["info", "byid", "--format", "json"]);
    assert_project_shape(&v);
}

#[test]
fn discover_json_shape_on_empty_registry() {
    let home = tempfile::tempdir().unwrap();
    // Fresh home has no discovery roots configured: exit 0, empty array.
    let v = run_json(home.path(), &["discover", "--format", "json"]);
    assert_eq!(v, Value::Array(vec![]), "empty discovery roots -> []");
}

// ---------------------------------------------------------------- repo

#[test]
fn repo_add_and_list_json_shape() {
    let (home, _dir, _project) = fixture("host");
    let scratch = tempfile::tempdir().unwrap();
    let repo_dir = scratch.path().join("control-api");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let v = run_json(
        home.path(),
        &[
            "repo",
            "add",
            "host",
            repo_dir.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_repository_shape(&v);
    assert_eq!(
        v["root_path"],
        repo_dir.canonicalize().unwrap().display().to_string()
    );
    assert!(v["remote_url"].is_null());
    assert!(v["default_branch"].is_null());

    let listed = run_json(home.path(), &["repo", "list", "host", "--format", "json"]);
    assert_array_shape(&listed, assert_repository_shape);
    assert_eq!(listed.as_array().unwrap().len(), 1);

    // repo list on a project without repositories: empty array, exit 0.
    let (home2, _d, _p) = fixture("no-repos");
    let empty = run_json(
        home2.path(),
        &["repo", "list", "no-repos", "--format", "json"],
    );
    assert_eq!(empty, Value::Array(vec![]));
}

#[test]
fn repo_remove_json_shape() {
    let (home, _dir, _project) = fixture("host");
    let scratch = tempfile::tempdir().unwrap();
    let repo_dir = scratch.path().join("legacy");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let added = run_json(
        home.path(),
        &[
            "repo",
            "add",
            "host",
            repo_dir.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    let repo_id = added["id"].as_str().unwrap().to_string();

    let v = run_json(
        home.path(),
        &["repo", "remove", "host", &repo_id, "--format", "json"],
    );
    assert_mutation_shape(&v, "repo-remove", &Value::String(repo_id));

    let listed = run_json(home.path(), &["repo", "list", "host", "--format", "json"]);
    assert_eq!(listed, Value::Array(vec![]));
}

// ---------------------------------------------------------------- plugin

#[test]
fn plugin_list_enable_disable_json_shape() {
    let home = tempfile::tempdir().unwrap();
    // Empty registry (no plugins dir): still exit 0, empty array.
    let empty = run_json(home.path(), &["plugin", "list", "--format", "json"]);
    assert_eq!(empty, Value::Array(vec![]));

    // Fixture plugin.
    let plugins = data_root(home.path()).join("plugins").join("docker");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join("plugin.toml"),
        r#"
[plugin]
id = "docker"
name = "Docker Integration"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-docker"
"#,
    )
    .unwrap();

    let listed = run_json(home.path(), &["plugin", "list", "--format", "json"]);
    let entries = listed.as_array().expect("plugin list is an array");
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    let mut keys: Vec<&str> = entry
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "api_version",
            "enabled",
            "error",
            "id",
            "manifest_path",
            "name",
            "origin",
            "status",
            "version",
        ],
        "plugin list entry key set must stay stable: {entry}"
    );
    assert!(entry["id"].is_string());
    assert!(entry["manifest_path"].is_string());
    assert!(entry["status"].is_string());
    assert!(entry["enabled"].is_boolean());
    assert_eq!(entry["origin"], "user");

    let disabled = run_json(
        home.path(),
        &["plugin", "disable", "docker", "--format", "json"],
    );
    let mut keys: Vec<&str> = disabled
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["enabled", "id"], "plugin disable shape: {disabled}");
    assert_eq!(disabled["id"], "docker");
    assert_eq!(disabled["enabled"], false);

    let enabled = run_json(
        home.path(),
        &["plugin", "enable", "docker", "--format", "json"],
    );
    assert_eq!(enabled["id"], "docker");
    assert_eq!(enabled["enabled"], true);

    // plugin list created the database as a side effect (same as plugin_cli tests).
    assert!(db_path(home.path()).is_file());
}

/// `plugin actions` (V3 §8.1): the shape the Lua adapter registers into the
/// palette. No plugins installed is the common case and must be `[]`.
#[test]
fn plugin_actions_json_shape() {
    let home = tempfile::tempdir().unwrap();
    let empty = run_json(home.path(), &["plugin", "actions", "--format", "json"]);
    assert_eq!(empty, Value::Array(vec![]));

    // A manifest that declares actions but whose plugin binary is missing
    // contributes nothing: the command still exits 0.
    let plugins = data_root(home.path()).join("plugins").join("docker");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join("plugin.toml"),
        r#"
[plugin]
id = "docker"
name = "Docker Integration"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-docker-does-not-exist"

[plugin.contributions]
actions = ["docker.action.ps"]

[capabilities]
ui_contributions = true
"#,
    )
    .unwrap();

    let listed = run_json(home.path(), &["plugin", "actions", "--format", "json"]);
    assert_eq!(
        listed,
        Value::Array(vec![]),
        "an unreachable plugin contributes no actions"
    );
}

// ---------------------------------------------------------------- exit codes

#[test]
fn unknown_ids_exit_nonzero_with_readable_stderr() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("ghost-target");
    std::fs::create_dir_all(&dir).unwrap();
    let random_uuid = uuid::Uuid::new_v4().to_string();

    let cases: &[&[&str]] = &[
        &["rename", "ghost", "x", "--format", "json"],
        &["remove", &random_uuid, "--format", "json"],
        &["open", "ghost", "--format", "json"],
        &["favorite", "ghost", "--format", "json"],
        &["info", "ghost", "--format", "json"],
        &[
            "repo",
            "add",
            "ghost",
            dir.to_str().unwrap(),
            "--format",
            "json",
        ],
        &["repo", "remove", "ghost", &random_uuid, "--format", "json"],
        &["repo", "list", "ghost", "--format", "json"],
    ];
    for args in cases {
        let out = run(home.path(), args);
        assert!(
            !out.success,
            "`{}` must exit nonzero for unknown id: stdout {:?} stderr {:?}",
            args.join(" "),
            out.stdout,
            out.stderr
        );
        assert_eq!(out.code, Some(1), "exit code 1: {}", args.join(" "));
        assert!(
            !out.stderr.trim().is_empty(),
            "`{}` must print a readable error to stderr",
            args.join(" ")
        );
        assert!(
            out.stdout.trim().is_empty(),
            "`{}` must not print partial JSON on stdout: {:?}",
            args.join(" "),
            out.stdout
        );
    }

    // Invalid (malformed) id: readable error too, not a panic.
    let out = run(home.path(), &["remove", "not-a-uuid", "--format", "json"]);
    assert!(!out.success);
    assert!(
        out.stderr.contains("invalid project id"),
        "stderr: {}",
        out.stderr
    );

    // Malformed repository id on a real project: the project resolves, the
    // repo id must not. (On an unknown project the resolve error comes first.)
    let proj = scratch.path().join("host");
    std::fs::create_dir_all(&proj).unwrap();
    run(home.path(), &["add", proj.to_str().unwrap()]);
    let out = run(
        home.path(),
        &["repo", "remove", "host", "not-a-uuid", "--format", "json"],
    );
    assert!(!out.success);
    assert!(
        out.stderr.contains("invalid repository id"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn add_missing_path_exits_nonzero_with_readable_stderr() {
    let home = tempfile::tempdir().unwrap();
    let out = run(
        home.path(),
        &["add", "/definitely/not/a/dir", "--format", "json"],
    );
    assert!(!out.success);
    assert!(
        !out.stderr.trim().is_empty(),
        "readable stderr: {}",
        out.stderr
    );
    assert!(
        out.stdout.trim().is_empty(),
        "no partial JSON: {:?}",
        out.stdout
    );
}

// ---------------------------------------------------------------- git

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test Author",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git must spawn")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_fixture() -> (tempfile::TempDir, PathBuf, String) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let oid = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    (tmp, repo, oid)
}

fn sorted_keys(v: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = v
        .as_object()
        .unwrap_or_else(|| panic!("expected object: {v}"))
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

fn assert_file_change_shape(v: &Value) {
    assert_eq!(
        sorted_keys(v),
        [
            "additions",
            "binary",
            "deletions",
            "kind",
            "old_path",
            "path"
        ]
    );
    assert!(v["path"].is_string(), "{v}");
    assert!(v["old_path"].is_string() || v["old_path"].is_null(), "{v}");
    assert!(v["kind"].is_string(), "{v}");
    assert!(v["additions"].is_u64() || v["additions"].is_null(), "{v}");
    assert!(v["deletions"].is_u64() || v["deletions"].is_null(), "{v}");
    assert!(v["binary"].is_boolean(), "{v}");
}

fn assert_git_ref_shape(v: &Value) {
    assert_eq!(sorted_keys(v), ["kind", "name", "target"]);
    assert!(v["name"].is_string(), "{v}");
    assert!(v["kind"].is_string(), "{v}");
    assert!(v["target"].is_string(), "{v}");
}

fn assert_commit_shape(v: &Value) {
    assert_eq!(
        sorted_keys(v),
        [
            "author_email",
            "author_name",
            "author_time",
            "body",
            "id",
            "parents",
            "subject"
        ]
    );
    assert!(v["id"].is_string(), "{v}");
    assert!(v["parents"].is_array(), "{v}");
    for parent in v["parents"].as_array().unwrap() {
        assert!(parent.is_string(), "{v}");
    }
    assert!(v["author_name"].is_string(), "{v}");
    assert!(
        v["author_email"].is_string() || v["author_email"].is_null(),
        "{v}"
    );
    assert!(v["author_time"].is_string(), "{v}");
    assert!(v["subject"].is_string(), "{v}");
    assert!(v["body"].is_string() || v["body"].is_null(), "{v}");
}

#[test]
fn git_status_json_shape_and_null_fields() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (_tmp, repo, _oid) = git_fixture();
    std::fs::write(repo.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::write(repo.join("new.txt"), "new\n").unwrap();
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "status",
            "--repo",
            repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(
        sorted_keys(&v),
        [
            "conflicted",
            "git_dir",
            "head",
            "root",
            "staged",
            "unstaged",
            "untracked",
            "upstream"
        ]
    );
    assert!(v["root"].is_string(), "{v}");
    assert!(v["git_dir"].is_string(), "{v}");
    assert_eq!(sorted_keys(&v["head"]), ["branch", "kind", "oid"]);
    assert_eq!(v["head"]["kind"], "branch");
    assert_eq!(v["head"]["branch"], "main");
    assert!(v["head"]["oid"].is_null(), "branch head oid is null: {v}");
    assert!(v["upstream"].is_null(), "no upstream must be null: {v}");
    assert!(v["staged"].is_array(), "{v}");
    assert_eq!(v["staged"].as_array().unwrap().len(), 0);
    let unstaged = v["unstaged"].as_array().unwrap();
    assert_eq!(unstaged.len(), 1);
    assert_file_change_shape(&unstaged[0]);
    assert_eq!(unstaged[0]["kind"], "modified");
    assert_eq!(unstaged[0]["old_path"], Value::Null);
    assert_eq!(v["untracked"], serde_json::json!(["new.txt"]));
    assert_eq!(v["conflicted"], serde_json::json!([]));

    // Unborn branch: null oid and null upstream, all lists empty.
    let tmp2 = tempfile::tempdir().unwrap();
    let empty = tmp2.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git_ok(&empty, &["init", "-q", "-b", "main"]);
    let v = run_json(
        home.path(),
        &[
            "git",
            "status",
            "--repo",
            empty.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(v["head"]["kind"], "unborn");
    assert_eq!(v["head"]["branch"], "main");
    assert!(v["head"]["oid"].is_null(), "{v}");
    assert!(v["upstream"].is_null(), "{v}");
}

#[test]
fn git_log_json_shape() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (_tmp, repo, oid) = git_fixture();
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "log",
            "--repo",
            repo.to_str().unwrap(),
            "--limit",
            "1",
            "--format",
            "json",
        ],
    );
    assert_eq!(sorted_keys(&v), ["commits", "has_more", "head", "refs"]);
    assert!(v["has_more"].is_boolean(), "{v}");
    assert_eq!(v["head"], oid);
    let commits = v["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 1);
    assert_commit_shape(&commits[0]);
    assert_eq!(commits[0]["id"], oid);
    assert!(
        commits[0]["body"].is_null(),
        "log page carries no body: {v}"
    );
    assert_eq!(commits[0]["subject"], "init");
    assert_array_shape(&v["refs"], assert_git_ref_shape);
}

#[test]
fn git_show_json_shape() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (_tmp, repo, oid) = git_fixture();
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "show",
            "--repo",
            repo.to_str().unwrap(),
            "--sha",
            &oid,
            "--format",
            "json",
        ],
    );
    assert_eq!(sorted_keys(&v), ["commit", "files"]);
    assert_commit_shape(&v["commit"]);
    assert_eq!(v["commit"]["id"], oid);
    assert!(v["commit"]["body"].is_null(), "{v}");
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_file_change_shape(&files[0]);
    assert_eq!(files[0]["path"], "a.txt");
    assert_eq!(files[0]["kind"], "added");
    assert_eq!(files[0]["old_path"], Value::Null);
}

#[test]
fn git_worktrees_json_shape() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (tmp, repo, oid) = git_fixture();
    let linked = tmp.path().join("linked");
    git_ok(
        tmp.path(),
        &[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "worktrees",
            "--repo",
            repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(sorted_keys(&v), ["root", "worktrees"]);
    assert!(v["root"].is_string(), "{v}");
    let worktrees = v["worktrees"].as_array().unwrap();
    assert_eq!(worktrees.len(), 2, "{v}");
    for worktree in worktrees {
        assert_eq!(
            sorted_keys(worktree),
            [
                "ahead",
                "bare",
                "behind",
                "branch",
                "detached",
                "dirty_count",
                "head",
                "is_current",
                "is_main",
                "locked",
                "missing",
                "path",
                "prunable",
                "summary_error"
            ]
        );
        assert!(worktree["path"].is_string(), "{worktree}");
        assert!(worktree["head"].is_string() || worktree["head"].is_null());
        assert!(worktree["branch"].is_string() || worktree["branch"].is_null());
        assert!(worktree["detached"].is_boolean());
        assert!(worktree["bare"].is_boolean());
        assert!(worktree["locked"].is_string() || worktree["locked"].is_null());
        assert!(worktree["prunable"].is_string() || worktree["prunable"].is_null());
        assert!(worktree["is_main"].is_boolean());
        assert!(worktree["is_current"].is_boolean());
        assert!(worktree["dirty_count"].is_u64());
        assert!(worktree["ahead"].is_u64() || worktree["ahead"].is_null());
        assert!(worktree["behind"].is_u64() || worktree["behind"].is_null());
        assert!(worktree["missing"].is_boolean());
        assert_eq!(worktree["summary_error"], false, "{worktree}");
    }
    let main = worktrees
        .iter()
        .find(|worktree| worktree["is_main"] == true)
        .expect("main worktree");
    assert_eq!(main["is_current"], true);
    assert_eq!(main["branch"], "main");
    assert_eq!(main["head"], oid);
    let feature = worktrees
        .iter()
        .find(|worktree| worktree["branch"] == "feature")
        .expect("linked worktree");
    assert_eq!(feature["is_current"], false);
    assert_eq!(feature["dirty_count"], 0);
    assert_eq!(feature["detached"], false);
    assert_eq!(feature["missing"], false);
}

#[test]
fn git_worktrees_json_keeps_row_when_one_summary_fails() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (tmp, repo, _oid) = git_fixture();
    let linked = tmp.path().join("linked");
    git_ok(
        tmp.path(),
        &[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    // Break the linked worktree's git link so its status summary fails.
    std::fs::remove_file(linked.join(".git")).unwrap();

    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "worktrees",
            "--repo",
            repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    let worktrees = v["worktrees"].as_array().unwrap();
    assert_eq!(worktrees.len(), 2, "{v}");
    let main = worktrees
        .iter()
        .find(|worktree| worktree["is_main"] == true)
        .expect("main worktree");
    assert_eq!(main["summary_error"], false, "{main}");
    assert!(main["dirty_count"].is_u64(), "{main}");
    let broken = worktrees
        .iter()
        .find(|worktree| worktree["branch"] == "feature")
        .expect("linked worktree row kept");
    assert_eq!(broken["summary_error"], true, "{broken}");
    assert!(broken["dirty_count"].is_null(), "{broken}");
    assert!(broken["ahead"].is_null(), "{broken}");
    assert!(broken["behind"].is_null(), "{broken}");
    assert_eq!(broken["missing"], false, "{broken}");
}

#[test]
fn git_refs_json_shape() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let (_tmp, repo, _oid) = git_fixture();
    std::fs::write(repo.join("a.txt"), "stashed\n").unwrap();
    git_ok(&repo, &["stash", "push", "-q", "-m", "wip"]);
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "refs",
            "--repo",
            repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(sorted_keys(&v), ["refs", "stashes"]);
    assert_array_shape(&v["refs"], assert_git_ref_shape);
    let stashes = v["stashes"].as_array().unwrap();
    assert_eq!(stashes.len(), 1);
    assert_eq!(sorted_keys(&stashes[0]), ["author_time", "name", "subject"]);
    assert_eq!(stashes[0]["name"], "stash@{0}");
    assert!(stashes[0]["author_time"].is_string(), "{v}");
    assert!(stashes[0]["subject"].is_string(), "{v}");
}

#[test]
fn git_log_out_of_range_author_time_is_null() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    let tree = git_ok(&repo, &["mktree"]);
    let tree = tree.trim();
    let commit = format!(
        "tree {tree}\nauthor A <a@b> 999999999999999999 +0000\ncommitter A <a@b> 999999999999999999 +0000\n\nhuge\n"
    );
    let out = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(commit.as_bytes())?;
            child.wait_with_output()
        })
        .expect("hash-object");
    assert!(out.status.success(), "{out:?}");
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    git_ok(&repo, &["update-ref", "refs/heads/main", &oid]);
    let home = tempfile::tempdir().unwrap();
    let v = run_json(
        home.path(),
        &[
            "git",
            "log",
            "--repo",
            repo.to_str().unwrap(),
            "--limit",
            "1",
            "--format",
            "json",
        ],
    );
    let commit = &v["commits"][0];
    assert!(
        commit["author_time"].is_null(),
        "out-of-range timestamp must serialize as null: {commit}"
    );
}

#[test]
fn git_json_failures_report_error_kind_and_empty_stdout() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let plain = tempfile::tempdir().unwrap();
    let out = run(
        home.path(),
        &[
            "git",
            "status",
            "--repo",
            plain.path().to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(!out.success);
    assert!(out.stdout.trim().is_empty(), "stdout: {:?}", out.stdout);
    assert!(
        out.stderr.contains("NotARepository"),
        "stderr must include the error kind: {}",
        out.stderr
    );

    let (_tmp, repo, _oid) = git_fixture();
    let out = run(
        home.path(),
        &[
            "git",
            "show",
            "--repo",
            repo.to_str().unwrap(),
            "--sha",
            "not-an-oid",
            "--format",
            "json",
        ],
    );
    assert!(!out.success);
    assert!(out.stdout.trim().is_empty(), "stdout: {:?}", out.stdout);
    assert!(
        out.stderr.contains("Parse"),
        "stderr must include the error kind: {}",
        out.stderr
    );
}
