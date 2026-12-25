use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

const PLUGIN_ID: &str = "example";
const PLUGIN_NAME: &str = "Example Plugin";
const PLUGIN_VERSION: &str = "0.1.0";

fn contributions() -> Value {
    json!([
        {
            "type": "page",
            "id": "example.page",
            "title": "Example Page",
            "priority": 10
        },
        {
            "type": "sidebar_entry",
            "id": "example.sidebar",
            "title": "Example",
            "placement": { "page": "example.page" },
            "priority": 20
        },
        {
            "type": "widget",
            "id": "example.status",
            "title": "Example Status",
            "placement": { "page": "dashboard", "region": "widgets" },
            "priority": 40
        },
        {
            "type": "project_card",
            "id": "example.card",
            "title": "Example Card",
            "placement": { "page": "dashboard", "region": "cards" },
            "priority": 60
        },
        {
            "type": "status_indicator",
            "id": "example.heartbeat",
            "title": "Example Plugin OK",
            "placement": { "page": "dashboard", "region": "status" },
            "priority": 70
        },
        {
            "type": "panel",
            "id": "example.panel",
            "title": "Example Panel",
            "placement": { "page": "project.detail", "region": "panels" },
            "priority": 50
        },
        {
            "type": "action",
            "id": "example.action",
            "title": "Say Hello",
            "placement": { "page": "project.detail" },
            "priority": 30
        },
        {
            "type": "action",
            "id": "example.action.dashboard",
            "title": "Example Action",
            "placement": { "page": "dashboard" },
            "priority": 30
        },
        {
            "type": "settings_panel",
            "id": "example.settings",
            "title": "Example Settings",
            "placement": { "page": "settings" },
            "priority": 50
        }
    ])
}

fn render_page() -> Value {
    json!({
        "state": "ready",
        "components": [
            { "type": "text", "text": "Example Page", "style": "accent" },
            { "type": "label", "text": "Reference page contribution" },
            {
                "type": "badge",
                "text": "ok",
                "tone": "success"
            },
            { "type": "divider" },
            {
                "type": "list",
                "items": ["pages", "widgets", "panels", "actions"],
                "empty_text": "Nothing to show"
            },
            {
                "type": "table",
                "columns": ["Key", "Value"],
                "rows": [["plugin", "example"], ["version", PLUGIN_VERSION]]
            },
            {
                "type": "key_value",
                "items": [
                    { "label": "Plugin", "value": PLUGIN_ID },
                    { "label": "Status", "value": "running" }
                ]
            },
            {
                "type": "progress",
                "value": 0.5,
                "label": "Example progress"
            },
            {
                "type": "status",
                "state": "ok",
                "text": "Example plugin active"
            },
            {
                "type": "button",
                "id": "btn-hello",
                "label": "Say Hello",
                "action": "example.action"
            },
            {
                "type": "group",
                "title": "Details",
                "children": [
                    { "type": "text", "text": "Example Page group content" }
                ]
            }
        ]
    })
}

/// The v2 example view: static rows exercising toolbar actions, badges,
/// confirm/input dialogs, `open_url`, `notice`, and `refresh`.
fn view(view_id: &str) -> Result<Value, (i64, String)> {
    if view_id != "example.view" {
        return Err((-32602, format!("unknown view: {view_id}")));
    }
    Ok(json!({
        "id": "example.view",
        "title": "Example View",
        "toolbar": [
            { "id": "refresh", "label": "Refresh", "key": "R" }
        ],
        "groups": [
            {
                "id": "main",
                "title": "Rows",
                "rows": [
                    {
                        "id": "hello",
                        "title": "Hello row",
                        "subtitle": "Static row from the example plugin",
                        "badges": [
                            { "text": "ok", "tone": "ok" },
                            { "text": "example", "tone": "accent" }
                        ],
                        "actions": [
                            {
                                "id": "confirm",
                                "label": "Confirm action",
                                "key": "c",
                                "confirm": {
                                    "title": "Run the example action?",
                                    "detail": "Static example confirm dialog",
                                    "danger": false
                                }
                            },
                            {
                                "id": "input",
                                "label": "Input action",
                                "key": "i",
                                "input": { "prompt": "Type a message", "default": "hello" }
                            }
                        ]
                    },
                    {
                        "id": "links",
                        "title": "Open a URL",
                        "badges": [{ "text": "link", "tone": "accent" }],
                        "actions": [
                            { "id": "open_url", "label": "Open example.com", "key": "o" }
                        ]
                    },
                    {
                        "id": "refresh_row",
                        "title": "Refresh row",
                        "actions": [
                            { "id": "refresh_row", "label": "Refresh", "key": "f" }
                        ]
                    }
                ]
            }
        ],
        "empty_text": "No example rows",
        "error_text": "Example view unavailable"
    }))
}

