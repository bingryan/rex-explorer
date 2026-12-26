//! Fact/section collection for the CLI (V3 §6.2 / §4.3).
//!
//! `list --facts` and `status` each start the plugin host for one bounded
//! collection pass, then shut it down. Collection is strictly best-effort:
//! any failure (no plugins, a plugin that stalls, invalid payloads) yields an
//! empty contribution for that plugin and the command still exits 0 with
//! today's output shape.

use std::path::Path;
use std::time::Duration;

use rex_explorer_plugin_api::{ActionContribution, FactContribution, SectionContribution};
use rex_explorer_plugin_runtime::{ContributionContext, PluginManager};
use rex_explorer_storage::Database;
use serde_json::Value;
use tracing::warn;

use crate::plugin_cmd;

/// Default per-plugin budget for one collection call (spec §12: independent
/// timeout, e.g. 2s; a timeout is an empty contribution). The per-plugin
/// `fact_timeout_ms` / `section_timeout_ms` setting overrides it.
pub const DEFAULT_CONTRIBUTION_TIMEOUT_MS: u64 = 2_000;
/// Default budget for one whole `list --facts` pass, covering every project.
pub const DEFAULT_BATCH_BUDGET_MS: u64 = 3_000;

/// Plugin setting keys that override the per-plugin timeout (milliseconds).
pub const FACT_TIMEOUT_SETTING: &str = "fact_timeout_ms";
pub const SECTION_TIMEOUT_SETTING: &str = "section_timeout_ms";
/// Plugin setting key that overrides the whole-pass `list --facts` budget.
pub const FACT_BATCH_BUDGET_SETTING: &str = "fact_batch_budget_ms";

fn setting_ms(db: &Database, plugin_id: &str, key: &str) -> Option<u64> {
    db.plugin_settings_repo()
        .get(plugin_id, key)
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
}

/// Discover + start the enabled plugins under `data_dir/plugins`, applying
/// per-plugin contribution timeouts from the database. `None` when there is
/// nothing to collect from (no plugins configured/enabled, or unusable DB).
async fn start_manager(
    data_dir: &Path,
    db_path: &Path,
    timeout_setting: &str,
    default_timeout_ms: u64,
) -> Option<(PluginManager, Database)> {
    let plugins_dir = data_dir.join("plugins");
    let bundled = plugin_cmd::bundled_plugins_dirs();
    let scanned = plugin_cmd::scan_catalog(&plugins_dir, &bundled);
    if scanned.is_empty() {
        return None;
    }
    let mut db = Database::open(db_path).ok()?;
    db.migrate().ok()?;
    let entries = scanned.iter().map(|plugin| plugin.entry.clone()).collect();
    let synced = plugin_cmd::sync_plugins(&db, entries).ok()?;
    let enabled: Vec<String> = synced
        .iter()
        .filter(|entry| entry.status == "valid" && entry.enabled)
        .map(|entry| entry.id.clone())
        .collect();
    if enabled.is_empty() {
        return None;
    }

    let mut manager = PluginManager::new()
        .require_env_approval()
        .with_plugin_data_root(data_dir.to_path_buf());
    for dir in &bundled {
        manager.discover(dir);
    }
    manager.discover(&plugins_dir);
    for id in &enabled {
        let timeout = setting_ms(&db, id, timeout_setting).unwrap_or(default_timeout_ms);
        manager = manager.with_contribution_timeout(id.clone(), Duration::from_millis(timeout));
        manager = manager.with_approved_env_passthrough(
            id.clone(),
            plugin_cmd::approved_env_passthrough(&db, id),
        );
        if let Err(error) = manager.start(id).await {
            warn!(plugin_id = %id, %error, "plugin failed to start; skipping its contribution");
        }
    }
    Some((manager, db))
}

