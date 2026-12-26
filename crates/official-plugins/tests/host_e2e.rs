//! Host end-to-end integration for the official plugins (V3).
//!
//! Each test installs a real plugin binary + manifest into a temp data dir,
//! then drives collection through `PluginManager` (the same path the CLI's
//! `collect` module uses for `list --facts` / `status`). The CLI's own
//! end-to-end rows are covered by `crates/cli/tests/facts_e2e.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_api::{FactContribution, SectionContribution};
use rex_explorer_plugin_runtime::{ContributionContext, PluginManager};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test User"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "Initial commit"]);
}

fn install_plugin(data_dir: &Path, bin_dir: &Path, name: &str, bin_name: &str, bin_src: &str) {
    let manifest_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("plugins")
        .join(name)
        .join("plugin.toml");
    let manifest_dst = data_dir.join("plugins").join(name).join("plugin.toml");
    fs::create_dir_all(manifest_dst.parent().unwrap()).unwrap();
    fs::copy(&manifest_src, &manifest_dst).unwrap();

    let bin_dst = bin_dir.join(bin_name);
    fs::copy(bin_src, &bin_dst).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&bin_dst).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_dst, perms).unwrap();
    }
}

/// Manifest with an empty `[plugin.contributions]`: declares no facts and no
/// sections, so the manager never calls the plugin for contributions.
fn silent_manifest(id: &str) -> (Manifest, String) {
    let manifest = Manifest {
        plugin: PluginInfo {
            id: id.to_string(),
            name: id.to_string(),
            version: "0.1.0".to_string(),
            api_version: "1".to_string(),
            description: None,
            author: None,
            contributions: Default::default(),
            views: Vec::new(),
        },
        entrypoint: Entrypoint {
            command: format!("rex-explorer-plugin-{id}"),
            args: Vec::new(),
        },
        capabilities: Capabilities {
            project_actions: true,
            ui_contributions: true,
            ..Default::default()
        },
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
    };
    let toml = format!(
        r#"[plugin]
id = "{id}"
name = "{id}"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-{id}"

[capabilities]
project_actions = true
ui_contributions = true
"#
    );
    (manifest, toml)
}

fn start(plugins_dir: &Path, extra_path: &Path) -> PluginManager {
    let path = format!(
        "{}:{}",
        extra_path.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut manager = PluginManager::new().with_env("PATH", path).with_timeouts(
        rex_explorer_plugin_runtime::PluginTimeouts {
            initialize: Duration::from_secs(2),
            shutdown: Duration::from_secs(1),
            default_request: Duration::from_secs(2),
            contribution: Duration::from_secs(2),
        },
    );
    let discovered = manager.discover(plugins_dir);
    assert!(discovered > 0, "no plugins discovered");
    manager
}

fn context(root: &Path) -> ContributionContext {
    ContributionContext {
        project_id: Some("p-1".to_string()),
        name: Some("demo".to_string()),
        root_path: Some(root.to_string_lossy().to_string()),
    }
}

async fn collect_git(root: &Path) -> (Vec<FactContribution>, Vec<SectionContribution>) {
    let data = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    install_plugin(
        data.path(),
        bin_dir.path(),
        "git",
        "rex-explorer-plugin-git",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-git"),
    );
    let mut manager = start(&data.path().join("plugins"), bin_dir.path());
    manager.start("git").await.expect("git plugin starts");
    let facts = manager.collect_facts(&context(root)).await;
    let sections = manager.collect_sections(&context(root)).await;
    manager.stop_all().await;
    (facts, sections)
}

#[tokio::test(flavor = "multi_thread")]
async fn git_plugin_contributes_branch_facts_and_repository_section() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    fs::write(repo.path().join("dirty.txt"), "x\n").unwrap();

    let (facts, sections) = collect_git(repo.path()).await;
    assert_eq!(facts.len(), 2, "{facts:?}");
    assert_eq!(facts[0].id, "git.status_line");
    assert_eq!(facts[0].subtitle_parts[0], "main");
    assert!(
        facts[0].subtitle_parts.contains(&"1 modified".to_string()),
        "{facts:?}"
    );
    assert!(facts[0].detail_parts[0].starts_with("1 repo"), "{facts:?}");
    assert_eq!(facts[1].id, "git.repo_status");

    assert_eq!(sections.len(), 1, "{sections:?}");
    assert_eq!(sections[0].id, "git.repositories");
    assert_eq!(sections[0].title, "Git");
    assert_eq!(sections[0].lines[0].value, "main · 1 modified");
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks_plugin_contributes_section_through_runtime() {
    let data = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    fs::write(
        repo.path().join("rex-explorer.toml"),
        "[project.tasks]\nhello = \"echo hi\"\n",
    )
    .unwrap();
    install_plugin(
        data.path(),
        bin_dir.path(),
        "tasks",
        "rex-explorer-plugin-tasks",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-tasks"),
    );
    let mut manager = start(&data.path().join("plugins"), bin_dir.path());
    manager.start("tasks").await.expect("tasks plugin starts");

    let sections = manager.collect_sections(&context(repo.path())).await;
    manager.stop_all().await;
    assert_eq!(sections.len(), 1, "{sections:?}");
    assert_eq!(sections[0].id, "tasks.list");
    assert_eq!(sections[0].lines[0].label, "hello");
    assert_eq!(sections[0].lines[0].value, "echo hi");
}

#[tokio::test(flavor = "multi_thread")]
async fn git_and_tasks_sections_render_together_ordered_by_priority() {
    let data = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    fs::write(
        repo.path().join("rex-explorer.toml"),
        "[project.tasks]\nbuild = \"cargo build\"\n",
    )
    .unwrap();
    // Install tasks first so discovery order cannot be the reason git comes
    // before it: only priority decides.
    install_plugin(
        data.path(),
        bin_dir.path(),
        "tasks",
        "rex-explorer-plugin-tasks",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-tasks"),
    );
    install_plugin(
        data.path(),
        bin_dir.path(),
        "git",
        "rex-explorer-plugin-git",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-git"),
    );
    let mut manager = start(&data.path().join("plugins"), bin_dir.path());
    manager.start("tasks").await.unwrap();
    manager.start("git").await.unwrap();

    let first = manager.collect_sections(&context(repo.path())).await;
    let ids: Vec<&str> = first.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["git.repositories", "tasks.list"], "{first:?}");
    assert_eq!(first[0].priority, 20);
    assert_eq!(first[1].priority, 25);
    assert_eq!(first[0].title, "Git");
    assert_eq!(first[1].title, "Tasks");

    // Deterministic across repeated collections.
    let again: Vec<String> = manager
        .collect_sections(&context(repo.path()))
        .await
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(again, ids);
    manager.stop_all().await;
}

