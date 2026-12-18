use rex_explorer_plugin_runtime::rpc::{CloseReason, RpcOptions};
use rex_explorer_plugin_runtime::{ProcessHost, RuntimeError, SpawnConfig};
use serde_json::{Value, json};
use std::time::Duration;

const MOCK_PLUGIN: &str = env!("CARGO_BIN_EXE_mock-plugin");

fn config(mode: &str) -> SpawnConfig {
    SpawnConfig {
        program: MOCK_PLUGIN.to_string(),
        args: Vec::new(),
        env: vec![("MOCK_PLUGIN_MODE".to_string(), mode.to_string())],
        cwd: None,
        plugin_id: None,
    }
}

fn init_params() -> Value {
    json!({
        "api_version": "1",
        "host": {"name": "rex-explorer", "version": "0.1.0"}
    })
}

#[tokio::test]
async fn initialize_request_works_with_mock_plugin() {
    let mut cfg = config("ok");
    cfg.env.push(("MOCK_PLUGIN_ID".into(), "custom-id".into()));
    cfg.env.push(("MOCK_PLUGIN_API_VERSION".into(), "1".into()));
    cfg.env.push((
        "MOCK_PLUGIN_CAPABILITIES_JSON".into(),
        r#"{"project_metadata":true}"#.into(),
    ));

    let mut host = ProcessHost::spawn(&cfg, RpcOptions::default())
        .await
        .unwrap();
    assert!(host.pid().is_some());

    let initialized = host
        .rpc()
        .request("initialize", init_params())
        .await
        .unwrap();
    assert_eq!(initialized["api_version"], "1");
    assert_eq!(initialized["plugin"]["id"], "custom-id");
    assert_eq!(initialized["plugin"]["name"], "Mock Plugin");

    let info = host
        .rpc()
        .request("plugin.get_info", json!({}))
        .await
        .unwrap();
    assert_eq!(info["id"], "custom-id");

    let caps = host
        .rpc()
        .request("plugin.get_capabilities", json!({}))
        .await
        .unwrap();
    assert_eq!(caps["capabilities"]["project_metadata"], true);
    assert_eq!(caps["permissions"]["network"], false);

    let list = host.rpc().request("project.list", json!({})).await.unwrap();
    assert_eq!(list, json!({"projects": []}));

    let executed = host
        .rpc()
        .request("command.execute", json!({"command_id": "echo"}))
        .await
        .unwrap();
    assert_eq!(
        executed,
        json!({"result": {"echo": {"command_id": "echo"}}})
    );

    let unknown = host
        .rpc()
        .request("does.not.exist", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(unknown, RuntimeError::Rpc(_)), "got {unknown:?}");

    let shutdown = host.rpc().request("shutdown", json!({})).await.unwrap();
    assert_eq!(shutdown, Value::Null);

    let status = tokio::time::timeout(Duration::from_secs(5), host.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    // kill is idempotent after exit
    host.kill().await.unwrap();
}

#[tokio::test]
async fn garbage_mode_recovers_and_serves() {
    let mut host = ProcessHost::spawn(&config("garbage"), RpcOptions::default())
        .await
        .unwrap();
    let initialized = host
        .rpc()
        .request("initialize", init_params())
        .await
        .unwrap();
    assert_eq!(initialized["api_version"], "1");
    assert_eq!(host.rpc().strikes(), 1);
    host.kill().await.unwrap();
}

#[tokio::test]
async fn noisy_stderr_forwarded_and_process_runs() {
    let mut host = ProcessHost::spawn(&config("noisy-stderr"), RpcOptions::default())
        .await
        .unwrap();
    let initialized = host
        .rpc()
        .request("initialize", init_params())
        .await
        .unwrap();
    assert_eq!(initialized["api_version"], "1");
    host.kill().await.unwrap();
}

#[tokio::test]
async fn kill_terminates_process_idempotently() {
    let mut host = ProcessHost::spawn(&config("ok"), RpcOptions::default())
        .await
        .unwrap();
    assert!(host.try_wait().unwrap().is_none());
    host.kill().await.unwrap();
    let status = host.try_wait().unwrap();
    assert!(status.is_some_and(|status| !status.success()));
    host.kill().await.unwrap();
}

#[tokio::test]
async fn missing_binary_returns_spawn_error() {
    let cfg = SpawnConfig {
        program: "/nonexistent/rex-explorer-plugin-binary".to_string(),
        args: Vec::new(),
        env: Vec::new(),
        cwd: None,
        plugin_id: None,
    };
    let err = ProcessHost::spawn(&cfg, RpcOptions::default())
        .await
        .err()
        .expect("spawn should fail");
    match err {
        RuntimeError::Spawn(message) => {
            assert!(
                message.contains("/nonexistent/rex-explorer-plugin-binary"),
                "message: {message}"
            );
        }
        other => panic!("expected Spawn error, got {other:?}"),
    }
}

#[tokio::test]
async fn crash_on_init_exits_nonzero_and_fails_request() {
    let mut host = ProcessHost::spawn(&config("crash-on-init"), RpcOptions::default())
        .await
        .unwrap();
    let err = host
        .rpc()
        .request_with_timeout("initialize", init_params(), Duration::from_secs(2))
        .await
        .expect_err("initialize should fail when plugin crashes");
    assert!(
        matches!(err, RuntimeError::Closed | RuntimeError::Rpc(_)),
        "got {err:?}"
    );
    let status = tokio::time::timeout(Duration::from_secs(5), host.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn exit_immediately_exits_nonzero() {
    let mut host = ProcessHost::spawn(&config("exit-immediately"), RpcOptions::default())
        .await
        .unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), host.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn always_garbage_reaches_three_strikes_and_closes() {
    let mut host = ProcessHost::spawn(&config("always-garbage"), RpcOptions::default())
        .await
        .unwrap();
    let mut closed = host.rpc().subscribe_closed();
    for _ in 0..3 {
        let _ = host.rpc().notify("ping", json!({}));
    }
    let reason = tokio::time::timeout(
        Duration::from_secs(5),
        closed.wait_for(|reason| reason.is_some()),
    )
    .await
    .expect("connection did not close")
    .unwrap()
    .clone();
    assert_eq!(reason, Some(CloseReason::TooManyStrikes));
    assert_eq!(host.rpc().strikes(), 3);
    host.kill().await.unwrap();
}

#[tokio::test]
async fn hang_init_then_kill_terminates_process() {
    let mut host = ProcessHost::spawn(&config("hang-init"), RpcOptions::default())
        .await
        .unwrap();
    let err = host
        .rpc()
        .request_with_timeout("initialize", init_params(), Duration::from_millis(150))
        .await
        .expect_err("initialize should time out");
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");
    host.kill().await.unwrap();
    assert!(host.try_wait().unwrap().is_some());
}

#[tokio::test]
async fn env_is_cleared_except_allowlist_and_explicit_env() {
    // Test-only env mutation for the child-process env filtering assertion.
    unsafe { std::env::set_var("REX_PLUGIN_TEST_SECRET", "topsecret") };
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("env.txt");
    let cfg = SpawnConfig {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!(
                "printf 'secret=%s custom=%s path=%s' \"$REX_PLUGIN_TEST_SECRET\" \"$REX_PLUGIN_TEST_CUSTOM\" \"${{PATH:+set}}\" > {}",
                out.display()
            ),
        ],
        env: vec![("REX_PLUGIN_TEST_CUSTOM".to_string(), "yes".to_string())],
        cwd: None,
        plugin_id: None,
    };
    let mut host = ProcessHost::spawn(&cfg, RpcOptions::default())
        .await
        .unwrap();
    let _ = host.wait().await;
    let text = std::fs::read_to_string(&out).unwrap();
    unsafe { std::env::remove_var("REX_PLUGIN_TEST_SECRET") };
    assert_eq!(text, "secret= custom=yes path=set");
}

#[tokio::test]
async fn huge_stderr_line_is_bounded_and_kill_works() {
    let cfg = SpawnConfig {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf '%300000s' '' | tr ' ' a; sleep 30".to_string(),
        ],
        env: Vec::new(),
        cwd: None,
        plugin_id: Some("noisy".to_string()),
    };
    let mut host = ProcessHost::spawn(&cfg, RpcOptions::default())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let killed = tokio::time::timeout(Duration::from_secs(2), host.kill()).await;
    assert!(
        killed.is_ok(),
        "kill must not hang after huge stderr output"
    );
}
