use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::capability::{Capability, methods};
use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_runtime::{
    CapabilityCheckError, ConfirmationHook, PermissionPolicy, PluginManager, PluginState,
    PluginTimeouts, PrivilegedOperation, RuntimeError,
};
use serde_json::json;

const MOCK: &str = env!("CARGO_BIN_EXE_mock-plugin");

fn short_timeouts() -> PluginTimeouts {
    PluginTimeouts {
        // 300ms is too tight for a cold process exec on slow/CI hosts; still short enough for hang tests.
        initialize: Duration::from_millis(1000),
        shutdown: Duration::from_millis(400),
        default_request: Duration::from_millis(1000),
        contribution: Duration::from_millis(1000),
    }
}

fn manifest(id: &str, mode: &str, capabilities: Capabilities) -> Manifest {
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
        // `env` has no path separators so the manifest passes validation; args escape the mock path
        // and inject MOCK_PLUGIN_MODE without modifying the host process environment.
        entrypoint: Entrypoint {
            command: "env".to_string(),
            args: vec![
                format!("MOCK_PLUGIN_MODE={mode}"),
                format!("MOCK_PLUGIN_ID={id}"),
                MOCK.to_string(),
            ],
        },
        capabilities,
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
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
            .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect::<Vec<_>>()
            .join(", "),
        caps.project_actions,
        caps.project_metadata,
        caps.ui_contributions,
        caps.lifecycle_hooks,
    );
    std::fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
}

fn all_caps() -> Capabilities {
    Capabilities {
        project_actions: true,
        project_metadata: true,
        ui_contributions: true,
        lifecycle_hooks: true,
        pane_launch: true,
    }
}

fn manager_with(plugins: &[Manifest]) -> (tempfile::TempDir, PluginManager) {
    let tmp = tempfile::tempdir().unwrap();
    for m in plugins {
        write_plugin(tmp.path(), m);
    }
    let mut manager = PluginManager::new().with_timeouts(short_timeouts());
    let count = manager.discover(tmp.path());
    assert_eq!(count, plugins.len());
    (tmp, manager)
}

#[test]
fn discover_registers_valid_and_records_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    let valid = manifest("good", "ok", Capabilities::default());
    write_plugin(tmp.path(), &valid);

    // invalid api_version
    let bad_dir = tmp.path().join("bad-api");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::write(
        bad_dir.join("plugin.toml"),
        r#"[plugin]
id = "bad-api"
name = "Bad"
version = "0.1.0"
api_version = "2"

[entrypoint]
command = "whatever"
"#,
    )
    .unwrap();

    // malformed TOML
    let broken_dir = tmp.path().join("broken");
    std::fs::create_dir_all(&broken_dir).unwrap();
    std::fs::write(broken_dir.join("plugin.toml"), "not = [valid").unwrap();

    // dir without plugin.toml is skipped entirely
    std::fs::create_dir_all(tmp.path().join("empty-dir")).unwrap();
    // stray file is skipped entirely
    std::fs::write(tmp.path().join("stray.txt"), "x").unwrap();

    let mut manager = PluginManager::new();
    assert_eq!(manager.discover(tmp.path()), 1);

    let plugins = manager.plugins();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].manifest.plugin.id, "good");
    assert_eq!(*manager.state("good").unwrap(), PluginState::Validated);
    assert!(manager.get("bad-api").is_none());
    assert!(manager.get("broken").is_none());

    let failures = manager.failures();
    assert_eq!(failures.len(), 2);
    assert!(
        failures
            .iter()
            .any(|f| f.plugin_dir.ends_with("bad-api")
                && f.error.contains("incompatible api_version"))
    );
    assert!(failures.iter().any(|f| f.plugin_dir.ends_with("broken")));
}

#[test]
fn discover_missing_dir_registers_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let mut manager = PluginManager::new();
    assert_eq!(manager.discover(&tmp.path().join("nope")), 0);
    assert!(manager.plugins().is_empty());
    assert!(manager.failures().is_empty());
}

