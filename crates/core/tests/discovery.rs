use rex_explorer_core::config::DiscoveryConfig;
use rex_explorer_core::discovery::{DiscoveredProject, scan};
use std::fs;
use std::path::Path;

fn mkdirs(root: &Path, rel: &str) -> std::path::PathBuf {
    let p = root.join(rel);
    fs::create_dir_all(&p).unwrap();
    p
}

fn base_config(root: &Path) -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: true,
        max_depth: 3,
        follow_symlinks: false,
        hidden_directories: false,
        ignore: Vec::new(),
        roots: vec![rex_explorer_core::config::RootConfig {
            path: root.to_string_lossy().to_string(),
            enabled: true,
        }],
    }
}

fn find<'a>(found: &'a [DiscoveredProject], path: &Path) -> &'a DiscoveredProject {
    found
        .iter()
        .find(|d| d.path == path)
        .expect("expected discovered project present")
}

#[test]
fn finds_dirs_to_max_depth() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "l1/l2/l3/l4"); // l4 exceeds depth 3
    let found = scan(&base_config(root.path())).unwrap();
    assert!(find(&found, &root.path().join("l1")).path.ends_with("l1"));
    assert!(
        find(&found, &root.path().join("l1/l2"))
            .path
            .ends_with("l2")
    );
    assert!(
        find(&found, &root.path().join("l1/l2/l3"))
            .path
            .ends_with("l3")
    );
    assert!(
        found.iter().all(|d| !d.path.ends_with("l4")),
        "depth 4 must be skipped"
    );
}

#[test]
fn detects_git() {
    let root = tempfile::tempdir().unwrap();
    let repo = mkdirs(root.path(), "repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let plain = mkdirs(root.path(), "plain");
    let found = scan(&base_config(root.path())).unwrap();
    assert!(find(&found, &repo).is_git);
    assert!(!find(&found, &plain).is_git);
}

#[test]
fn disabled_root_skipped() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "d");
    let mut cfg = base_config(root.path());
    cfg.roots[0].enabled = false;
    assert!(scan(&cfg).unwrap().is_empty());
}

#[test]
fn disabled_config_returns_empty() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "d");
    let mut cfg = base_config(root.path());
    cfg.enabled = false;
    assert!(scan(&cfg).unwrap().is_empty());
}

#[test]
fn permission_error_dir_skipped() {
    let root = tempfile::tempdir().unwrap();
    let blocked = mkdirs(root.path(), "blocked");
    mkdirs(&blocked, "inside");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let found = scan(&base_config(root.path())).unwrap();
    #[cfg(unix)]
    assert!(
        !found.iter().any(|d| d.path.ends_with("inside")),
        "unreadable dir skipped"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn symlink_not_followed_when_disabled() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    mkdirs(outside.path(), "target");
    mkdirs(root.path(), "real");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("target"), root.path().join("link")).unwrap();
    let found = scan(&base_config(root.path())).unwrap();
    #[cfg(unix)]
    assert!(
        !found.iter().any(|d| d.path.ends_with("target")),
        "symlink target must not be scanned"
    );
}

#[test]
fn marks_already_registered() {
    let root = tempfile::tempdir().unwrap();
    let reg_dir = mkdirs(root.path(), "registered");
    mkdirs(root.path(), "fresh");
    let registered: Vec<std::path::PathBuf> = vec![reg_dir.clone()];
    let found = scan_with_registered(&base_config(root.path()), &registered).unwrap();
    assert!(find(&found, &reg_dir).already_registered);
    assert!(!find(&found, &root.path().join("fresh")).already_registered);
}

fn scan_with_registered(
    cfg: &DiscoveryConfig,
    registered: &[std::path::PathBuf],
) -> rex_explorer_core::Result<Vec<DiscoveredProject>> {
    let found = scan(cfg)?;
    Ok(found
        .into_iter()
        .map(|mut d| {
            d.already_registered = registered.contains(&d.path);
            d
        })
        .collect())
}

