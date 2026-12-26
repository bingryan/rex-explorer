use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::capability::{Capability, methods};
use rex_explorer_plugin_api::contribution::{
    ActionContribution, Contribution, ContributionType, FactContribution, MAX_ACTIONS_PER_PLUGIN,
    SectionContribution, validate_contributions,
};
use rex_explorer_plugin_api::manifest::{
    HOST_API_VERSION, HOST_NAME, HOST_VERSION, Manifest, is_valid_env_passthrough_name,
};
use rex_explorer_plugin_api::protocol::{HostInfo, InitializeParams, InitializeResult};
use rex_explorer_plugin_api::ui::RenderOutput;
use rex_explorer_plugin_api::view::{View, ViewActionArgs};
use serde_json::{Value, json};
use tracing::warn;

use crate::discovery::discover_plugins;
use crate::error::{Result, RuntimeError};
use crate::lifecycle::{Lifecycle, PluginState};
use crate::permissions::{CapabilityCheckError, PermissionPolicy};
use crate::process::{ProcessHost, SpawnConfig};
use crate::rpc::{RpcConnection, RpcOptions};

/// Default per-plugin budget for one fact/section collection call (V3 §12:
/// "插件调用 | 独立超时（如 2s），超时即空贡献").
pub const DEFAULT_CONTRIBUTION_TIMEOUT: Duration = Duration::from_secs(2);

/// A single plugin may contribute at most this many facts per collection call;
/// the excess is dropped with a warning (budget cap, V3 §8.1).
pub const MAX_FACTS_PER_PLUGIN: usize = 32;
/// A single plugin may contribute at most this many sections per collection call.
pub const MAX_SECTIONS_PER_PLUGIN: usize = 32;
/// Timeout for one `ui.get_view` background refresh.
pub const VIEW_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Timeout for one v2 view action (`command.execute` may perform network writes).
pub const VIEW_ACTION_TIMEOUT: Duration = Duration::from_secs(60);
/// Environment variable carrying the plugin's private data directory.
pub const PLUGIN_DATA_DIR_ENV: &str = "REX_EXPLORER_PLUGIN_DATA_DIR";

/// Private data directory for a plugin under the host data root.
pub fn plugin_data_dir(root: &Path, plugin_id: &str) -> PathBuf {
    root.join("plugin-data").join(plugin_id)
}

