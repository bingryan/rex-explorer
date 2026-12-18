//! Tasks official plugin reading `<project>/rex-explorer.toml`.
//!
//! V3 (spec §8.1): the plugin contributes one status section (`tasks.list`)
//! with one line per task (`name` → command) plus the `tasks.action.run`
//! palette action. The old renderable panel/page contributions are gone.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{args_root_path, bounded_tail, context_root_path, run_bounded};

/// Section priority: after git (20). The cross-plugin
/// ordering test relies on these being distinct and documented.
pub const CONTRIBUTION_PRIORITY: i64 = 25;

/// How long a task may run before its process group is stopped.
const TASK_TIMEOUT: Duration = Duration::from_secs(6);

/// Declared contributions: palette actions only. The `tasks.list` section is
/// declared in the manifest and served via `get_sections`; no facts.
pub fn contributions() -> Value {
    json!([
        {
            "type": "action",
            "id": "tasks.action.run",
            "title": "Tasks: Run",
            "placement": { "page": "project.detail" },
            "priority": 40
        }
    ])
}

enum TaskLoadError {
    Missing,
    Invalid(String),
}

fn load_tasks(root: &str) -> Result<Vec<(String, String)>, TaskLoadError> {
    let path = Path::new(root).join("rex-explorer.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(TaskLoadError::Missing),
        Err(error) => {
            return Err(TaskLoadError::Invalid(format!(
                "cannot read rex-explorer.toml: {error}"
            )));
        }
    };
    let value: toml::Value = match toml::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return Err(TaskLoadError::Invalid(format!(
                "invalid rex-explorer.toml: {error}"
            )));
        }
    };
    let project = value.get("project").and_then(toml::Value::as_table);
    let table = project
        .and_then(|project| project.get("tasks"))
        .and_then(toml::Value::as_table)
        .or_else(|| {
            project
                .and_then(|project| project.get("commands"))
                .and_then(toml::Value::as_table)
        });
    let Some(table) = table else {
        return Err(TaskLoadError::Missing);
    };
    let mut tasks = BTreeMap::new();
    for (name, value) in table {
        if let Some(command) = value.as_str() {
            tasks.insert(name.clone(), command.to_string());
        }
    }
    if tasks.is_empty() {
        return Err(TaskLoadError::Missing);
    }
    Ok(tasks.into_iter().collect())
}

/// `{ "sections": [ { id, title, priority, lines } ] }`.
///
/// One line per task: `label = task name`, `value = command`. Empty when the
/// file is missing, has no task table, or is unreadable — a status pane never
/// shows plugin file errors as section content.
pub fn sections(params: &Value) -> Value {
    let Some(root) = context_root_path(params) else {
        return json!({ "sections": [] });
    };
    let tasks = match load_tasks(&root) {
        Ok(tasks) => tasks,
        Err(TaskLoadError::Missing | TaskLoadError::Invalid(_)) => {
            return json!({ "sections": [] });
        }
    };
    let lines: Vec<Value> = tasks
        .iter()
        .map(|(name, command)| {
            json!({
                "label": name,
                "value": command,
                "status": "ok"
            })
        })
        .collect();
    json!({
        "sections": [{
            "id": "tasks.list",
            "title": "Tasks",
            "priority": CONTRIBUTION_PRIORITY,
            "lines": lines
        }]
    })
}

fn execute_run(params: &Value) -> Value {
    let Some(root) = args_root_path(params) else {
        return json!({ "message": "missing project root" });
    };
    let name = params
        .get("args")
        .and_then(|args| args.get("button_id"))
        .and_then(Value::as_str)
        .and_then(|button_id| button_id.strip_prefix("task:"))
        .filter(|name| !name.is_empty());
    let Some(name) = name else {
        return json!({ "message": "select a task from the Tasks section" });
    };
    let tasks = match load_tasks(&root) {
        Err(TaskLoadError::Missing) => return json!({ "message": "No tasks configured" }),
        Err(TaskLoadError::Invalid(message)) => {
            return json!({ "message": bounded_tail(&message) });
        }
        Ok(tasks) => tasks,
    };
    let Some((_, command)) = tasks.iter().find(|(task_name, _)| task_name == name) else {
        return json!({ "message": format!("task {name} not found") });
    };
    let args = vec!["-c".to_string(), command.clone()];
    match run_bounded("sh", &args, Some(Path::new(&root)), &[], TASK_TIMEOUT, true) {
        Err(error) => json!({ "message": format!("task {name} failed: {error}") }),
        Ok(output) if output.timed_out => {
            // The whole process group (the shell and anything it spawned) is
            // killed on timeout so no orphan keeps running after the action.
            json!({
                "message": format!(
                    "task {name} timed out after {}s and was stopped",
                    TASK_TIMEOUT.as_secs()
                )
            })
        }
        Ok(output) if output.success() => {
            json!({ "message": format!("task {name} succeeded") })
        }
        Ok(output) => {
            let code = output.code();
            let mut tail = bounded_tail(&output.stderr);
            if tail.is_empty() {
                tail = bounded_tail(&output.stdout);
            }
            let message = if tail.is_empty() {
                format!("task {name} failed (exit {code})")
            } else {
                format!("task {name} failed (exit {code}): {tail}")
            };
            json!({ "message": message })
        }
    }
}

pub fn execute(command_id: &str, params: &Value) -> Result<Value, (i64, String)> {
    match command_id {
        "tasks.action.run" => Ok(execute_run(params)),
        _ => Err((-32602, format!("unknown command: {command_id}"))),
    }
}
