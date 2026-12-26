//! Shared stdio JSON-RPC server and helpers for the official rex-explorer plugins.

pub mod git;
pub mod github;
pub mod tasks;

use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::capability::methods;
use rex_explorer_plugin_api::manifest::{Capabilities, Permissions};
use serde_json::{Value, json};

/// Maximum characters kept from a command's stderr/stdout tail in messages.
pub const BOUNDED_TAIL_CHARS: usize = 400;

/// Spec for one official plugin binary.
///
/// V3 (spec §8.1): plugins contribute facts (picker rows) and sections (status
/// pane). The old renderable UI contributions (panels/pages/widgets) are gone;
/// `ui.render` still exists for protocol compatibility and returns an empty
/// placeholder.
pub type ExecuteFn = fn(&str, &Value) -> Result<Value, (i64, String)>;
/// `ui.get_view`: `(view_id, params) -> view JSON`.
pub type ViewFn = fn(&str, &Value) -> Result<Value, (i64, String)>;

pub struct Plugin {
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub author: &'static str,
    pub capabilities: Capabilities,
    pub permissions: Permissions,
    /// `ui.get_contributions`: declared palette actions (and nothing renderable).
    pub contributions: fn() -> Value,
    /// `get_facts`: `{ "facts": [FactContribution, ..] }`.
    pub facts: fn(&Value) -> Value,
    /// `get_sections`: `{ "sections": [SectionContribution, ..] }`.
    pub sections: fn(&Value) -> Value,
    /// `ui.get_view`: v2 views, `(view_id, params) -> view JSON`.
    pub get_view: Option<ViewFn>,
    pub execute: ExecuteFn,
}

pub fn default_capabilities() -> Capabilities {
    Capabilities {
        project_actions: true,
        project_metadata: false,
        ui_contributions: true,
        lifecycle_hooks: false,
        ..Default::default()
    }
}

pub fn default_permissions() -> Permissions {
    Permissions {
        filesystem: vec!["project_root".to_string()],
        process_execution: true,
        network: false,
    }
}

/// Shared `get_facts` body for plugins that contribute no picker-row facts.
/// The runtime only calls declared plugins, so this is a defensive empty
/// answer rather than an expected path.
pub fn no_facts(_params: &Value) -> Value {
    json!({ "facts": [] })
}

/// Shared `get_sections` body for plugins that contribute no status sections.
pub fn no_sections(_params: &Value) -> Value {
    json!({ "sections": [] })
}

/// Runs the line-delimited JSON-RPC stdio loop until EOF or `shutdown`.
///
/// Responses are single JSON lines on stdout, flushed immediately. Malformed
/// input lines and notifications are ignored (diagnostics go to stderr only).
pub fn run_plugin(plugin: Plugin) {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut reader = stdin.lock();
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("[{}] stdin read error: {error}", plugin.id);
                break;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("[{}] ignoring malformed line: {error}", plugin.id);
                continue;
            }
        };
        let Some(object) = message.as_object() else {
            eprintln!("[{}] ignoring non-object message", plugin.id);
            continue;
        };
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            if let Some(id) = object.get("id") {
                write_stdout_line(
                    &mut out,
                    &error_response(id.clone(), -32600, "invalid request"),
                );
            }
            continue;
        };
        // Notifications carry no id and never receive a response.
        let Some(id) = object.get("id").cloned() else {
            continue;
        };
        let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
        if method == methods::SHUTDOWN {
            write_stdout_line(&mut out, &success_response(id, Value::Null));
            break;
        }
        let response = match dispatch_request(&plugin, method, &params) {
            Ok(result) => success_response(id, result),
            Err((code, message)) => error_response(id, code, &message),
        };
        write_stdout_line(&mut out, &response);
    }
}

/// Bounded tail of command stderr/stdout included in failure messages.
pub fn bounded_tail(text: &str) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= BOUNDED_TAIL_CHARS {
        trimmed.to_string()
    } else {
        trimmed.chars().skip(count - BOUNDED_TAIL_CHARS).collect()
    }
}

/// Resolves an external CLI binary, allowing tests to inject a fake via env.
pub fn bin_from_env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Maximum bytes retained from each of stdout and stderr of a subprocess.
pub const MAX_CAPTURE_BYTES: usize = 64 * 1024;

