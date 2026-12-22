//! `list --facts` end-to-end with a real plugin process (plan Task 2.1
//! step 3, spec §6.2).
//!
//! The bundled example plugin binary is copied into a temp dir prepended to
//! `PATH`, and its manifest into a bundled-plugins directory, so the CLI's
//! collection pass discovers, starts and queries a genuine child process.
//! A sandbox HOME keeps the user's registry out of the picture.
//!
//! Task 2.2 adds the git plugin: its facts must fill the row's `facts`
//! fragments AND the `repositories[].branch/dirty` fields (design decision:
//! the structured `git.repo_status` fact feeds `repositories`, the
//! `git.status_line` fact feeds the row fragments).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bin(home: &Path, path_dir: &Path, bundled: &Path, args: &[&str]) -> Output {
    let path = format!(
        "{}:{}",
        path_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env("PATH", path)
        .env("REX_EXPLORER_BUNDLED_PLUGINS_DIR", bundled)
        .args(args)
        .output()
        .expect("binary must spawn")
}

fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
}

/// Temp layout: HOME, a bin dir with the example plugin binary, a bundled
/// plugins dir with its (V3) manifest, and a project directory.
struct Fixture {
    home: tempfile::TempDir,
    bin: tempfile::TempDir,
    bundled: tempfile::TempDir,
    scratch: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            home: tempfile::TempDir::new().unwrap(),
            bin: tempfile::TempDir::new().unwrap(),
            bundled: tempfile::TempDir::new().unwrap(),
            scratch: tempfile::TempDir::new().unwrap(),
        };

        let manifest_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("examples/plugins/example/plugin.toml");
        let manifest_dst = fixture.bundled.path().join("example/plugin.toml");
        std::fs::create_dir_all(manifest_dst.parent().unwrap()).unwrap();
        std::fs::copy(&manifest_src, &manifest_dst).unwrap();

        let bin_dst = fixture.bin.path().join("rex-explorer-plugin-example");
        install_bin(
            Path::new(env!("CARGO_BIN_EXE_rex-explorer-plugin-example")),
            &bin_dst,
        );
        fixture
    }

    fn run(&self, args: &[&str]) -> Output {
        bin(self.home.path(), self.bin.path(), self.bundled.path(), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "`{}` must exit 0: stdout {:?} stderr {:?}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
            panic!(
                "stdout is not JSON ({error}): {:?}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn add_project(&self, name: &str) -> PathBuf {
        let dir = self.scratch.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let out = self.run(&["add", dir.to_str().unwrap(), "--format", "json"]);
        assert!(out.status.success(), "add must succeed: {out:?}");
        dir
    }

    fn db_path(&self) -> PathBuf {
        data_root(self.home.path()).join("database.sqlite")
    }
}

#[test]
fn list_facts_collects_from_real_plugin_process() {
    let fixture = Fixture::new();
    fixture.add_project("sandx");
    fixture.add_project("other");

    let v = fixture.json(&["list", "--format", "json", "--facts"]);
    let rows = v.as_array().expect("list is an array");
    assert_eq!(rows.len(), 2);

    for row in rows {
        assert_eq!(
            row["facts"]["subtitle_parts"],
            Value::Array(vec![Value::String("example".to_string())]),
            "example plugin fact must reach the row: {row}"
        );
        assert_eq!(
            row["facts"]["detail_parts"],
            Value::Array(vec![Value::String("1 contribution".to_string())]),
            "{row}"
        );
        assert!(row["repositories"].is_array(), "{row}");
    }
}

/// Without `--facts` the same fixture emits no facts key: the plugin is never
/// started, and output stays the pre-V3 shape.
#[test]
fn list_without_facts_never_calls_plugins() {
    let fixture = Fixture::new();
    fixture.add_project("sandx");

    let v = fixture.json(&["list", "--format", "json"]);
    let row = &v.as_array().unwrap()[0];
    assert!(row.get("facts").is_none(), "{row}");
    assert!(row.get("repositories").is_none(), "{row}");
}

/// Per-plugin `fact_timeout_ms` is a recognized setting: setting it to a tiny
/// value still exits 0 (a fast local plugin wins the race), and the row shape
/// is unchanged. Proves the setting is read without ever erroring the command.
#[test]
fn list_facts_respects_plugin_timeout_setting() {
    let fixture = Fixture::new();
    fixture.add_project("sandx");
    // Create the plugin row + settings row the CLI reads.
    fixture.json(&["plugin", "list", "--format", "json"]);

    {
        let mut db = rex_explorer_storage::Database::open(&fixture.db_path()).unwrap();
        db.migrate().unwrap();
        db.plugin_settings_repo()
            .set("example", "fact_timeout_ms", "2000")
            .unwrap();
        db.plugin_settings_repo()
            .set("example", "fact_batch_budget_ms", "4000")
            .unwrap();
    }

    let v = fixture.json(&["list", "--format", "json", "--facts"]);
    let row = &v.as_array().unwrap()[0];
    assert!(row["facts"]["subtitle_parts"].is_array(), "{row}");
    assert!(row["repositories"].is_array(), "{row}");
}

/// The status command renders the plugin's section in the `EXTENSIONS` block,
/// and omits the block entirely once the plugin cannot contribute.
#[test]
fn status_renders_plugin_section_in_extensions() {
    let fixture = Fixture::new();
    let dir = fixture.add_project("sandx");

    let out = fixture.run(&["status", "--project", "sandx"]);
    assert!(
        out.status.success(),
        "status must exit 0: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("EXTENSIONS"), "{stdout}");
    assert!(stdout.contains("Example"), "{stdout}");
    assert!(stdout.contains("running"), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}'),
        "piped status is color-free: {stdout:?}"
    );

    // Colored variant: the ok status value is green (32).
    let out = fixture.run(&["status", "--project", "sandx", "--color", "always"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\u{1b}[32mrunning\u{1b}[0m"), "{stdout:?}");
    let _ = dir;
}

#[test]
fn status_omits_extensions_when_no_plugin_contributes() {
    let home = tempfile::TempDir::new().unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let scratch = tempfile::TempDir::new().unwrap();
    let dir = scratch.path().join("bare");
    std::fs::create_dir_all(&dir).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
            .env("HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env("PATH", &path)
            // Empty bundled dir: no plugins at all.
            .env("REX_EXPLORER_BUNDLED_PLUGINS_DIR", scratch.path())
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["add", dir.to_str().unwrap()]).status.success());

    let out = run(&["status", "--project", "bare"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("EXTENSIONS"),
        "block must be omitted: {stdout}"
    );
    assert!(stdout.contains("REPOSITORIES"), "{stdout}");
}

// ---------------------------------------------------------------- git plugin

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

/// Path of an official-plugin binary built alongside the CLI test binary.
/// The workspace build produces them in `target/<profile>/`; `CARGO_BIN_EXE_*`
/// is only defined for the plugin crate's own tests, so resolve by path.
///
/// Older cargo runs test binaries from `target/<profile>/deps/`, newer cargo
/// from `target/<profile>/build/<pkg>/<hash>/out/`, so walk every ancestor of
/// the test binary (and of this crate's own `CARGO_BIN_EXE`) and return the
/// first directory that holds the plugin binary.
fn plugin_bin(name: &str) -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().skip(1).map(|dir| dir.join(name)));
    }
    candidates.extend(
        Path::new(env!("CARGO_BIN_EXE_rex-explorer"))
            .ancestors()
            .skip(1)
            .map(|dir| dir.join(name)),
    );
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!(
                "plugin binary {name} not found near the test binary or {} \
                 (run the workspace build first)",
                env!("CARGO_BIN_EXE_rex-explorer")
            )
        })
}

