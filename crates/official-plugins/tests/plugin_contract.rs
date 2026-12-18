use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::contribution::{Contribution, validate_contributions};
use rex_explorer_plugin_api::manifest::parse_manifest;
use rex_explorer_plugin_api::ui::{RenderOutput, RenderState};
use serde_json::{Value, json};

struct PluginProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl PluginProc {
    fn spawn(path: &str) -> Self {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {path}: {e}"));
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
        serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("stdout line is not valid JSON: {e}: {line:?}"))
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
        assert_eq!(response["result"], Value::Null);
        let deadline = Instant::now() + Duration::from_secs(5);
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

fn manifest_path(id: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("plugins")
        .join(id)
        .join("plugin.toml")
}

#[test]
fn manifests_parse_validate_and_match_contract() {
    let cases = [
        ("git", "rex-explorer-plugin-git", "Git", true),
        ("tasks", "rex-explorer-plugin-tasks", "Tasks", true),
    ];
    for (id, command, name, network) in cases {
        let path = manifest_path(id);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let manifest = parse_manifest(&text).unwrap_or_else(|e| panic!("{id} manifest: {e}"));
        assert_eq!(manifest.plugin.id, id);
        assert_eq!(manifest.plugin.name, name);
        assert_eq!(manifest.plugin.version, "0.1.0");
        assert_eq!(manifest.plugin.api_version, "1");
        assert_eq!(manifest.entrypoint.command, command);
        assert!(manifest.capabilities.project_actions);
        assert!(!manifest.capabilities.project_metadata);
        assert!(manifest.capabilities.ui_contributions);
        assert!(!manifest.capabilities.lifecycle_hooks);
        assert!(manifest.permissions.process_execution);
        assert_eq!(
            manifest.permissions.network, network,
            "{id} network permission"
        );
        assert_eq!(manifest.permissions.filesystem, vec!["project_root"]);
        // V3 manifests declare facts/sections; no V2 widget keys remain.
        let declared = manifest.contributions();
        assert!(
            declared.widgets.is_empty(),
            "{id} must not declare widgets: {declared:?}"
        );
        assert!(
            !declared.actions.is_empty(),
            "{id} must declare its actions"
        );
    }
}

#[test]
fn manifests_declare_the_migrated_fact_and_section_ids() {
    let cases = [
        (
            "git",
            vec!["git.status_line", "git.repo_status"],
            vec!["git.repositories"],
        ),
        ("tasks", vec![], vec!["tasks.list"]),
    ];
    for (id, facts, sections) in cases {
        let path = manifest_path(id);
        let text = std::fs::read_to_string(&path).unwrap();
        let manifest = parse_manifest(&text).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(manifest.contributions().facts, facts, "{id} facts");
        assert_eq!(manifest.contributions().sections, sections, "{id} sections");
    }
}

fn validate_contribution_json(value: Value) -> Vec<Contribution> {
    let contributions: Vec<Contribution> =
        serde_json::from_value(value).expect("contributions deserialize");
    validate_contributions(&contributions).expect("contributions validate");
    contributions
}

#[test]
fn plugin_behaviors_handlers_emit_only_action_contributions() {
    let cases: [(&str, Value, usize); 2] = [
        (
            "git",
            rex_explorer_official_plugins::git::contributions(),
            2,
        ),
        (
            "tasks",
            rex_explorer_official_plugins::tasks::contributions(),
            1,
        ),
    ];
    for (id, value, count) in cases {
        let contributions = validate_contribution_json(value);
        assert_eq!(contributions.len(), count, "{id} contribution count");
        // V2 widget/panel/page contributions are replaced by facts/sections.
        assert!(
            contributions
                .iter()
                .all(|c| c.kind == rex_explorer_plugin_api::ContributionType::Action),
            "{id} must only declare actions: {contributions:?}"
        );
    }
}

#[test]
fn all_plugin_binaries_satisfy_stdio_contract() {
    let cases: [(&str, &str, &str, &str, usize, bool); 2] = [
        (
            "git",
            env!("CARGO_BIN_EXE_rex-explorer-plugin-git"),
            "Git",
            "git.action.status",
            2,
            true,
        ),
        (
            "tasks",
            env!("CARGO_BIN_EXE_rex-explorer-plugin-tasks"),
            "Tasks",
            "tasks.action.run",
            1,
            true,
        ),
    ];
    for (id, bin, name, action_id, count, network) in cases {
        let mut proc = PluginProc::spawn(bin);

        let init = proc.result(
            "initialize",
            json!({
                "api_version": "1",
                "host": { "name": "rex-explorer", "version": "0.1.0" }
            }),
        );
        assert_eq!(
            init,
            json!({
                "api_version": "1",
                "plugin": { "id": id, "name": name, "version": "0.1.0" }
            }),
            "{id} initialize shape"
        );

        let info = proc.result("plugin.get_info", json!({}));
        assert_eq!(info["id"], json!(id), "{id} get_info");
        assert_eq!(info["name"], json!(name));
        assert_eq!(info["version"], json!("0.1.0"));

        let caps = proc.result("plugin.get_capabilities", json!({}));
        assert_eq!(caps["capabilities"]["project_actions"], json!(true));
        assert_eq!(caps["capabilities"]["project_metadata"], json!(false));
        assert_eq!(caps["capabilities"]["ui_contributions"], json!(true));
        assert_eq!(caps["capabilities"]["lifecycle_hooks"], json!(false));
        assert_eq!(caps["permissions"]["filesystem"], json!(["project_root"]));
        assert_eq!(caps["permissions"]["process_execution"], json!(true));
        assert_eq!(caps["permissions"]["network"], json!(network));

        let contributions = proc.result("ui.get_contributions", json!({}));
        let list: Vec<Contribution> =
            serde_json::from_value(contributions["contributions"].clone())
                .expect("contributions deserialize");
        assert_eq!(list.len(), count, "{id} contribution count");
        validate_contributions(&list).expect("contributions validate");
        let ids: HashSet<String> = list.iter().map(|c| c.id.clone()).collect();
        assert!(ids.contains(action_id), "{id} missing {action_id}");

        // V3: no renderable contributions remain; a stale render call gets an
        // empty placeholder instead of an error.
        let rendered = proc.result("ui.render", json!({ "contribution_id": action_id }));
        let output = RenderOutput::from_json(rendered)
            .unwrap_or_else(|e| panic!("{id} render payload invalid: {e}"));
        assert_eq!(output.state, RenderState::Empty, "{id} render state");

        // `get_facts` / `get_sections` answer with the documented envelopes
        // even without a project context (empty lists).
        let facts = proc.result("get_facts", json!({}));
        assert!(facts["facts"].is_array(), "{id}: {facts}");
        let sections = proc.result("get_sections", json!({}));
        assert!(sections["sections"].is_array(), "{id}: {sections}");

        let registered = proc.result(
            "ui.register_contributions",
            json!({ "contributions": [{ "id": "a" }, { "id": "b" }] }),
        );
        assert_eq!(
            registered["registered"],
            json!(["a", "b"]),
            "{id}: {registered}"
        );
        let registered = proc.result("command.register", json!({ "commands": [{ "id": "c1" }] }));
        assert_eq!(
            registered["registered"],
            json!(["c1"]),
            "{id}: {registered}"
        );
        assert_eq!(
            proc.result("ui.unregister_contributions", json!({ "ids": ["a"] })),
            Value::Null
        );
        assert_eq!(
            proc.result("event.subscribe", json!({ "events": [] })),
            Value::Null
        );
        assert_eq!(
            proc.result("event.unsubscribe", json!({ "events": [] })),
            Value::Null
        );
        assert_eq!(
            proc.result("project.list", json!({})),
            json!({ "projects": [] })
        );

        // Unknown method -> -32601.
        let unknown = proc.request("plugin.does_not_exist", json!({}));
        assert_eq!(unknown["error"]["code"], json!(-32601), "{id}: {unknown}");

        // Bad command.execute params -> -32602.
        let bad = proc.request("command.execute", json!({}));
        assert_eq!(bad["error"]["code"], json!(-32602), "{id}: {bad}");
        let bad_command =
            proc.request("command.execute", json!({ "command_id": "does.not.exist" }));
        assert_eq!(
            bad_command["error"]["code"],
            json!(-32602),
            "{id}: {bad_command}"
        );

        // Malformed line is ignored; notifications produce no response.
        proc.send_raw("not json at all");
        let id_num = proc.next_id;
        proc.next_id += 1;
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "plugin.get_info",
            "params": {}
        });
        proc.send_raw(&notification.to_string());
        proc.send_raw(
            &json!({
                "jsonrpc": "2.0",
                "id": id_num,
                "method": "plugin.get_info",
                "params": {}
            })
            .to_string(),
        );
        let response = proc.read_line();
        assert_eq!(response["id"], json!(id_num), "{id}: {response}");
        assert_eq!(response["result"]["id"], json!(id));

        proc.shutdown();
    }
}