/// Move the legacy `<root>/plugins/<id>/data` directory once when the new
/// `<root>/plugin-data/<id>` location does not exist yet.
pub fn migrate_legacy_plugin_data(root: &Path, plugin_id: &str) -> std::io::Result<()> {
    let legacy = root.join("plugins").join(plugin_id).join("data");
    let new_dir = plugin_data_dir(root, plugin_id);
    if new_dir.exists() {
        if legacy.exists() {
            warn!(
                legacy = %legacy.display(),
                new_dir = %new_dir.display(),
                "leaving legacy plugin data in place; new data directory already exists"
            );
        }
        return Ok(());
    }
    if !legacy.exists() {
        return Ok(());
    }
    if let Some(parent) = new_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&legacy, &new_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Create the plugin's private data directory (mode 0700) before spawning.
pub fn prepare_plugin_data_dir(root: &Path, plugin_id: &str) -> std::io::Result<PathBuf> {
    migrate_legacy_plugin_data(root, plugin_id)?;
    let data_dir = plugin_data_dir(root, plugin_id);
    std::fs::create_dir_all(&data_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(data_dir)
}

#[derive(Debug, Clone)]
pub struct PluginTimeouts {
    pub initialize: Duration,
    pub shutdown: Duration,
    pub default_request: Duration,
    /// Per-plugin budget for `get_facts` / `get_sections`; a timeout yields an
    /// empty contribution and never fails the plugin.
    pub contribution: Duration,
}

impl Default for PluginTimeouts {
    fn default() -> Self {
        Self {
            initialize: Duration::from_secs(30),
            shutdown: Duration::from_secs(10),
            default_request: Duration::from_secs(10),
            contribution: DEFAULT_CONTRIBUTION_TIMEOUT,
        }
    }
}

pub struct ManagedPlugin {
    pub manifest: Manifest,
    pub plugin_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub lifecycle: Lifecycle,
    pub process: Option<ProcessHost>,
    pub subscriptions: HashSet<String>,
}

pub struct PluginManager {
    plugins: HashMap<String, ManagedPlugin>,
    failures: Vec<DiscoveryFailure>,
    policy: PermissionPolicy,
    timeouts: PluginTimeouts,
    /// Per-plugin overrides for [`PluginTimeouts::contribution`].
    contribution_timeouts: HashMap<String, Duration>,
    rpc_options: RpcOptions,
    env: Vec<(String, String)>,
    /// Per-plugin approved `env_passthrough` names. `None` leaves passthrough
    /// unrestricted (library/test default); production hosts call
    /// [`require_env_approval`](Self::require_env_approval) and set per-plugin
    /// entries so manifest changes cannot pass new names without re-approval.
    approved_env: Option<HashMap<String, HashSet<String>>>,
    /// Host application-data root; when set, each plugin process receives
    /// `REX_EXPLORER_PLUGIN_DATA_DIR=<root>/plugin-data/<id>`.
    data_root: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct DiscoveryFailure {
    pub plugin_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub error: String,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginManager {
    pub fn new() -> Self {
        Self {
            plugins: HashMap::new(),
            failures: Vec::new(),
            policy: PermissionPolicy::auto_approve(),
            timeouts: PluginTimeouts::default(),
            contribution_timeouts: HashMap::new(),
            rpc_options: RpcOptions::default(),
            env: Vec::new(),
            approved_env: None,
            data_root: None,
        }
    }

    pub fn with_policy(policy: PermissionPolicy) -> Self {
        Self {
            plugins: HashMap::new(),
            failures: Vec::new(),
            policy,
            timeouts: PluginTimeouts::default(),
            contribution_timeouts: HashMap::new(),
            rpc_options: RpcOptions::default(),
            env: Vec::new(),
            approved_env: None,
            data_root: None,
        }
    }

    pub fn with_timeouts(mut self, timeouts: PluginTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// Per-plugin override for the fact/section collection budget. Falls back
    /// to [`PluginTimeouts::contribution`].
    pub fn with_contribution_timeout(
        mut self,
        plugin_id: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        self.contribution_timeouts.insert(plugin_id.into(), timeout);
        self
    }

    fn contribution_timeout(&self, plugin_id: &str) -> Duration {
        self.contribution_timeouts
            .get(plugin_id)
            .copied()
            .unwrap_or(self.timeouts.contribution)
    }

    pub fn with_rpc_options(mut self, options: RpcOptions) -> Self {
        self.rpc_options = options;
        self
    }

    /// Environment overrides applied to every spawned plugin process.
    /// Later values win over the inherited allowlisted environment.
    pub fn with_plugin_data_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.data_root = Some(root.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Switch the manager into approval-enforced mode even when no per-plugin
    /// entries exist: plugins without an entry receive no `env_passthrough`.
    pub fn require_env_approval(mut self) -> Self {
        self.approved_env.get_or_insert_with(HashMap::new);
        self
    }

    /// Restrict `env_passthrough` for `plugin_id` to the names approved by the
    /// user (intersection with the manifest's current declaration). Calling
    /// this at least once switches the manager to approval-enforced mode.
    pub fn with_approved_env_passthrough(
        mut self,
        plugin_id: impl Into<String>,
        names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.approved_env.get_or_insert_with(HashMap::new).insert(
            plugin_id.into(),
            names.into_iter().map(Into::into).collect(),
        );
        self
    }

    /// Scans plugins_dir; valid manifests registered at state Validated; invalid recorded in failures() (not registered). Returns number registered.
    pub fn discover(&mut self, plugins_dir: &Path) -> usize {
        let mut registered = 0;
        for entry in discover_plugins(plugins_dir) {
            match entry.outcome {
                Ok(manifest) => {
                    let id = manifest.plugin.id.clone();
                    self.plugins.insert(
                        id,
                        ManagedPlugin {
                            manifest,
                            plugin_dir: entry.plugin_dir,
                            manifest_path: entry.manifest_path,
                            lifecycle: {
                                let mut lifecycle = Lifecycle::new();
                                let _ = lifecycle.validated();
                                lifecycle
                            },
                            process: None,
                            subscriptions: HashSet::new(),
                        },
                    );
                    registered += 1;
                }
                Err(error) => {
                    self.failures.push(DiscoveryFailure {
                        plugin_dir: entry.plugin_dir,
                        manifest_path: entry.manifest_path,
                        error: error.to_string(),
                    });
                }
            }
        }
        registered
    }

    pub fn failures(&self) -> &[DiscoveryFailure] {
        &self.failures
    }

    pub fn plugins(&self) -> Vec<&ManagedPlugin> {
        let mut plugins: Vec<&ManagedPlugin> = self.plugins.values().collect();
        plugins.sort_by(|a, b| a.manifest.plugin.id.cmp(&b.manifest.plugin.id));
        plugins
    }

    pub fn get(&self, plugin_id: &str) -> Option<&ManagedPlugin> {
        self.plugins.get(plugin_id)
    }

    pub fn state(&self, plugin_id: &str) -> Option<&PluginState> {
        self.plugins.get(plugin_id).map(|p| p.lifecycle.state())
    }

    /// Spawn process (SpawnConfig::from_entrypoint, cwd = plugin_dir), initialize handshake (check result.api_version == "1"),
    /// -> Active. Any failure: state Failed(msg), process killed if spawned, returns Err — never panics.
    /// Only plugins in Validated (or Discovered, which is validated first) state may start.
    pub async fn start(&mut self, plugin_id: &str) -> Result<()> {
        let extra_env = self.env.clone();
        let approved_env = self.approved_env.clone();
        let plugin_data_root = self.data_root.clone();
        let plugin = self.plugins.get_mut(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;

        match plugin.lifecycle.state() {
            PluginState::Validated => {}
            PluginState::Discovered => {
                if let Err(error) = plugin.lifecycle.validated() {
                    return Err(RuntimeError::PluginUnavailable(error.to_string()));
                }
            }
            other => {
                return Err(RuntimeError::PluginUnavailable(format!(
                    "plugin {plugin_id} cannot start from state {}",
                    other.label()
                )));
            }
        }

        if !self.policy.check_start(plugin_id) {
            plugin.lifecycle.fail("start denied by permission policy");
            return Err(RuntimeError::CapabilityDenied(format!(
                "start denied for plugin {plugin_id}"
            )));
        }

        let initialize_timeout = self.timeouts.initialize;
        let rpc_options = self.rpc_options.clone();
        let mut config = SpawnConfig::from_entrypoint(&plugin.manifest.entrypoint)
            .with_cwd(&plugin.plugin_dir)
            .with_plugin_id(plugin_id);
        // Manifest-declared env passthrough: copied from the host into this
        // plugin's process only. Names were validated at discovery; the check
        // is repeated defensively. Values are never logged.
        for name in &plugin.manifest.env_passthrough {
            if !is_valid_env_passthrough_name(name) {
                warn!(%plugin_id, name = %name, "skipping invalid env_passthrough name");
                continue;
            }
            if let Some(approved) = &approved_env
                && !approved
                    .get(plugin_id)
                    .is_some_and(|names| names.contains(name))
            {
                warn!(
                    %plugin_id,
                    name = %name,
                    "skipping env_passthrough name not approved by install/enable"
                );
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                config = config.with_env(name, value);
            }
        }
        if let Some(root) = plugin_data_root {
            match prepare_plugin_data_dir(&root, plugin_id) {
                Ok(data_dir) => {
                    config = config
                        .with_env(PLUGIN_DATA_DIR_ENV, data_dir.to_string_lossy().to_string());
                }
                Err(error) => {
                    let message = format!("cannot prepare plugin data directory: {error}");
                    plugin.lifecycle.fail(message.clone());
                    return Err(RuntimeError::PluginUnavailable(message));
                }
            }
        }
        for (key, value) in extra_env {
            config = config.with_env(key, value);
        }

        let mut process = match ProcessHost::spawn(&config, rpc_options).await {
            Ok(process) => process,
            Err(error) => {
                plugin.lifecycle.fail(error.to_string());
                return Err(error);
            }
        };

        if let Err(error) = plugin.lifecycle.started() {
            let _ = process.kill().await;
            plugin.lifecycle.fail(error.to_string());
            return Err(RuntimeError::PluginUnavailable(error.to_string()));
        }

        let params = InitializeParams {
            api_version: HOST_API_VERSION.to_string(),
            host: HostInfo {
                name: HOST_NAME.to_string(),
                version: HOST_VERSION.to_string(),
            },
        };
        let params_value = match serde_json::to_value(&params) {
            Ok(value) => value,
            Err(error) => {
                let _ = process.kill().await;
                let message = format!("failed to encode initialize params: {error}");
                plugin.lifecycle.fail(message.clone());
                return Err(RuntimeError::Protocol(message));
            }
        };

        let response = match process
            .rpc()
            .request_with_timeout(methods::INITIALIZE, params_value, initialize_timeout)
            .await
        {
            Ok(response) => response,
            Err(error) => {
                let _ = process.kill().await;
                plugin.lifecycle.fail(error.to_string());
                return Err(error);
            }
        };

        match serde_json::from_value::<InitializeResult>(response) {
            Ok(result) if result.api_version == HOST_API_VERSION => {}
            Ok(result) => {
                let _ = process.kill().await;
                let message = format!(
                    "incompatible initialize api_version: {} (host supports {HOST_API_VERSION})",
                    result.api_version
                );
                plugin.lifecycle.fail(message.clone());
                return Err(RuntimeError::Protocol(message));
            }
            Err(error) => {
                let _ = process.kill().await;
                let message = format!("invalid initialize response: {error}");
                plugin.lifecycle.fail(message.clone());
                return Err(RuntimeError::Protocol(message));
            }
        }

        if let Err(error) = plugin
            .lifecycle
            .initialized()
            .and_then(|()| plugin.lifecycle.activated())
        {
            let _ = process.kill().await;
            plugin.lifecycle.fail(error.to_string());
            return Err(RuntimeError::PluginUnavailable(error.to_string()));
        }

        plugin.process = Some(process);
        Ok(())
    }

    /// Restarts a plugin from Failed: kills any leftover process, clears its
    /// event subscriptions, resets it to Validated, then starts it again.
    pub async fn restart(&mut self, plugin_id: &str) -> Result<()> {
        let plugin = self.plugins.get_mut(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;
        if let Some(mut process) = plugin.process.take() {
            let _ = process.kill().await;
        }
        plugin.subscriptions.clear();
        plugin
            .lifecycle
            .reset_to_validated()
            .map_err(|error| RuntimeError::PluginUnavailable(error.to_string()))?;
        self.start(plugin_id).await
    }

    /// Starts every plugin currently in Validated state (sorted by id); failures do not stop the loop.
    pub async fn start_all(&mut self) -> Vec<(String, Result<()>)> {
        let ids: Vec<String> = self
            .plugins()
            .into_iter()
            .filter(|plugin| matches!(plugin.lifecycle.state(), PluginState::Validated))
            .map(|plugin| plugin.manifest.plugin.id.clone())
            .collect();
        let mut results = Vec::with_capacity(ids.len());
        for id in ids {
            let outcome = self.start(&id).await;
            results.push((id, outcome));
        }
        results
    }

    /// Sends shutdown (ignore errors), kills process, state Stopped.
    /// Already Stopped -> Ok (idempotent, no-op). Failed plugins keep their Failed state (process killed if any) and return Ok.
    pub async fn stop(&mut self, plugin_id: &str) -> Result<()> {
        let timeout = self.timeouts.shutdown;
        self.stop_with_timeout(plugin_id, timeout).await
    }

    async fn stop_with_timeout(&mut self, plugin_id: &str, timeout: Duration) -> Result<()> {
        let plugin = self.plugins.get_mut(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;
        match plugin.lifecycle.state() {
            PluginState::Stopped => return Ok(()),
            PluginState::Failed(_) => {
                if let Some(mut process) = plugin.process.take() {
                    let _ = process
                        .rpc()
                        .request_with_timeout(methods::SHUTDOWN, serde_json::json!({}), timeout)
                        .await;
                    let _ = process.kill().await;
                }
                return Ok(());
            }
            _ => {}
        }

        if let Some(mut process) = plugin.process.take() {
            let _ = process
                .rpc()
                .request_with_timeout(methods::SHUTDOWN, serde_json::json!({}), timeout)
                .await;
            let _ = process.kill().await;
        }

        if let Err(error) = plugin.lifecycle.stopped() {
            return Err(RuntimeError::PluginUnavailable(error.to_string()));
        }
        Ok(())
    }

    /// Stops every plugin under one overall deadline (the configured shutdown
    /// timeout, 10 s by default) instead of N × timeout for hung plugins.
    pub async fn stop_all(&mut self) {
        let ids: Vec<String> = self
            .plugins()
            .into_iter()
            .map(|plugin| plugin.manifest.plugin.id.clone())
            .collect();
        let deadline = Instant::now() + self.timeouts.shutdown;
        for id in ids {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = self.stop_with_timeout(&id, remaining).await;
        }
    }

    /// Requires state Active (else PluginUnavailable); policy.check_call on manifest (capability denied / unknown method);
    /// for command.execute also requires confirmation hook true. Dispatches over RpcConnection using default_request timeout.
    /// Transport failures (timeout, closed connection, strikes exhausted) mark the plugin Failed and kill its process.
    pub async fn call(&mut self, plugin_id: &str, method: &str, params: Value) -> Result<Value> {
        self.ensure_active_and_allowed(plugin_id, method)?;
        if method == methods::COMMAND_EXECUTE {
            let plugin = self.plugins.get(plugin_id).ok_or_else(|| {
                RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
            })?;
            self.policy
                .check_command_execute(&plugin.manifest, &params)
                .map_err(map_check_error)?;
        }
        let timeout = self.timeouts.default_request;
        self.request_via_rpc(plugin_id, method, params, timeout)
            .await
    }

    /// Whether the plugin's manifest grants `capability` (false for unknown
    /// plugins). Host-side effect validation uses this for `pane_launch`.
    pub fn capability_granted(&self, plugin_id: &str, capability: Capability) -> bool {
        self.plugins
            .get(plugin_id)
            .is_some_and(|plugin| plugin.manifest.capabilities.has(capability))
    }

    /// The manifest of a managed plugin, for host-side effect validation.
    pub fn manifest(&self, plugin_id: &str) -> Option<&Manifest> {
        self.plugins.get(plugin_id).map(|plugin| &plugin.manifest)
    }

    /// Calls one v2 view (`ui.get_view {view_id, context}`), validates and
    /// truncates the result to host limits.
    ///
    /// A timeout or transport failure yields an error for the caller to show
    /// as stale; unlike `ui.render`/collection calls, a timeout does not
    /// fail the plugin (a slow network refresh must not kill it). A closed
    /// connection or strike exhaustion still fails the plugin.
    pub async fn fetch_view(
        &mut self,
        plugin_id: &str,
        view_id: &str,
        context: Value,
        timeout: Option<Duration>,
    ) -> Result<View> {
        self.ensure_active_and_allowed(plugin_id, methods::UI_GET_VIEW)?;
        let declared = self
            .plugins
            .get(plugin_id)
            .is_some_and(|plugin| plugin.manifest.plugin.views.iter().any(|v| v.id == view_id));
        if !declared {
            return Err(RuntimeError::Protocol(format!(
                "plugin {plugin_id} does not declare view {view_id}"
            )));
        }
        let context = if context.is_null() {
            json!({})
        } else {
            context
        };
        let params = json!({ "view_id": view_id, "context": context });
        let rpc = self.acquire_rpc(plugin_id).await?;
        let timeout = timeout.unwrap_or(VIEW_FETCH_TIMEOUT);
        let result = match rpc
            .request_with_timeout(methods::UI_GET_VIEW, params, timeout)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                if matches!(error, RuntimeError::Closed | RuntimeError::TooManyStrikes) {
                    self.fail_plugin(plugin_id, error.to_string()).await;
                }
                return Err(error);
            }
        };
        let mut view: View = serde_json::from_value(result)
            .map_err(|error| RuntimeError::Protocol(format!("invalid view payload: {error}")))?;
        if view.id != view_id {
            return Err(RuntimeError::Protocol(format!(
                "ui.get_view returned view id {:?}, expected {view_id:?}",
                view.id
            )));
        }
        for warning in view.apply_limits() {
            warn!(%plugin_id, %view_id, "{}", warning);
        }
        Ok(view)
    }

    /// Runs one v2 view action: `command.execute` with
    /// `{command_id: action_id, args: {view_id, row_id?, action_id,
    /// input_value?, choice_id?, context}}` and the 60 s action timeout.
    ///
    /// Capability and the permission policy's confirmation hook still apply,
    /// exactly as for any other `command.execute`.
    pub async fn execute_view_action(
        &mut self,
        plugin_id: &str,
        args: &ViewActionArgs,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        self.ensure_active_and_allowed(plugin_id, methods::COMMAND_EXECUTE)?;
        let params = json!({
            "command_id": args.action_id,
            "args": serde_json::to_value(args).map_err(|error| {
                RuntimeError::Protocol(format!("failed to encode view action args: {error}"))
            })?,
        });
        let plugin = self.plugins.get(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;
        self.policy
            .check_command_execute(&plugin.manifest, &params)
            .map_err(map_check_error)?;
        let timeout = timeout.unwrap_or(VIEW_ACTION_TIMEOUT);
        self.request_via_rpc(plugin_id, methods::COMMAND_EXECUTE, params, timeout)
            .await
    }

    /// Requires state Active and capability ui_contributions. Calls ui.get_contributions with `{}`,
    /// validates the returned contributions, and returns them. Invalid payloads yield Protocol without failing the plugin.
    pub async fn fetch_contributions(&mut self, plugin_id: &str) -> Result<Vec<Contribution>> {
        self.ensure_active_and_allowed(plugin_id, methods::UI_GET_CONTRIBUTIONS)?;
        let timeout = self.timeouts.default_request;
        let result = self
            .request_via_rpc(plugin_id, methods::UI_GET_CONTRIBUTIONS, json!({}), timeout)
            .await?;
        let contributions = result
            .as_object()
            .and_then(|object| object.get("contributions"))
            .cloned()
            .ok_or_else(|| {
                RuntimeError::Protocol(
                    "ui.get_contributions result must be an object with a contributions array"
                        .to_string(),
                )
            })?;
        let parsed: Vec<Contribution> = serde_json::from_value(contributions).map_err(|error| {
            RuntimeError::Protocol(format!("invalid contributions payload: {error}"))
        })?;
        validate_contributions(&parsed).map_err(|error| {
            RuntimeError::Protocol(format!("invalid contributions payload: {error}"))
        })?;
        Ok(parsed)
    }

    /// Requires state Active and capability ui_contributions. Calls ui.render with
    /// `{contribution_id, project_id?, context}` and parses/validates the RenderOutput.
    /// Invalid payloads yield Protocol without failing the plugin.
    pub async fn render(
        &mut self,
        plugin_id: &str,
        contribution_id: &str,
        project_id: Option<&str>,
        context: Value,
    ) -> Result<RenderOutput> {
        self.ensure_active_and_allowed(plugin_id, methods::UI_RENDER)?;
        let context = if context.is_null() {
            json!({})
        } else {
            context
        };
        let mut params = serde_json::Map::new();
        params.insert(
            "contribution_id".to_string(),
            Value::String(contribution_id.to_string()),
        );
        if let Some(project_id) = project_id {
            params.insert(
                "project_id".to_string(),
                Value::String(project_id.to_string()),
            );
        }
        params.insert("context".to_string(), context);
        let timeout = self.timeouts.default_request;
        let result = self
            .request_via_rpc(
                plugin_id,
                methods::UI_RENDER,
                Value::Object(params),
                timeout,
            )
            .await?;
        RenderOutput::from_json(result)
            .map_err(|error| RuntimeError::Protocol(format!("invalid render payload: {error}")))
    }

    /// Collects `FactContribution`s for one project from every Active plugin
    /// that declares `[plugin.contributions] facts` (V3 §8.1/§8.3).
    ///
    /// Each plugin gets its own budget ([`PluginTimeouts::contribution`] or the
    /// [`with_contribution_timeout`](Self::with_contribution_timeout) override).
    /// A timeout, transport error, or invalid payload yields no facts for that
    /// plugin plus a warning — the collection itself always succeeds, and other
    /// plugins' facts are unaffected (Review Focus 3).
    ///
    /// Result is sorted by priority (ascending) then contribution id.
    pub async fn collect_facts(&mut self, context: &ContributionContext) -> Vec<FactContribution> {
        self.collect_facts_for(std::slice::from_ref(context), None)
            .await
            .pop()
            .unwrap_or_default()
    }

    /// Batch form of [`collect_facts`](Self::collect_facts): one result list per
    /// context, index-aligned. Each plugin is asked once per project inside a
    /// single per-plugin budget, so `list --facts` costs at most one budget
    /// window per plugin (not one per plugin × project). `total_budget` (when
    /// given) caps the whole pass; plugins reached after it expires contribute
    /// nothing.
    pub async fn collect_facts_for(
        &mut self,
        contexts: &[ContributionContext],
        total_budget: Option<Duration>,
    ) -> Vec<Vec<FactContribution>> {
        let ids = self.declaring_plugins(|contributions| !contributions.facts.is_empty());
        let payloads = self
            .collect_from_plugins(&ids, methods::GET_FACTS, "facts", contexts, total_budget)
            .await;
        payloads
            .into_iter()
            .map(|items| {
                let mut accepted: Vec<FactContribution> = Vec::new();
                for item in items {
                    match serde_json::from_value::<FactContribution>(item) {
                        Ok(fact) => match fact.validate() {
                            Ok(()) => accepted.push(fact),
                            Err(error) => {
                                warn!(%error, "dropping invalid fact contribution")
                            }
                        },
                        Err(error) => {
                            warn!(%error, "dropping malformed fact contribution")
                        }
                    }
                }
                sort_by_priority(&mut accepted, |f| (f.priority, f.id.as_str()));
                accepted
            })
            .collect()
    }

    /// Collects `SectionContribution`s for one project from every Active plugin
    /// that declares `[plugin.contributions] sections` (V3 §8.1/§8.3).
    ///
    /// Same per-plugin budget and failure isolation as [`collect_facts`](Self::collect_facts).
    /// Result is sorted by priority (ascending) then contribution id.
    pub async fn collect_sections(
        &mut self,
        context: &ContributionContext,
    ) -> Vec<SectionContribution> {
        let ids = self.declaring_plugins(|contributions| !contributions.sections.is_empty());
        let mut payloads = self
            .collect_from_plugins(
                &ids,
                methods::GET_SECTIONS,
                "sections",
                std::slice::from_ref(context),
                None,
            )
            .await;
        let mut out: Vec<SectionContribution> = Vec::new();
        for item in payloads.pop().unwrap_or_default() {
            match serde_json::from_value::<SectionContribution>(item) {
                Ok(section) => match section.validate() {
                    Ok(()) => out.push(section),
                    Err(error) => warn!(%error, "dropping invalid section contribution"),
                },
                Err(error) => warn!(%error, "dropping malformed section contribution"),
            }
        }
        sort_by_priority(&mut out, |s| (s.priority, s.id.as_str()));
        out
    }

    /// Runs one palette action through the plugin that declared it: a
    /// `command.execute` with `command_id` and the caller's params (V3 §8.1).
    ///
    /// The confirmation hook in the permission policy still applies, exactly
    /// as for any other `command.execute` call — this method adds routing,
    /// not authority.
    pub async fn execute_action(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        params: Value,
    ) -> Result<Value> {
        let mut params = match params {
            Value::Object(map) => map,
            _ => {
                return Err(RuntimeError::Protocol(
                    "command.execute params must be an object".to_string(),
                ));
            }
        };
        params.insert(
            "command_id".to_string(),
            Value::String(command_id.to_string()),
        );
        self.call(plugin_id, methods::COMMAND_EXECUTE, Value::Object(params))
            .await
    }

    /// Collects the palette actions every Active plugin declares, one
    /// `ActionContribution` per declared id (V3 §8.1: actions land in the
    /// command palette, not on a page).
    ///
    /// Same per-plugin budget and failure isolation as
    /// [`collect_sections`](Self::collect_sections). The declarations come
    /// from `ui.get_contributions` (the only place a plugin publishes an
    /// action title); the tool method that runs one is `command.execute`.
    /// Non-action contributions are ignored, so a plugin may declare both.
    /// Result is sorted by priority (ascending) then id.
    pub async fn collect_actions(&mut self) -> Vec<ActionContribution> {
        let ids = self.declaring_plugins(|contributions| !contributions.actions.is_empty());
        let mut out: Vec<ActionContribution> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for plugin_id in ids {
            let mut per_plugin = 0usize;
            let declared: HashSet<String> = self
                .plugins
                .get(&plugin_id)
                .map(|plugin| plugin.manifest.contributions().actions.clone())
                .unwrap_or_default()
                .into_iter()
                .collect();
            let items = match self.fetch_contributions(&plugin_id).await {
                Ok(items) => items,
                Err(error) => {
                    warn!(%plugin_id, %error, "skipping action collection");
                    continue;
                }
            };
            for item in items {
                if item.kind != ContributionType::Action {
                    continue;
                }
                // The manifest is the plugin's declaration of what it serves;
                // a title for an id it never declared would fail on execute.
                if !declared.contains(item.id.as_str()) {
                    warn!(
                        %plugin_id,
                        id = %item.id,
                        "dropping action contribution the manifest does not declare"
                    );
                    continue;
                }
                if per_plugin >= MAX_ACTIONS_PER_PLUGIN {
                    warn!(
                        %plugin_id,
                        cap = MAX_ACTIONS_PER_PLUGIN,
                        "dropping actions beyond the per-plugin budget"
                    );
                    break;
                }
                let action = ActionContribution {
                    id: item.id.clone(),
                    title: item.title.clone(),
                    priority: item.priority,
                    plugin_id: plugin_id.clone(),
                };
                match action.validate() {
                    Ok(()) => {}
                    Err(error) => {
                        warn!(%error, "dropping invalid action contribution");
                        continue;
                    }
                }
                // Two plugins may declare the same action id; the first wins
                // (plugins are visited in id order) so the palette lists it
                // once and the row keeps a working target.
                if !seen.insert(action.id.clone()) {
                    warn!(id = %action.id, "dropping duplicate action contribution");
                    continue;
                }
                per_plugin += 1;
                out.push(action);
            }
        }
        sort_by_priority(&mut out, |a| (a.priority, a.id.as_str()));
        out
    }

    /// Ids of the plugins currently managed (sorted).
    pub fn plugin_ids(&self) -> Vec<String> {
        self.plugins()
            .into_iter()
            .map(|plugin| plugin.manifest.plugin.id.clone())
            .collect()
    }

    /// Shared collection loop. Plugin-outer so each plugin is asked once per
    /// context inside a single budget; any failure skips that plugin's
    /// remaining contexts (empty contribution) without touching other plugins.
    /// Returns the raw `<field>` array per context, budget-truncated.
    async fn collect_from_plugins(
        &mut self,
        plugin_ids: &[String],
        method: &str,
        field: &str,
        contexts: &[ContributionContext],
        total_budget: Option<Duration>,
    ) -> Vec<Vec<Value>> {
        let batch_deadline = total_budget.map(|budget| Instant::now() + budget);
        let mut out: Vec<Vec<Value>> = vec![Vec::new(); contexts.len()];
        for plugin_id in plugin_ids {
            if batch_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                warn!(
                    %plugin_id,
                    method,
                    "collection budget exhausted; skipping remaining plugins"
                );
                break;
            }
            let timeout = self.contribution_timeout(plugin_id);
            let deadline = Instant::now() + timeout;
            if let Err(error) = self.ensure_active_and_allowed(plugin_id, method) {
                warn!(%plugin_id, %error, "skipping contribution collection");
                continue;
            }
            let rpc = match self.acquire_rpc(plugin_id).await {
                Ok(rpc) => rpc,
                Err(error) => {
                    warn!(%plugin_id, %error, "skipping contribution collection");
                    continue;
                }
            };
            for (index, context) in contexts.iter().enumerate() {
                let mut remaining = deadline.saturating_duration_since(Instant::now());
                if let Some(batch_deadline) = batch_deadline {
                    remaining =
                        remaining.min(batch_deadline.saturating_duration_since(Instant::now()));
                }
                if remaining.is_zero() {
                    warn!(
                        %plugin_id,
                        method,
                        timeout_ms = timeout.as_millis() as u64,
                        "plugin contribution budget exhausted; using empty contribution"
                    );
                    break;
                }
                match rpc
                    .request_with_timeout(method, context.to_params(), remaining)
                    .await
                {
                    Ok(value) => {
                        let mut items = contribution_array(&value, field);
                        // Per-plugin budget: one plugin can never flood a row/section list.
                        let cap = if field == "facts" {
                            MAX_FACTS_PER_PLUGIN
                        } else {
                            MAX_SECTIONS_PER_PLUGIN
                        };
                        if items.len() > cap {
                            warn!(
                                %plugin_id,
                                count = items.len(),
                                cap,
                                "dropping {} beyond per-plugin budget",
                                field
                            );
                            items.truncate(cap);
                        }
                        out[index].extend(items);
                    }
                    Err(RuntimeError::Timeout(_)) => {
                        warn!(
                            %plugin_id,
                            method,
                            timeout_ms = timeout.as_millis() as u64,
                            "plugin contribution timed out; using empty contribution"
                        );
                        break;
                    }
                    Err(error) => {
                        if matches!(error, RuntimeError::Closed | RuntimeError::TooManyStrikes) {
                            self.fail_plugin(plugin_id, error.to_string()).await;
                        }
                        warn!(
                            %plugin_id,
                            %error,
                            "plugin contribution failed; using empty contribution"
                        );
                        break;
                    }
                }
            }
        }
        out
    }

    /// Sorted plugin ids whose manifest declares contributions matching `predicate`.
    fn declaring_plugins(
        &self,
        predicate: impl Fn(&rex_explorer_plugin_api::manifest::ManifestContributions) -> bool,
    ) -> Vec<String> {
        self.plugins()
            .into_iter()
            .filter(|plugin| {
                plugin.lifecycle.state().is_active() && predicate(plugin.manifest.contributions())
            })
            .map(|plugin| plugin.manifest.plugin.id.clone())
            .collect()
    }

    fn ensure_active_and_allowed(&self, plugin_id: &str, method: &str) -> Result<()> {
        let plugin = self.plugins.get(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;
        if !plugin.lifecycle.state().is_active() {
            return Err(RuntimeError::PluginUnavailable(format!(
                "plugin {plugin_id} is not active (state: {})",
                plugin.lifecycle.state().label()
            )));
        }
        self.policy
            .check_call(&plugin.manifest, method)
            .map_err(map_check_error)
    }

    async fn acquire_rpc(&mut self, plugin_id: &str) -> Result<RpcConnection> {
        let plugin = self.plugins.get_mut(plugin_id).ok_or_else(|| {
            RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
        })?;
        let reason = match plugin.process.as_mut() {
            None => Some(format!("plugin {plugin_id} has no running process")),
            Some(process) => {
                if let Some(close) = process.rpc().close_reason() {
                    Some(format!("connection closed: {close:?}"))
                } else {
                    match process.try_wait() {
                        Ok(Some(status)) => Some(format!("process exited: {status}")),
                        Ok(None) => None,
                        Err(error) => Some(format!("process health check failed: {error}")),
                    }
                }
            }
        };
        if let Some(reason) = reason {
            if let Some(mut process) = plugin.process.take() {
                let _ = process.kill().await;
            }
            plugin.lifecycle.fail(reason.clone());
            return Err(RuntimeError::PluginUnavailable(reason));
        }
        Ok(plugin
            .process
            .as_ref()
            .expect("process checked above")
            .rpc()
            .clone())
    }

    async fn request_via_rpc(
        &mut self,
        plugin_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let rpc = self.acquire_rpc(plugin_id).await?;
        match rpc.request_with_timeout(method, params, timeout).await {
            Ok(value) => Ok(value),
            Err(error) => {
                if matches!(
                    error,
                    RuntimeError::Timeout(_) | RuntimeError::Closed | RuntimeError::TooManyStrikes
                ) {
                    if matches!(error, RuntimeError::Timeout(_)) {
                        rpc.close();
                    }
                    self.fail_plugin(plugin_id, error.to_string()).await;
                }
                Err(error)
            }
        }
    }

    async fn fail_plugin(&mut self, plugin_id: &str, reason: String) {
        if let Some(plugin) = self.plugins.get_mut(plugin_id) {
            if let Some(mut process) = plugin.process.take() {
                let _ = process.kill().await;
            }
            plugin.lifecycle.fail(reason);
        }
    }

    /// Capability check lifecycle_hooks, sends event.subscribe RPC, stores events in subscriptions on success.
    pub async fn subscribe(&mut self, plugin_id: &str, events: &[String]) -> Result<()> {
        let rpc = {
            let plugin = self.plugins.get_mut(plugin_id).ok_or_else(|| {
                RuntimeError::PluginUnavailable(format!("unknown plugin: {plugin_id}"))
            })?;
            if !plugin.lifecycle.state().is_active() {
                return Err(RuntimeError::PluginUnavailable(format!(
                    "plugin {plugin_id} is not active (state: {})",
                    plugin.lifecycle.state().label()
                )));
            }
            self.policy
                .check_call(&plugin.manifest, methods::EVENT_SUBSCRIBE)
                .map_err(map_check_error)?;
            let Some(process) = plugin.process.as_ref() else {
                return Err(RuntimeError::PluginUnavailable(format!(
                    "plugin {plugin_id} has no running process"
                )));
            };
            process.rpc().clone()
        };
        let request_timeout = self.timeouts.default_request;
        match rpc
            .request_with_timeout(
                methods::EVENT_SUBSCRIBE,
                serde_json::json!({ "events": events }),
                request_timeout,
            )
            .await
        {
            Ok(_) => {
                if let Some(plugin) = self.plugins.get_mut(plugin_id) {
                    for event in events {
                        plugin.subscriptions.insert(event.clone());
                    }
                }
                Ok(())
            }
            Err(error) => {
                if matches!(
                    error,
                    RuntimeError::Timeout(_) | RuntimeError::Closed | RuntimeError::TooManyStrikes
                ) {
                    if matches!(error, RuntimeError::Timeout(_)) {
                        rpc.close();
                    }
                    self.fail_plugin(plugin_id, error.to_string()).await;
                }
                Err(error)
            }
        }
    }

    /// Sends `event` notification {event, data} to every Active plugin subscribed to `event`. Failures logged, ignored.
    pub async fn emit_event(&self, event: &str, data: Value) {
        for plugin in self.plugins.values() {
            if !plugin.lifecycle.state().is_active() || !plugin.subscriptions.contains(event) {
                continue;
            }
            let Some(process) = plugin.process.as_ref() else {
                continue;
            };
            let payload = serde_json::json!({ "event": event, "data": data });
            if let Err(error) = process.rpc().notify(methods::EVENT_NOTIFICATION, payload) {
                warn!(
                    plugin_id = %plugin.manifest.plugin.id,
                    %error,
                    "failed to deliver event notification"
                );
            }
        }
    }

    /// Reaps plugins whose connection closed or process exited: state -> Failed(reason).
    pub async fn check_health(&mut self) {
        for plugin in self.plugins.values_mut() {
            if !matches!(
                plugin.lifecycle.state(),
                PluginState::Started | PluginState::Initialized | PluginState::Active
            ) {
                continue;
            }
            let failure = {
                let Some(process) = plugin.process.as_mut() else {
                    plugin.lifecycle.fail("plugin has no running process");
                    continue;
                };
                if let Some(reason) = process.rpc().close_reason() {
                    let _ = process.kill().await;
                    Some(format!("connection closed: {reason:?}"))
                } else {
                    match process.try_wait() {
                        Ok(Some(status)) => {
                            let _ = process.kill().await;
                            Some(format!("process exited: {status}"))
                        }
                        Ok(None) => None,
                        Err(error) => {
                            let _ = process.kill().await;
                            Some(format!("process health check failed: {error}"))
                        }
                    }
                }
            };
            if let Some(reason) = failure {
                plugin.lifecycle.fail(reason);
            }
        }
    }
}

/// Project scope passed to `get_facts` / `get_sections` (V3 §8.1). Empty
/// `project_id` means "registry-wide, no project selected".
#[derive(Debug, Clone, Default)]
pub struct ContributionContext {
    pub project_id: Option<String>,
    pub name: Option<String>,
    pub root_path: Option<String>,
}

impl ContributionContext {
    /// `{ project_id?, context: { name?, root_path? } }`; absent values are
    /// omitted so a plugin can distinguish "unset" from "empty".
    fn to_params(&self) -> Value {
        let mut object = serde_json::Map::new();
        if let Some(project_id) = &self.project_id {
            object.insert("project_id".to_string(), Value::String(project_id.clone()));
        }
        let mut context = serde_json::Map::new();
        if let Some(name) = &self.name {
            context.insert("name".to_string(), Value::String(name.clone()));
        }
        if let Some(root_path) = &self.root_path {
            context.insert("root_path".to_string(), Value::String(root_path.clone()));
        }
        object.insert("context".to_string(), Value::Object(context));
        Value::Object(object)
    }
}

/// Pulls the contribution array out of `{ "<field>": [...] }`. A missing or
/// non-array field yields an empty list (a plugin contributing nothing is valid).
fn contribution_array(result: &Value, field: &str) -> Vec<Value> {
    result
        .get(field)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Stable ordering: priority ascending, then contribution id. Equal
/// priorities therefore resolve identically on every run.
fn sort_by_priority<T>(items: &mut [T], key: impl Fn(&T) -> (i64, &str)) {
    items.sort_by(|a, b| {
        let (a_priority, a_id) = key(a);
        let (b_priority, b_id) = key(b);
        a_priority.cmp(&b_priority).then_with(|| a_id.cmp(b_id))
    });
}

fn map_check_error(error: CapabilityCheckError) -> RuntimeError {
    match error {
        CapabilityCheckError::CapabilityDenied {
            plugin_id,
            method,
            required,
        } => RuntimeError::CapabilityDenied(format!(
            "plugin {plugin_id} lacks capability {} required by {method}",
            required.as_str()
        )),
        CapabilityCheckError::UnknownMethod(method) => RuntimeError::UnknownMethod(method),
    }
}
