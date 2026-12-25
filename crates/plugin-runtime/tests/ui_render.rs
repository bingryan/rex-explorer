use std::path::Path;
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::ContributionType;
use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_api::ui::{
    BadgeTone, Component, KeyValueItem, RenderOutput, RenderState, StatusKind, TextStyle,
};
use rex_explorer_plugin_runtime::{PluginManager, PluginState, PluginTimeouts, RuntimeError};
use serde_json::json;

const MOCK: &str = env!("CARGO_BIN_EXE_mock-plugin");

fn short_timeouts() -> PluginTimeouts {
    PluginTimeouts {
        initialize: Duration::from_millis(1000),
        shutdown: Duration::from_millis(400),
        default_request: Duration::from_millis(1000),
        contribution: Duration::from_millis(1000),
    }
}

fn write_plugin(dir: &Path, manifest: &Manifest) {
    let plugin_dir = dir.join(&manifest.plugin.id);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let caps = &manifest.capabilities;
    let toml = format!(
        r#"[plugin]
id = "{}"
name = "{}"
version = "{}"
api_version = "{}"

[entrypoint]
command = "{}"
args = [{}]

[capabilities]
project_actions = {}
project_metadata = {}
ui_contributions = {}
lifecycle_hooks = {}
"#,
        manifest.plugin.id,
        manifest.plugin.name,
        manifest.plugin.version,
        manifest.plugin.api_version,
        manifest.entrypoint.command,
        manifest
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
            .join(", "),
        caps.project_actions,
        caps.project_metadata,
        caps.ui_contributions,
        caps.lifecycle_hooks,
    );
    std::fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
}

fn ui_caps() -> Capabilities {
    Capabilities {
        ui_contributions: true,
        ..Default::default()
    }
}

fn manifest_env(id: &str, caps: Capabilities, env: &[(&str, &str)]) -> Manifest {
    let mut args: Vec<String> = env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    args.push(format!("MOCK_PLUGIN_ID={id}"));
    args.push(MOCK.to_string());
    Manifest {
        plugin: PluginInfo {
            id: id.to_string(),
            name: format!("Test {id}"),
            version: "0.1.0".to_string(),
            api_version: "1".to_string(),
            description: None,
            author: None,
            contributions: Default::default(),
            views: Vec::new(),
        },
        entrypoint: Entrypoint {
            command: "env".to_string(),
            args,
        },
        capabilities: caps,
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
    }
}

fn manager_with(
    plugins: &[Manifest],
    timeouts: PluginTimeouts,
) -> (tempfile::TempDir, PluginManager) {
    let tmp = tempfile::tempdir().unwrap();
    for m in plugins {
        write_plugin(tmp.path(), m);
    }
    let mut manager = PluginManager::new().with_timeouts(timeouts);
    let count = manager.discover(tmp.path());
    assert_eq!(count, plugins.len());
    (tmp, manager)
}

const TWO_CONTRIBUTIONS: &str = r#"[
  {
    "id": "demo-widget",
    "type": "widget",
    "title": "Demo Widget",
    "placement": { "page": "dashboard", "region": "widgets" },
    "priority": 10
  },
  {
    "id": "demo-page",
    "type": "page",
    "title": "Demo Page"
  }
]"#;

#[tokio::test]
async fn fetch_contributions_returns_parsed_contributions() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_CONTRIBUTIONS_JSON", TWO_CONTRIBUTIONS),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let contributions = manager.fetch_contributions("uihost").await.unwrap();
    assert_eq!(contributions.len(), 2);

    assert_eq!(contributions[0].id, "demo-widget");
    assert_eq!(contributions[0].kind, ContributionType::Widget);
    assert_eq!(contributions[0].title, "Demo Widget");
    assert_eq!(contributions[0].priority, 10);
    let placement = contributions[0].placement.as_ref().unwrap();
    assert_eq!(placement.page.as_deref(), Some("dashboard"));
    assert_eq!(placement.region.as_deref(), Some("widgets"));

    assert_eq!(contributions[1].id, "demo-page");
    assert_eq!(contributions[1].kind, ContributionType::Page);
    assert_eq!(contributions[1].title, "Demo Page");
    assert!(contributions[1].placement.is_none());
}

#[tokio::test]
async fn fetch_contributions_invalid_json_env_defaults_to_empty() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_CONTRIBUTIONS_JSON", "not json"),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let contributions = manager.fetch_contributions("uihost").await.unwrap();
    assert!(contributions.is_empty());
}

#[tokio::test]
async fn manager_env_overrides_reach_spawned_plugins() {
    let (_tmp, manager) =
        manager_with(&[manifest_env("envexit", ui_caps(), &[])], short_timeouts());
    let mut manager = manager.with_env("MOCK_PLUGIN_MODE", "exit-immediately");
    let err = manager
        .start("envexit")
        .await
        .expect_err("plugin must observe MOCK_PLUGIN_MODE from manager env and exit");
    assert!(
        !err.to_string().is_empty(),
        "start failure must carry a reason: {err:?}"
    );
    assert!(!matches!(
        manager.state("envexit"),
        Some(PluginState::Active)
    ));
}

