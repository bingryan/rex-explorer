//! Plugin API v2 views: focused-terminal context resolution, a background
//! refresh worker, and the host-side cache.
//!
//! Nothing here runs on the panel's draw path. The worker thread owns the
//! plugin host and all `ui.get_view` calls; the render loop reads the shared
//! snapshot and sends triggers (context changed, view activated, refresh now,
//! reload catalog). The cache is keyed by `(plugin id, view id, repo_root)`
//! and a failed or timed-out fetch keeps the last good rows while recording a
//! visible stale reason.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rex_explorer_core::git::repo::Head;
use rex_explorer_core::git::{self, GitCommand};
use rex_explorer_plugin_api::manifest::validate_manifest_file;
use rex_explorer_plugin_api::view::{
    InstalledView, View, ViewAction, ViewActionArgs, ViewContext, ViewRemote, ViewRow,
};
use rex_explorer_plugin_runtime::{
    PluginManager, PluginState, VIEW_ACTION_TIMEOUT, VIEW_FETCH_TIMEOUT as RUNTIME_FETCH_TIMEOUT,
};
use rex_explorer_storage::Database;
use serde_json::Value;

use super::plugin_effects::{ValidatedEffects, validate_action_result};

/// Debounce between a context change and the refetch it causes.
pub const VIEW_CONTEXT_DEBOUNCE: Duration = Duration::from_secs(1);
/// Timeout for one background `ui.get_view` call.
pub const VIEW_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Worker poll interval while idle.
const WORKER_TICK: Duration = Duration::from_millis(50);

/// Cache key for one view result: plugin, view, and the repository root of
/// the context it was fetched for (`None` outside a repository).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ViewKey {
    pub plugin_id: String,
    pub view_id: String,
    pub repo_root: Option<PathBuf>,
}

/// Last good result plus the reason the latest attempt failed (if any).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewEntry {
    pub view: Option<View>,
    pub stale: Option<String>,
    pub fetched_at: Option<Instant>,
}

/// One installed plugin as Tab4's INSTALLED section lists it (enabled and
/// disabled alike), with the env names its manifest declares and the ones
/// not yet approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPluginSummary {
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub valid: bool,
    pub env_passthrough: Vec<String>,
    pub missing_env: Vec<String>,
}

/// Snapshot shared between the view worker and the panel loop.
#[derive(Debug, Clone, Default)]
pub struct PluginViewState {
    /// Enabled, valid v2 views in declaration order.
    pub views: Vec<InstalledView>,
    /// Every installed plugin (enabled, disabled, invalid) sorted by id.
    pub installed: Vec<InstalledPluginSummary>,
    /// Cached results keyed by plugin/view/repository root.
    pub entries: HashMap<ViewKey, ViewEntry>,
    /// Latest resolved context for the focused terminal.
    pub context: ViewContext,
    /// Repository root of `context`, when inside a repository.
    pub repo_root: Option<PathBuf>,
    /// Bumped on every context change so the panel can detect it.
    pub context_seq: u64,
}