#[tokio::test]
async fn start_call_subscribe_emit_stop_roundtrip() {
    let (_tmp, mut manager) = manager_with(&[manifest("demo", "ok", all_caps())]);
    manager.start("demo").await.unwrap();
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Active);
    let pid = manager.get("demo").unwrap().process.as_ref().unwrap().pid();
    assert!(pid.is_some());

    let info = manager
        .call("demo", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "demo");

    let project = manager
        .call("demo", methods::PROJECT_GET, json!({"project_id": "p-1"}))
        .await
        .unwrap();
    assert!(project.is_null());

    let list = manager
        .call("demo", methods::PROJECT_LIST, json!({}))
        .await
        .unwrap();
    assert_eq!(list, json!({"projects": []}));

    manager
        .subscribe("demo", &["project.opened".to_string()])
        .await
        .unwrap();
    assert!(
        manager
            .get("demo")
            .unwrap()
            .subscriptions
            .contains("project.opened")
    );

    manager
        .emit_event("project.opened", json!({"project_id": "p-1"}))
        .await;
    // event for an unsubscribed name is ignored too
    manager
        .emit_event("project.removed", json!({"project_id": "p-1"}))
        .await;

    // still healthy and responsive after notifications
    let info2 = manager
        .call("demo", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info2["id"], "demo");

    manager.stop("demo").await.unwrap();
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Stopped);
    assert!(manager.get("demo").unwrap().process.is_none());
}

#[tokio::test]
async fn missing_executable_marks_failed_without_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = manifest("ghost", "ok", Capabilities::default());
    m.entrypoint.command = "definitely-not-a-real-plugin-binary-xyz".to_string();
    m.entrypoint.args = vec![];
    write_plugin(tmp.path(), &m);

    let mut manager = PluginManager::new().with_timeouts(short_timeouts());
    assert_eq!(manager.discover(tmp.path()), 1);
    let err = manager.start("ghost").await.unwrap_err();
    assert!(matches!(err, RuntimeError::Spawn(_)), "got {err:?}");
    assert!(matches!(
        manager.state("ghost").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("ghost").unwrap().process.is_none());
}

#[tokio::test]
async fn crash_on_init_marks_failed() {
    let (_tmp, mut manager) = manager_with(&[manifest(
        "crasher",
        "crash-on-init",
        Capabilities::default(),
    )]);
    let err = manager.start("crasher").await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::Closed | RuntimeError::TooManyStrikes),
        "got {err:?}"
    );
    assert!(matches!(
        manager.state("crasher").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("crasher").unwrap().process.is_none());
}