/// A git binary that never answers must yield empty facts/sections while the
/// other plugin still contributes and both plugins stay Active.
#[tokio::test(flavor = "multi_thread")]
async fn stalling_git_contributes_nothing_and_does_not_affect_tasks() {
    let data = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    fs::write(
        repo.path().join("rex-explorer.toml"),
        "[project.tasks]\nbuild = \"cargo build\"\n",
    )
    .unwrap();
    install_plugin(
        data.path(),
        bin_dir.path(),
        "tasks",
        "rex-explorer-plugin-tasks",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-tasks"),
    );
    install_plugin(
        data.path(),
        bin_dir.path(),
        "git",
        "rex-explorer-plugin-git",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-git"),
    );

    // Fake `git` that hangs: the git plugin's own bounded probes give up.
    let fake_git = bin_dir.path().join("git");
    fs::write(&fake_git, "#!/bin/sh\nsleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Plugins run with a cleared environment (runtime allowlist) and the
    // manager's PATH, which has `bin_dir` first — so the plugin's `git`
    // lookup finds the fake without any extra env plumbing.
    let mut manager = start(&data.path().join("plugins"), bin_dir.path());
    manager.start("tasks").await.unwrap();
    manager.start("git").await.unwrap();

    let started = std::time::Instant::now();
    let facts = manager.collect_facts(&context(repo.path())).await;
    let sections = manager.collect_sections(&context(repo.path())).await;
    let elapsed = started.elapsed();

    assert!(
        facts.is_empty(),
        "stalled git must yield no facts: {facts:?}"
    );
    assert_eq!(sections.len(), 1, "{sections:?}");
    assert_eq!(sections[0].id, "tasks.list");
    assert!(
        elapsed < Duration::from_secs(10),
        "collection must stay bounded, took {elapsed:?}"
    );
    assert_eq!(
        manager.state("git"),
        Some(&rex_explorer_plugin_runtime::PluginState::Active),
        "a slow git must never take the plugin down"
    );
    assert_eq!(
        manager.state("tasks"),
        Some(&rex_explorer_plugin_runtime::PluginState::Active)
    );
    manager.stop_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn github_plugin_manifest_serves_v2_view_through_runtime() {
    let data = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    install_plugin(
        data.path(),
        bin_dir.path(),
        "github",
        "rex-explorer-plugin-github",
        env!("CARGO_BIN_EXE_rex-explorer-plugin-github"),
    );
    let mut manager = start(&data.path().join("plugins"), bin_dir.path());
    manager.start("github").await.expect("github plugin starts");
    let view = manager
        .fetch_view(
            "github",
            "github",
            serde_json::json!({ "cwd": "/tmp" }),
            Some(Duration::from_secs(5)),
        )
        .await
        .expect("github view");
    assert_eq!(view.id, "github");
    assert_eq!(view.title, "GitHub");
    assert_eq!(
        view.empty_text.as_deref(),
        Some("Open a terminal in a GitHub repository")
    );
    manager.stop_all().await;
}

#[test]
fn manifest_without_contributions_declares_nothing() {
    let (_manifest, toml) = silent_manifest("quiet");
    let parsed = rex_explorer_plugin_api::parse_manifest(&toml).unwrap();
    assert_eq!(parsed.plugin.id, "quiet");
    assert!(parsed.contributions().facts.is_empty());
    assert!(parsed.contributions().sections.is_empty());
}