/// Result of a bounded subprocess run.
pub struct CommandResult {
    pub status: Option<std::process::ExitStatus>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl CommandResult {
    pub fn success(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }

    pub fn code(&self) -> i32 {
        self.status.and_then(|status| status.code()).unwrap_or(-1)
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn spawn_reader<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept.len() < cap {
                        let take = n.min(cap - kept.len());
                        kept.extend_from_slice(&chunk[..take]);
                    }
                    // Keep draining past the cap so the child never blocks on a
                    // full pipe.
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&kept).to_string());
    });
    rx
}

fn collect_reader(rx: Option<std::sync::mpsc::Receiver<String>>) -> String {
    rx.and_then(|rx| rx.recv_timeout(std::time::Duration::from_millis(500)).ok())
        .unwrap_or_default()
}

/// Runs a subprocess with bounded captured output and a deadline. On timeout
/// the child's process group is killed when `kill_on_timeout` is true;
/// otherwise the child keeps running detached (an explicit opt-in).
pub fn run_bounded(
    bin: &str,
    args: &[String],
    dir: Option<&Path>,
    envs: &[(&str, &str)],
    timeout: Duration,
    kill_on_timeout: bool,
) -> io::Result<CommandResult> {
    run_bounded_capped(
        bin,
        args,
        dir,
        envs,
        timeout,
        kill_on_timeout,
        MAX_CAPTURE_BYTES,
    )
}

