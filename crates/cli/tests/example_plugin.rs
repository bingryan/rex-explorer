use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::{
    Component, Contribution, ContributionType, RenderOutput, parse_manifest, validate_contributions,
};
use serde_json::{Value, json};

struct PluginProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl PluginProc {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rex-explorer-plugin-example"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn example plugin binary");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send_raw(&mut self, line: &str) {
        self.stdin.write_all(line.as_bytes()).expect("write line");
        self.stdin.write_all(b"\n").expect("write newline");
        self.stdin.flush().expect("flush stdin");
    }

    fn read_line(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).expect("read stdout");
        assert!(n > 0, "plugin closed stdout unexpectedly");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| {
            panic!("stdout line is not valid JSON: {e}: {line:?}");
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            })
            .to_string(),
        );
        let response = self.read_line();
        assert_eq!(response["jsonrpc"], "2.0", "response: {response}");
        assert_eq!(response["id"], json!(id), "response: {response}");
        response
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.request(method, params);
        assert!(
            response.get("error").is_none(),
            "{method} returned error: {response}"
        );
        response.get("result").cloned().unwrap_or(Value::Null)
    }

    fn shutdown(mut self) {
        let response = self.request("shutdown", json!({}));
        assert!(
            response.get("error").is_none(),
            "shutdown error: {response}"
        );
        assert!(response.get("result").is_some());
        assert_eq!(response["result"], Value::Null);

        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match self.child.try_wait().expect("try_wait") {
                Some(status) => {
                    assert!(status.success(), "plugin exited with {status}");
                    return;
                }
                None if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    panic!("plugin did not exit within timeout after shutdown");
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for PluginProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn manifest_file_parses_and_validates() {
    let manifest_path: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("examples/plugins/example/plugin.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", manifest_path.display()));
    let manifest = parse_manifest(&text).expect("manifest parses and validates");
    assert_eq!(manifest.plugin.id, "example");
    assert_eq!(manifest.plugin.api_version, "2");
    assert_eq!(manifest.entrypoint.command, "rex-explorer-plugin-example");
    assert!(manifest.capabilities.project_actions);
    assert!(manifest.capabilities.project_metadata);
    assert!(manifest.capabilities.ui_contributions);
    assert!(manifest.capabilities.lifecycle_hooks);
    assert_eq!(manifest.plugin.views.len(), 1);
    assert_eq!(manifest.plugin.views[0].id, "example.view");
    assert_eq!(manifest.plugin.views[0].title, "Example View");
    assert_eq!(manifest.plugin.views[0].refresh_secs, 60);
    assert!(manifest.permissions.process_execution);
    assert!(!manifest.permissions.network);
    assert_eq!(manifest.permissions.filesystem, vec!["project_root"]);
}

#[test]
fn v2_view_and_effects_round_trip_through_the_host_manager() {
    use rex_explorer_cli::panel::validate_action_result;
    use rex_explorer_plugin_api::{ViewActionArgs, ViewContext};
    use rex_explorer_plugin_runtime::PluginManager;

    static PATH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = PATH_LOCK.lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let example_bin = bin_dir.join("rex-explorer-plugin-example");
    std::fs::copy(
        env!("CARGO_BIN_EXE_rex-explorer-plugin-example"),
        &example_bin,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&example_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&example_bin, perms).unwrap();
    }
    let plugin_dir = tmp.path().join("plugins/example");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let manifest_text = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("examples/plugins/example/plugin.toml"),
    )
    .unwrap();
    std::fs::write(plugin_dir.join("plugin.toml"), manifest_text).unwrap();

    let previous_path = std::env::var_os("PATH");
    let mut path = std::ffi::OsString::from(bin_dir.clone());
    if let Some(previous) = &previous_path {
        path.push(":");
        path.push(previous);
    }
    // SAFETY: PATH_LOCK held for the whole test.
    unsafe { std::env::set_var("PATH", &path) };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut manager = PluginManager::new();
            assert_eq!(manager.discover(&tmp.path().join("plugins")), 1);
            manager.start("example").await.unwrap();

            let context = ViewContext {
                cwd: Some("/tmp/demo".to_string()),
                repo_root: Some("/tmp/demo".to_string()),
                common_git_dir: Some("/tmp/demo/.git".to_string()),
                branch: Some("main".to_string()),
                remotes: Vec::new(),
            };
            let context_json = serde_json::to_value(&context).unwrap();
            let view = manager
                .fetch_view(
                    "example",
                    "example.view",
                    context_json,
                    Some(Duration::from_secs(10)),
                )
                .await
                .expect("example.view loads");
            assert_eq!(view.id, "example.view");
            assert_eq!(view.groups.len(), 1);
            assert_eq!(view.groups[0].rows.len(), 3);
            let hello = &view.groups[0].rows[0];
            assert_eq!(hello.id, "hello");
            assert_eq!(hello.actions.len(), 2);
            assert!(hello.actions[0].confirm.is_some());

            // Confirm action: host receives message + notice + refresh effects.
            let confirm_args = ViewActionArgs {
                view_id: "example.view".to_string(),
                row_id: Some("hello".to_string()),
                action_id: "confirm".to_string(),
                input_value: Some("typed message".to_string()),
                choice_id: None,
                context: context.clone(),
            };
            let result = manager
                .execute_view_action("example", &confirm_args, Some(Duration::from_secs(10)))
                .await
                .expect("confirm action executes");
            assert_eq!(
                result["message"],
                "confirmed: input=typed message, choice=(none)"
            );
            let effects = validate_action_result(&result, false, &context);
            assert!(effects.warnings.is_empty(), "{:?}", effects.warnings);
            assert!(effects.refresh);
            // The top-level message becomes a notice before explicit effects.
            assert_eq!(effects.notices.len(), 2);
            assert_eq!(
                effects.notices[0].text,
                "confirmed: input=typed message, choice=(none)"
            );
            assert_eq!(
                effects.notices[1].text,
                "Example action confirmed: typed message"
            );

            // open_url effect is https-only; refresh rows return refresh.
            let open_args = ViewActionArgs {
                view_id: "example.view".to_string(),
                row_id: Some("links".to_string()),
                action_id: "open_url".to_string(),
                input_value: None,
                choice_id: None,
                context: context.clone(),
            };
            let opened = manager
                .execute_view_action("example", &open_args, Some(Duration::from_secs(10)))
                .await
                .unwrap();
            let effects = validate_action_result(&opened, false, &context);
            assert_eq!(effects.open_urls, vec!["https://example.com"]);
            assert_eq!(effects.warnings.len(), 0);

            // Input action passes the typed value through.
            let input_args = ViewActionArgs {
                view_id: "example.view".to_string(),
                row_id: Some("hello".to_string()),
                action_id: "input".to_string(),
                input_value: Some("hello from the input dialog".to_string()),
                choice_id: None,
                context,
            };
            let typed = manager
                .execute_view_action("example", &input_args, Some(Duration::from_secs(10)))
                .await
                .unwrap();
            let effects = validate_action_result(&typed, false, &ViewContext::default());
            assert!(
                effects
                    .notices
                    .iter()
                    .any(|notice| notice.text == "Input: hello from the input dialog"),
                "{:?}",
                effects.notices
            );

            // Unknown view is refused by the host before dispatch.
            let err = manager
                .fetch_view(
                    "example",
                    "example.missing",
                    json!({}),
                    Some(Duration::from_secs(5)),
                )
                .await
                .expect_err("unknown view must fail");
            assert!(err.to_string().contains("does not declare view"), "{err}");
            manager.stop_all().await;
        });
    }));

    // SAFETY: PATH_LOCK still held.
    match previous_path {
        Some(previous) => unsafe { std::env::set_var("PATH", previous) },
        None => unsafe { std::env::remove_var("PATH") },
    }
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn collect_variants(components: &[Component], seen: &mut HashSet<&'static str>) {
    for component in components {
        let name = match component {
            Component::Text { .. } => "text",
            Component::Label { .. } => "label",
            Component::Badge { .. } => "badge",
            Component::Divider => "divider",
            Component::List { .. } => "list",
            Component::Table { .. } => "table",
            Component::KeyValue { .. } => "key_value",
            Component::Progress { .. } => "progress",
            Component::Status { .. } => "status",
            Component::Button { .. } => "button",
            Component::Group { children, .. } => {
                seen.insert("group");
                collect_variants(children, seen);
                continue;
            }
        };
        seen.insert(name);
    }
}