/// Parse `git remote -v` output into deduplicated `(name, url)` pairs,
/// preferring the fetch URL, with credentials stripped. Sorted by name.
pub fn parse_remote_urls(output: &str) -> Vec<ViewRemote> {
    let mut fetch: HashMap<String, String> = HashMap::new();
    let mut push: HashMap<String, String> = HashMap::new();
    for line in output.lines() {
        let line = line.trim_end();
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let (url, kind) = if let Some(url) = rest.strip_suffix(" (fetch)") {
            (url.trim(), "fetch")
        } else if let Some(url) = rest.strip_suffix(" (push)") {
            (url.trim(), "push")
        } else {
            let mut parts = rest.split_whitespace();
            let Some(url) = parts.next() else { continue };
            let kind = match parts.next() {
                Some("(push)") => "push",
                _ => "fetch",
            };
            (url, kind)
        };
        let url = git::sanitize_remote_urls(url);
        if kind == "fetch" {
            fetch.entry(name.to_string()).or_insert(url);
        } else {
            push.entry(name.to_string()).or_insert(url);
        }
    }
    let mut names: HashSet<String> = fetch.keys().cloned().collect();
    names.extend(push.keys().cloned());
    let mut out: Vec<ViewRemote> = names
        .into_iter()
        .map(|name| {
            let url = fetch
                .get(&name)
                .or_else(|| push.get(&name))
                .cloned()
                .unwrap_or_default();
            ViewRemote { name, url }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Resolve the view context for one focused-terminal cwd: repository root,
/// common git dir, current branch, and sanitized remotes. Outside a
/// repository only `cwd` is set.
pub fn resolve_view_context(cwd: Option<&Path>) -> (ViewContext, Option<PathBuf>) {
    let Some(cwd) = cwd else {
        return (ViewContext::default(), None);
    };
    let mut context = ViewContext {
        cwd: Some(cwd.display().to_string()),
        ..Default::default()
    };
    let Some(location) = git::locate_worktree(cwd) else {
        return (context, None);
    };
    context.repo_root = Some(location.root.display().to_string());
    context.common_git_dir = Some(location.common_dir.display().to_string());
    if let Ok(repo) = git::discover(&location.root) {
        context.branch = match &repo.head {
            Head::Branch(branch) | Head::Unborn(branch) => Some(branch.clone()),
            Head::Detached(_) => None,
        };
    }
    if let Ok(out) = GitCommand::read(&location.root, ["remote", "-v"])
        .timeout(Duration::from_secs(2))
        .run()
        && !out.truncated
    {
        context.remotes = parse_remote_urls(&String::from_utf8_lossy(&out.stdout));
    }
    (context, Some(location.root))
}

/// Every view declared by an enabled, valid v2 plugin, in manifest order
/// (plugins sorted by directory/id). Missing data dirs yield an empty list.
pub fn installed_views(data_dir: &Path, db_path: &Path) -> Vec<InstalledView> {
    scan_installed(data_dir, db_path).0
}

/// Scan installed plugins once, returning both the enabled valid v2 views and
/// a summary row per installed plugin (sorted by id) with its manifest env
/// names and the ones not yet approved.
pub fn scan_installed(
    data_dir: &Path,
    db_path: &Path,
) -> (Vec<InstalledView>, Vec<InstalledPluginSummary>) {
    let plugins_dir = data_dir.join("plugins");
    let bundled = crate::plugin_cmd::bundled_plugins_dirs();
    if !plugins_dir.is_dir() && bundled.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Ok(mut db) = Database::open(db_path) else {
        return (Vec::new(), Vec::new());
    };
    if db.migrate().is_err() {
        return (Vec::new(), Vec::new());
    }
    let notes = crate::plugin_cmd::sync_bundled_upgrades(&db, &plugins_dir);
    crate::plugin_cmd::print_upgrade_notes(&notes, false);
    let scanned = crate::plugin_cmd::scan_catalog(&plugins_dir, &bundled);
    if scanned.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let entries = scanned.iter().map(|plugin| plugin.entry.clone()).collect();
    let Ok(synced) = crate::plugin_cmd::sync_plugins(&db, entries) else {
        return (Vec::new(), Vec::new());
    };
    let enabled: HashSet<String> = synced
        .into_iter()
        .filter(|entry| entry.status == "valid" && entry.enabled)
        .map(|entry| entry.id)
        .collect();
    let mut views = Vec::new();
    let mut installed = Vec::with_capacity(scanned.len());
    for plugin in scanned {
        let entry = &plugin.entry;
        let valid = entry.status == "valid";
        let is_enabled = valid && enabled.contains(&entry.id);
        let mut version = entry.version.clone().unwrap_or_default();
        let mut env_passthrough = Vec::new();
        let mut missing_env = Vec::new();
        if valid && let Ok(manifest) = validate_manifest_file(Path::new(&entry.manifest_path)) {
            version = manifest.plugin.version.clone();
            env_passthrough = manifest.env_passthrough.clone();
            let approved = crate::plugin_cmd::approved_env_passthrough(&db, &entry.id);
            missing_env = env_passthrough
                .iter()
                .filter(|name| !approved.contains(name))
                .cloned()
                .collect();
            if is_enabled && manifest.plugin.api_version == "2" {
                for declaration in manifest.plugin.views {
                    views.push(InstalledView {
                        plugin_id: manifest.plugin.id.clone(),
                        declaration,
                    });
                }
            }
        }
        installed.push(InstalledPluginSummary {
            id: entry.id.clone(),
            version,
            enabled: is_enabled,
            valid,
            env_passthrough,
            missing_env,
        });
    }
    installed.sort_by(|a, b| a.id.cmp(&b.id));
    (views, installed)
}

/// A view fetch backend. Production wraps the plugin runtime; tests inject a
/// deterministic fake.
pub(crate) trait ViewFetcher: Send {
    fn fetch(
        &mut self,
        plugin_id: &str,
        view_id: &str,
        context: &ViewContext,
    ) -> Result<View, String>;
}

struct RuntimeFetcher {
    data_dir: PathBuf,
    db_path: PathBuf,
    runtime: Option<RuntimeHost>,
    restart: RestartBackoff,
}

/// Restart backoff after a plugin failure: 1 s, then 5 s, then 30 s cap.
const RESTART_BACKOFF_SECS: [u64; 3] = [1, 5, 30];

#[derive(Debug, Default)]
struct RestartState {
    attempts: u32,
    next_at: Option<Instant>,
    reason: String,
}

struct RuntimeHost {
    rt: tokio::runtime::Runtime,
    manager: PluginManager,
    enabled: HashSet<String>,
    /// Manifest `env_passthrough` names missing from the approved list.
    unapproved_env: HashMap<String, Vec<String>>,
    /// Hash of the enabled set, manifests, and approved env names used to
    /// build this host, so a catalog reload only rebuilds when they changed.
    fingerprint: String,
}

impl RuntimeHost {
    /// Graceful stop of every plugin (shutdown request, 10 s cap, then kill)
    /// before the host is dropped for a rebuild.
    fn shutdown(&mut self) {
        self.rt.block_on(self.manager.stop_all());
    }
}

/// Per-plugin restart backoff owned by the worker thread, not the host, so a
/// rebuild or `r` refresh never resets a failed plugin's backoff.
#[derive(Debug, Default)]
struct RestartBackoff {
    states: HashMap<String, RestartState>,
}

impl RestartBackoff {
    fn schedule(&mut self, plugin_id: &str, attempt: u32, reason: String) {
        let index = (attempt as usize).min(RESTART_BACKOFF_SECS.len() - 1);
        let delay = Duration::from_secs(RESTART_BACKOFF_SECS[index]);
        let state = self.states.entry(plugin_id.to_string()).or_default();
        state.attempts = attempt;
        state.next_at = Some(Instant::now() + delay);
        state.reason = reason;
    }

    fn ensure_started(&mut self, host: &mut RuntimeHost, plugin_id: &str) -> Result<(), String> {
        if !host.enabled.contains(plugin_id) {
            return Err(format!("plugin {plugin_id} is not enabled"));
        }
        match host.manager.state(plugin_id).cloned() {
            Some(PluginState::Active) => {
                self.states.remove(plugin_id);
                Ok(())
            }
            Some(PluginState::Validated) => {
                let now = Instant::now();
                let attempt = match self.states.get(plugin_id) {
                    Some(state) if state.next_at.is_some_and(|next| now < next) => {
                        return Err(format!("plugin failed: {}", state.reason));
                    }
                    Some(state) => state.attempts + 1,
                    None => 0,
                };
                match host.rt.block_on(host.manager.start(plugin_id)) {
                    Ok(()) => {
                        self.states.remove(plugin_id);
                        Ok(())
                    }
                    Err(error) => {
                        let reason = error.to_string();
                        self.schedule(plugin_id, attempt, reason.clone());
                        Err(format!("plugin start failed: {reason}"))
                    }
                }
            }
            Some(PluginState::Stopped) => Err(format!("plugin {plugin_id} is stopped")),
            Some(PluginState::Failed(reason)) => self.restart_failed(host, plugin_id, &reason),
            Some(other) => Err(format!("plugin is {}", other.label())),
            None => Err(format!("plugin {plugin_id} is unavailable")),
        }
    }

    fn restart_failed(
        &mut self,
        host: &mut RuntimeHost,
        plugin_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let now = Instant::now();
        let attempt = match self.states.get(plugin_id) {
            None => {
                self.schedule(plugin_id, 0, reason.to_string());
                return Err(format!("plugin failed: {reason}"));
            }
            Some(state) if state.next_at.is_some_and(|next| now < next) => {
                return Err(format!("plugin failed: {reason}"));
            }
            Some(state) => state.attempts + 1,
        };
        match host.rt.block_on(host.manager.restart(plugin_id)) {
            Ok(()) => {
                self.states.remove(plugin_id);
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                self.schedule(plugin_id, attempt, message.clone());
                Err(format!(
                    "plugin failed: {reason}; restart failed: {message}"
                ))
            }
        }
    }
}

impl RuntimeFetcher {
    fn new(data_dir: PathBuf, db_path: PathBuf) -> Self {
        Self {
            data_dir,
            db_path,
            runtime: None,
            restart: RestartBackoff::default(),
        }
    }

    /// Rebuild the host only when the catalog fingerprint changed; rebuilding
    /// stops running plugins through their graceful shutdown path first.
    fn reload(&mut self) {
        let changed = match &self.runtime {
            Some(host) => host_fingerprint(&self.data_dir, &self.db_path)
                .map_or(true, |fingerprint| fingerprint != host.fingerprint),
            None => false,
        };
        if changed && let Some(mut host) = self.runtime.take() {
            host.shutdown();
        }
    }

    fn ensure_host(&mut self) -> Result<(), String> {
        // A failed build is never cached: the next call retries.
        if self.runtime.is_none() {
            self.runtime = Some(build_host(&self.data_dir, &self.db_path)?);
        }
        Ok(())
    }
}

/// Catalog state used to build a host and fingerprint it for reloads.
struct HostScan {
    plugins_dir: PathBuf,
    bundled: Vec<PathBuf>,
    enabled: HashSet<String>,
    approved: HashMap<String, Vec<String>>,
    unapproved_env: HashMap<String, Vec<String>>,
    fingerprint: String,
    empty: bool,
}

/// Scan plugins and DB once, producing the enabled set, approved env names,
/// and a fingerprint of (enabled set, manifest paths + mtimes + content hashes,
/// approved env names). The fingerprint decides whether a host rebuild is
/// actually needed.
fn scan_host(data_dir: &Path, db_path: &Path) -> Result<HostScan, String> {
    let plugins_dir = data_dir.join("plugins");
    let bundled = crate::plugin_cmd::bundled_plugins_dirs();
    let mut db = Database::open(db_path).map_err(|error| error.to_string())?;
    db.migrate().map_err(|error| error.to_string())?;
    let notes = crate::plugin_cmd::sync_bundled_upgrades(&db, &plugins_dir);
    crate::plugin_cmd::print_upgrade_notes(&notes, false);
    let scanned = crate::plugin_cmd::scan_catalog(&plugins_dir, &bundled);
    let empty = scanned.is_empty();
    let entries = scanned.iter().map(|plugin| plugin.entry.clone()).collect();
    let synced = crate::plugin_cmd::sync_plugins(&db, entries).map_err(|e| e.to_string())?;
    let mut enabled_list: Vec<String> = synced
        .into_iter()
        .filter(|entry| entry.status == "valid" && entry.enabled)
        .map(|entry| entry.id)
        .collect();
    enabled_list.sort();
    let mut approved = HashMap::new();
    for id in &enabled_list {
        approved.insert(
            id.clone(),
            crate::plugin_cmd::approved_env_passthrough(&db, id),
        );
    }
    let mut unapproved_env = HashMap::new();
    for id in &enabled_list {
        let Some(plugin) = scanned
            .iter()
            .find(|plugin| &plugin.entry.id == id && plugin.entry.status == "valid")
        else {
            continue;
        };
        let Ok(manifest) = validate_manifest_file(Path::new(&plugin.entry.manifest_path)) else {
            continue;
        };
        let approved_names = approved.get(id).cloned().unwrap_or_default();
        let missing: Vec<String> = manifest
            .env_passthrough
            .into_iter()
            .filter(|name| !approved_names.contains(name))
            .collect();
        if !missing.is_empty() {
            unapproved_env.insert(id.clone(), missing);
        }
    }
    let mut manifests: Vec<(String, String, String)> = scanned
        .iter()
        .map(|plugin| {
            (
                plugin.entry.id.clone(),
                plugin.entry.status.clone(),
                plugin.entry.manifest_path.clone(),
            )
        })
        .collect();
    manifests.sort();
    let mut hasher = DefaultHasher::new();
    "plugin-host-v2".hash(&mut hasher);
    enabled_list.hash(&mut hasher);
    for (id, status, path) in &manifests {
        id.hash(&mut hasher);
        status.hash(&mut hasher);
        path.hash(&mut hasher);
        match std::fs::metadata(path) {
            Ok(meta) => {
                true.hash(&mut hasher);
                meta.len().hash(&mut hasher);
                meta.modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .hash(&mut hasher);
            }
            Err(_) => false.hash(&mut hasher),
        }
        if let Ok(bytes) = std::fs::read(path) {
            bytes.hash(&mut hasher);
        }
    }
    for plugin in &scanned {
        let command = validate_manifest_file(Path::new(&plugin.entry.manifest_path))
            .ok()
            .map(|manifest| manifest.entrypoint.command);
        match command
            .as_deref()
            .and_then(|command| resolve_plugin_binary(command, &plugin.plugin_dir))
        {
            Some(binary) => {
                true.hash(&mut hasher);
                binary.hash(&mut hasher);
                match std::fs::metadata(&binary) {
                    Ok(meta) => {
                        true.hash(&mut hasher);
                        meta.len().hash(&mut hasher);
                        meta.modified()
                            .ok()
                            .and_then(|modified| {
                                modified.duration_since(std::time::UNIX_EPOCH).ok()
                            })
                            .map(|duration| duration.as_nanos())
                            .hash(&mut hasher);
                    }
                    Err(_) => false.hash(&mut hasher),
                }
            }
            None => false.hash(&mut hasher),
        }
    }
    for id in &enabled_list {
        id.hash(&mut hasher);
        approved.get(id).hash(&mut hasher);
    }
    let fingerprint = format!("{:016x}", hasher.finish());
    Ok(HostScan {
        plugins_dir,
        bundled,
        enabled: enabled_list.into_iter().collect(),
        approved,
        unapproved_env,
        fingerprint,
        empty,
    })
}

/// Resolves a plugin's entrypoint command to the binary file on disk: a path
/// with separators is resolved relative to the plugin directory; a bare name
/// is searched on `PATH`.
fn resolve_plugin_binary(command: &str, plugin_dir: &Path) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    let path = Path::new(command);
    if command.contains('/') || command.contains('\\') {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            plugin_dir.join(path)
        };
        return resolved.is_file().then_some(resolved);
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(command))
        .find(|candidate| candidate.is_file())
}

fn host_fingerprint(data_dir: &Path, db_path: &Path) -> Result<String, String> {
    scan_host(data_dir, db_path).map(|scan| scan.fingerprint)
}

fn build_host(data_dir: &Path, db_path: &Path) -> Result<RuntimeHost, String> {
    let scan = scan_host(data_dir, db_path)?;
    if scan.empty {
        return Err("no plugins are installed".to_string());
    }
    let mut manager = PluginManager::new()
        .require_env_approval()
        .with_plugin_data_root(data_dir.to_path_buf());
    for dir in &scan.bundled {
        manager.discover(dir);
    }
    manager.discover(&scan.plugins_dir);
    for id in &scan.enabled {
        manager = manager.with_approved_env_passthrough(
            id.clone(),
            scan.approved.get(id).cloned().unwrap_or_default(),
        );
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    Ok(RuntimeHost {
        rt,
        manager,
        enabled: scan.enabled,
        unapproved_env: scan.unapproved_env,
        fingerprint: scan.fingerprint,
    })
}

impl ViewFetcher for RuntimeFetcher {
    fn fetch(
        &mut self,
        plugin_id: &str,
        view_id: &str,
        context: &ViewContext,
    ) -> Result<View, String> {
        self.ensure_host()?;
        let host = self
            .runtime
            .as_mut()
            .ok_or_else(|| "plugin host unavailable".to_string())?;
        self.restart.ensure_started(host, plugin_id)?;
        let context = serde_json::to_value(context).map_err(|error| error.to_string())?;
        let unapproved = host.unapproved_env.get(plugin_id).cloned();
        let fetched = host.rt.block_on(host.manager.fetch_view(
            plugin_id,
            view_id,
            context,
            Some(RUNTIME_FETCH_TIMEOUT),
        ));
        match fetched {
            Ok(mut view) => {
                if unapproved.is_some_and(|names| !names.is_empty()) {
                    let note =
                        format!("env not approved: run `rex-explorer plugin enable {plugin_id}`");
                    view.error_text = Some(match view.error_text.take() {
                        Some(existing) if !existing.is_empty() => {
                            format!("{existing} · {note}")
                        }
                        _ => note,
                    });
                }
                Ok(view)
            }
            Err(error) => {
                let reason = fetch_error_reason(error);
                match unapproved.filter(|names| !names.is_empty()) {
                    Some(_) => Err(format!(
                        "{reason} · env not approved: run `rex-explorer plugin enable {plugin_id}`"
                    )),
                    None => Err(reason),
                }
            }
        }
    }
}

fn fetch_error_reason(error: rex_explorer_plugin_runtime::RuntimeError) -> String {
    match error {
        rex_explorer_plugin_runtime::RuntimeError::Timeout(_) => "timed out".to_string(),
        other => other.to_string(),
    }
}

/// One plugin view action handed to the action worker.
pub struct PluginActionJob {
    pub plugin_id: String,
    pub args: ViewActionArgs,
}

/// Result of one v2 view action, delivered back to the panel loop.
pub struct PluginActionCompletion {
    pub plugin_id: String,
    pub view_id: String,
    pub row_id: Option<String>,
    pub action_id: String,
    pub pane_launch: bool,
    pub result: Result<serde_json::Value, String>,
    /// Context the action was dispatched with; effects validate against it
    /// even if the focused terminal changes while the action runs.
    pub context: ViewContext,
}

impl PluginActionCompletion {
    pub fn validate_result(&self, value: &Value) -> ValidatedEffects {
        validate_action_result(value, self.pane_launch, &self.context)
    }
}

/// Background worker for `command.execute` of view actions (60 s budget, so
/// network writes never block the panel loop). Serializes actions one at a
/// time.
pub struct PluginActionWorker {
    jobs: Sender<ActionWorkerMessage>,
    results: std::sync::mpsc::Receiver<PluginActionCompletion>,
}

enum ActionWorkerMessage {
    Job(Box<PluginActionJob>),
    ReloadCatalog,
}

impl PluginActionWorker {
    pub fn spawn(
        data_dir: PathBuf,
        db_path: PathBuf,
        wake: Sender<crate::mouse::PanelInput>,
    ) -> Self {
        let (job_tx, job_rx) = std::sync::mpsc::channel::<ActionWorkerMessage>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<PluginActionCompletion>();
        std::thread::spawn(move || {
            let mut host: Option<RuntimeHost> = None;
            let mut restart = RestartBackoff::default();
            while let Ok(message) = job_rx.recv() {
                let job = match message {
                    ActionWorkerMessage::ReloadCatalog => {
                        let changed = host.as_ref().is_some_and(|current| {
                            host_fingerprint(&data_dir, &db_path)
                                .map_or(true, |fingerprint| fingerprint != current.fingerprint)
                        });
                        if changed && let Some(mut old) = host.take() {
                            old.shutdown();
                        }
                        continue;
                    }
                    ActionWorkerMessage::Job(job) => *job,
                };
                // Build or rebuild the host on demand. A failed build is not
                // cached: the next action retries.
                let mut build_error = None;
                if host.is_none() {
                    match build_host(&data_dir, &db_path) {
                        Ok(built) => host = Some(built),
                        Err(error) => build_error = Some(error),
                    }
                }
                let (pane_launch, result) = match host.as_mut() {
                    Some(host) => {
                        let pane_launch = host.manager.capability_granted(
                            &job.plugin_id,
                            rex_explorer_plugin_api::Capability::PaneLaunch,
                        );
                        let result = match restart.ensure_started(host, &job.plugin_id) {
                            Ok(()) => host
                                .rt
                                .block_on(host.manager.execute_view_action(
                                    &job.plugin_id,
                                    &job.args,
                                    Some(VIEW_ACTION_TIMEOUT),
                                ))
                                .map_err(fetch_error_reason),
                            Err(error) => Err(error),
                        };
                        (pane_launch, result)
                    }
                    None => (
                        false,
                        Err(build_error.unwrap_or_else(|| "plugin host unavailable".to_string())),
                    ),
                };
                let completion = PluginActionCompletion {
                    plugin_id: job.plugin_id,
                    view_id: job.args.view_id,
                    row_id: job.args.row_id,
                    action_id: job.args.action_id,
                    pane_launch,
                    result,
                    context: job.args.context,
                };
                if done_tx.send(completion).is_err() {
                    break;
                }
                let _ = wake.send(crate::mouse::PanelInput::Wake);
            }
        });
        Self {
            jobs: job_tx,
            results: done_rx,
        }
    }

    pub fn submit(&self, job: PluginActionJob) -> bool {
        self.jobs
            .send(ActionWorkerMessage::Job(Box::new(job)))
            .is_ok()
    }

    /// Rebuild the host on the next action (catalog, enabled set, manifests).
    pub fn reload_catalog(&self) {
        let _ = self.jobs.send(ActionWorkerMessage::ReloadCatalog);
    }

    pub fn try_recv(&self) -> Option<PluginActionCompletion> {
        self.results.try_recv().ok()
    }
}

#[cfg(test)]
impl PluginActionWorker {
    /// Deterministic test double: records submitted jobs without running a
    /// plugin host.
    pub(crate) fn recording() -> (Self, std::sync::mpsc::Receiver<PluginActionJob>) {
        let (job_tx, job_rx) = std::sync::mpsc::channel::<ActionWorkerMessage>();
        let (record_tx, record_rx) = std::sync::mpsc::channel::<PluginActionJob>();
        std::thread::spawn(move || {
            while let Ok(message) = job_rx.recv() {
                if let ActionWorkerMessage::Job(job) = message
                    && record_tx.send(*job).is_err()
                {
                    break;
                }
            }
        });
        let (_done_tx, done_rx) = std::sync::mpsc::channel::<PluginActionCompletion>();
        (
            Self {
                jobs: job_tx,
                results: done_rx,
            },
            record_rx,
        )
    }
}

/// The view currently shown in Tab4's cache entry, if one has been fetched.
pub(crate) fn plugin_view(panel: &super::PluginViewPanel) -> Option<&View> {
    panel.entry.as_ref().and_then(|entry| entry.view.as_ref())
}

/// Find one row of the displayed view.
pub(crate) fn plugin_row<'a>(
    panel: &'a super::PluginViewPanel,
    row_id: &str,
) -> Option<&'a ViewRow> {
    plugin_view(panel)?
        .groups
        .iter()
        .flat_map(|group| &group.rows)
        .find(|row| row.id == row_id)
}