#[tokio::test]
async fn capability_denied_for_ui_methods_never_dispatches() {
    let (_tmp, mut manager) = manager_with(
        &[
            manifest_env(
                "nofetch",
                Capabilities::default(),
                &[
                    ("MOCK_PLUGIN_MODE", "ok"),
                    ("MOCK_PLUGIN_EXIT_ON_METHOD", "ui.get_contributions"),
                ],
            ),
            manifest_env(
                "norender",
                Capabilities::default(),
                &[
                    ("MOCK_PLUGIN_MODE", "ok"),
                    ("MOCK_PLUGIN_EXIT_ON_METHOD", "ui.render"),
                ],
            ),
        ],
        short_timeouts(),
    );
    manager.start("nofetch").await.unwrap();
    manager.start("norender").await.unwrap();

    let err = manager
        .fetch_contributions("nofetch")
        .await
        .expect_err("ui.get_contributions must be denied");
    match err {
        RuntimeError::CapabilityDenied(message) => {
            assert!(message.contains("ui_contributions"), "{message}");
        }
        other => panic!("expected CapabilityDenied, got {other:?}"),
    }
    assert_eq!(*manager.state("nofetch").unwrap(), PluginState::Active);
    let info = manager
        .call("nofetch", "plugin.get_info", json!({}))
        .await
        .expect("plugin must still be alive after denied fetch");
    assert_eq!(info["id"], "nofetch");

    let err = manager
        .render("norender", "demo-widget", None, json!({}))
        .await
        .expect_err("ui.render must be denied");
    match err {
        RuntimeError::CapabilityDenied(message) => {
            assert!(message.contains("ui_contributions"), "{message}");
        }
        other => panic!("expected CapabilityDenied, got {other:?}"),
    }
    assert_eq!(*manager.state("norender").unwrap(), PluginState::Active);
    let info = manager
        .call("norender", "plugin.get_info", json!({}))
        .await
        .expect("plugin must still be alive after denied render");
    assert_eq!(info["id"], "norender");
}

#[tokio::test]
async fn render_returns_default_output() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[("MOCK_PLUGIN_MODE", "ok")],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let output = manager
        .render(
            "uihost",
            "demo-widget",
            Some("project-1"),
            json!({ "name": "Demo", "root_path": "/tmp/demo" }),
        )
        .await
        .unwrap();
    assert_eq!(
        output,
        RenderOutput {
            state: RenderState::Ready,
            message: None,
            components: vec![Component::Text {
                text: "mock render".to_string(),
                style: TextStyle::Normal,
            }],
        }
    );

    let output = manager
        .render("uihost", "demo-widget", None, serde_json::Value::Null)
        .await
        .unwrap();
    assert_eq!(output.components.len(), 1);
}

#[tokio::test]
async fn render_parses_all_component_variants() {
    let raw = json!({
        "state": "ready",
        "components": [
            { "type": "text", "text": "hello", "style": "accent" },
            { "type": "label", "text": "lbl" },
            { "type": "badge", "text": "new", "tone": "success" },
            { "type": "divider" },
            { "type": "list", "items": ["a", "b"], "empty_text": "none" },
            { "type": "table", "columns": ["A", "B"], "rows": [["1", "2"]] },
            { "type": "key_value", "items": [{ "label": "L", "value": "V" }] },
            { "type": "progress", "value": 0.5, "label": "loading", "text": "50%" },
            { "type": "status", "state": "ok", "text": "fine" },
            { "type": "button", "id": "btn", "label": "Click", "disabled": false, "action": "act-1" },
            { "type": "group", "title": "G", "children": [{ "type": "badge", "text": "in-group" }] }
        ]
    });
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_RENDER_RAW_JSON", &raw.to_string()),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let output = manager
        .render(
            "uihost",
            "demo-widget",
            Some("project-1"),
            json!({ "name": "Demo" }),
        )
        .await
        .unwrap();
    assert_eq!(
        output,
        RenderOutput {
            state: RenderState::Ready,
            message: None,
            components: vec![
                Component::Text {
                    text: "hello".to_string(),
                    style: TextStyle::Accent,
                },
                Component::Label {
                    text: "lbl".to_string(),
                },
                Component::Badge {
                    text: "new".to_string(),
                    tone: BadgeTone::Success,
                },
                Component::Divider,
                Component::List {
                    items: vec!["a".to_string(), "b".to_string()],
                    empty_text: Some("none".to_string()),
                },
                Component::Table {
                    columns: vec!["A".to_string(), "B".to_string()],
                    rows: vec![vec!["1".to_string(), "2".to_string()]],
                },
                Component::KeyValue {
                    items: vec![KeyValueItem {
                        label: "L".to_string(),
                        value: "V".to_string(),
                    }],
                },
                Component::Progress {
                    value: 0.5,
                    label: Some("loading".to_string()),
                    text: Some("50%".to_string()),
                },
                Component::Status {
                    state: StatusKind::Ok,
                    text: "fine".to_string(),
                },
                Component::Button {
                    id: "btn".to_string(),
                    label: "Click".to_string(),
                    disabled: false,
                    action: Some("act-1".to_string()),
                },
                Component::Group {
                    title: Some("G".to_string()),
                    children: vec![Component::Badge {
                        text: "in-group".to_string(),
                        tone: BadgeTone::Neutral,
                    }],
                },
            ],
        }
    );
}