/// `command.execute` for an example view action. Returns `message` and
/// `effects` at the top level (API v2).
fn view_action(params: &Value) -> Result<Value, (i64, String)> {
    let args = params.get("args").cloned().unwrap_or(Value::Null);
    let view_id = args.get("view_id").and_then(Value::as_str).unwrap_or("");
    if view_id != "example.view" {
        return Err((-32602, format!("unknown view: {view_id}")));
    }
    let action_id = args.get("action_id").and_then(Value::as_str).unwrap_or("");
    let input_value = args
        .get("input_value")
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    let choice_id = args
        .get("choice_id")
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    match action_id {
        "confirm" => Ok(json!({
            "message": format!("confirmed: input={input_value}, choice={choice_id}"),
            "effects": [
                {
                    "type": "notice",
                    "text": format!("Example action confirmed: {input_value}"),
                    "tone": "ok"
                },
                { "type": "refresh" }
            ]
        })),
        "input" => Ok(json!({
            "message": format!("input received: {input_value}"),
            "effects": [
                { "type": "notice", "text": format!("Input: {input_value}"), "tone": "accent" }
            ]
        })),
        "open_url" => Ok(json!({
            "message": "opening example.com",
            "effects": [
                { "type": "open_url", "url": "https://example.com" },
                { "type": "notice", "text": "Opened example.com", "tone": "accent" }
            ]
        })),
        "refresh" | "refresh_row" => Ok(json!({
            "message": "refreshed",
            "effects": [
                { "type": "refresh" },
                { "type": "notice", "text": "Example view refreshed", "tone": "muted" }
            ]
        })),
        other => Err((-32602, format!("unknown example view action: {other}"))),
    }
}

fn context_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params
        .get("context")
        .and_then(|c| c.get(key))
        .and_then(Value::as_str)
        .or_else(|| params.get(key).and_then(Value::as_str))
}

fn render(params: &Value) -> Value {
    let id = params
        .get("contribution_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    match id {
        "example.status" => json!({
            "state": "ready",
            "components": [
                {
                    "type": "key_value",
                    "items": [
                        { "label": "Status", "value": "running" },
                        { "label": "Plugin", "value": "example" }
                    ]
                },
                { "type": "badge", "text": "ok", "tone": "success" }
            ]
        }),
        "example.panel" => {
            let name = context_str(params, "name").unwrap_or("(unknown)");
            let root_path = context_str(params, "root_path").unwrap_or("(unknown)");
            json!({
                "state": "ready",
                "components": [
                    {
                        "type": "group",
                        "title": "Project",
                        "children": [
                            {
                                "type": "key_value",
                                "items": [
                                    { "label": "Name", "value": name },
                                    { "label": "Path", "value": root_path }
                                ]
                            },
                            { "type": "progress", "label": "Ready", "value": 0.5 },
                            { "type": "status", "state": "ok", "text": "example plugin active" }
                        ]
                    }
                ]
            })
        }
        "example.page" => render_page(),
        "example.card" => json!({
            "state": "ready",
            "components": [
                { "type": "text", "text": "Provided by example plugin" }
            ]
        }),
        "example.settings" => json!({
            "state": "ready",
            "components": [
                {
                    "type": "key_value",
                    "items": [{ "label": "Greeting", "value": "Hello" }]
                }
            ]
        }),
        "example.heartbeat" => json!({
            "state": "ready",
            "components": [
                { "type": "status", "state": "ok", "text": "Example Plugin OK" }
            ]
        }),
        other => json!({
            "state": "error",
            "message": format!("unknown contribution: {other}"),
            "components": []
        }),
    }
}