/// Find a row action by id in the displayed view.
pub(crate) fn plugin_row_action<'a>(
    panel: &'a super::PluginViewPanel,
    row_id: &str,
    action_id: &str,
) -> Option<&'a ViewAction> {
    plugin_row(panel, row_id)?
        .actions
        .iter()
        .find(|action| action.id == action_id)
}

/// Find a toolbar action by id in the displayed view.
pub(crate) fn plugin_toolbar_action<'a>(
    panel: &'a super::PluginViewPanel,
    action_id: &str,
) -> Option<&'a ViewAction> {
    plugin_view(panel)?
        .toolbar
        .iter()
        .find(|action| action.id == action_id)
}

fn key_matches(action: &ViewAction, key: char) -> bool {
    action.key.as_deref().is_some_and(|bound| {
        let mut chars = bound.chars();
        chars.next() == Some(key) && chars.next().is_none()
    })
}

/// The action target bound to `key`: the selected row's actions first, then
/// the view toolbar.
pub(crate) fn plugin_action_for_key(
    panel: &super::PluginViewPanel,
    selected_row: Option<&str>,
    key: char,
) -> Option<super::PanelTarget> {
    let installed = panel.selected_view()?;
    let view = plugin_view(panel)?;
    if let Some(row_id) = selected_row
        && let Some(row) = plugin_row(panel, row_id)
        && let Some(action) = row.actions.iter().find(|action| key_matches(action, key))
    {
        return Some(super::PanelTarget::PluginAction {
            plugin_id: installed.plugin_id.clone(),
            view_id: installed.declaration.id.clone(),
            row_id: Some(row_id.to_string()),
            action_id: action.id.clone(),
        });
    }
    view.toolbar
        .iter()
        .find(|action| key_matches(action, key))
        .map(|action| super::PanelTarget::PluginToolbar {
            plugin_id: installed.plugin_id.clone(),
            view_id: installed.declaration.id.clone(),
            action_id: action.id.clone(),
        })
}