#[test]
fn config_toml_parses_spec_shape() {
    let raw = r#"
[discovery]
enabled = true
max_depth = 3
follow_symlinks = false

[[discovery.roots]]
path = "~/Developer"
enabled = true
"#;
    let cfg: rex_explorer_core::config::GlobalConfig = toml::from_str(raw).unwrap();
    assert!(cfg.discovery.enabled);
    assert_eq!(cfg.discovery.max_depth, 3);
    assert_eq!(cfg.discovery.roots[0].path, "~/Developer");
}

#[test]
fn config_tilde_expands() {
    let raw = r#"
[discovery]
enabled = true

[[discovery.roots]]
path = "~/Developer"
enabled = true
"#;
    let cfg: rex_explorer_core::config::GlobalConfig = toml::from_str(raw).unwrap();
    let expanded = rex_explorer_core::config::expand_tilde(&cfg.discovery.roots[0].path).unwrap();
    assert!(
        expanded.starts_with(dirs::home_dir().unwrap()),
        "must expand to $HOME"
    );
    assert!(!expanded.to_string_lossy().contains('~'));
}

#[test]
fn symlink_cycle_terminates() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "real");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.path(), root.path().join("loop")).unwrap();
    let mut cfg = base_config(root.path());
    cfg.follow_symlinks = true;
    cfg.max_depth = 10;
    let found = scan(&cfg).unwrap();
    let loops: Vec<_> = found.iter().filter(|d| d.path.ends_with("loop")).collect();
    assert_eq!(loops.len(), 1, "cycle must terminate, visiting loop once");
}

#[test]
fn hidden_directories_false_skips_dotdirs() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), ".secret");
    mkdirs(root.path(), "visible");
    let found = scan(&base_config(root.path())).unwrap();
    assert!(!found.iter().any(|d| d.name == ".secret"));
    assert!(found.iter().any(|d| d.name == "visible"));
}

#[test]
fn hidden_directories_true_includes_dotdirs_but_not_git() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), ".secret");
    mkdirs(root.path(), ".git");
    let mut cfg = base_config(root.path());
    cfg.hidden_directories = true;
    let found = scan(&cfg).unwrap();
    assert!(found.iter().any(|d| d.name == ".secret"));
    assert!(!found.iter().any(|d| d.name == ".git"));
}

#[test]
fn ignore_pattern_skips_directory_and_children() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "node_modules/pkg");
    mkdirs(root.path(), "build-tmp/inside");
    mkdirs(root.path(), "normal");
    let mut cfg = base_config(root.path());
    cfg.ignore = vec!["node_modules".into(), "build-*".into()];
    let found = scan(&cfg).unwrap();
    assert!(
        !found
            .iter()
            .any(|d| d.name == "node_modules" || d.name == "pkg")
    );
    assert!(
        !found
            .iter()
            .any(|d| d.name == "build-tmp" || d.name == "inside")
    );
    assert!(found.iter().any(|d| d.name == "normal"));
}

#[test]
fn ignore_pattern_matches_relative_path() {
    let root = tempfile::tempdir().unwrap();
    mkdirs(root.path(), "packages/legacy/inner");
    mkdirs(root.path(), "packages/current");
    let mut cfg = base_config(root.path());
    cfg.ignore = vec!["packages/legacy".into()];
    let found = scan(&cfg).unwrap();
    assert!(
        !found
            .iter()
            .any(|d| d.name == "legacy" || d.name == "inner")
    );
    assert!(found.iter().any(|d| d.name == "current"));
}

#[test]
fn config_toml_parses_hidden_directories_and_ignore() {
    let raw = r#"
[discovery]
enabled = true
max_depth = 3
hidden_directories = true
ignore = ["node_modules", "build-*"]
"#;
    let cfg: rex_explorer_core::config::GlobalConfig = toml::from_str(raw).unwrap();
    assert!(cfg.discovery.hidden_directories);
    assert_eq!(cfg.discovery.ignore, vec!["node_modules", "build-*"]);
    let default: rex_explorer_core::config::GlobalConfig =
        toml::from_str("[discovery]\nenabled = true").unwrap();
    assert!(!default.discovery.hidden_directories);
    assert!(default.discovery.ignore.is_empty());
}