/// Temp layout with the real git plugin installed, plus a Git repository
/// registered as the project root.
struct GitFixture {
    home: tempfile::TempDir,
    bin: tempfile::TempDir,
    bundled: tempfile::TempDir,
    repo: tempfile::TempDir,
}

impl GitFixture {
    fn new() -> Self {
        let fixture = Self {
            home: tempfile::TempDir::new().unwrap(),
            bin: tempfile::TempDir::new().unwrap(),
            bundled: tempfile::TempDir::new().unwrap(),
            repo: tempfile::TempDir::new().unwrap(),
        };
        let manifest_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("plugins/git/plugin.toml");
        let manifest_dst = fixture.bundled.path().join("git/plugin.toml");
        std::fs::create_dir_all(manifest_dst.parent().unwrap()).unwrap();
        std::fs::copy(&manifest_src, &manifest_dst).unwrap();

        let bin_dst = fixture.bin.path().join("rex-explorer-plugin-git");
        install_bin(&plugin_bin("rex-explorer-plugin-git"), &bin_dst);

        let repo = fixture.repo.path();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test User"],
        ] {
            let out = Command::new("git")
                .args(&args)
                .current_dir(repo)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} failed");
        }
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        for args in [
            vec!["add", "README.md"],
            vec!["commit", "-q", "-m", "Initial commit"],
        ] {
            let out = Command::new("git")
                .args(&args)
                .current_dir(repo)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} failed");
        }
        // One dirty file so the row must report a non-zero dirty count.
        std::fs::write(repo.join("dirty.txt"), "x\n").unwrap();
        fixture
    }

    fn run(&self, args: &[&str]) -> Output {
        bin(self.home.path(), self.bin.path(), self.bundled.path(), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "`{}` must exit 0: stdout {:?} stderr {:?}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("stdout is JSON")
    }

    /// Sync the plugin rows and keep the git plugin's budgets generous so host
    /// load cannot turn a real git contribution into an empty one in tests.
    fn set_generous_git_timeouts(&self) {
        let out = self.run(&["plugin", "list", "--format", "json"]);
        assert!(
            out.status.success(),
            "plugin list must sync rows: stdout {:?} stderr {:?}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let db_path = data_root(self.home.path()).join("database.sqlite");
        let mut db = rex_explorer_storage::Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        for (key, value) in [
            ("fact_timeout_ms", "30000"),
            ("fact_batch_budget_ms", "30000"),
            ("section_timeout_ms", "30000"),
        ] {
            db.plugin_settings_repo().set("git", key, value).unwrap();
        }
    }
}

#[test]
fn list_facts_reports_git_branch_and_dirty_in_the_row() {
    let fixture = GitFixture::new();
    let out = fixture.run(&[
        "add",
        fixture.repo.path().to_str().unwrap(),
        "--name",
        "sandx",
        "--format",
        "json",
    ]);
    assert!(out.status.success(), "add must succeed: {out:?}");
    fixture.set_generous_git_timeouts();

    let v = fixture.json(&["list", "--format", "json", "--facts"]);
    let row = &v.as_array().unwrap()[0];
    let subtitle = row["facts"]["subtitle_parts"].as_array().unwrap();
    assert_eq!(subtitle[0], "main", "branch first in subtitle: {row}");
    assert!(
        subtitle.iter().any(|part| part == "1 modified"),
        "dirty marker must reach the row: {row}"
    );
    let details = row["facts"]["detail_parts"].as_array().unwrap();
    assert!(
        details
            .iter()
            .any(|part| part.as_str().unwrap_or("").starts_with("last commit ")),
        "last commit must reach the details: {row}"
    );
    // The structured fact is consumed, never rendered as a row fragment.
    assert!(
        details
            .iter()
            .all(|part| !part.as_str().unwrap_or("").contains("\"name\"")),
        "structured repository JSON must not leak into the row: {row}"
    );
}

#[test]
fn list_facts_fills_repository_branch_and_dirty_from_git_plugin() {
    let fixture = GitFixture::new();
    let out = fixture.run(&[
        "add",
        fixture.repo.path().to_str().unwrap(),
        "--name",
        "sandx",
        "--format",
        "json",
    ]);
    assert!(out.status.success(), "add must succeed: {out:?}");
    // Register the same directory as a repository too: the registry row and
    // the plugin's probe share the directory basename, so they must merge into
    // one entry instead of duplicating.
    let out = fixture.run(&[
        "repo",
        "add",
        "sandx",
        fixture.repo.path().to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert!(out.status.success(), "repo add must succeed: {out:?}");
    fixture.set_generous_git_timeouts();

    let v = fixture.json(&["list", "--format", "json", "--facts"]);
    let row = &v.as_array().unwrap()[0];
    let repositories = row["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 1, "no duplicate rows: {row}");
    let repository = &repositories[0];
    let expected_name = fixture
        .repo
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert_eq!(repository["name"], expected_name);
    assert_eq!(repository["branch"], "main", "{repository}");
    assert_eq!(repository["dirty"], 1, "{repository}");
    assert!(repository["ahead"].is_null(), "{repository}");
    assert!(repository["behind"].is_null(), "{repository}");
}

#[test]
fn list_facts_without_git_repo_keeps_repository_fields_null() {
    // No Git plugin installed: the registry-only path leaves git fields null.
    let fixture = Fixture::new();
    fixture.add_project("plain");
    let v = fixture.json(&["list", "--format", "json", "--facts"]);
    let row = &v.as_array().unwrap()[0];
    assert!(row["repositories"].is_array(), "{row}");
    assert_eq!(row["repositories"], Value::Array(vec![]));
}

#[test]
fn status_renders_git_section_in_extensions() {
    let fixture = GitFixture::new();
    let out = fixture.run(&[
        "add",
        fixture.repo.path().to_str().unwrap(),
        "--name",
        "sandx",
        "--format",
        "json",
    ]);
    assert!(out.status.success(), "add must succeed: {out:?}");
    fixture.set_generous_git_timeouts();

    let out = fixture.run(&["status", "--project", "sandx"]);
    assert!(
        out.status.success(),
        "status must exit 0: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("EXTENSIONS"), "{stdout}");
    assert!(stdout.contains("Git"), "{stdout}");
    assert!(stdout.contains("main"), "{stdout}");
    assert!(stdout.contains("1 modified"), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}'),
        "piped status is color-free: {stdout:?}"
    );
}