#[derive(Debug)]
struct ActiveView {
    plugin_id: String,
    view_id: String,
    refresh: Duration,
    due: Instant,
}

/// Trigger sent to the background view worker.
enum ViewTrigger {
    Context(Option<PathBuf>),
    Active(Option<(String, String)>),
    Refresh,
    ReloadCatalog,
}

/// Deterministic worker state, separated from the thread so the cache and
/// scheduling rules are unit-testable without sleeping.
pub(crate) struct ViewWorkerCore {
    shared: Arc<Mutex<PluginViewState>>,
    active: Option<ActiveView>,
    /// Deadline of a pending context-change debounce.
    debounce_until: Option<Instant>,
    /// Resolve context once when Tab4 opens with at least one view.
    context_due: bool,
    /// Latest queued context trigger while a view is active and the deadline
    /// of its 1 s debounce; later triggers overwrite earlier ones and restart
    /// the debounce.
    pending_context: Option<(Instant, Option<PathBuf>)>,
    /// A refresh arrived while no view was active; the next Tab4 visit must
    /// fetch immediately instead of waiting out the refresh interval.
    dirty: bool,
}

impl ViewWorkerCore {
    pub(crate) fn new(shared: Arc<Mutex<PluginViewState>>, catalog: Vec<InstalledView>) -> Self {
        {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.views = catalog;
        }
        Self {
            shared,
            active: None,
            debounce_until: None,
            context_due: false,
            pending_context: None,
            dirty: false,
        }
    }

    /// Context is only resolved while Tab4 shows a view and views exist.
    pub(crate) fn needs_context(&self) -> bool {
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        self.active.is_some() && !guard.views.is_empty()
    }

    /// Queue a context change; ignored while no view is active and coalesced
    /// into a single debounced request while active.
    pub(crate) fn request_context(&mut self, fallback: Option<PathBuf>, now: Instant) {
        if self.needs_context() {
            self.pending_context = Some((now + VIEW_CONTEXT_DEBOUNCE, fallback));
        }
    }

    /// The queued trigger whose 1 s debounce has elapsed, if any.
    pub(crate) fn take_context_request(&mut self, now: Instant) -> Option<Option<PathBuf>> {
        match &self.pending_context {
            Some((deadline, _)) if *deadline <= now => {
                self.pending_context.take().map(|(_, fallback)| fallback)
            }
            _ => None,
        }
    }

    /// Drop and return a queued trigger regardless of its deadline (a fresh
    /// Tab4 open resolves immediately and supersedes it).
    pub(crate) fn take_pending_context(&mut self) -> Option<Option<PathBuf>> {
        self.pending_context.take().map(|(_, fallback)| fallback)
    }

    pub(crate) fn take_context_due(&mut self) -> bool {
        std::mem::take(&mut self.context_due)
    }

    pub(crate) fn set_installed(&mut self, installed: Vec<InstalledPluginSummary>) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.installed = installed;
    }

    pub(crate) fn reload_catalog(&mut self, catalog: Vec<InstalledView>) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.views = catalog;
        if let Some(active) = &mut self.active {
            match lookup_view(&guard.views, &active.plugin_id, &active.view_id) {
                Some(declaration) => {
                    active.refresh = Duration::from_secs(declaration.refresh_secs.max(30));
                }
                None => self.active = None,
            }
        }
    }

    /// Resolve and store the context for `cwd`; a real change schedules a
    /// refetch after the 1 s debounce.
    #[cfg(test)]
    pub(crate) fn set_context(&mut self, cwd: Option<&Path>, now: Instant) {
        self.resolve_context(cwd, now, true);
    }

    /// Like [`set_context`], but a fresh Tab4 open resolves without waiting
    /// out the change debounce.
    pub(crate) fn resolve_context(&mut self, cwd: Option<&Path>, now: Instant, debounce: bool) {
        let (context, repo_root) = resolve_view_context(cwd);
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.context != context || guard.repo_root != repo_root;
        if !changed {
            if !debounce {
                self.debounce_until = None;
            }
            return;
        }
        guard.context = context;
        guard.repo_root = repo_root;
        guard.context_seq = guard.context_seq.wrapping_add(1);
        drop(guard);
        if debounce {
            self.debounce_until = Some(now + VIEW_CONTEXT_DEBOUNCE);
        } else {
            self.debounce_until = None;
            if let Some(active) = &mut self.active {
                active.due = now;
            }
        }
    }

    /// Tab4 opened on a view, or left Tab4 (`None`). Opening a different view
    /// fetches it immediately unless a context debounce is pending.
    pub(crate) fn set_active(&mut self, view: Option<(String, String)>, now: Instant) {
        let Some((plugin_id, view_id)) = view else {
            self.active = None;
            self.context_due = false;
            self.pending_context = None;
            return;
        };
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.plugin_id == plugin_id && a.view_id == view_id)
        {
            return;
        }
        if self.active.is_none() {
            self.context_due = true;
            self.pending_context = None;
        }
        let refresh = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            lookup_view(&guard.views, &plugin_id, &view_id)
                .map(|declaration| Duration::from_secs(declaration.refresh_secs.max(30)))
                .unwrap_or(Duration::from_secs(120))
        };
        let due = if std::mem::take(&mut self.dirty) {
            self.debounce_until = None;
            now
        } else {
            match self.debounce_until {
                Some(deadline) if deadline > now => deadline,
                _ => now,
            }
        };
        self.active = Some(ActiveView {
            plugin_id,
            view_id,
            refresh,
            due,
        });
    }

    pub(crate) fn refresh_now(&mut self, now: Instant) {
        if let Some(active) = &mut self.active {
            active.due = now;
        } else {
            self.dirty = true;
        }
    }

    /// Run one scheduler step: fetch the active view if it is due. Returns
    /// true when the panel should repaint. Fetches are synchronous on the
    /// worker thread, so there is never more than one in-flight fetch per
    /// view.
    pub(crate) fn tick(&mut self, now: Instant, fetcher: &mut dyn ViewFetcher) -> bool {
        if let Some(deadline) = self.debounce_until
            && now >= deadline
        {
            self.debounce_until = None;
            if let Some(active) = &mut self.active {
                active.due = now;
            }
        }
        let Some(active) = &self.active else {
            return false;
        };
        if now < active.due {
            return false;
        }
        let (context, repo_root) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (guard.context.clone(), guard.repo_root.clone())
        };
        let result = fetcher.fetch(&active.plugin_id, &active.view_id, &context);
        let key = ViewKey {
            plugin_id: active.plugin_id.clone(),
            view_id: active.view_id.clone(),
            repo_root,
        };
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entries.entry(key).or_default();
            match result {
                Ok(view) => {
                    entry.view = Some(view);
                    entry.stale = None;
                }
                Err(reason) => {
                    entry.stale = Some(reason);
                }
            }
            entry.fetched_at = Some(now);
        }
        if let Some(active) = &mut self.active {
            active.due = now + active.refresh;
        }
        true
    }
}

fn lookup_view<'a>(
    views: &'a [InstalledView],
    plugin_id: &str,
    view_id: &str,
) -> Option<&'a rex_explorer_plugin_api::view::ViewDeclaration> {
    views
        .iter()
        .find(|view| view.plugin_id == plugin_id && view.declaration.id == view_id)
        .map(|view| &view.declaration)
}

/// Background thread that refreshes the active plugin view.
pub struct PluginViewWorker {
    trigger: Sender<ViewTrigger>,
    shared: Arc<Mutex<PluginViewState>>,
}