#[tokio::test]
async fn hang_on_init_times_out_and_fails() {
    let (_tmp, mut manager) =
        manager_with(&[manifest("hanger", "hang-init", Capabilities::default())]);
    let started = Instant::now();
    let err = manager.start("hanger").await.unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    assert!(matches!(
        manager.state("hanger").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("hanger").unwrap().process.is_none());
    assert!(elapsed >= Duration::from_millis(900), "elapsed {elapsed:?}");
    assert!(elapsed < Duration::from_secs(4), "elapsed {elapsed:?}");
}

#[tokio::test]
async fn ignore_shutdown_still_stops_and_kills_process() {
    let (_tmp, mut manager) = manager_with(&[manifest(
        "stubborn",
        "ignore-shutdown",
        Capabilities::default(),
    )]);
    manager.start("stubborn").await.unwrap();
    assert_eq!(*manager.state("stubborn").unwrap(), PluginState::Active);
    let pid = manager
        .get("stubborn")
        .unwrap()
        .process
        .as_ref()
        .unwrap()
        .pid()
        .unwrap();

    let started = Instant::now();
    manager.stop("stubborn").await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(*manager.state("stubborn").unwrap(), PluginState::Stopped);
    assert!(manager.get("stubborn").unwrap().process.is_none());
    assert!(
        elapsed >= Duration::from_millis(300),
        "stop skipped the shutdown grace period: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(3), "elapsed {elapsed:?}");

    // process must be gone
    let mut gone = false;
    for _ in 0..50 {
        let status = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap();
        if !status.success() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "process {pid} still alive after stop");
}

#[tokio::test]
async fn capability_denied_and_unknown_method_before_dispatch() {
    let (_tmp, mut manager) = manager_with(&[manifest("nocaps", "ok", Capabilities::default())]);
    manager.start("nocaps").await.unwrap();

    // free methods work without capabilities
    let info = manager
        .call("nocaps", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "nocaps");
    let caps = manager
        .call("nocaps", methods::PLUGIN_GET_CAPABILITIES, json!({}))
        .await
        .unwrap();
    assert!(caps.get("capabilities").is_some());

    // capability denied
    let err = manager
        .call("nocaps", methods::PROJECT_GET, json!({"project_id": "p"}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );
    assert!(err.to_string().contains("project_metadata"));

    // unknown method rejected host-side
    let err = manager
        .call("nocaps", "no.such.method", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, RuntimeError::UnknownMethod(_)), "got {err:?}");

    // subscribe requires lifecycle_hooks
    let err = manager
        .subscribe("nocaps", &["project.opened".to_string()])
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );
}

#[test]
fn capability_check_error_rpc_code_is_32000() {
    let m = manifest("nocaps", "ok", Capabilities::default());
    let policy = PermissionPolicy::auto_approve();
    let err = policy.check_call(&m, methods::PROJECT_GET).unwrap_err();
    assert_eq!(
        err,
        CapabilityCheckError::CapabilityDenied {
            plugin_id: "nocaps".to_string(),
            method: "project.get".to_string(),
            required: Capability::ProjectMetadata,
        }
    );
    assert_eq!(err.rpc_error().code, -32000);
}

#[tokio::test]
async fn deny_all_policy_blocks_start() {
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(
        tmp.path(),
        &manifest("blocked", "ok", Capabilities::default()),
    );
    let mut manager =
        PluginManager::with_policy(PermissionPolicy::deny_all()).with_timeouts(short_timeouts());
    assert_eq!(manager.discover(tmp.path()), 1);

    let err = manager.start("blocked").await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );
    assert!(matches!(
        manager.state("blocked").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(
        manager
            .plugins()
            .iter()
            .all(|p| !p.lifecycle.state().is_active())
    );
}

#[tokio::test]
async fn start_all_continues_past_failures() {
    let (_tmp, mut manager) = manager_with(&[
        manifest("good", "ok", Capabilities::default()),
        manifest("crasher", "crash-on-init", Capabilities::default()),
    ]);

    let results = manager.start_all().await;
    assert_eq!(results.len(), 2);
    let map: std::collections::HashMap<String, bool> = results
        .into_iter()
        .map(|(id, res)| (id, res.is_ok()))
        .collect();
    assert_eq!(map.get("good"), Some(&true));
    assert_eq!(map.get("crasher"), Some(&false));

    assert_eq!(*manager.state("good").unwrap(), PluginState::Active);
    assert!(matches!(
        manager.state("crasher").unwrap(),
        PluginState::Failed(_)
    ));

    // the good plugin still serves calls
    let info = manager
        .call("good", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "good");
}

struct DenyExecute;

impl ConfirmationHook for DenyExecute {
    fn confirm(&self, _plugin_id: &str, op: &PrivilegedOperation) -> bool {
        matches!(op, PrivilegedOperation::StartPlugin)
    }
}

#[tokio::test]
async fn command_execute_requires_capability_and_confirmation() {
    // 1. manifest without project_actions: refused before plugin, even with AutoApprove
    let (_tmp, mut manager) = manager_with(&[manifest("noactions", "ok", Capabilities::default())]);
    manager.start("noactions").await.unwrap();
    let err = manager
        .call(
            "noactions",
            methods::COMMAND_EXECUTE,
            json!({"command_id": "c1"}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );

    // 2. AutoApprove allows when manifest declares project_actions (and hook receives command_id)
    let actions = Capabilities {
        project_actions: true,
        ..Default::default()
    };
    let (_tmp2, mut manager) = manager_with(&[manifest("actions", "ok", actions.clone())]);
    manager.start("actions").await.unwrap();
    let result = manager
        .call(
            "actions",
            methods::COMMAND_EXECUTE,
            json!({"command_id": "c1", "project_id": "p1", "args": {}}),
        )
        .await
        .unwrap();
    assert_eq!(result["result"]["echo"]["command_id"], "c1");

    // 3. hook denying execution: capability ok but confirmation refuses
    let tmp = tempfile::tempdir().unwrap();
    write_plugin(tmp.path(), &manifest("gated", "ok", actions));
    let mut manager =
        PluginManager::with_policy(PermissionPolicy::with_hook(Arc::new(DenyExecute)))
            .with_timeouts(short_timeouts());
    assert_eq!(manager.discover(tmp.path()), 1);
    manager.start("gated").await.unwrap();
    let err = manager
        .call(
            "gated",
            methods::COMMAND_EXECUTE,
            json!({"command_id": "c1"}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::CapabilityDenied(_)),
        "got {err:?}"
    );
    // other capabilities unaffected
    assert!(
        manager
            .call("gated", methods::PLUGIN_GET_INFO, json!({}))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn start_on_active_and_stop_on_stopped_are_handled() {
    let (_tmp, mut manager) = manager_with(&[manifest("demo", "ok", Capabilities::default())]);
    manager.start("demo").await.unwrap();
    let err = manager.start("demo").await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::PluginUnavailable(_)),
        "got {err:?}"
    );
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Active);

    manager.stop("demo").await.unwrap();
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Stopped);
    // second stop is a no-op
    manager.stop("demo").await.unwrap();
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Stopped);

    // starting a stopped plugin is rejected cleanly
    let err = manager.start("demo").await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::PluginUnavailable(_)),
        "got {err:?}"
    );
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Stopped);

    // unknown id
    assert!(matches!(
        manager.start("nope").await.unwrap_err(),
        RuntimeError::PluginUnavailable(_)
    ));
    assert!(matches!(
        manager.stop("nope").await.unwrap_err(),
        RuntimeError::PluginUnavailable(_)
    ));
    assert!(matches!(
        manager
            .call("nope", methods::PLUGIN_GET_INFO, json!({}))
            .await
            .unwrap_err(),
        RuntimeError::PluginUnavailable(_)
    ));
    assert!(matches!(
        manager
            .call("demo", methods::PLUGIN_GET_INFO, json!({}))
            .await
            .unwrap_err(),
        RuntimeError::PluginUnavailable(_)
    ));

    // stop on a Failed plugin keeps Failed and returns Ok
    let (_tmp2, mut failing) = manager_with(&[manifest(
        "crasher",
        "crash-on-init",
        Capabilities::default(),
    )]);
    let _ = failing.start("crasher").await;
    assert!(matches!(
        failing.state("crasher").unwrap(),
        PluginState::Failed(_)
    ));
    failing.stop("crasher").await.unwrap();
    assert!(matches!(
        failing.state("crasher").unwrap(),
        PluginState::Failed(_)
    ));
}

