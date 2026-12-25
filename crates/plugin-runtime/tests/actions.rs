//! `collect_actions` (V3 spec §8.1: plugin actions land in the command
//! palette). The mock plugin process publishes its `ui.get_contributions`
//! from `MOCK_PLUGIN_CONTRIBUTIONS_JSON`, so each case here is one manifest
//! plus one contribution list.

use std::path::Path;
use std::time::Duration;

use rex_explorer_plugin_api::ManifestContributions;
use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_runtime::{PluginManager, PluginTimeouts};

const MOCK: &str = env!("CARGO_BIN_EXE_mock-plugin");

fn short_timeouts() -> PluginTimeouts {
    PluginTimeouts {
        initialize: Duration::from_millis(1000),
        shutdown: Duration::from_millis(400),
        default_request: Duration::from_millis(1000),
        contribution: Duration::from_millis(1000),
    }
}

fn ui_caps() -> Capabilities {
    Capabilities {
        ui_contributions: true,
        ..Default::default()
    }
}

/// A plugin whose manifest declares `actions` and whose process publishes
/// `contributions` from `ui.get_contributions`.
fn manifest(id: &str, actions: &[&str], contributions_json: &str) -> Manifest {
    Manifest {
        plugin: PluginInfo {
            id: id.to_string(),
            name: format!("Test {id}"),
            version: "0.1.0".to_string(),
            api_version: "1".to_string(),
            description: None,
            author: None,
            contributions: ManifestContributions {
                actions: actions.iter().map(|a| a.to_string()).collect(),
                ..Default::default()
            },
            views: Vec::new(),
        },
        entrypoint: Entrypoint {
            command: "env".to_string(),
            args: vec![
                format!("MOCK_PLUGIN_CONTRIBUTIONS_JSON={contributions_json}"),
                format!("MOCK_PLUGIN_ID={id}"),
                MOCK.to_string(),
            ],
        },
        capabilities: ui_caps(),
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
    }
}

fn write_plugin(dir: &Path, manifest: &Manifest) {
    let plugin_dir = dir.join(&manifest.plugin.id);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let actions = manifest
        .plugin
        .contributions
        .actions
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let args = manifest
        .entrypoint
        .args
        .iter()
        .map(|a| {
            format!(
                "\"{}\"",
                a.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let toml = format!(
        r#"[plugin]
id = "{}"
name = "{}"
version = "{}"
api_version = "{}"

[entrypoint]
command = "{}"
args = [{}]

[plugin.contributions]
actions = [{}]

[capabilities]
ui_contributions = true
"#,
        manifest.plugin.id,
        manifest.plugin.name,
        manifest.plugin.version,
        manifest.plugin.api_version,
        manifest.entrypoint.command,
        args,
        actions,
    );
    std::fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
}

async fn manager_with(plugins: &[Manifest]) -> (tempfile::TempDir, PluginManager) {
    let tmp = tempfile::tempdir().unwrap();
    for manifest in plugins {
        write_plugin(tmp.path(), manifest);
    }
    let mut manager = PluginManager::new().with_timeouts(short_timeouts());
    assert_eq!(manager.discover(tmp.path()), plugins.len());
    for plugin in plugins {
        manager.start(&plugin.plugin.id).await.unwrap();
    }
    (tmp, manager)
}

#[tokio::test]
async fn collects_declared_actions_sorted_by_priority_then_id() {
    let declared = r#"[
      { "type": "action", "id": "git.action.fetch", "title": "Git: Fetch", "priority": 31 },
      { "type": "action", "id": "git.action.status", "title": "Git: Status", "priority": 30 }
    ]"#;
    let (_tmp, mut manager) = manager_with(&[manifest(
        "git",
        &["git.action.status", "git.action.fetch"],
        declared,
    )])
    .await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].id, "git.action.status");
    assert_eq!(actions[0].title, "Git: Status");
    assert_eq!(actions[1].id, "git.action.fetch");
}

#[tokio::test]
async fn actions_need_no_placement_page() {
    // V3 §8.1: the palette has no pages, so the V2 `placement.page`
    // requirement must not reject a palette action.
    let declared = r#"[{ "type": "action", "id": "tasks.action.run", "title": "Tasks: Run" }]"#;
    let (_tmp, mut manager) =
        manager_with(&[manifest("tasks", &["tasks.action.run"], declared)]).await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, "tasks.action.run");
    assert_eq!(actions[0].priority, 100, "default priority applies");
}

#[tokio::test]
async fn non_action_contributions_are_ignored() {
    let declared = r#"[
      { "type": "action", "id": "p.action", "title": "P: Do" },
      { "type": "page", "id": "p.page", "title": "P Page" },
      { "type": "widget", "id": "p.widget", "title": "P Widget", "placement": { "page": "p.page" } }
    ]"#;
    let (_tmp, mut manager) = manager_with(&[manifest("p", &["p.action"], declared)]).await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, "p.action");
}

#[tokio::test]
async fn action_the_manifest_does_not_declare_is_dropped() {
    // The manifest is what the plugin advertises and what `command.execute`
    // validates against, so a title for an undeclared id would be dead in
    // the palette.
    let declared = r#"[
      { "type": "action", "id": "p.action", "title": "P: Do" },
      { "type": "action", "id": "p.undeclared", "title": "P: Ghost" }
    ]"#;
    let (_tmp, mut manager) = manager_with(&[manifest("p", &["p.action"], declared)]).await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].id, "p.action");
}

#[tokio::test]
async fn duplicate_ids_across_plugins_appear_once() {
    let first = r#"[{ "type": "action", "id": "shared.action", "title": "First Wins" }]"#;
    let second = r#"[{ "type": "action", "id": "shared.action", "title": "Second Loses" }]"#;
    let (_tmp, mut manager) = manager_with(&[
        manifest("a-plugin", &["shared.action"], first),
        manifest("b-plugin", &["shared.action"], second),
    ])
    .await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(
        actions[0].title, "First Wins",
        "plugins are visited in id order"
    );
}

#[tokio::test]
async fn plugin_declaring_no_actions_is_never_asked() {
    // The example plugin's manifest here declares nothing, so its process is
    // not consulted at all -- a plugin without actions costs no RPC.
    let mut quiet = manifest("quiet", &[], "[]");
    quiet
        .entrypoint
        .args
        .push("MOCK_PLUGIN_MODE=exit-immediately".to_string());
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(tmp.path(), &quiet);
    let mut manager = PluginManager::new().with_timeouts(short_timeouts());
    assert_eq!(manager.discover(tmp.path()), 1);

    assert!(manager.collect_actions().await.is_empty());
}

#[tokio::test]
async fn a_malformed_payload_costs_only_that_plugins_actions() {
    // `fetch_contributions` validates the whole payload, so one bad entry
    // drops the batch for its own plugin -- and no other plugin.
    let bad = r#"[
      { "type": "action", "id": "bad.ok", "title": "Bad: Fine" },
      { "type": "action", "id": "bad.blank", "title": "   " }
    ]"#;
    let good = r#"[{ "type": "action", "id": "good.action", "title": "Good: Do" }]"#;
    let (_tmp, mut manager) = manager_with(&[
        manifest("bad", &["bad.ok", "bad.blank"], bad),
        manifest("good", &["good.action"], good),
    ])
    .await;

    let actions = manager.collect_actions().await;
    assert_eq!(actions.len(), 1, "the healthy plugin is unaffected");
    assert_eq!(actions[0].id, "good.action");
}
