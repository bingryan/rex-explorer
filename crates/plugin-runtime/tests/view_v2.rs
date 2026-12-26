use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::Capability;
use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_api::view::{ViewActionArgs, ViewContext, ViewDeclaration};
use rex_explorer_plugin_runtime::{
    ManagedPlugin, PluginManager, PluginState, PluginTimeouts, RuntimeError,
};
use serde_json::json;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn mock_bin() -> String {
    PathBuf::from(env!("CARGO_BIN_EXE_mock-plugin"))
        .display()
        .to_string()
}

fn manifest(id: &str, caps: Capabilities, views: Vec<ViewDeclaration>) -> Manifest {
    Manifest {
        plugin: PluginInfo {
            id: id.to_string(),
            name: format!("Test {id}"),
            version: "0.1.0".to_string(),
            api_version: "2".to_string(),
            description: None,
            author: None,
            contributions: Default::default(),
            views,
        },
        entrypoint: Entrypoint {
            command: "env".to_string(),
            args: vec![
                "MOCK_PLUGIN_MODE=ok".to_string(),
                format!("MOCK_PLUGIN_ID={id}"),
                mock_bin(),
            ],
        },
        capabilities: caps,
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
    }
}

fn push_env(manifest: &mut Manifest, kv: impl Into<String>) {
    let position = manifest.entrypoint.args.len().saturating_sub(1);
    manifest.entrypoint.args.insert(position, kv.into());
}

fn view_decl(id: &str) -> ViewDeclaration {
    ViewDeclaration {
        id: id.to_string(),
        title: "PRs".to_string(),
        refresh_secs: 60,
    }
}