impl PluginViewWorker {
    pub fn spawn(
        session_id: Option<String>,
        data_dir: PathBuf,
        db_path: PathBuf,
        wake: Sender<crate::mouse::PanelInput>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let shared = Arc::new(Mutex::new(PluginViewState::default()));
        let (trigger_tx, trigger_rx) = std::sync::mpsc::channel::<ViewTrigger>();
        let thread_shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let (catalog, installed) = scan_installed(&data_dir, &db_path);
            let loaded = !catalog.is_empty() || !installed.is_empty();
            let mut core = ViewWorkerCore::new(Arc::clone(&thread_shared), catalog);
            core.set_installed(installed);
            let mut fetcher = RuntimeFetcher::new(data_dir.clone(), db_path.clone());
            if loaded {
                let _ = wake.send(crate::mouse::PanelInput::ViewWake);
            }
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut catalog_reloaded = false;
                match trigger_rx.recv_timeout(WORKER_TICK) {
                    Ok(mut trigger) => {
                        let now = Instant::now();
                        loop {
                            match trigger {
                                ViewTrigger::Context(fallback) => {
                                    core.request_context(fallback, now);
                                }
                                ViewTrigger::Active(view) => core.set_active(view, now),
                                ViewTrigger::Refresh => core.refresh_now(now),
                                ViewTrigger::ReloadCatalog => {
                                    let (catalog, installed) = scan_installed(&data_dir, &db_path);
                                    core.reload_catalog(catalog);
                                    core.set_installed(installed);
                                    fetcher.reload();
                                    catalog_reloaded = true;
                                }
                            }
                            match trigger_rx.try_recv() {
                                Ok(next) => trigger = next,
                                Err(_) => break,
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
                // Resolve context only on a fresh Tab4 open or once a
                // triggered change's 1 s debounce elapses, and only while
                // Tab4 shows a view with views installed.
                let now = Instant::now();
                let due = core.take_context_due();
                let pending = if due {
                    core.take_pending_context()
                } else {
                    core.take_context_request(now)
                };
                if (due || pending.is_some()) && core.needs_context() {
                    let fallback = pending.flatten();
                    let cwd = super::viewer_bridge::live_terminal_dir(session_id.as_deref())
                        .or(fallback)
                        .or_else(|| std::env::current_dir().ok());
                    core.resolve_context(cwd.as_deref(), now, false);
                }
                let fetched = core.tick(Instant::now(), &mut fetcher);
                if (catalog_reloaded || fetched)
                    && wake.send(crate::mouse::PanelInput::ViewWake).is_err()
                {
                    return;
                }
            }
        });
        Self {
            trigger: trigger_tx,
            shared,
        }
    }

    pub fn shared(&self) -> Arc<Mutex<PluginViewState>> {
        Arc::clone(&self.shared)
    }

    #[cfg(test)]
    pub(crate) fn fake() -> Self {
        let (trigger, _rx) = std::sync::mpsc::channel();
        Self {
            trigger,
            shared: Arc::new(Mutex::new(PluginViewState::default())),
        }
    }

    /// Re-resolve the focused terminal context (debounced 1 s on change).
    pub fn context_changed(&self, fallback_cwd: Option<PathBuf>) {
        let _ = self.trigger.send(ViewTrigger::Context(fallback_cwd));
    }

    /// Tell the worker which view Tab4 is showing (`None` when Tab4 is closed).
    pub fn set_active(&self, view: Option<(String, String)>) {
        let _ = self.trigger.send(ViewTrigger::Active(view));
    }

    pub fn refresh_now(&self) {
        let _ = self.trigger.send(ViewTrigger::Refresh);
    }

    pub fn reload_catalog(&self) {
        let _ = self.trigger.send(ViewTrigger::ReloadCatalog);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::process::Command;

    use rex_explorer_plugin_api::view::ViewDeclaration;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q"]);
        git_ok(tmp.path(), &["checkout", "-q", "-b", "feat-x"]);
        std::fs::write(tmp.path().join("a.txt"), "hello\n").unwrap();
        git_ok(tmp.path(), &["add", "a.txt"]);
        git_ok(tmp.path(), &["commit", "-q", "-m", "init"]);
        tmp
    }

    fn sample_view(_plugin_id: &str, view_id: &str, title: &str) -> View {
        View {
            id: view_id.to_string(),
            title: title.to_string(),
            toolbar: Vec::new(),
            groups: Vec::new(),
            empty_text: None,
            error_text: None,
        }
    }

    fn declaration(view_id: &str, refresh_secs: u64) -> InstalledView {
        InstalledView {
            plugin_id: "p".to_string(),
            declaration: ViewDeclaration {
                id: view_id.to_string(),
                title: "View".to_string(),
                refresh_secs,
            },
        }
    }

    struct FakeFetcher {
        calls: Vec<(String, String, ViewContext)>,
        results: VecDeque<Result<View, String>>,
    }

    impl FakeFetcher {
        fn new(results: Vec<Result<View, String>>) -> Self {
            Self {
                calls: Vec::new(),
                results: results.into(),
            }
        }
    }

    impl ViewFetcher for FakeFetcher {
        fn fetch(
            &mut self,
            plugin_id: &str,
            view_id: &str,
            context: &ViewContext,
        ) -> Result<View, String> {
            self.calls
                .push((plugin_id.to_string(), view_id.to_string(), context.clone()));
            self.results
                .pop_front()
                .unwrap_or_else(|| Err("no scripted result".to_string()))
        }
    }

    #[test]
    fn parse_remote_urls_prefers_fetch_and_strips_credentials() {
        let output = "\
origin\thttps://user:secret@example.com/org/repo.git (fetch)
origin\thttps://user:secret@example.com/org/repo.git (push)
upstream\tgit@github.com:org/upstream.git (fetch)
upstream\tgit@github.com:org/upstream.git (push)
";
        let parsed = parse_remote_urls(output);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "origin");
        assert_eq!(parsed[0].url, "https://example.com/org/repo.git");
        assert_eq!(parsed[1].name, "upstream");
        assert_eq!(parsed[1].url, "git@github.com:org/upstream.git");

        // Push-only remotes still appear.
        let push_only = parse_remote_urls("mirror\thttps://u:p@host/repo (push)\n");
        assert_eq!(push_only[0].name, "mirror");
        assert_eq!(push_only[0].url, "https://host/repo");
    }

    #[test]
    fn resolve_view_context_reads_repo_branch_common_dir_and_sanitized_remotes() {
        if !git_available() {
            return;
        }
        let repo = init_repo();
        git_ok(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://user:secret@example.com/org/repo.git",
            ],
        );
        let (context, repo_root) = resolve_view_context(Some(repo.path()));
        assert_eq!(
            repo_root.as_deref(),
            Some(git::locate_worktree(repo.path()).unwrap().root.as_path())
        );
        assert_eq!(
            context.repo_root.as_deref(),
            Some(repo_root.as_ref().unwrap().to_str().unwrap())
        );
        assert!(
            context
                .common_git_dir
                .as_deref()
                .is_some_and(|dir| dir.ends_with(".git"))
        );
        assert_eq!(context.branch.as_deref(), Some("feat-x"));
        assert_eq!(
            context.remotes,
            vec![ViewRemote {
                name: "origin".to_string(),
                url: "https://example.com/org/repo.git".to_string(),
            }]
        );

        // Outside a repository only cwd is set.
        let plain = tempfile::tempdir().unwrap();
        let (context, repo_root) = resolve_view_context(Some(plain.path()));
        assert_eq!(repo_root, None);
        assert_eq!(context.cwd.as_deref(), Some(plain.path().to_str().unwrap()));
        assert_eq!(context.repo_root, None);
        assert_eq!(context.common_git_dir, None);
        assert_eq!(context.branch, None);
        assert!(context.remotes.is_empty());