#[tokio::test]
async fn check_health_noop_when_healthy_and_reaps_killed_process() {
    let (_tmp, mut manager) = manager_with(&[manifest("demo", "ok", Capabilities::default())]);
    manager.start("demo").await.unwrap();
    manager.check_health().await;
    assert_eq!(*manager.state("demo").unwrap(), PluginState::Active);

    let pid = manager
        .get("demo")
        .unwrap()
        .process
        .as_ref()
        .unwrap()
        .pid()
        .unwrap();
    let status = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    let mut reaped = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        manager.check_health().await;
        if matches!(manager.state("demo").unwrap(), PluginState::Failed(_)) {
            reaped = true;
            break;
        }
    }
    assert!(
        reaped,
        "killed plugin was not marked Failed by check_health"
    );
    let err = manager
        .call("demo", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::PluginUnavailable(_)),
        "got {err:?}"
    );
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

fn metadata_caps() -> Capabilities {
    Capabilities {
        project_metadata: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn capability_denied_request_never_reaches_plugin() {
    // Review Focus #5: the mock plugin exits if it ever receives project.get.
    let (_tmp, mut manager) = manager_with(&[manifest_env(
        "guard",
        Capabilities::default(),
        &[
            ("MOCK_PLUGIN_MODE", "ok"),
            ("MOCK_PLUGIN_EXIT_ON_METHOD", "project.get"),
        ],
    )]);
    manager.start("guard").await.unwrap();

    let err = manager
        .call("guard", methods::PROJECT_GET, json!({"project_id": "p"}))
        .await
        .expect_err("capability must be denied");
    match err {
        RuntimeError::CapabilityDenied(message) => {
            assert!(message.contains("project_metadata"), "{message}");
        }
        other => panic!("expected CapabilityDenied, got {other:?}"),
    }
    assert_eq!(*manager.state("guard").unwrap(), PluginState::Active);
    // Plugin still alive and responsive proves the denied call was never forwarded.
    let info = manager
        .call("guard", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .expect("plugin must still be alive after denied call");
    assert_eq!(info["id"], "guard");
}

#[tokio::test]
async fn active_plugin_strikes_fail_call_mark_failed_and_kill_process() {
    let (_tmp, mut manager) = manager_with(&[manifest_env(
        "garbling",
        metadata_caps(),
        &[
            ("MOCK_PLUGIN_MODE", "ok"),
            ("MOCK_PLUGIN_GARBAGE_ON_METHOD", "project.list"),
        ],
    )]);
    manager.start("garbling").await.unwrap();
    assert_eq!(*manager.state("garbling").unwrap(), PluginState::Active);

    let err = manager
        .call("garbling", methods::PROJECT_LIST, json!({}))
        .await
        .expect_err("strike exhaustion must fail the request");
    assert!(
        matches!(err, RuntimeError::TooManyStrikes),
        "expected TooManyStrikes, got {err:?}"
    );
    assert!(
        matches!(manager.state("garbling").unwrap(), PluginState::Failed(_)),
        "state was {:?}",
        manager.state("garbling").unwrap()
    );
    assert!(
        manager.get("garbling").unwrap().process.is_none(),
        "process must be killed and released after strikes are exhausted"
    );
}

#[tokio::test]
async fn normal_call_timeout_fails_plugin_and_keeps_other_plugins_active() {
    let tmp = tempfile::tempdir().unwrap();
    let hanging = manifest_env(
        "hanging",
        metadata_caps(),
        &[
            ("MOCK_PLUGIN_MODE", "ok"),
            ("MOCK_PLUGIN_HANG_METHOD", "project.list"),
        ],
    );
    let good = manifest("good", "ok", Capabilities::default());
    write_plugin(tmp.path(), &hanging);
    write_plugin(tmp.path(), &good);

    let mut manager = PluginManager::new().with_timeouts(PluginTimeouts {
        initialize: Duration::from_millis(1000),
        shutdown: Duration::from_millis(400),
        default_request: Duration::from_millis(150),
        contribution: Duration::from_millis(1000),
    });
    assert_eq!(manager.discover(tmp.path()), 2);
    manager.start("hanging").await.unwrap();
    manager.start("good").await.unwrap();

    let started = Instant::now();
    let err = manager
        .call("hanging", methods::PROJECT_LIST, json!({}))
        .await
        .expect_err("hung call must time out");
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    assert!(started.elapsed() >= Duration::from_millis(100));

    assert!(matches!(
        manager.state("hanging").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("hanging").unwrap().process.is_none());
    assert_eq!(*manager.state("good").unwrap(), PluginState::Active);
    let info = manager
        .call("good", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "good");
}

#[tokio::test]
async fn mid_request_crash_fails_call_marks_failed_and_keeps_others_active() {
    let (_tmp, mut manager) = manager_with(&[
        manifest_env(
            "crasher",
            metadata_caps(),
            &[
                ("MOCK_PLUGIN_MODE", "ok"),
                ("MOCK_PLUGIN_EXIT_ON_METHOD", "project.list"),
            ],
        ),
        manifest("good", "ok", Capabilities::default()),
    ]);
    manager.start("crasher").await.unwrap();
    manager.start("good").await.unwrap();

    let err = manager
        .call("crasher", methods::PROJECT_LIST, json!({}))
        .await
        .expect_err("crash mid-request must fail the call");
    assert!(matches!(err, RuntimeError::Closed), "got {err:?}");
    assert!(matches!(
        manager.state("crasher").unwrap(),
        PluginState::Failed(_)
    ));
    assert!(manager.get("crasher").unwrap().process.is_none());

    assert_eq!(*manager.state("good").unwrap(), PluginState::Active);
    let info = manager
        .call("good", methods::PLUGIN_GET_INFO, json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "good");
}