fn write_plugin(dir: &Path, manifest: &Manifest) -> PathBuf {
    let plugin_dir = dir.join(&manifest.plugin.id);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let mut toml = String::new();
    if !manifest.env_passthrough.is_empty() {
        toml.push_str("env_passthrough = [\n");
        for name in &manifest.env_passthrough {
            toml.push_str(&format!("  \"{name}\",\n"));
        }
        toml.push_str("]\n\n");
    }
    toml.push_str(&format!(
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
pane_launch = {}

[permissions]
filesystem = []
process_execution = false
network = false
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
            .map(|arg| format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect::<Vec<_>>()
            .join(", "),
        manifest.capabilities.project_actions,
        manifest.capabilities.project_metadata,
        manifest.capabilities.ui_contributions,
        manifest.capabilities.lifecycle_hooks,
        manifest.capabilities.pane_launch,
    ));
    for view in &manifest.plugin.views {
        toml.push_str(&format!(
            "\n[[plugin.views]]\nid = \"{}\"\ntitle = \"{}\"\nrefresh_secs = {}\n",
            view.id, view.title, view.refresh_secs
        ));
    }
    std::fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
    plugin_dir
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
    assert_eq!(manager.discover(tmp.path()), plugins.len());
    (tmp, manager)
}

fn ui_caps() -> Capabilities {
    Capabilities {
        ui_contributions: true,
        project_actions: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn env_passthrough_reaches_only_declaring_plugin_and_denies_others() {
    let _guard = ENV_LOCK.lock().await;
    let name = "REX_TEST_PASSTHROUGH_TOKEN";
    let other = "REX_TEST_UNDECLARED_TOKEN";
    // SAFETY: env lock held; values restored below.
    unsafe {
        std::env::set_var(name, "secret-value");
        std::env::set_var(other, "must-not-leak");
    }
    let mut with = manifest("withe", ui_caps(), vec![]);
    with.env_passthrough = vec![name.to_string()];
    let mut without = manifest("withoute", ui_caps(), vec![]);
    push_env(&mut without, format!("MOCK_PLUGIN_ECHO_ENV={name}"));
    // The declaring plugin also echoes both variables through get_info.
    push_env(&mut with, format!("MOCK_PLUGIN_ECHO_ENV={name},{other}"));
    let (_tmp, mut manager) = manager_with(&[with, without], PluginTimeouts::default());
    manager.start("withe").await.unwrap();
    manager.start("withoute").await.unwrap();

    let info_with = manager
        .call("withe", "plugin.get_info", json!({}))
        .await
        .unwrap();
    assert_eq!(info_with["env"][name], json!("secret-value"));
    assert_eq!(
        info_with["env"][other],
        json!(null),
        "undeclared vars stay out of the child env"
    );
    let info_without = manager
        .call("withoute", "plugin.get_info", json!({}))
        .await
        .unwrap();
    assert_eq!(
        info_without["env"][name],
        json!(null),
        "declared var only reaches the declaring plugin"
    );

    manager.stop_all().await;
    // SAFETY: env lock held.
    unsafe {
        std::env::remove_var(name);
        std::env::remove_var(other);
    }
}

#[tokio::test]
async fn env_passthrough_only_passes_approved_names() {
    let _guard = ENV_LOCK.lock().await;
    let approved = "REX_TEST_APPROVED_TOKEN";
    let unapproved = "REX_TEST_UNAPPROVED_TOKEN";
    // SAFETY: env lock held; values restored below.
    unsafe {
        std::env::set_var(approved, "approved-value");
        std::env::set_var(unapproved, "must-not-leak");
    }
    let mut manifest = manifest("scoped", ui_caps(), vec![]);
    manifest.env_passthrough = vec![approved.to_string(), unapproved.to_string()];
    push_env(
        &mut manifest,
        format!("MOCK_PLUGIN_ECHO_ENV={approved},{unapproved}"),
    );
    let (_tmp, mut manager) = manager_with(&[manifest], PluginTimeouts::default());
    // Only the name approved at install/enable time is passed; a newly added
    // manifest name is skipped until re-approved.
    manager = manager.with_approved_env_passthrough("scoped", [approved]);
    manager.start("scoped").await.unwrap();
    let info = manager
        .call("scoped", "plugin.get_info", json!({}))
        .await
        .unwrap();
    assert_eq!(info["env"][approved], json!("approved-value"));
    assert_eq!(
        info["env"][unapproved],
        json!(null),
        "unapproved manifest name must not pass"
    );
    manager.stop_all().await;
    // SAFETY: env lock held.
    unsafe {
        std::env::remove_var(approved);
        std::env::remove_var(unapproved);
    }
}

#[tokio::test]
async fn require_env_approval_denies_missing_entries() {
    let _guard = ENV_LOCK.lock().await;
    let name = "REX_TEST_NO_APPROVAL_TOKEN";
    // SAFETY: env lock held; value removed below.
    unsafe { std::env::set_var(name, "must-not-leak") };
    let mut manifest = manifest("unlisted", ui_caps(), vec![]);
    manifest.env_passthrough = vec![name.to_string()];
    push_env(&mut manifest, format!("MOCK_PLUGIN_ECHO_ENV={name}"));
    let (_tmp, mut manager) = manager_with(&[manifest], PluginTimeouts::default());
    // Switching to approval-enforced mode with no per-plugin entries leaves
    // the manifest's declared names unapproved.
    manager = manager.require_env_approval();
    manager.start("unlisted").await.unwrap();
    let info = manager
        .call("unlisted", "plugin.get_info", json!({}))
        .await
        .unwrap();
    assert_eq!(
        info["env"][name],
        json!(null),
        "no approval entry must pass no env"
    );
    manager.stop_all().await;
    // SAFETY: env lock held.
    unsafe { std::env::remove_var(name) };
}

#[tokio::test]
async fn invalid_env_passthrough_names_are_rejected_at_discovery() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("bad");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        r#"env_passthrough = ["PATH"]

[plugin]
id = "bad"
name = "Bad"
version = "0.1.0"
api_version = "2"

[entrypoint]
command = "mock-plugin"
"#,
    )
    .unwrap();
    let mut manager = PluginManager::new();
    assert_eq!(manager.discover(tmp.path()), 0);
    assert_eq!(manager.failures().len(), 1);
    assert!(
        manager.failures()[0].error.contains("PATH"),
        "{}",
        manager.failures()[0].error
    );
}

#[tokio::test]
async fn fetch_view_requires_declared_view_and_ui_capability() {
    let undeclared = manifest("undeclared", ui_caps(), vec![view_decl("declared")]);
    let no_cap = manifest("nocap", Capabilities::default(), vec![view_decl("prs")]);
    let (_tmp, mut manager) = manager_with(&[undeclared, no_cap], PluginTimeouts::default());
    manager.start("undeclared").await.unwrap();
    manager.start("nocap").await.unwrap();

    let err = manager
        .fetch_view("undeclared", "other", json!({}), None)
        .await
        .expect_err("undeclared view must be refused");
    assert!(matches!(err, RuntimeError::Protocol(_)), "got {err:?}");

    let err = manager
        .fetch_view("nocap", "prs", json!({}), None)
        .await
        .expect_err("missing ui_contributions must be denied");
    match err {
        RuntimeError::CapabilityDenied(message) => assert!(message.contains("ui_contributions")),
        other => panic!("expected CapabilityDenied, got {other:?}"),
    }
    manager.stop_all().await;
}

#[tokio::test]
async fn fetch_view_parses_and_truncates_and_mismatched_id_is_protocol_error() {
    let mut ok = manifest("views", ui_caps(), vec![view_decl("prs")]);
    push_env(
        &mut ok,
        format!(
            "MOCK_PLUGIN_VIEW_JSON={}",
            json!({
            "id": "prs",
            "title": "x".repeat(400),
            "groups": [{
                "id": "main",
                "title": "Main",
                "rows": [{
                    "id": "r1",
                    "title": "Row",
                    "badges": [{"text": "ready", "tone": "ok"}],
                    "actions": [{"id": "open", "label": "Open"}]
                }]
            }]
            })
        ),
    );
    let mut wrong = manifest("wrong", ui_caps(), vec![view_decl("prs")]);
    push_env(
        &mut wrong,
        format!(
            "MOCK_PLUGIN_VIEW_JSON={}",
            json!({ "id": "other", "title": "Other" })
        ),
    );
    let (_tmp, mut manager) = manager_with(&[ok, wrong], PluginTimeouts::default());
    manager.start("views").await.unwrap();
    manager.start("wrong").await.unwrap();

    let view = manager
        .fetch_view(
            "views",
            "prs",
            serde_json::to_value(ViewContext::default()).unwrap(),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(view.id, "prs");
    assert_eq!(view.title.chars().count(), 300);
    assert_eq!(view.groups[0].rows[0].badges[0].text, "ready");

    let err = manager
        .fetch_view("wrong", "prs", json!({}), Some(Duration::from_secs(5)))
        .await
        .expect_err("mismatched id must be a protocol error");
    assert!(matches!(err, RuntimeError::Protocol(_)), "got {err:?}");
    manager.stop_all().await;
}

#[tokio::test]
async fn fetch_view_timeout_keeps_plugin_alive() {
    let mut slow = manifest("slow", ui_caps(), vec![view_decl("prs")]);
    push_env(&mut slow, "MOCK_PLUGIN_HANG_METHOD=ui.get_view");
    let (_tmp, mut manager) = manager_with(&[slow], PluginTimeouts::default());
    manager.start("slow").await.unwrap();

    let err = manager
        .fetch_view("slow", "prs", json!({}), Some(Duration::from_millis(120)))
        .await
        .expect_err("hung view must time out");
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    assert_eq!(
        *manager.state("slow").unwrap(),
        PluginState::Active,
        "a slow view refresh must not fail the plugin"
    );
    manager.stop_all().await;
}

#[tokio::test]
async fn execute_view_action_sends_view_args_and_capability_checks() {
    let view = view_decl("prs");
    let ok = manifest("act", ui_caps(), vec![view.clone()]);
    let no_actions = manifest(
        "noact",
        Capabilities {
            ui_contributions: true,
            ..Default::default()
        },
        vec![view.clone()],
    );
    let (_tmp, mut manager) = manager_with(&[ok, no_actions], PluginTimeouts::default());
    manager.start("act").await.unwrap();
    manager.start("noact").await.unwrap();

    let args = ViewActionArgs {
        view_id: "prs".to_string(),
        row_id: Some("r1".to_string()),
        action_id: "merge".to_string(),
        input_value: Some("lgtm".to_string()),
        choice_id: Some("squash".to_string()),
        context: ViewContext {
            cwd: Some("/tmp/repo".to_string()),
            repo_root: Some("/tmp/repo".to_string()),
            common_git_dir: Some("/tmp/repo/.git".to_string()),
            branch: Some("main".to_string()),
            remotes: vec![],
        },
    };
    let result = manager
        .execute_view_action("act", &args, Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(result["result"]["echo"]["command_id"], "merge");
    let sent = &result["result"]["echo"]["args"];
    assert_eq!(sent["view_id"], "prs");
    assert_eq!(sent["row_id"], "r1");
    assert_eq!(sent["action_id"], "merge");
    assert_eq!(sent["input_value"], "lgtm");
    assert_eq!(sent["choice_id"], "squash");
    assert_eq!(sent["context"]["branch"], "main");

    let err = manager
        .execute_view_action("noact", &args, Some(Duration::from_secs(5)))
        .await
        .expect_err("project_actions capability is required");
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );
    manager.stop_all().await;
}

#[tokio::test]
async fn failed_action_timeout_recovers_after_restart() {
    let mut slow = manifest("recover", ui_caps(), vec![view_decl("prs")]);
    push_env(&mut slow, "MOCK_PLUGIN_HANG_METHOD=command.execute");
    let (_tmp, mut manager) = manager_with(&[slow], PluginTimeouts::default());
    manager.start("recover").await.unwrap();

    let args = ViewActionArgs {
        view_id: "prs".to_string(),
        row_id: None,
        action_id: "act".to_string(),
        input_value: None,
        choice_id: None,
        context: ViewContext::default(),
    };
    let err = manager
        .execute_view_action("recover", &args, Some(Duration::from_millis(120)))
        .await
        .expect_err("hung action must time out");
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    assert!(
        matches!(manager.state("recover"), Some(PluginState::Failed(_))),
        "a timed-out action fails the plugin for backoff recovery"
    );

    manager.restart("recover").await.unwrap();
    let view = manager
        .fetch_view("recover", "prs", json!({}), Some(Duration::from_secs(5)))
        .await
        .expect("restarted plugin serves views again");
    assert_eq!(view.id, "prs");
    manager.stop_all().await;
}

#[tokio::test]
async fn stop_all_shares_one_overall_deadline() {
    let mut plugins = Vec::new();
    for index in 0..4 {
        let mut plugin = manifest(&format!("hang{index}"), ui_caps(), vec![]);
        push_env(&mut plugin, "MOCK_PLUGIN_MODE=ignore-shutdown");
        plugins.push(plugin);
    }
    let (_tmp, mut manager) = manager_with(
        &plugins,
        PluginTimeouts {
            initialize: Duration::from_secs(2),
            shutdown: Duration::from_millis(150),
            default_request: Duration::from_secs(2),
            contribution: Duration::from_secs(2),
        },
    );
    for index in 0..4 {
        manager.start(&format!("hang{index}")).await.unwrap();
    }
    let started = Instant::now();
    manager.stop_all().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(450),
        "stop_all must share one overall deadline, took {elapsed:?}"
    );
    for index in 0..4 {
        assert_eq!(
            manager.state(&format!("hang{index}")),
            Some(&PluginState::Stopped)
        );
    }
}

#[tokio::test]
async fn plugin_data_dir_env_points_into_host_data_root() {
    let mut plugin = manifest("datadir", ui_caps(), vec![]);
    push_env(
        &mut plugin,
        "MOCK_PLUGIN_ECHO_ENV=REX_EXPLORER_PLUGIN_DATA_DIR",
    );
    let (tmp, mut manager) = manager_with(&[plugin], PluginTimeouts::default());
    manager = manager.with_plugin_data_root(tmp.path());
    manager.start("datadir").await.unwrap();
    let info = manager
        .call("datadir", "plugin.get_info", json!({}))
        .await
        .unwrap();
    let expected = tmp.path().join("plugin-data").join("datadir");
    assert_eq!(
        info["env"]["REX_EXPLORER_PLUGIN_DATA_DIR"],
        json!(expected.to_string_lossy())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&expected).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    manager.stop_all().await;
}

#[tokio::test]
async fn legacy_plugin_data_dir_is_migrated_once() {
    let mut plugin = manifest("datadir", ui_caps(), vec![]);
    push_env(
        &mut plugin,
        "MOCK_PLUGIN_ECHO_ENV=REX_EXPLORER_PLUGIN_DATA_DIR",
    );
    let (tmp, mut manager) = manager_with(&[plugin], PluginTimeouts::default());
    let legacy = tmp.path().join("plugins/datadir/data");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("settings.json"), "{\"kept\":true}").unwrap();
    manager = manager.with_plugin_data_root(tmp.path());
    manager.start("datadir").await.unwrap();
    let info = manager
        .call("datadir", "plugin.get_info", json!({}))
        .await
        .unwrap();
    let expected = tmp.path().join("plugin-data").join("datadir");
    assert_eq!(
        info["env"]["REX_EXPLORER_PLUGIN_DATA_DIR"],
        json!(expected.to_string_lossy())
    );
    assert_eq!(
        std::fs::read_to_string(expected.join("settings.json")).unwrap(),
        "{\"kept\":true}"
    );
    assert!(!legacy.exists(), "legacy data dir moved out of install dir");
    manager.stop_all().await;
}