        let (empty, root) = resolve_view_context(None);
        assert!(empty.cwd.is_none());
        assert_eq!(root, None);
    }

    #[test]
    fn worker_debounces_context_then_fetches_and_keeps_stale_rows_on_error() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(PluginViewState::default()));
        let mut core = ViewWorkerCore::new(shared.clone(), vec![declaration("prs", 30)]);
        let mut fetcher = FakeFetcher::new(vec![
            Ok(sample_view("p", "prs", "first")),
            Err("timed out".to_string()),
            Ok(sample_view("p", "prs", "second")),
        ]);

        let t0 = Instant::now();
        core.set_context(Some(tmp.path()), t0);
        core.set_active(Some(("p".to_string(), "prs".to_string())), t0);
        // Context debounce defers the first fetch by 1 s.
        assert!(!core.tick(t0, &mut fetcher));
        assert!(fetcher.calls.is_empty());
        assert!(!core.tick(t0 + Duration::from_millis(999), &mut fetcher));
        assert!(fetcher.calls.is_empty());

        let t1 = t0 + Duration::from_secs(1);
        assert!(core.tick(t1, &mut fetcher));
        assert_eq!(fetcher.calls.len(), 1);
        assert_eq!(fetcher.calls[0].0, "p");
        assert_eq!(fetcher.calls[0].1, "prs");
        let key = ViewKey {
            plugin_id: "p".to_string(),
            view_id: "prs".to_string(),
            repo_root: None,
        };
        {
            let guard = shared.lock().unwrap();
            let entry = &guard.entries[&key];
            assert_eq!(entry.view.as_ref().map(|v| v.title.as_str()), Some("first"));
            assert_eq!(entry.stale, None);
            assert_eq!(
                guard.context.cwd.as_deref(),
                Some(tmp.path().to_str().unwrap())
            );
        }

        // Not due again until the 30 s refresh interval; manual refresh runs now.
        assert!(!core.tick(t1 + Duration::from_secs(29), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 1);
        core.refresh_now(t1 + Duration::from_secs(5));
        assert!(core.tick(t1 + Duration::from_secs(5), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 2);
        {
            let guard = shared.lock().unwrap();
            let entry = &guard.entries[&key];
            assert_eq!(
                entry.view.as_ref().map(|v| v.title.as_str()),
                Some("first"),
                "a failed fetch keeps the old rows"
            );
            assert_eq!(entry.stale.as_deref(), Some("timed out"));
        }

        // Next refresh succeeds and clears the stale reason.
        core.refresh_now(t1 + Duration::from_secs(40));
        assert!(core.tick(t1 + Duration::from_secs(40), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 3);
        {
            let guard = shared.lock().unwrap();
            let entry = &guard.entries[&key];
            assert_eq!(
                entry.view.as_ref().map(|v| v.title.as_str()),
                Some("second")
            );
            assert_eq!(entry.stale, None);
        }

        // Periodic refresh fires at the interval.
        let last = t1 + Duration::from_secs(40);
        assert!(!core.tick(last + Duration::from_secs(29), &mut fetcher));
        assert!(core.tick(last + Duration::from_secs(30), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 4);
    }

    #[test]
    fn context_resolution_is_gated_on_active_tab4_and_coalesced() {
        let shared = Arc::new(Mutex::new(PluginViewState::default()));
        let mut core = ViewWorkerCore::new(shared.clone(), vec![declaration("prs", 30)]);
        let now = Instant::now();

        assert!(!core.needs_context(), "no active view means no resolve");
        core.request_context(Some(PathBuf::from("/ignored")), now);
        assert_eq!(
            core.take_context_request(now + Duration::from_secs(2)),
            None,
            "triggers while Tab4 is closed are dropped"
        );
        let _ = core.take_context_due();

        core.set_active(Some(("p".to_string(), "prs".to_string())), now);
        assert!(core.needs_context());
        assert!(core.take_context_due(), "opening Tab4 resolves once");
        assert!(!core.take_context_due(), "the open resolve is one-shot");

        core.request_context(Some(PathBuf::from("/a")), now);
        core.request_context(Some(PathBuf::from("/b")), now + Duration::from_millis(500));
        assert_eq!(
            core.take_context_request(now + Duration::from_millis(1000)),
            None,
            "a context trigger is debounced for 1 s"
        );
        assert_eq!(
            core.take_context_request(now + Duration::from_millis(1499)),
            None,
            "a later trigger restarts the debounce"
        );
        assert_eq!(
            core.take_context_request(now + Duration::from_millis(1500)),
            Some(Some(PathBuf::from("/b"))),
            "a burst coalesces into the latest trigger"
        );
        assert_eq!(
            core.take_context_request(now + Duration::from_millis(3000)),
            None
        );

        core.set_active(None, now + Duration::from_secs(2));
        assert!(!core.needs_context());
        core.request_context(Some(PathBuf::from("/c")), now + Duration::from_secs(2));
        assert_eq!(
            core.take_context_request(now + Duration::from_secs(5)),
            None
        );
    }

    #[test]
    fn view_worker_wakes_with_view_wake_not_context_wake_after_fetch() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let log = data_dir.join("events.log");
        write_logging_plugin(data_dir, &log);
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = PluginViewWorker::spawn(
            None,
            data_dir.to_path_buf(),
            data_dir.join("database.sqlite"),
            wake_tx,
            stop.clone(),
        );
        worker.set_active(Some(("p".to_string(), "v".to_string())));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut view_wakes = 0;
        while Instant::now() < deadline && view_wakes < 2 {
            match wake_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(crate::mouse::PanelInput::ViewWake) => view_wakes += 1,
                Ok(other) => panic!("view worker must not send a context wake: {other:?}"),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(view_wakes, 2, "loaded wake plus post-fetch wake");
        assert_eq!(log_lines(&log), ["start"]);
    }

    #[test]
    fn refresh_while_tab4_closed_fetches_immediately_on_next_visit() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(PluginViewState::default()));
        let mut core = ViewWorkerCore::new(shared.clone(), vec![declaration("prs", 30)]);
        let mut fetcher = FakeFetcher::new(vec![Ok(sample_view("p", "prs", "refreshed"))]);
        let t0 = Instant::now();
        // A pending context debounce would otherwise defer the first fetch.
        core.set_context(Some(tmp.path()), t0);
        core.refresh_now(t0);
        core.set_active(Some(("p".to_string(), "prs".to_string())), t0);
        assert!(
            core.tick(t0, &mut fetcher),
            "dirty cache fetches on the next Tab4 visit without waiting"
        );
        assert_eq!(fetcher.calls.len(), 1);
    }

    #[test]
    fn worker_context_change_debounces_and_switches_cache_key() {
        if !git_available() {
            return;
        }
        let plain = tempfile::tempdir().unwrap();
        let repo = init_repo();
        let shared = Arc::new(Mutex::new(PluginViewState::default()));
        let mut core = ViewWorkerCore::new(shared.clone(), vec![declaration("prs", 30)]);
        let mut fetcher = FakeFetcher::new(vec![
            Ok(sample_view("p", "prs", "outside")),
            Ok(sample_view("p", "prs", "inside")),
        ]);
        let t0 = Instant::now();
        core.set_context(Some(plain.path()), t0);
        core.set_active(Some(("p".to_string(), "prs".to_string())), t0);
        assert!(core.tick(t0 + Duration::from_secs(1), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 1);
        assert_eq!(fetcher.calls[0].2.repo_root, None);

        // Move into a repository: debounce 1 s, then fetch under a new key.
        let t2 = t0 + Duration::from_secs(10);
        core.set_context(Some(repo.path()), t2);
        assert!(!core.tick(t2 + Duration::from_millis(500), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 1);
        assert!(core.tick(t2 + Duration::from_secs(1), &mut fetcher));
        assert_eq!(fetcher.calls.len(), 2);
        let expected_root = git::locate_worktree(repo.path()).unwrap().root;
        assert_eq!(
            fetcher.calls[1].2.repo_root.as_deref(),
            Some(expected_root.to_str().unwrap())
        );
        let guard = shared.lock().unwrap();
        assert_eq!(
            guard.entries.len(),
            2,
            "old cache entry stays for the old repo_root"
        );
        let new_key = ViewKey {
            plugin_id: "p".to_string(),
            view_id: "prs".to_string(),
            repo_root: Some(expected_root),
        };
        assert_eq!(
            guard.entries[&new_key]
                .view
                .as_ref()
                .map(|v| v.title.as_str()),
            Some("inside")
        );
        assert_eq!(guard.context_seq, 2);
    }

    fn write_logging_plugin(data_dir: &Path, log: &Path) -> PathBuf {
        let plugin_dir = data_dir.join("plugins/p");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let script = plugin_dir.join("plugin.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
log="$1"
echo start >> "$log"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1","plugin":{"id":"p","name":"P","version":"0.1.0"}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"v","title":"Row","groups":[]}}\n' "$id" ;;
    *'"command.execute"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"shutdown"'*)
      echo shutdown >> "$log"
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"; exit 0 ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        let manifest = plugin_dir.join("plugin.toml");
        std::fs::write(
            &manifest,
            format!(
                r#"[plugin]
id = "p"
name = "P"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "View"

[entrypoint]
command = "sh"
args = ["{}", "{}"]

[capabilities]
ui_contributions = true
project_actions = true
"#,
                script.display(),
                log.display()
            ),
        )
        .unwrap();
        manifest
    }

    fn log_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn write_v2_plugin(data_dir: &Path, id: &str, view: Option<&str>) {
        let dir = data_dir.join("plugins").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = format!(
            r#"[plugin]
id = "{id}"
name = "Test"
version = "0.1.0"
api_version = "2"

[entrypoint]
command = "sh"
args = ["-c", "exit 1"]

[capabilities]
ui_contributions = true
"#
        );
        if let Some(view) = view {
            manifest.push_str(&format!(
                "\n[[plugin.views]]\nid = \"{view}\"\ntitle = \"View\"\n"
            ));
        }
        std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    }

    #[test]
    fn runtime_fetcher_retries_init_and_rebuilds_host_on_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let db_path = data_dir.join("database.sqlite");
        let mut fetcher = RuntimeFetcher::new(data_dir.to_path_buf(), db_path.clone());

        // No plugins installed: the init error must not be cached forever.
        let err = fetcher
            .fetch("p", "v", &ViewContext::default())
            .expect_err("no plugins yet");
        assert!(err.contains("no plugins"), "{err}");

        write_v2_plugin(data_dir, "p", Some("v"));
        let err = fetcher
            .fetch("p", "v", &ViewContext::default())
            .expect_err("script exits before initialize");
        assert!(
            !err.contains("no plugins"),
            "host build retried after the earlier failure: {err}"
        );

        // Disabling the plugin in the DB is only observed after rebuild.
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        db.plugin_repo().set_enabled("p", false).unwrap();
        drop(db);
        let stale = fetcher
            .fetch("p", "v", &ViewContext::default())
            .expect_err("cached host still tries to start the plugin");
        assert!(!stale.contains("not enabled"), "{stale}");
        fetcher.reload();
        let rebuilt = fetcher
            .fetch("p", "v", &ViewContext::default())
            .expect_err("rebuilt host sees the disabled plugin");
        assert!(rebuilt.contains("not enabled"), "{rebuilt}");
    }

    #[test]
    fn reload_catalog_keeps_unchanged_host_and_shuts_down_before_rebuild() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let log = data_dir.join("events.log");
        let manifest = write_logging_plugin(data_dir, &log);
        let mut fetcher =
            RuntimeFetcher::new(data_dir.to_path_buf(), data_dir.join("database.sqlite"));
        let context = ViewContext::default();
        fetcher.fetch("p", "v", &context).expect("first fetch");
        assert_eq!(log_lines(&log), ["start"]);

        fetcher.reload();
        fetcher
            .fetch("p", "v", &context)
            .expect("unchanged host keeps plugins running");
        assert_eq!(
            log_lines(&log),
            ["start"],
            "an unchanged fingerprint must not rebuild or restart the plugin"
        );

        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!("{text}\n# manifest edit\n")).unwrap();
        fetcher.reload();
        assert_eq!(
            log_lines(&log),
            ["start", "shutdown"],
            "a changed fingerprint stops running plugins via graceful shutdown"
        );
        fetcher.fetch("p", "v", &context).expect("rebuilt fetch");
        assert_eq!(log_lines(&log), ["start", "shutdown", "start"]);
    }

    #[test]
    fn binary_change_triggers_host_rebuild() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugin_dir = data_dir.join("plugins/p");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let bin_dir = data_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let binary_name = "rex-test-fingerprint-plugin";
        let script = bin_dir.join(binary_name);
        let log = data_dir.join("events.log");
        let script_body = |extra: &str| {
            format!(
                r#"#!/bin/sh
echo start >> "{}"
{}
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"api_version":"1","plugin":{{"id":"p","name":"P","version":"0.1.0"}}}}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"v","title":"Row","groups":[]}}}}\n' "$id" ;;
    *'"shutdown"'*)
      echo shutdown >> "{}"
      printf '{{"jsonrpc":"2.0","id":%s,"result":null}}\n' "$id"; exit 0 ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"unknown"}}}}\n' "$id" ;;
  esac