#[tokio::test]
async fn invalid_render_payload_is_protocol_error_and_plugin_stays_active() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                (
                    "MOCK_PLUGIN_RENDER_RAW_JSON",
                    r#"{"components":[{"type":"nope"}]}"#,
                ),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let err = manager
        .render("uihost", "demo-widget", None, json!({}))
        .await
        .expect_err("unknown component must be a protocol error");
    assert!(matches!(err, RuntimeError::Protocol(_)), "got {err:?}");
    assert_eq!(*manager.state("uihost").unwrap(), PluginState::Active);

    let info = manager
        .call("uihost", "plugin.get_info", json!({}))
        .await
        .expect("plugin must remain responsive after invalid payload");
    assert_eq!(info["id"], "uihost");
}

#[tokio::test]
async fn invalid_contributions_payload_is_protocol_error_and_plugin_stays_active() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                (
                    "MOCK_PLUGIN_CONTRIBUTIONS_JSON",
                    r#"[{"id":"bad id!","type":"page","title":"Oops"}]"#,
                ),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let err = manager
        .fetch_contributions("uihost")
        .await
        .expect_err("invalid contribution id must be a protocol error");
    assert!(matches!(err, RuntimeError::Protocol(_)), "got {err:?}");
    assert_eq!(*manager.state("uihost").unwrap(), PluginState::Active);

    let info = manager
        .call("uihost", "plugin.get_info", json!({}))
        .await
        .expect("plugin must remain responsive after invalid payload");
    assert_eq!(info["id"], "uihost");
}

#[tokio::test]
async fn non_active_plugin_is_unavailable_for_ui_methods() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[("MOCK_PLUGIN_MODE", "ok")],
        )],
        short_timeouts(),
    );

    let fetch_err = manager
        .fetch_contributions("uihost")
        .await
        .expect_err("validated plugin must not serve contributions");
    assert!(
        matches!(fetch_err, RuntimeError::PluginUnavailable(_)),
        "got {fetch_err:?}"
    );
    let render_err = manager
        .render("uihost", "demo-widget", None, json!({}))
        .await
        .expect_err("validated plugin must not render");
    assert!(
        matches!(render_err, RuntimeError::PluginUnavailable(_)),
        "got {render_err:?}"
    );

    manager.start("uihost").await.unwrap();
    manager.stop("uihost").await.unwrap();

    let fetch_err = manager
        .fetch_contributions("uihost")
        .await
        .expect_err("stopped plugin must not serve contributions");
    assert!(
        matches!(fetch_err, RuntimeError::PluginUnavailable(_)),
        "got {fetch_err:?}"
    );
    let render_err = manager
        .render("uihost", "demo-widget", None, json!({}))
        .await
        .expect_err("stopped plugin must not render");
    assert!(
        matches!(render_err, RuntimeError::PluginUnavailable(_)),
        "got {render_err:?}"
    );
}

#[tokio::test]
async fn render_timeout_fails_plugin_and_kills_process() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_HANG_METHOD", "ui.render"),
            ],
        )],
        PluginTimeouts {
            initialize: Duration::from_millis(1000),
            shutdown: Duration::from_millis(400),
            default_request: Duration::from_millis(150),
            contribution: Duration::from_millis(1000),
        },
    );
    manager.start("uihost").await.unwrap();

    let started = Instant::now();
    let err = manager
        .render("uihost", "demo-widget", None, json!({}))
        .await
        .expect_err("hung render must time out");
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert!(matches!(
        manager.state("uihost").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("uihost").unwrap().process.is_none());
}

#[tokio::test]
async fn fetch_contributions_crash_fails_plugin() {
    let (_tmp, mut manager) = manager_with(
        &[manifest_env(
            "uihost",
            ui_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_EXIT_ON_METHOD", "ui.get_contributions"),
            ],
        )],
        short_timeouts(),
    );
    manager.start("uihost").await.unwrap();

    let err = manager
        .fetch_contributions("uihost")
        .await
        .expect_err("crash mid-request must fail the call");
    assert!(matches!(err, RuntimeError::Closed), "got {err:?}");
    assert!(matches!(
        manager.state("uihost").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("uihost").unwrap().process.is_none());
}