fn echo_ids(params: &Value, field: &str) -> Value {
    let ids: Vec<Value> = params
        .get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").cloned())
                .collect()
        })
        .unwrap_or_default();
    json!({ "registered": ids })
}

fn handle(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(json!({
            "api_version": "1",
            "plugin": {
                "id": PLUGIN_ID,
                "name": PLUGIN_NAME,
                "version": PLUGIN_VERSION
            }
        })),
        "shutdown" => Ok(Value::Null),
        "plugin.get_info" => Ok(json!({
            "id": PLUGIN_ID,
            "name": PLUGIN_NAME,
            "version": PLUGIN_VERSION,
            "description": "Reference external plugin demonstrating the UI Contribution API",
            "author": "rex-explorer"
        })),
        "plugin.get_capabilities" => Ok(json!({
            "capabilities": {
                "project_actions": true,
                "project_metadata": true,
                "ui_contributions": true,
                "lifecycle_hooks": true
            },
            "permissions": {
                "filesystem": ["project_root"],
                "process_execution": true,
                "network": false
            }
        })),
        "ui.get_contributions" => Ok(json!({ "contributions": contributions() })),
        "ui.get_view" => {
            let view_id = params.get("view_id").and_then(Value::as_str).unwrap_or("");
            view(view_id)
        }
        "ui.render" => Ok(render(params)),
        "get_facts" => Ok(json!({
            "facts": [
                {
                    "id": "example.fact",
                    "subtitle_parts": ["example"],
                    "detail_parts": ["1 contribution"],
                    "priority": 100
                }
            ]
        })),
        "get_sections" => Ok(json!({
            "sections": [
                {
                    "id": "example.section",
                    "title": "Example",
                    "priority": 100,
                    "lines": [
                        { "label": "status", "value": "running", "status": "ok" }
                    ]
                }
            ]
        })),
        "ui.register_contributions" => Ok(echo_ids(params, "contributions")),
        "ui.unregister_contributions" => Ok(Value::Null),
        "command.register" => Ok(echo_ids(params, "commands")),
        "command.execute" => {
            let command_id = params
                .get("command_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            match command_id {
                "example.action" | "example.action.dashboard" => {
                    let project_id = params.get("project_id").cloned().unwrap_or(Value::Null);
                    Ok(json!({
                        "result": {
                            "message": "Hello from example plugin",
                            "project_id": project_id
                        }
                    }))
                }
                "example.view" => view_action(params),
                other => {
                    if params
                        .get("args")
                        .and_then(|args| args.get("view_id"))
                        .is_some()
                    {
                        view_action(params)
                    } else {
                        Err((-32602, format!("invalid params: unknown command: {other}")))
                    }
                }
            }
        }
        "event.subscribe" | "event.unsubscribe" => Ok(Value::Null),
        "project.get" => {
            let project_id = params
                .get("project_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let root_path = context_str(params, "root_path").unwrap_or("/example");
            Ok(json!({
                "id": project_id,
                "name": "Example Project",
                "description": "Example metadata from the example plugin",
                "root_path": root_path,
                "available": true,
                "favorite": false
            }))
        }
        "project.list" => Ok(json!({ "projects": [] })),
        _ => Err((-32601, "method not found".to_string())),
    }
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("example plugin: invalid JSON: {error}");
                continue;
            }
        };
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let id = msg.get("id").cloned().filter(|v| !v.is_null());

        if id.is_none() {
            // Notification: diagnostics go to stderr only, never stdout.
            if method == "event" {
                eprintln!("example plugin: event received: {params}");
            }
            continue;
        }

        let response = match handle(method, &params) {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message }
            }),
        };

        if serde_json::to_writer(&mut out, &response).is_err() {
            break;
        }
        if out.write_all(b"\n").is_err() || out.flush().is_err() {
            break;
        }

        if method == "shutdown" {
            std::process::exit(0);
        }
    }
}