done
"#,
                log.display(),
                extra,
                log.display()
            )
        };
        std::fs::write(&script, script_body("")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        struct PathGuard(Option<std::ffi::OsString>);
        impl Drop for PathGuard {
            fn drop(&mut self) {
                // SAFETY: this test prepends its own bin dir and restores PATH.
                unsafe {
                    match &self.0 {
                        Some(path) => std::env::set_var("PATH", path),
                        None => std::env::remove_var("PATH"),
                    }
                }
            }
        }
        let old_path = std::env::var_os("PATH");
        let new_path = match &old_path {
            Some(path) => format!("{}:{}", bin_dir.display(), path.to_string_lossy()),
            None => bin_dir.display().to_string(),
        };
        let _path_guard = {
            // SAFETY: only this test prepends a bin dir; prior entries stay.
            unsafe { std::env::set_var("PATH", &new_path) };
            PathGuard(old_path)
        };
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!(
                r#"[plugin]
id = "p"
name = "P"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "View"

[entrypoint]
command = "{}"

[capabilities]
ui_contributions = true
"#,
                binary_name
            ),
        )
        .unwrap();
        let mut fetcher =
            RuntimeFetcher::new(data_dir.to_path_buf(), data_dir.join("database.sqlite"));
        let context = ViewContext::default();
        fetcher.fetch("p", "v", &context).expect("first fetch");
        assert_eq!(log_lines(&log), ["start"]);

        // Replace the plugin binary with different content/size: the host
        // fingerprint (binary path + mtime + size) must notice and rebuild.
        std::fs::write(&script, script_body("# binary changed")).unwrap();
        fetcher.reload();
        fetcher.fetch("p", "v", &context).expect("rebuilt fetch");
        assert_eq!(log_lines(&log), ["start", "shutdown", "start"]);
    }

    #[test]
    fn rebuild_does_not_reset_restart_backoff() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugin_dir = data_dir.join("plugins/flaky");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let script = plugin_dir.join("plugin.sh");
        let state = plugin_dir.join("ran");
        let log = data_dir.join("starts.log");
        std::fs::write(
            &script,
            r#"#!/bin/sh
state="$1"
log="$2"
echo start >> "$log"
if [ -f "$state" ]; then first=0; else : > "$state"; first=1; fi
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      if [ "$first" = 1 ]; then exit 1; fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1","plugin":{"id":"flaky","name":"Flaky","version":"0.1.0"}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"v","title":"Recovered","groups":[]}}\n' "$id" ;;
    *'"shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"; exit 0 ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        let manifest = plugin_dir.join("plugin.toml");
        std::fs::write(
            &manifest,
            format!(
                r#"[plugin]
id = "flaky"
name = "Flaky"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "Recovered"

[entrypoint]
command = "sh"
args = ["{}", "{}", "{}"]

[capabilities]
ui_contributions = true
"#,
                script.display(),
                state.display(),
                log.display()
            ),
        )
        .unwrap();
        let mut fetcher =
            RuntimeFetcher::new(data_dir.to_path_buf(), data_dir.join("database.sqlite"));
        let context = ViewContext::default();
        let first = fetcher
            .fetch("flaky", "v", &context)
            .expect_err("first start fails");
        assert!(first.contains("plugin start failed"), "{first}");
        assert_eq!(log_lines(&log), ["start"]);

        // Force a rebuild by editing the manifest; the backoff lives in the
        // worker, so the fresh host must still wait out the 1 s delay.
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!("{text}\n# rebuilt\n")).unwrap();
        fetcher.reload();
        let during_backoff = fetcher
            .fetch("flaky", "v", &context)
            .expect_err("rebuild keeps the restart backoff");
        assert!(during_backoff.contains("plugin failed"), "{during_backoff}");
        assert_eq!(log_lines(&log), ["start"], "no new process during backoff");

        std::thread::sleep(Duration::from_millis(1100));
        let view = fetcher
            .fetch("flaky", "v", &context)
            .expect("restart after backoff succeeds");
        assert_eq!(view.title, "Recovered");
        assert_eq!(log_lines(&log), ["start", "start"]);
    }

    struct EnvRestore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            // SAFETY: callers hold the test module's env lock.
            unsafe { std::env::set_var(key, value) };
            Self { key, previous }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            // SAFETY: callers hold the test module's env lock.
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    #[test]
    fn production_host_enforces_env_passthrough_approval_entries() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = "REX_TEST_PANEL_PASSTHROUGH";
        let _restore = EnvRestore::set(name, "approved-secret");

        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugin_dir = data_dir.join("plugins/envp");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let script = plugin_dir.join("plugin.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
name="$1"
val=$(printenv "$name" || true)
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1","plugin":{"id":"envp","name":"Env","version":"0.1.0"}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"v","title":"env=[%s]","groups":[]}}\n' "$id" "$val" ;;
    *'"shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"; exit 0 ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!(
                r#"env_passthrough = ["{name}"]

[plugin]
id = "envp"
name = "Env"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "Env"

[entrypoint]
command = "sh"
args = ["{}", "{name}"]

[capabilities]
ui_contributions = true
"#,
                script.display()
            ),
        )
        .unwrap();

        let db_path = data_dir.join("database.sqlite");
        let mut fetcher = RuntimeFetcher::new(data_dir.to_path_buf(), db_path.clone());
        let context = ViewContext::default();
        let unapproved = fetcher.fetch("envp", "v", &context).expect("fetch");
        assert_eq!(
            unapproved.title, "env=[]",
            "no approval entry means no passthrough env"
        );
        let error = unapproved.error_text.as_deref().unwrap_or("");
        assert!(
            error.contains("env not approved: run `rex-explorer plugin enable envp`"),
            "unapproved env must be visible in the error line: {error:?}"
        );

        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        crate::plugin_cmd::approve_env_passthrough(&db, "envp", &[name.to_string()]).unwrap();
        drop(db);
        fetcher.reload();
        let approved = fetcher.fetch("envp", "v", &context).expect("fetch");
        assert_eq!(approved.title, "env=[approved-secret]");
        assert_eq!(approved.error_text, None);
    }

    #[test]
    fn relative_entrypoint_paths_resolve_against_the_plugin_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_dir = tmp.path().join("plugins/p");
        let bin_dir = plugin_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script = bin_dir.join("plugin.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        assert_eq!(
            resolve_plugin_binary("bin/plugin.sh", &plugin_dir),
            Some(script.clone())
        );
        assert_eq!(resolve_plugin_binary("bin/missing.sh", &plugin_dir), None);
        assert_eq!(
            resolve_plugin_binary(&script.to_string_lossy(), &plugin_dir),
            Some(script)
        );
    }

    #[test]
    fn failed_fetch_keeps_the_env_not_approved_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugin_dir = data_dir.join("plugins/envfail");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let script = plugin_dir.join("plugin.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1","plugin":{"id":"envfail","name":"EnvFail","version":"0.1.0"}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"backend exploded"}}\n' "$id" ;;
    *'"shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"; exit 0 ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!(
                r#"env_passthrough = ["REX_TEST_PANEL_UNAPPROVED"]

