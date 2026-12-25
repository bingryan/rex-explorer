use std::io::{self, BufRead, Write};
use std::process;
use std::time::Duration;

use serde_json::{Value, json};

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn write_line(out: &mut impl Write, line: &str) -> io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

fn collect_ids(params: &Value, field: &str) -> Vec<String> {
    params
        .get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let mode = env_or("MOCK_PLUGIN_MODE", "ok");
    let plugin_id = env_or("MOCK_PLUGIN_ID", "mock");
    let api_version = env_or("MOCK_PLUGIN_API_VERSION", "1");
    let exit_on_method = std::env::var("MOCK_PLUGIN_EXIT_ON_METHOD").ok();
    let hang_on_method = std::env::var("MOCK_PLUGIN_HANG_METHOD").ok();
    let garbage_on_method = std::env::var("MOCK_PLUGIN_GARBAGE_ON_METHOD").ok();
    let capabilities: Value = std::env::var("MOCK_PLUGIN_CAPABILITIES_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({}));
    let contributions: Vec<Value> = std::env::var("MOCK_PLUGIN_CONTRIBUTIONS_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let facts: Value = std::env::var("MOCK_PLUGIN_FACTS_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!([]));
    let sections: Value = std::env::var("MOCK_PLUGIN_SECTIONS_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!([]));
    let render_raw: Option<Value> = std::env::var("MOCK_PLUGIN_RENDER_RAW_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let view_json: Option<Value> = std::env::var("MOCK_PLUGIN_VIEW_JSON")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    if mode == "exit-immediately" {
        process::exit(1);
    }

    if mode == "noisy-stderr" {
        for index in 1..=3 {
            let _ = writeln!(io::stderr(), "mock-plugin diagnostic line {index}");
        }
        let _ = io::stderr().flush();
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut out = stdout.lock();

    if mode == "garbage" && write_line(&mut out, "not json").is_err() {
        process::exit(1);
    }

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }

        if mode == "always-garbage" {
            if write_line(&mut out, "not json").is_err() {
                break;
            }
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => continue,
        };

        let method = match message.get("method").and_then(Value::as_str) {
            Some(method) => method.to_string(),
            None => continue,
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        if garbage_on_method.as_deref() == Some(method.as_str()) {
            for _ in 0..3 {
                let _ = write_line(&mut out, "garbage protocol line");
            }
            continue;
        }

        let id = match message.get("id") {
            Some(value) if !value.is_null() => Some(value.clone()),
            _ => None,
        };
        let Some(id) = id else {
            // Notification: no response.
            if method == "event" {
                let event_name = params.get("event").and_then(Value::as_str).unwrap_or("");
                let _ = writeln!(io::stderr(), "EVENT {event_name}");
                let _ = io::stderr().flush();
            }
            continue;
        };

        if exit_on_method.as_deref() == Some(method.as_str()) {
            process::exit(42);
        }
        if hang_on_method.as_deref() == Some(method.as_str()) {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        if mode == "crash-on-init" && method == "initialize" {
            process::exit(1);
        }
        if mode == "hang-init" && method == "initialize" {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        if mode == "ignore-shutdown" && method == "shutdown" {
            continue;
        }

        let mut exit_after_reply = false;
        let outcome: std::result::Result<Value, (i64, &str)> = match method.as_str() {
            "initialize" => Ok(json!({
                "api_version": api_version,
                "plugin": {
                    "id": plugin_id,
                    "name": "Mock Plugin",
                    "version": "0.1.0"
                }
            })),
            "shutdown" => {
                exit_after_reply = true;
                Ok(Value::Null)
            }
            "plugin.get_info" => {
                let mut info = json!({
                    "id": plugin_id,
                    "name": "Mock Plugin",
                    "version": "0.1.0"
                });
                if let Ok(names) = std::env::var("MOCK_PLUGIN_ECHO_ENV") {
                    let mut env = serde_json::Map::new();
                    for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                        let value = std::env::var(name).ok();
                        env.insert(name.to_string(), json!(value));
                    }
                    info["env"] = Value::Object(env);
                }
                Ok(info)
            }
            "plugin.get_capabilities" => Ok(json!({
                "capabilities": capabilities,
                "permissions": {
                    "filesystem": [],
                    "process_execution": false,
                    "network": false
                }
            })),
            "project.get" => Ok(Value::Null),
            "project.list" => Ok(json!({"projects": []})),
            "ui.register_contributions" => {
                let ids = collect_ids(&params, "contributions");
                Ok(json!({"registered": ids}))
            }
            "ui.unregister_contributions" => Ok(Value::Null),
            "ui.get_contributions" => Ok(json!({ "contributions": contributions.clone() })),
            "ui.get_view" => {
                let view_id = params.get("view_id").and_then(Value::as_str).unwrap_or("");
                Ok(view_json.clone().unwrap_or_else(
                    || json!({ "id": view_id, "title": "mock view", "groups": [] }),
                ))
            }
            "get_facts" => Ok(json!({ "facts": facts.clone() })),
            "get_sections" => Ok(json!({ "sections": sections.clone() })),
            "ui.render" => Ok(render_raw.clone().unwrap_or_else(
                || json!({ "components": [{ "type": "text", "text": "mock render" }] }),
            )),
            "command.register" => {
                let ids = collect_ids(&params, "commands");
                Ok(json!({"registered": ids}))
            }
            "command.execute" => Ok(json!({"result": {"echo": params}})),
            "event.subscribe" | "event.unsubscribe" => Ok(Value::Null),
            _ => Err((-32601, "method not found")),
        };

        let response = match outcome {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        };

        let serialized = match serde_json::to_string(&response) {
            Ok(serialized) => serialized,
            Err(_) => continue,
        };
        if write_line(&mut out, &serialized).is_err() {
            break;
        }
        if exit_after_reply {
            process::exit(0);
        }
    }
}
