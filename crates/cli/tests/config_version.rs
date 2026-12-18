use std::process::Command;

fn run(home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
        .env("HOME", home)
        .args(args)
        .output()
        .expect("binary must spawn");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out.status.success(), stdout, stderr)
}

#[test]
fn config_show_prints_effective_config() {
    let home = tempfile::tempdir().unwrap();
    let (ok, stdout, stderr) = run(home.path(), &["config", "show"]);
    assert!(ok, "config show failed: {stderr}");
    for section in ["[general]", "[discovery]", "[tui]"] {
        assert!(stdout.contains(section), "missing {section}: {stdout}");
    }
}

#[test]
fn bare_config_still_prints_config() {
    let home = tempfile::tempdir().unwrap();
    let (ok1, first, stderr1) = run(home.path(), &["config"]);
    assert!(ok1, "config failed: {stderr1}");
    let (ok2, second, stderr2) = run(home.path(), &["config", "show"]);
    assert!(ok2, "config show failed: {stderr2}");
    assert_eq!(first, second);
    assert!(first.contains("[general]"), "{first}");
}

#[test]
fn version_subcommand_prints_package_version() {
    let home = tempfile::tempdir().unwrap();
    let (ok, stdout, stderr) = run(home.path(), &["version"]);
    assert!(ok, "version failed: {stderr}");
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "missing version in {stdout}"
    );
}

#[test]
fn unknown_config_subcommand_still_fails() {
    let home = tempfile::tempdir().unwrap();
    let (ok, _stdout, stderr) = run(home.path(), &["config", "bogus"]);
    assert!(!ok, "unknown config subcommand must fail");
    assert!(!stderr.is_empty(), "expected clap error output");
}

#[test]
fn version_and_config_work_with_unwritable_data_dir() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join(".local/share/rex-explorer");
    std::fs::create_dir_all(&data).unwrap();
    // A directory where the database file should be makes SQLite unopenable.
    std::fs::create_dir_all(data.join("database.sqlite")).unwrap();
    let lock = std::fs::File::open(&data).unwrap();
    let _ = lock;

    let (ok, stdout, stderr) = run(home.path(), &["version"]);
    assert!(ok, "version must not need the database: {stderr}");
    assert!(stdout.contains(env!("CARGO_PKG_VERSION")), "{stdout}");

    let (ok, stdout, stderr) = run(home.path(), &["config", "show"]);
    assert!(ok, "config show must not need the database: {stderr}");
    assert!(stdout.contains("[general]"), "{stdout}");
}