#[test]
fn handshake_contributions_render_and_shutdown() {
    let mut proc = PluginProc::spawn();

    // initialize: exact contract shape, no nested plugin.api_version
    let init = proc.result(
        "initialize",
        json!({
            "api_version": "1",
            "host": { "name": "rex-explorer", "version": "0.1.0" }
        }),
    );
    assert_eq!(init["api_version"], "1");
    assert_eq!(init["plugin"]["id"], "example");
    assert_eq!(init["plugin"]["name"], "Example Plugin");
    assert_eq!(init["plugin"]["version"], "0.1.0");
    assert!(init["plugin"].get("api_version").is_none());

    // plugin info
    let info = proc.result("plugin.get_info", json!({}));
    assert_eq!(info["id"], "example");
    assert_eq!(info["name"], "Example Plugin");
    assert_eq!(info["version"], "0.1.0");
    assert_eq!(
        info["description"],
        "Reference external plugin demonstrating the UI Contribution API"
    );
    assert_eq!(info["author"], "rex-explorer");

    // capabilities
    let caps = proc.result("plugin.get_capabilities", json!({}));
    assert_eq!(caps["capabilities"]["project_actions"], true);
    assert_eq!(caps["capabilities"]["project_metadata"], true);
    assert_eq!(caps["capabilities"]["ui_contributions"], true);
    assert_eq!(caps["capabilities"]["lifecycle_hooks"], true);
    assert_eq!(caps["permissions"]["filesystem"], json!(["project_root"]));
    assert_eq!(caps["permissions"]["process_execution"], true);
    assert_eq!(caps["permissions"]["network"], false);

    // contributions: 9 covering all 8 types, all valid
    let contrib_result = proc.result("ui.get_contributions", json!({}));
    let raw_contributions = contrib_result["contributions"]
        .as_array()
        .expect("contributions array");
    assert_eq!(raw_contributions.len(), 9);
    let contributions: Vec<Contribution> = raw_contributions
        .iter()
        .cloned()
        .map(|v| serde_json::from_value(v).expect("contribution deserializes"))
        .collect();
    validate_contributions(&contributions).expect("contributions validate");
    let types: Vec<ContributionType> = contributions.iter().map(|c| c.kind).collect();
    for expected in [
        ContributionType::Page,
        ContributionType::Widget,
        ContributionType::Panel,
        ContributionType::SidebarEntry,
        ContributionType::ProjectCard,
        ContributionType::StatusIndicator,
        ContributionType::Action,
        ContributionType::SettingsPanel,
    ] {
        assert!(
            types.contains(&expected),
            "missing contribution type {expected:?}"
        );
    }
    let ids: HashSet<&str> = contributions.iter().map(|c| c.id.as_str()).collect();
    for expected_id in [
        "example.page",
        "example.sidebar",
        "example.status",
        "example.card",
        "example.heartbeat",
        "example.panel",
        "example.action",
        "example.action.dashboard",
        "example.settings",
    ] {
        assert!(
            ids.contains(expected_id),
            "missing contribution id {expected_id}"
        );
    }

    // render every contribution id: parseable RenderOutput passing validate()
    let mut page_output: Option<RenderOutput> = None;
    for id in &ids {
        let rendered = proc.result(
            "ui.render",
            json!({
                "contribution_id": id,
                "project_id": "proj-1",
                "context": { "name": "Demo", "root_path": "/tmp/demo" }
            }),
        );
        let output = RenderOutput::from_json(rendered).expect("render output validates");
        if *id == "example.page" {
            page_output = Some(output);
        }
    }

    // example.page includes all 11 primitive types
    let page = page_output.expect("rendered example.page");
    let mut seen = HashSet::new();
    collect_variants(&page.components, &mut seen);
    let all = [
        "text",
        "label",
        "badge",
        "divider",
        "list",
        "table",
        "key_value",
        "progress",
        "status",
        "button",
        "group",
    ];
    for variant in all {
        assert!(
            seen.contains(variant),
            "example.page missing component type {variant}"
        );
    }
    let has_hello_button = page
        .components
        .iter()
        .any(|c| matches!(c, Component::Button { id, action, .. } if id == "btn-hello" && action.as_deref() == Some("example.action")));
    assert!(
        has_hello_button,
        "example.page should have Say Hello button"
    );

    // specific renders
    let status = RenderOutput::from_json(
        proc.result("ui.render", json!({ "contribution_id": "example.status" })),
    )
    .expect("status render valid");
    assert!(
        status
            .components
            .iter()
            .any(|c| matches!(c, Component::KeyValue { .. }))
    );
    assert!(
        status
            .components
            .iter()
            .any(|c| matches!(c, Component::Badge { .. }))
    );

    let panel = RenderOutput::from_json(proc.result(
        "ui.render",
        json!({
            "contribution_id": "example.panel",
            "context": { "name": "Demo", "root_path": "/tmp/demo" }
        }),
    ))
    .expect("panel render valid");
    assert!(
        panel
            .components
            .iter()
            .any(|c| matches!(c, Component::Group { .. }))
    );

    // unknown contribution -> RenderOutput error state, successful RPC result
    let unknown = RenderOutput::from_json(proc.result(
        "ui.render",
        json!({ "contribution_id": "example.does.not.exist" }),
    ))
    .expect("unknown render still RenderOutput");
    assert_eq!(unknown.state, rex_explorer_plugin_api::RenderState::Error);
    assert_eq!(
        unknown.message.as_deref(),
        Some("unknown contribution: example.does.not.exist")
    );
    assert!(unknown.components.is_empty());

    // registration echo
    let registered = proc.result(
        "ui.register_contributions",
        json!({ "contributions": [ { "id": "a.one" }, { "id": "a.two" } ] }),
    );
    assert_eq!(registered["registered"], json!(["a.one", "a.two"]));
    let registered = proc.result(
        "command.register",
        json!({ "commands": [ { "id": "cmd.one" } ] }),
    );
    assert_eq!(registered["registered"], json!(["cmd.one"]));
    assert_eq!(
        proc.result("ui.unregister_contributions", json!({ "ids": ["a.one"] })),
        Value::Null
    );
    assert_eq!(
        proc.result("event.subscribe", json!({ "events": ["project.opened"] })),
        Value::Null
    );
    assert_eq!(
        proc.result("event.unsubscribe", json!({ "events": ["project.opened"] })),
        Value::Null
    );

    // project.get returns metadata
    let project = proc.result("project.get", json!({ "project_id": "proj-42" }));
    assert_eq!(project["id"], "proj-42");
    assert_eq!(project["name"], "Example Project");

    // project.list empty
    let list = proc.result("project.list", json!({}));
    assert_eq!(list["projects"], json!([]));

    // command.execute action
    let executed = proc.result(
        "command.execute",
        json!({ "command_id": "example.action", "project_id": "proj-42" }),
    );
    assert_eq!(executed["result"]["message"], "Hello from example plugin");
    assert_eq!(executed["result"]["project_id"], "proj-42");
    let executed_dash = proc.result(
        "command.execute",
        json!({ "command_id": "example.action.dashboard" }),
    );
    assert_eq!(
        executed_dash["result"]["message"],
        "Hello from example plugin"
    );

    // unknown command -> -32602
    let bad_cmd = proc.request("command.execute", json!({ "command_id": "nope" }));
    assert_eq!(bad_cmd["error"]["code"], -32602);

    // unknown method -> -32601
    let unknown_method = proc.request("does.not.exist", json!({}));
    assert_eq!(unknown_method["error"]["code"], -32601);
    assert_eq!(unknown_method["error"]["message"], "method not found");

    // shutdown -> null result, process exits success
    proc.shutdown();
}

#[test]
fn events_do_not_pollute_stdout() {
    let mut proc = PluginProc::spawn();
    proc.send_raw(
        &json!({
            "jsonrpc": "2.0",
            "method": "event",
            "params": { "event": "project.opened", "data": { "project_id": "p1" } }
        })
        .to_string(),
    );
    let response = proc.request("plugin.get_info", json!({}));
    assert_eq!(response["result"]["id"], "example");
    proc.shutdown();
}