/// Collects facts for every context in one bounded pass, then stops plugins.
///
/// Returns one list per context (index-aligned), each sorted by priority then
/// id. Never fails: an unavailable plugin host yields empty lists.
pub async fn collect_facts(
    data_dir: &Path,
    db_path: &Path,
    contexts: &[ContributionContext],
) -> Vec<Vec<FactContribution>> {
    if contexts.is_empty() {
        return Vec::new();
    }
    let Some((mut manager, db)) = start_manager(
        data_dir,
        db_path,
        FACT_TIMEOUT_SETTING,
        DEFAULT_CONTRIBUTION_TIMEOUT_MS,
    )
    .await
    else {
        return vec![Vec::new(); contexts.len()];
    };
    // Whole-pass budget: settings may only tighten it, never remove the bound.
    let budget_ms = manager
        .plugin_ids()
        .iter()
        .filter_map(|id| setting_ms(&db, id, FACT_BATCH_BUDGET_SETTING))
        .min()
        .unwrap_or(DEFAULT_BATCH_BUDGET_MS);
    let batch = manager
        .collect_facts_for(contexts, Some(Duration::from_millis(budget_ms)))
        .await;
    manager.stop_all().await;
    batch
}

/// Collects sections for one project, then stops plugins.
pub async fn collect_sections(
    data_dir: &Path,
    db_path: &Path,
    context: &ContributionContext,
) -> Vec<SectionContribution> {
    let Some((mut manager, _db)) = start_manager(
        data_dir,
        db_path,
        SECTION_TIMEOUT_SETTING,
        DEFAULT_CONTRIBUTION_TIMEOUT_MS,
    )
    .await
    else {
        return Vec::new();
    };
    let sections = manager.collect_sections(context).await;
    manager.stop_all().await;
    sections
}

/// Collects the palette actions active plugins declare, then stops plugins
/// (V3 §8.1: actions land in the command palette).
///
/// Actions are project-independent at declaration time — Rex's palette is
/// global — so one pass covers them all. Never fails: an unavailable plugin
/// host yields an empty list.
pub async fn collect_actions(data_dir: &Path, db_path: &Path) -> Vec<ActionContribution> {
    let Some((mut manager, _db)) = start_manager(
        data_dir,
        db_path,
        SECTION_TIMEOUT_SETTING,
        DEFAULT_CONTRIBUTION_TIMEOUT_MS,
    )
    .await
    else {
        return Vec::new();
    };
    let actions = manager.collect_actions().await;
    manager.stop_all().await;
    actions
}

/// Runs one plugin action through the plugin that declared it.
///
/// The plugin id is resolved from the live action list rather than taken from
/// the caller, so a command id can only ever reach the plugin that advertises
/// it. `params` is the `command.execute` payload (V3 §8.1/§8.3).
pub async fn run_action(
    data_dir: &Path,
    db_path: &Path,
    command_id: &str,
    params: Value,
) -> Result<Value, String> {
    let Some((mut manager, _db)) = start_manager(
        data_dir,
        db_path,
        SECTION_TIMEOUT_SETTING,
        DEFAULT_CONTRIBUTION_TIMEOUT_MS,
    )
    .await
    else {
        return Err("no plugins are installed or enabled".to_string());
    };
    let actions = manager.collect_actions().await;
    let Some(action) = actions.into_iter().find(|a| a.id == command_id) else {
        manager.stop_all().await;
        return Err(format!("no plugin declares the action {command_id}"));
    };
    let result = manager
        .execute_action(&action.plugin_id, command_id, params)
        .await;
    manager.stop_all().await;
    result.map_err(|error| error.to_string()).map(|mut value| {
        sanitize_action_message(&mut value);
        value
    })
}

/// Sanitize v1 action `message` strings before they reach the terminal or
/// Rex's notice line. Handles the raw plugin result (`{ "result": { "message" } }`)
/// and a top-level message.
fn sanitize_action_message(value: &mut Value) {
    fn clean(value: &mut Value) {
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            let cleaned = crate::render::sanitize_plugin_text(message);
            if cleaned != message {
                value["message"] = Value::String(cleaned);
            }
        }
    }
    clean(value);
    if let Some(inner) = value.get_mut("result") {
        clean(inner);
    }
}