/// Same as [`run_bounded`] with an explicit per-stream capture cap.
pub fn run_bounded_capped(
    bin: &str,
    args: &[String],
    dir: Option<&Path>,
    envs: &[(&str, &str)],
    timeout: Duration,
    kill_on_timeout: bool,
    capture_bytes: usize,
) -> io::Result<CommandResult> {
    let mut command = Command::new(bin);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    let stdout_rx = child
        .stdout
        .take()
        .map(|pipe| spawn_reader(pipe, capture_bytes));
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| spawn_reader(pipe, capture_bytes));
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    if kill_on_timeout {
                        #[cfg(unix)]
                        unsafe {
                            kill(-(pid as i32), 9);
                            let _ = child.kill();
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = child.kill();
                        }
                        let _ = child.wait();
                    }
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    if timed_out && !kill_on_timeout {
        // Detached child keeps running; reader threads keep draining and are
        // left to finish on their own when the child exits.
        return Ok(CommandResult {
            status: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        });
    }
    let stdout = collect_reader(stdout_rx);
    let stderr = collect_reader(stderr_rx);
    Ok(CommandResult {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

/// Convenience wrapper for short CLI reads (git status, list, etc.).
pub fn command_output(bin: &str, args: &[String], dir: Option<&Path>) -> io::Result<CommandResult> {
    run_bounded(bin, args, dir, &[], Duration::from_secs(5), true)
}

/// Reads a string field from the render `context` (or top-level params).
pub fn context_str(params: &Value, key: &str) -> Option<String> {
    let from_context = params
        .get("context")
        .and_then(|context| context.get(key))
        .and_then(Value::as_str);
    let from_args_context = params
        .get("args")
        .and_then(|args| args.get("context"))
        .and_then(|context| context.get(key))
        .and_then(Value::as_str);
    let top_level = params.get(key).and_then(Value::as_str);
    from_context
        .or(from_args_context)
        .or(top_level)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Project root for `ui.render` params (host supplies `context.root_path`).
pub fn context_root_path(params: &Value) -> Option<String> {
    context_str(params, "root_path")
}

/// Project root for `command.execute` params (host supplies `args.root_path`).
pub fn args_root_path(params: &Value) -> Option<String> {
    let from_args = params
        .get("args")
        .and_then(|args| args.get("root_path"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    from_args
        .or_else(|| context_root_path(params))
        .filter(|value| !value.is_empty())
}

pub fn error_output(message: impl Into<String>) -> Value {
    json!({
        "state": "error",
        "message": message.into(),
        "components": []
    })
}

pub fn empty_output(message: impl Into<String>) -> Value {
    json!({
        "state": "empty",
        "message": message.into(),
        "components": []
    })
}

pub fn write_stdout_line(out: &mut impl Write, value: &Value) {
    if let Ok(text) = serde_json::to_string(value) {
        let _ = out.write_all(text.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
}

fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn contribution_exists(plugin: &Plugin, id: &str, kind: Option<&str>) -> bool {
    (plugin.contributions)()
        .as_array()
        .map(|items| {
            items.iter().any(|contribution| {
                contribution.get("id").and_then(Value::as_str) == Some(id)
                    && kind.is_none_or(|expected| {
                        contribution.get("type").and_then(Value::as_str) == Some(expected)
                    })
            })
        })
        .unwrap_or(false)
}

/// V3 §8.1: no renderable contributions remain. `ui.render` stays in the
/// protocol but always yields an empty placeholder so a stale caller cannot
/// crash or hang the host.
fn render_placeholder(_contribution_id: &str, _params: &Value) -> Result<Value, (i64, String)> {
    Ok(json!({
        "state": "empty",
        "message": "No preview available",
        "components": []
    }))
}

fn registered_ids(params: &Value, field: &str) -> Value {
    let ids: Vec<Value> = params
        .get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .map(|id| Value::String(id.to_string()))
                .collect()
        })
        .unwrap_or_default();
    json!({ "registered": ids })
}

pub fn dispatch_request(
    plugin: &Plugin,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    match method {
        methods::INITIALIZE => Ok(json!({
            "api_version": "1",
            "plugin": {
                "id": plugin.id,
                "name": plugin.name,
                "version": plugin.version
            }
        })),
        methods::PLUGIN_GET_INFO => Ok(json!({
            "id": plugin.id,
            "name": plugin.name,
            "version": plugin.version,
            "description": plugin.description,
            "author": plugin.author
        })),
        methods::PLUGIN_GET_CAPABILITIES => Ok(json!({
            "capabilities": serde_json::to_value(&plugin.capabilities).unwrap_or(Value::Null),
            "permissions": serde_json::to_value(&plugin.permissions).unwrap_or(Value::Null)
        })),
        methods::UI_GET_CONTRIBUTIONS => Ok(json!({ "contributions": (plugin.contributions)() })),
        methods::UI_REGISTER_CONTRIBUTIONS => Ok(registered_ids(params, "contributions")),
        methods::COMMAND_REGISTER => Ok(registered_ids(params, "commands")),
        methods::UI_UNREGISTER_CONTRIBUTIONS
        | methods::EVENT_SUBSCRIBE
        | methods::EVENT_UNSUBSCRIBE => Ok(Value::Null),
        methods::PROJECT_LIST => Ok(json!({ "projects": [] })),
        methods::UI_RENDER => {
            let contribution_id = params
                .get("contribution_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing contribution_id".to_string()))?;
            if !contribution_exists(plugin, contribution_id, None) {
                return Err((-32602, format!("unknown contribution: {contribution_id}")));
            }
            render_placeholder(contribution_id, params)
        }
        methods::GET_FACTS => Ok((plugin.facts)(params)),
        methods::GET_SECTIONS => Ok((plugin.sections)(params)),
        methods::UI_GET_VIEW => {
            let view_id = params
                .get("view_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing view_id".to_string()))?;
            match plugin.get_view {
                Some(get_view) => get_view(view_id, params),
                None => Err((-32601, "method not found: ui.get_view".to_string())),
            }
        }
        methods::COMMAND_EXECUTE => {
            let command_id = params
                .get("command_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing command_id".to_string()))?;
            if plugin.get_view.is_none() && !contribution_exists(plugin, command_id, Some("action"))
            {
                return Err((-32602, format!("unknown command: {command_id}")));
            }
            let value = (plugin.execute)(command_id, params)?;
            Ok(json!({ "result": value }))
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["-c".to_string(), script.to_string()]
    }

    #[test]
    fn run_bounded_caps_stdout_and_drains_rest() {
        let result = run_bounded(
            "sh",
            &sh("yes | head -c 200000"),
            None,
            &[],
            Duration::from_secs(5),
            true,
        )
        .unwrap();
        assert!(result.success(), "timed_out: {}", result.timed_out);
        assert_eq!(result.stdout.len(), MAX_CAPTURE_BYTES);
    }

    #[test]
    fn run_bounded_kills_on_timeout() {
        let started = Instant::now();
        let result = run_bounded(
            "sh",
            &sh("sleep 30"),
            None,
            &[],
            Duration::from_millis(150),
            true,
        )
        .unwrap();
        assert!(result.timed_out);
        assert!(result.status.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout should return promptly"
        );
    }

    #[test]
    fn run_bounded_detached_timeout_reports_started() {
        let started = Instant::now();
        let result = run_bounded(
            "sh",
            &sh("sleep 1"),
            None,
            &[],
            Duration::from_millis(150),
            false,
        )
        .unwrap();
        assert!(result.timed_out);
        assert!(result.status.is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