[plugin]
id = "envfail"
name = "EnvFail"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "View"

[entrypoint]
command = "sh"
args = ["{}"]

[capabilities]
ui_contributions = true
"#,
                script.display()
            ),
        )
        .unwrap();
        let mut fetcher =
            RuntimeFetcher::new(data_dir.to_path_buf(), data_dir.join("database.sqlite"));
        let error = fetcher
            .fetch("envfail", "v", &ViewContext::default())
            .expect_err("fetch must fail");
        assert!(
            error.contains("env not approved: run `rex-explorer plugin enable envfail`"),
            "failed fetch keeps the approval hint: {error:?}"
        );
        assert!(error.contains("backend exploded"), "{error:?}");
    }

    #[test]
    fn failed_plugin_restarts_with_backoff_and_stale_reports_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugin_dir = data_dir.join("plugins/flaky");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let script = plugin_dir.join("plugin.sh");
        let state = plugin_dir.join("ran");
        std::fs::write(
            &script,
            r#"#!/bin/sh
state="$1"
if [ -f "$state" ]; then first=0; else : > "$state"; first=1; fi
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*)
      if [ "$first" = 1 ]; then exit 1; fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1","plugin":{"id":"flaky","name":"Flaky","version":"0.1.0"}}}\n' "$id" ;;
    *'"ui.get_view"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"v","title":"Recovered","groups":[]}}\n' "$id" ;;
    *'"shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"; exit 0 ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!(
                r#"[plugin]
id = "flaky"
name = "Flaky"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "v"
title = "Recovered"

[entrypoint]
command = "sh"
args = ["{}", "{}"]

[capabilities]
ui_contributions = true
"#,
                script.display(),
                state.display()
            ),
        )
        .unwrap();
        let mut fetcher =
            RuntimeFetcher::new(data_dir.to_path_buf(), data_dir.join("database.sqlite"));
        let first = fetcher
            .fetch("flaky", "v", &ViewContext::default())
            .expect_err("first start fails");
        assert!(first.contains("plugin start failed"), "{first}");
        let during_backoff = fetcher
            .fetch("flaky", "v", &ViewContext::default())
            .expect_err("backoff still reports the failure");
        assert!(
            during_backoff.contains("plugin failed"),
            "stale line carries the failure: {during_backoff}"
        );
        std::thread::sleep(Duration::from_millis(1100));
        let view = fetcher
            .fetch("flaky", "v", &ViewContext::default())
            .expect("restart after backoff succeeds");
        assert_eq!(view.title, "Recovered");
    }

    #[test]
    fn action_worker_rebuilds_host_on_reload_catalog() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        write_v2_plugin(data_dir, "p", Some("v"));
        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        let worker = PluginActionWorker::spawn(
            data_dir.to_path_buf(),
            data_dir.join("database.sqlite"),
            wake_tx,
        );
        let args = ViewActionArgs {
            view_id: "v".to_string(),
            row_id: None,
            action_id: "act".to_string(),
            input_value: None,
            choice_id: None,
            context: ViewContext::default(),
        };
        let wait = |worker: &PluginActionWorker| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(done) = worker.try_recv() {
                    return done;
                }
                assert!(Instant::now() < deadline, "action worker timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(worker.submit(PluginActionJob {
            plugin_id: "p".to_string(),
            args: args.clone(),
        }));
        let first = wait(&worker);
        assert!(
            first.result.is_err(),
            "script exits before initialize: {:?}",
            first.result
        );
        assert!(
            !first.result.as_ref().unwrap_err().contains("not enabled"),
            "{:?}",
            first.result
        );
        let mut db = Database::open(&data_dir.join("database.sqlite")).unwrap();
        db.migrate().unwrap();
        db.plugin_repo().set_enabled("p", false).unwrap();
        drop(db);
        worker.reload_catalog();
        assert!(worker.submit(PluginActionJob {
            plugin_id: "p".to_string(),
            args,
        }));
        let second = wait(&worker);
        assert!(
            second.result.as_ref().unwrap_err().contains("not enabled"),
            "{:?}",
            second.result
        );
    }

    #[test]
    fn action_worker_keeps_host_on_unchanged_reload_and_rebuilds_when_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let log = data_dir.join("events.log");
        let manifest = write_logging_plugin(data_dir, &log);
        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        let worker = PluginActionWorker::spawn(
            data_dir.to_path_buf(),
            data_dir.join("database.sqlite"),
            wake_tx,
        );
        let args = ViewActionArgs {
            view_id: "v".to_string(),
            row_id: None,
            action_id: "act".to_string(),
            input_value: None,
            choice_id: None,
            context: ViewContext::default(),
        };
        let wait = |worker: &PluginActionWorker| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(done) = worker.try_recv() {
                    return done;
                }
                assert!(Instant::now() < deadline, "action worker timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let submit = |worker: &PluginActionWorker| {
            assert!(worker.submit(PluginActionJob {
                plugin_id: "p".to_string(),
                args: args.clone(),
            }));
            wait(worker)
        };
        assert!(submit(&worker).result.is_ok());
        assert_eq!(log_lines(&log), ["start"]);

        worker.reload_catalog();
        assert!(submit(&worker).result.is_ok());
        assert_eq!(
            log_lines(&log),
            ["start"],
            "unchanged reload keeps the action host and process"
        );

        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!("{text}\n# edited\n")).unwrap();
        worker.reload_catalog();
        assert!(submit(&worker).result.is_ok());
        assert_eq!(log_lines(&log), ["start", "shutdown", "start"]);
    }

    #[test]
    fn installed_views_lists_only_enabled_v2_manifests() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugins_dir = data_dir.join("plugins");
        std::fs::create_dir_all(plugins_dir.join("gh")).unwrap();
        std::fs::create_dir_all(plugins_dir.join("old")).unwrap();
        std::fs::write(
            plugins_dir.join("gh/plugin.toml"),
            r#"[plugin]
id = "gh"
name = "GitHub"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "gh.prs"
title = "Pull Requests"

[[plugin.views]]
id = "gh.issues"
title = "Issues"
refresh_secs = 45

[entrypoint]
command = "rex-explorer-plugin-gh"
"#,
        )
        .unwrap();
        std::fs::write(
            plugins_dir.join("old/plugin.toml"),
            r#"[plugin]
id = "old"
name = "Old"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-old"
"#,
        )
        .unwrap();
        let db_path = data_dir.join("database.sqlite");
        let views = installed_views(data_dir, &db_path);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].plugin_id, "gh");
        assert_eq!(views[0].declaration.id, "gh.prs");
        assert_eq!(views[0].declaration.refresh_secs, 120);
        assert_eq!(views[1].declaration.id, "gh.issues");
        assert_eq!(views[1].declaration.refresh_secs, 45);

        // Disabling the plugin hides its views.
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        db.plugin_repo().set_enabled("gh", false).unwrap();
        drop(db);
        assert!(installed_views(data_dir, &db_path).is_empty());
    }

    #[test]
    fn scan_installed_lists_disabled_plugins_and_missing_env() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugins_dir = data_dir.join("plugins");
        std::fs::create_dir_all(plugins_dir.join("gh")).unwrap();
        std::fs::create_dir_all(plugins_dir.join("zeta")).unwrap();
        std::fs::write(
            plugins_dir.join("gh/plugin.toml"),
            r#"env_passthrough = ["GH_TOKEN", "GITHUB_TOKEN"]

[plugin]
id = "gh"
name = "GitHub"
version = "0.23.0"
api_version = "2"

[[plugin.views]]
id = "gh.prs"
title = "Pull Requests"

[entrypoint]
command = "rex-explorer-plugin-gh"
"#,
        )
        .unwrap();
        std::fs::write(
            plugins_dir.join("zeta/plugin.toml"),
            r#"[plugin]
id = "zeta"
name = "Zeta"
version = "1.0.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-zeta"
"#,
        )
        .unwrap();
        let db_path = data_dir.join("database.sqlite");
        let (views, installed) = scan_installed(data_dir, &db_path);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].plugin_id, "gh");
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].id, "gh");
        assert_eq!(installed[0].version, "0.23.0");
        assert!(installed[0].valid && installed[0].enabled);
        assert_eq!(
            installed[0].missing_env,
            vec!["GH_TOKEN".to_string(), "GITHUB_TOKEN".to_string()]
        );
        assert_eq!(installed[1].id, "zeta");
        assert!(installed[1].valid && installed[1].enabled);

        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        db.plugin_repo().set_enabled("zeta", false).unwrap();
        crate::plugin_cmd::approve_env_passthrough(&db, "gh", &["GH_TOKEN".to_string()]).unwrap();
        drop(db);
        let (_, installed) = scan_installed(data_dir, &db_path);
        assert_eq!(installed.len(), 2, "disabled plugins stay listed");
        assert!(installed[1].valid && !installed[1].enabled);
        assert_eq!(
            installed[0].missing_env,
            vec!["GITHUB_TOKEN".to_string()],
            "only unapproved names are missing"
        );
    }
}
