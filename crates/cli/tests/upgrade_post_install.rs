use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const OLD_BINARIES: &[&str] = &[
    "rex-explorer",
    "rex-explorer-plugin-example",
    "rex-explorer-plugin-git",
    "rex-explorer-plugin-tasks",
];

const ALL_BINARIES: &[&str] = &[
    "rex-explorer",
    "rex-explorer-plugin-example",
    "rex-explorer-plugin-git",
    "rex-explorer-plugin-github",
    "rex-explorer-plugin-tasks",
];

struct Install {
    version_dir: PathBuf,
    bin_dir: PathBuf,
}

/// Lay out an install.sh-style install under a temp HOME: the current
/// binary copied into `<root>/v<version>/bin/` and only the binaries an old
/// release knew about linked into `~/.local/bin` (no
/// `rex-explorer-plugin-github` link yet).
fn setup_install(home: &Path) -> Install {
    let version_dir = home
        .join(".local/share/rex-explorer")
        .join(format!("v{}", env!("CARGO_PKG_VERSION")));
    let bin = version_dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(version_dir.join("lua")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_rex-explorer"), bin.join("rex-explorer")).unwrap();
    for name in ALL_BINARIES {
        if *name == "rex-explorer" {
            continue;
        }
        let path = bin.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let bin_dir = home.join(".local/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for name in OLD_BINARIES {
        std::os::unix::fs::symlink(bin.join(name), bin_dir.join(name)).unwrap();
    }
    Install {
        version_dir,
        bin_dir,
    }
}

fn post_install(home: &Path, install: &Install, bin_dir_env: Option<&Path>) -> Output {
    let mut command = Command::new(install.version_dir.join("bin/rex-explorer"));
    command
        .args(["upgrade", "--post-install", "0.20.0"])
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("REX_EXPLORER_BIN_DIR")
        .env_remove("REX_EXPLORER_DATA_DIR")
        .env("REX_EXPLORER_REX_BIN", home.join("no-such-rex"));
    if let Some(dir) = bin_dir_env {
        command.env("REX_EXPLORER_BIN_DIR", dir);
    }
    command.output().expect("upgrade binary must spawn")
}

#[test]
fn post_install_from_real_path_links_the_missing_github_binary() {
    let home = tempfile::tempdir().unwrap();
    let install = setup_install(home.path());
    assert!(
        !install.bin_dir.join("rex-explorer-plugin-github").exists(),
        "fixture must start without the github link"
    );

    let out = post_install(home.path(), &install, None);
    assert!(
        out.status.success(),
        "post-install failed: stdout: {} stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let version_dir = std::fs::canonicalize(&install.version_dir).unwrap();
    let link = install.bin_dir.join("rex-explorer-plugin-github");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        version_dir.join("bin/rex-explorer-plugin-github"),
        "real-path handoff must link the github binary into ~/.local/bin"
    );
}

#[test]
fn post_install_from_real_path_ignores_a_bin_dir_without_the_install_symlink() {
    let home = tempfile::tempdir().unwrap();
    let install = setup_install(home.path());
    let custom_bin = tempfile::tempdir().unwrap();

    let out = post_install(home.path(), &install, Some(custom_bin.path()));
    assert!(
        out.status.success(),
        "post-install failed: stdout: {} stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_dir(custom_bin.path()).unwrap().count(),
        0,
        "a custom bin dir without an install rex-explorer symlink must stay untouched"
    );
    assert!(
        !install.bin_dir.join("rex-explorer-plugin-github").exists(),
        "the HOME default must not be used when REX_EXPLORER_BIN_DIR is set"
    );
}

#[test]
fn post_install_from_real_path_ignores_an_unrelated_rex_explorer_symlink() {
    let home = tempfile::tempdir().unwrap();
    let install = setup_install(home.path());
    let custom_bin = tempfile::tempdir().unwrap();
    let elsewhere = home.path().join("elsewhere-rex-explorer");
    std::fs::write(&elsewhere, b"#!/bin/sh\n").unwrap();
    let decoy = custom_bin.path().join("rex-explorer");
    std::os::unix::fs::symlink(&elsewhere, &decoy).unwrap();

    let out = post_install(home.path(), &install, Some(custom_bin.path()));
    assert!(
        out.status.success(),
        "post-install failed: stdout: {} stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_link(&decoy).unwrap(),
        elsewhere,
        "an unrelated rex-explorer symlink must not be re-pointed"
    );
    assert_eq!(
        std::fs::read_dir(custom_bin.path()).unwrap().count(),
        1,
        "no plugin links may be added beside an unrelated rex-explorer symlink"
    );
}

fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
}

fn github_manifest(version: &str, env_passthrough: Option<&str>) -> String {
    let env_line = env_passthrough
        .map(|names| format!("env_passthrough = [{names}]\n"))
        .unwrap_or_default();
    format!(
        r#"{env_line}[plugin]
id = "github"
name = "GitHub"
version = "{version}"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-github"
"#
    )
}

#[test]
fn post_install_upgrades_a_stale_user_copy_of_a_bundled_plugin() {
    let home = tempfile::tempdir().unwrap();
    let install = setup_install(home.path());
    let bundled_dir = install.version_dir.join("plugins/github");
    std::fs::create_dir_all(&bundled_dir).unwrap();
    std::fs::write(
        bundled_dir.join("plugin.toml"),
        github_manifest("0.2.0", Some("\"GH_TOKEN\"")),
    )
    .unwrap();

    let user_plugins = data_root(home.path()).join("plugins");
    let user_dir = user_plugins.join("github");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("plugin.toml"), github_manifest("0.1.0", None)).unwrap();

    let out = post_install(home.path(), &install, None);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "post-install failed: stdout: {stdout} stderr: {stderr}"
    );
    assert!(
        stdout.contains("upgraded plugin github 0.1.0 -> 0.2.0"),
        "stdout: {stdout}"
    );
    assert!(
        std::fs::read_to_string(user_dir.join("plugin.toml"))
            .unwrap()
            .contains("version = \"0.2.0\"")
    );
    let backups: Vec<PathBuf> = std::fs::read_dir(&user_plugins)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("github.upgraded-"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "previous copy kept: {backups:?}");
    assert!(
        std::fs::read_to_string(backups[0].join("plugin.toml"))
            .unwrap()
            .contains("version = \"0.1.0\"")
    );

    let db = rex_explorer_storage::Database::open(&data_root(home.path()).join("database.sqlite"))
        .unwrap();
    let record = db.plugin_repo().get("github").unwrap().expect("record");
    assert_eq!(record.version, "0.2.0");
    let raw = db
        .plugin_settings_repo()
        .get("github", "env_passthrough_approved")
        .unwrap()
        .expect("new env names approved");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&raw).unwrap(),
        ["GH_TOKEN"]
    );
}