#[test]
fn legacy_data_dir_migration_sets_private_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy = tmp.path().join("plugins/github/data");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("settings.json"), "{}").unwrap();
    rex_explorer_plugin_runtime::migrate_legacy_plugin_data(tmp.path(), "github").unwrap();
    let expected = tmp.path().join("plugin-data/github");
    assert_eq!(
        std::fs::read_to_string(expected.join("settings.json")).unwrap(),
        "{}"
    );
    assert!(!legacy.exists(), "legacy data dir moved out of install dir");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&expected).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn pane_launch_capability_is_reported_per_plugin() {
    let with = manifest(
        "pane",
        Capabilities {
            pane_launch: true,
            ..Default::default()
        },
        vec![],
    );
    let without = manifest("nopane", Capabilities::default(), vec![]);
    let (_tmp, manager) = manager_with(&[with, without], PluginTimeouts::default());
    assert!(manager.capability_granted("pane", Capability::PaneLaunch));
    assert!(!manager.capability_granted("nopane", Capability::PaneLaunch));
    assert!(!manager.capability_granted("missing", Capability::PaneLaunch));
    assert_eq!(
        manager.manifest("pane").map(|m| m.plugin.id.as_str()),
        Some("pane")
    );
    // Keep `ManagedPlugin` import used by the compile-time API surface check.
    let _: Option<&ManagedPlugin> = manager.get("pane");
}
