use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, validate_manifest_file,
};
use rex_explorer_storage::{Database, PluginRecord};
use serde::Serialize;

use crate::{Format, PluginCommands};

/// Environment override for bundled plugin directories (path-list separated).
pub const BUNDLED_PLUGINS_DIR_ENV: &str = "REX_EXPLORER_BUNDLED_PLUGINS_DIR";

/// Environment opt-out from automatic bundled plugin upgrades.
pub const PLUGIN_NO_SYNC_ENV: &str = "REX_EXPLORER_PLUGIN_NO_SYNC";

const SYNC_LOCK_FILE: &str = ".sync.lock";
const SYNC_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a discovered plugin directory came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginOrigin {
    User,
    Bundled,
    /// A user copy that was automatically replaced by a newer bundled copy.
    BundledOverUser,
}

impl PluginOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bundled => "bundled",
            Self::BundledOverUser => "bundled-over-user",
        }
    }
}

/// A scanned plugin directory with its resolved location and origin.
#[derive(Debug, Clone)]
pub struct ScannedPlugin {
    pub entry: PluginListEntry,
    pub plugin_dir: PathBuf,
    pub origin: PluginOrigin,
    dir_name: String,
}

/// One discovered plugin directory in `plugin list` output (locked JSON shape).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PluginListEntry {
    pub id: String,
    pub manifest_path: String,
    pub status: String,
    pub enabled: bool,
    pub name: Option<String>,
    pub version: Option<String>,
    pub api_version: Option<String>,
    pub error: Option<String>,
    pub origin: PluginOrigin,
}

/// `plugin info` JSON output (locked shape).
#[derive(Debug, Serialize)]
pub struct PluginInfoOutput {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub entrypoint: Entrypoint,
    pub capabilities: Capabilities,
    pub permissions: Permissions,
    pub views: Vec<rex_explorer_plugin_api::view::ViewDeclaration>,
    pub env_passthrough: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_passthrough_unapproved: Vec<String>,
    pub manifest_path: String,
    pub enabled: bool,
}

/// `plugin validate` JSON output (locked shape).
#[derive(Debug, Serialize)]
pub struct ValidateOutput {
    pub valid: bool,
    pub manifest: Option<Manifest>,
    pub error: Option<String>,
}

/// Bundled plugin directories to scan in addition to the user plugins directory.
/// `REX_EXPLORER_BUNDLED_PLUGINS_DIR` overrides detection (split like `PATH`).
/// Otherwise uses a `plugins` directory shipped next to the executable (and
/// macOS app Resources/plugins when present).
pub fn bundled_plugins_dirs() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var(BUNDLED_PLUGINS_DIR_ENV) {
        let dirs: Vec<PathBuf> = std::env::split_paths(&raw)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        if !dirs.is_empty() {
            return dirs;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    bundled_dirs_for_exe(&exe)
}

fn bundled_dirs_for_path(exe: &Path, dirs: &mut Vec<PathBuf>) {
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    let sibling = exe_dir.join("plugins");
    if sibling.is_dir() && !dirs.contains(&sibling) {
        dirs.push(sibling);
    }
    if let Some(parent) = exe_dir.parent() {
        let installed = parent.join("plugins");
        if installed.is_dir() && !dirs.contains(&installed) {
            dirs.push(installed);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(parent) = exe_dir.parent() {
        let resources = parent.join("Resources").join("plugins");
        if resources.is_dir() && !dirs.contains(&resources) {
            dirs.push(resources);
        }
    }
}

/// Bundled plugin directories relative to an executable path: `plugins/` next
/// to the executable (`<exe>/plugins`), the installed layout's top-level
/// `plugins/` beside `bin/` (`<dest>/plugins` for `<dest>/bin/rex-explorer`),
/// and macOS app Resources when present.
fn bundled_dirs_for_exe(exe: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // `current_exe()` may be the `~/.local/bin` symlink (macOS), so probe the
    // real target's layout first and keep the invoked path as a fallback.
    if let Ok(canonical) = std::fs::canonicalize(exe) {
        bundled_dirs_for_path(&canonical, &mut dirs);
    }
    bundled_dirs_for_path(exe, &mut dirs);
    dirs
}

fn scan_one_dir(plugins_dir: &Path, origin: PluginOrigin) -> Vec<ScannedPlugin> {
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if name.starts_with('.') || is_upgrade_backup_name(&name) {
                return None;
            }
            Some((name, e.path()))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    dirs.into_iter()
        .filter_map(|(dir_name, dir)| {
            let manifest_path = dir.join("plugin.toml");
            if !manifest_path.is_file() {
                return None;
            }
            let manifest_path_str = manifest_path.display().to_string();
            let entry = match validate_manifest_file(&manifest_path) {
                Ok(manifest) => PluginListEntry {
                    id: manifest.plugin.id,
                    manifest_path: manifest_path_str,
                    status: "valid".to_string(),
                    enabled: true,
                    name: Some(manifest.plugin.name),
                    version: Some(manifest.plugin.version),
                    api_version: Some(manifest.plugin.api_version),
                    error: None,
                    origin,
                },
                Err(err) => PluginListEntry {
                    id: dir_name.clone(),
                    manifest_path: manifest_path_str,
                    status: "invalid".to_string(),
                    enabled: false,
                    name: None,
                    version: None,
                    api_version: None,
                    error: Some(err.to_string()),
                    origin,
                },
            };
            Some(ScannedPlugin {
                entry,
                plugin_dir: dir,
                origin,
                dir_name,
            })
        })
        .collect()
}

/// Scan user and bundled plugin directories. User-installed plugins shadow
/// bundled plugins with the same plugin id; later bundled dirs shadow earlier
/// ones. Results are sorted by immediate directory name.
pub fn scan_catalog(plugins_dir: &Path, bundled_dirs: &[PathBuf]) -> Vec<ScannedPlugin> {
    let mut scanned: Vec<ScannedPlugin> = Vec::new();
    let mut bundled_versions: BTreeMap<String, String> = BTreeMap::new();
    let mut sources: Vec<(&Path, PluginOrigin)> = bundled_dirs
        .iter()
        .map(|dir| (dir.as_path(), PluginOrigin::Bundled))
        .collect();
    sources.push((plugins_dir, PluginOrigin::User));

    for (dir, origin) in sources {
        for plugin in scan_one_dir(dir, origin) {
            if origin == PluginOrigin::Bundled
                && plugin.entry.status == "valid"
                && let Some(version) = &plugin.entry.version
            {
                bundled_versions.insert(plugin.entry.id.clone(), version.clone());
            }
            if let Some(existing) = scanned
                .iter_mut()
                .find(|existing| existing.entry.id == plugin.entry.id)
            {
                *existing = plugin;
            } else {
                scanned.push(plugin);
            }
        }
    }
    for plugin in &mut scanned {
        if plugin.origin == PluginOrigin::User
            && plugin.entry.status == "valid"
            && let Some(version) = plugin.entry.version.as_deref()
            && bundled_versions
                .get(&plugin.entry.id)
                .is_some_and(|bundled| bundled == version)
            && upgrade_backup_exists(plugins_dir, &plugin.entry.id)
        {
            plugin.origin = PluginOrigin::BundledOverUser;
            plugin.entry.origin = PluginOrigin::BundledOverUser;
        }
    }
    scanned.sort_by(|a, b| {
        a.dir_name
            .cmp(&b.dir_name)
            .then_with(|| a.entry.id.cmp(&b.entry.id))
            .then_with(|| match (a.origin, b.origin) {
                (PluginOrigin::User | PluginOrigin::BundledOverUser, PluginOrigin::Bundled) => {
                    std::cmp::Ordering::Less
                }
                (PluginOrigin::Bundled, PluginOrigin::User | PluginOrigin::BundledOverUser) => {
                    std::cmp::Ordering::Greater
                }
                _ => std::cmp::Ordering::Equal,
            })
    });
    scanned
}

fn catalog_entries(scanned: Vec<ScannedPlugin>) -> Vec<PluginListEntry> {
    scanned.into_iter().map(|plugin| plugin.entry).collect()
}

/// Scan `<plugins_dir>/*/plugin.toml` (user directory only), sorted by immediate
/// directory name. Missing plugins dir yields an empty list.
pub fn scan(plugins_dir: &Path) -> Vec<PluginListEntry> {
    catalog_entries(scan_catalog(plugins_dir, &[]))
}

pub(crate) fn scan_all_entries(plugins_dir: &Path) -> Vec<PluginListEntry> {
    catalog_entries(scan_catalog(plugins_dir, &bundled_plugins_dirs()))
}

/// Parse `<id>.upgraded-<timestamp>[-<slot>]`, the rollback copies kept beside
/// a replaced user plugin. They are not plugins. Returns None for anything
/// that is not one of those backup directory names.
fn parse_upgrade_backup_name(name: &str) -> Option<(&str, u64, u32)> {
    let (id, rest) = name.rsplit_once(".upgraded-")?;
    if id.is_empty() || id.starts_with('.') || id.contains(['/', '\\']) {
        return None;
    }
    let mut parts = rest.split('-');
    let timestamp_text = parts.next()?;
    if timestamp_text.is_empty() || !timestamp_text.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let timestamp: u64 = timestamp_text.parse().ok()?;
    let slot: u32 = match parts.next() {
        Some(slot_text) => {
            if slot_text.is_empty() || !slot_text.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            slot_text.parse().ok()?
        }
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((id, timestamp, slot))
}

/// Whether a directory name is one of the `<id>.upgraded-<timestamp>` copies.
fn is_upgrade_backup_name(name: &str) -> bool {
    parse_upgrade_backup_name(name).is_some()
}

/// Backup directories for `id`, newest first.
fn upgrade_backups(plugins_dir: &Path, id: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut backups: Vec<(u64, u32, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let (backup_id, timestamp, slot) = parse_upgrade_backup_name(name.to_str()?)?;
            (backup_id == id).then(|| (timestamp, slot, entry.path()))
        })
        .collect();
    backups.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
    backups.into_iter().map(|(_, _, path)| path).collect()
}

fn upgrade_backup_exists(plugins_dir: &Path, id: &str) -> bool {
    !upgrade_backups(plugins_dir, id).is_empty()
}

fn remove_upgrade_backups(plugins_dir: &Path, id: &str) {
    for backup in upgrade_backups(plugins_dir, id) {
        let _ = std::fs::remove_dir_all(backup);
    }
}

/// Group all `<id>.upgraded-*` backup directories by id, newest first.
fn all_upgrade_backups(plugins_dir: &Path) -> BTreeMap<String, Vec<PathBuf>> {
    let mut by_id: BTreeMap<String, Vec<(u64, u32, PathBuf)>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return BTreeMap::new();
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some((id, timestamp, slot)) = name.to_str().and_then(parse_upgrade_backup_name) else {
            continue;
        };
        by_id
            .entry(id.to_string())
            .or_default()
            .push((timestamp, slot, entry.path()));
    }
    by_id
        .into_iter()
        .map(|(id, mut backups)| {
            backups.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
            (id, backups.into_iter().map(|(_, _, path)| path).collect())
        })
        .collect()
}

/// Undo the first half of an interrupted swap: when a plugin directory is
/// absent but a backup was left behind, put the newest backup back in place.
fn repair_stranded_upgrade_backups(plugins_dir: &Path) {
    for (id, backups) in all_upgrade_backups(plugins_dir) {
        let destination = plugins_dir.join(&id);
        if destination.exists() {
            continue;
        }
        if let Some(newest) = backups.into_iter().next() {
            let _ = std::fs::rename(newest, destination);
        }
    }
}

/// Keep only the two newest rollback copies per plugin id.
fn gc_upgrade_backups(plugins_dir: &Path) {
    for backups in all_upgrade_backups(plugins_dir).into_values() {
        for old in backups.into_iter().skip(2) {
            let _ = std::fs::remove_dir_all(old);
        }
    }
}

/// One notice produced by [`sync_bundled_upgrades`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeNote {
    Upgraded {
        id: String,
        from: String,
        to: String,
        backup: PathBuf,
    },
    EnvPassthroughApproved {
        id: String,
        names: Vec<String>,
    },
    Skipped {
        id: String,
        reason: String,
    },
}

impl UpgradeNote {
    pub fn is_skipped(&self) -> bool {
        matches!(self, Self::Skipped { .. })
    }
}

impl std::fmt::Display for UpgradeNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Upgraded {
                id,
                from,
                to,
                backup,
            } => write!(
                f,
                "upgraded plugin {id} {from} -> {to} (previous copy kept at {})",
                backup.display()
            ),
            Self::EnvPassthroughApproved { id, names } => {
                if names.is_empty() {
                    write!(f, "plugin {id} env_passthrough changed; approved: (none)")
                } else {
                    write!(
                        f,
                        "plugin {id} env_passthrough changed; approved: {}",
                        names.join(", ")
                    )
                }
            }
            Self::Skipped { id, reason } => write!(f, "skipped plugin {id}: {reason}"),
        }
    }
}

fn plugin_sync_disabled_by_env() -> bool {
    std::env::var(PLUGIN_NO_SYNC_ENV)
        .ok()
        .is_some_and(|value| !value.is_empty() && value != "0")
}

/// Print sync notes. Skipped notes repeat on every scan, so callers that run
/// frequently (the panel) pass `include_skipped = false`.
pub(crate) fn print_upgrade_notes(notes: &[UpgradeNote], include_skipped: bool) {
    for note in notes {
        if include_skipped || !note.is_skipped() {
            eprintln!("{note}");
        }
    }
}

fn semver_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = semver_part(parts.next()?)?;
    let minor = semver_part(parts.next()?)?;
    let patch = semver_part(parts.next()?)?;
    parts.next().is_none().then_some((major, minor, patch))
}

fn bundled_plugins_by_id(dirs: &[PathBuf]) -> BTreeMap<String, ScannedPlugin> {
    let mut map = BTreeMap::new();
    for dir in dirs {
        for plugin in scan_one_dir(dir, PluginOrigin::Bundled) {
            map.insert(plugin.entry.id.clone(), plugin);
        }
    }
    map
}

fn user_plugins_by_id(plugins_dir: &Path) -> BTreeMap<String, ScannedPlugin> {
    let mut map = BTreeMap::new();
    for plugin in scan_one_dir(plugins_dir, PluginOrigin::User) {
        map.insert(plugin.entry.id.clone(), plugin);
    }
    map
}

fn upgrade_backup_path(plugins_dir: &Path, id: &str) -> PathBuf {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut candidate = plugins_dir.join(format!("{id}.upgraded-{timestamp}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = plugins_dir.join(format!("{id}.upgraded-{timestamp}-{suffix}"));
        suffix += 1;
    }
    candidate
}

/// Move `destination` aside to `backup`, then move `staging` into
/// `destination`. If the second rename fails, restore the old copy so the
/// plugin id is never missing.
fn swap_staged_into_place_with(
    staging: &Path,
    destination: &Path,
    backup: &Path,
    rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    rename(destination, backup)?;
    if let Err(error) = rename(staging, destination) {
        if let Err(restore_error) = rename(backup, destination) {
            return Err(std::io::Error::new(
                error.kind(),
                format!(
                    "could not move {} into place: {error}; restoring {} failed: {restore_error}; the previous copy remains at {}",
                    staging.display(),
                    backup.display(),
                    backup.display()
                ),
            ));
        }
        return Err(error);
    }
    Ok(())
}

fn same_env_set(left: &[String], right: &[String]) -> bool {
    let left: HashSet<&str> = left.iter().map(String::as_str).collect();
    let right: HashSet<&str> = right.iter().map(String::as_str).collect();
    left == right
}

/// Upgrade user plugin copies when the matching bundled plugin has a newer
/// manifest version. Third-party plugins and copies whose manifest is invalid
/// are never touched; equal or newer user copies are left alone. The previous
/// user copy is kept as `<id>.upgraded-<timestamp>` for rollback.
///
/// Returns the notices for the caller; the sync itself is serialized with an
/// flock in `plugins_dir` so concurrent invocations wait and then no-op.
pub fn sync_bundled_upgrades(db: &Database, plugins_dir: &Path) -> Vec<UpgradeNote> {
    if plugin_sync_disabled_by_env() || !plugins_dir.is_dir() {
        return Vec::new();
    }
    let bundled_dirs = bundled_plugins_dirs();
    if bundled_dirs.is_empty() {
        return Vec::new();
    }
    let lock_path = plugins_dir.join(SYNC_LOCK_FILE);
    let Ok(_lock) = crate::lock::acquire(&lock_path, SYNC_LOCK_TIMEOUT) else {
        return Vec::new();
    };
    let Ok(canonical_plugins) = std::fs::canonicalize(plugins_dir) else {
        return Vec::new();
    };
    repair_stranded_upgrade_backups(&canonical_plugins);
    let bundled = bundled_plugins_by_id(&bundled_dirs);
    let user = user_plugins_by_id(plugins_dir);
    let mut notes = Vec::new();
    for (id, bundled_plugin) in &bundled {
        let Some(user_plugin) = user.get(id) else {
            continue;
        };
        if user_plugin.entry.status != "valid" {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: "user manifest is invalid".to_string(),
            });
            continue;
        }
        if bundled_plugin.entry.status != "valid" {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: "bundled manifest is invalid".to_string(),
            });
            continue;
        }
        let bundled_version_text = bundled_plugin.entry.version.as_deref().unwrap_or("");
        let user_version_text = user_plugin.entry.version.as_deref().unwrap_or("");
        let Some(bundled_version) = parse_semver(bundled_version_text) else {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("bundled version is not semver: {bundled_version_text}"),
            });
            continue;
        };
        let Some(user_version) = parse_semver(user_version_text) else {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("user version is not semver: {user_version_text}"),
            });
            continue;
        };
        if bundled_version <= user_version {
            continue;
        }
        let Ok(manifest) = validate_manifest_file(Path::new(&bundled_plugin.entry.manifest_path))
        else {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: "bundled manifest could not be read".to_string(),
            });
            continue;
        };
        let Ok(source) = std::fs::canonicalize(&bundled_plugin.plugin_dir) else {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: "bundled plugin directory could not be resolved".to_string(),
            });
            continue;
        };
        let data_root = plugins_dir.parent().unwrap_or(plugins_dir);
        if let Err(error) = rex_explorer_plugin_runtime::migrate_legacy_plugin_data(data_root, id) {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("could not migrate legacy plugin data: {error}"),
            });
            continue;
        }
        let staging = canonical_plugins.join(unique_staging_name("upgrading", id));
        if let Err(error) = copy_dir_recursive(&source, &staging) {
            let _ = std::fs::remove_dir_all(&staging);
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("could not stage bundled copy: {error}"),
            });
            continue;
        }
        let destination = canonical_plugins.join(&user_plugin.dir_name);
        let backup = upgrade_backup_path(&canonical_plugins, id);
        let swapped =
            swap_staged_into_place_with(&staging, &destination, &backup, &mut |from, to| {
                std::fs::rename(from, to)
            });
        if let Err(error) = swapped {
            let _ = std::fs::remove_dir_all(&staging);
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("could not replace user copy: {error}"),
            });
            continue;
        }
        notes.push(UpgradeNote::Upgraded {
            id: id.clone(),
            from: user_version_text.to_string(),
            to: bundled_version_text.to_string(),
            backup: backup.clone(),
        });
        // Record the new version before approving env names: plugin_settings
        // rows reference the plugin record, and a first-ever sync may not have
        // created one yet.
        if let Err(error) = sync_plugins(db, scan_all_entries(plugins_dir)) {
            notes.push(UpgradeNote::Skipped {
                id: id.clone(),
                reason: format!("upgrade applied but database sync failed: {error}"),
            });
            continue;
        }
        if !same_env_set(&approved_env_passthrough(db, id), &manifest.env_passthrough) {
            match approve_env_passthrough(db, id, &manifest.env_passthrough) {
                Ok(()) => notes.push(UpgradeNote::EnvPassthroughApproved {
                    id: id.clone(),
                    names: manifest.env_passthrough,
                }),
                Err(error) => notes.push(UpgradeNote::Skipped {
                    id: id.clone(),
                    reason: format!("upgrade applied but env approval failed: {error}"),
                }),
            }
        }
    }
    gc_upgrade_backups(&canonical_plugins);
    notes
}

#[derive(Debug, Serialize)]
struct ToggleOutput<'a> {
    id: &'a str,
    enabled: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    env_passthrough: Vec<String>,
}

/// Plugin-setting key holding the JSON list of approved `env_passthrough`
/// names captured at install or enable time.
pub(crate) const ENV_PASSTHROUGH_APPROVED_KEY: &str = "env_passthrough_approved";

/// Record the manifest's current `env_passthrough` names as approved.
pub(crate) fn approve_env_passthrough(
    db: &Database,
    plugin_id: &str,
    names: &[String],
) -> Result<()> {
    let value = serde_json::to_string(names)?;
    db.plugin_settings_repo()
        .set(plugin_id, ENV_PASSTHROUGH_APPROVED_KEY, &value)?;
    Ok(())
}

/// Names the user previously approved for this plugin (empty when none were
/// recorded, so a new or changed manifest passes nothing until re-approved).
pub(crate) fn approved_env_passthrough(db: &Database, plugin_id: &str) -> Vec<String> {
    db.plugin_settings_repo()
        .get(plugin_id, ENV_PASSTHROUGH_APPROVED_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

/// Sync valid discovered plugins into the `plugins` table, returning entries
/// with `enabled` merged from the database.
pub(crate) fn sync_plugins(
    db: &Database,
    entries: Vec<PluginListEntry>,
) -> Result<Vec<PluginListEntry>> {
    let now = chrono::Utc::now().to_rfc3339();
    let repo = db.plugin_repo();
    let mut synced = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if entry.status != "valid" {
            entry.enabled = false;
            synced.push(entry);
            continue;
        }
        let existing = repo.get(&entry.id)?;
        let enabled = existing.as_ref().map(|r| r.enabled).unwrap_or(true);
        let installed_at = existing
            .map(|r| r.installed_at)
            .unwrap_or_else(|| now.clone());
        let record = PluginRecord {
            id: entry.id.clone(),
            name: entry.name.clone().unwrap_or_default(),
            version: entry.version.clone().unwrap_or_default(),
            api_version: entry.api_version.clone().unwrap_or_default(),
            enabled,
            installed_at,
            updated_at: now.clone(),
        };
        repo.upsert(&record)?;
        entry.enabled = enabled;
        synced.push(entry);
    }
    Ok(synced)
}

fn list(db: &Database, plugins_dir: &Path, format: Format, no_sync: bool) -> Result<()> {
    if !no_sync {
        let notes = sync_bundled_upgrades(db, plugins_dir);
        print_upgrade_notes(&notes, true);
    }
    let entries = sync_plugins(db, scan_all_entries(plugins_dir))?;
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&entries)?),
        Format::Table => {
            for entry in &entries {
                let version = entry.version.as_deref().unwrap_or("-");
                let enabled = if entry.enabled { "enabled" } else { "disabled" };
                print!(
                    "{}  {}  {}  {}  {}",
                    entry.id,
                    version,
                    entry.status,
                    enabled,
                    entry.origin.as_str()
                );
                if let Some(err) = &entry.error {
                    print!("  {err}");
                }
                println!();
            }
        }
    }
    Ok(())
}

fn info(db: &Database, plugins_dir: &Path, id: &str, format: Format) -> Result<()> {
    let notes = sync_bundled_upgrades(db, plugins_dir);
    print_upgrade_notes(&notes, true);
    let entry = sync_plugins(db, scan_all_entries(plugins_dir))?
        .into_iter()
        .find(|e| e.id == id && e.status == "valid");
    let Some(entry) = entry else {
        anyhow::bail!("plugin not found: {id}");
    };
    let manifest = validate_manifest_file(Path::new(&entry.manifest_path))
        .map_err(|e| anyhow::anyhow!("plugin not found: {id} ({e})"))?;

    let approved_env = approved_env_passthrough(db, &manifest.plugin.id);
    let env_passthrough_unapproved: Vec<String> = manifest
        .env_passthrough
        .iter()
        .filter(|name| !approved_env.contains(name))
        .cloned()
        .collect();
    let output = PluginInfoOutput {
        id: manifest.plugin.id,
        name: manifest.plugin.name,
        version: manifest.plugin.version,
        api_version: manifest.plugin.api_version,
        description: manifest.plugin.description,
        author: manifest.plugin.author,
        entrypoint: manifest.entrypoint,
        capabilities: manifest.capabilities,
        permissions: manifest.permissions,
        views: manifest.plugin.views,
        env_passthrough: manifest.env_passthrough,
        env_passthrough_unapproved,
        manifest_path: entry.manifest_path,
        enabled: entry.enabled,
    };

    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&output)?),
        Format::Table => {
            println!("id:           {}", output.id);
            println!("name:         {}", output.name);
            println!("version:      {}", output.version);
            println!("api_version:  {}", output.api_version);
            println!(
                "description:  {}",
                output.description.as_deref().unwrap_or("-")
            );
            println!("author:       {}", output.author.as_deref().unwrap_or("-"));
            println!("manifest:     {}", output.manifest_path);
            println!("enabled:      {}", output.enabled);
            let command = if output.entrypoint.args.is_empty() {
                output.entrypoint.command.clone()
            } else {
                format!(
                    "{} {}",
                    output.entrypoint.command,
                    output.entrypoint.args.join(" ")
                )
            };
            println!("entrypoint:   {command}");
            println!(
                "capabilities: project_actions={} project_metadata={} ui_contributions={} lifecycle_hooks={} pane_launch={}",
                output.capabilities.project_actions,
                output.capabilities.project_metadata,
                output.capabilities.ui_contributions,
                output.capabilities.lifecycle_hooks,
                output.capabilities.pane_launch,
            );
            println!(
                "permissions:  filesystem=[{}] process_execution={} network={}",
                output.permissions.filesystem.join(", "),
                output.permissions.process_execution,
                output.permissions.network,
            );
            if !output.views.is_empty() {
                let views: Vec<String> = output
                    .views
                    .iter()
                    .map(|view| format!("{} ({}s)", view.id, view.refresh_secs))
                    .collect();
                println!("views:        {}", views.join(", "));
            }
            if !output.env_passthrough.is_empty() {
                let names: Vec<String> = output
                    .env_passthrough
                    .iter()
                    .map(|name| {
                        if output.env_passthrough_unapproved.contains(name) {
                            format!("{name} (not approved)")
                        } else {
                            name.clone()
                        }
                    })
                    .collect();
                println!("env_passthrough: {}", names.join(", "));
            }
        }
    }
    Ok(())
}

fn validate(path: &Path, format: Format) -> Result<i32> {
    let manifest_path = if path.is_dir() {
        path.join("plugin.toml")
    } else {
        path.to_path_buf()
    };

    match validate_manifest_file(&manifest_path) {
        Ok(manifest) => {
            match format {
                Format::Json => {
                    let output = ValidateOutput {
                        valid: true,
                        manifest: Some(manifest),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&output)?);
                }
                Format::Table => {
                    println!("valid: {} {}", manifest.plugin.id, manifest.plugin.version);
                }
            }
            Ok(0)
        }
        Err(err) => {
            let message = err.to_string();
            match format {
                Format::Json => {
                    let output = ValidateOutput {
                        valid: false,
                        manifest: None,
                        error: Some(message),
                    };
                    println!("{}", serde_json::to_string_pretty(&output)?);
                }
                Format::Table => {
                    eprintln!("invalid: {message}");
                }
            }
            Ok(1)
        }
    }
}

fn set_enabled(
    db: &Database,
    plugins_dir: &Path,
    id: &str,
    enabled: bool,
    format: Format,
) -> Result<()> {
    let entries = sync_plugins(db, scan_all_entries(plugins_dir))?;
    if !entries.iter().any(|e| e.id == id && e.status == "valid") {
        anyhow::bail!("plugin not found: {id}");
    }
    if !db.plugin_repo().set_enabled(id, enabled)? {
        anyhow::bail!("plugin not found: {id}");
    }
    let mut approved = Vec::new();
    if enabled
        && let Some(entry) = entries.iter().find(|e| e.id == id)
        && let Ok(manifest) = validate_manifest_file(Path::new(&entry.manifest_path))
    {
        approved = manifest.env_passthrough;
        approve_env_passthrough(db, id, &approved)?;
    }
    match format {
        Format::Json => println!(
            "{}",
            serde_json::to_string(&ToggleOutput {
                id,
                enabled,
                env_passthrough: approved.clone(),
            })?
        ),
        Format::Table => {
            if enabled {
                println!("enabled: {id}");
                if !approved.is_empty() {
                    println!("env_passthrough: {}", approved.join(", "));
                }
            } else {
                println!("disabled: {id}");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct InstallOutput {
    id: String,
    name: String,
    version: String,
    path: String,
    api_version: String,
    capabilities: Capabilities,
    permissions: Permissions,
    views: Vec<rex_explorer_plugin_api::view::ViewDeclaration>,
    env_passthrough: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RemoveOutput {
    id: String,
    path: String,
}

fn unique_staging_name(prefix: &str, id: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!(".{prefix}-{id}-{}-{nanos}", std::process::id())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)?;
        } else {
            anyhow::bail!("unsupported entry in plugin directory: {}", from.display());
        }
    }
    Ok(())
}

fn resolve_install_source(path: &Path, plugins_dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let raw = path.to_str().unwrap_or("");
    let bare_name = !raw.is_empty() && !raw.contains('/') && raw != "." && raw != "..";
    if bare_name {
        // A bare name always means a bundled id; local paths must say ./<name>.
        let bundled = scan_catalog(plugins_dir, &bundled_plugins_dirs());
        if let Some(found) = bundled.into_iter().find(|plugin| {
            plugin.origin == PluginOrigin::Bundled
                && plugin.entry.id == raw
                && plugin.entry.status == "valid"
        }) {
            let manifest_path = PathBuf::from(&found.entry.manifest_path);
            return Ok((found.plugin_dir, manifest_path));
        }
        if path.exists() {
            anyhow::bail!("no bundled plugin named {raw}; use ./{raw} to install from a path");
        }
        anyhow::bail!("plugin path not found: {}", path.display());
    }
    if path.is_dir() {
        return Ok((path.to_path_buf(), path.join("plugin.toml")));
    }
    if path.is_file() {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return Ok((parent, path.to_path_buf()));
    }
    anyhow::bail!("plugin path not found: {}", path.display());
}

fn install(
    db: &Database,
    plugins_dir: &Path,
    path: &Path,
    force: bool,
    format: Format,
) -> Result<()> {
    let (source_dir, manifest_path) = resolve_install_source(path, plugins_dir)?;
    let manifest = validate_manifest_file(&manifest_path).map_err(|error| {
        anyhow::anyhow!(
            "invalid plugin manifest at {}: {error}",
            manifest_path.display()
        )
    })?;
    let id = manifest.plugin.id.clone();

    // Migrate a legacy `<plugins>/<id>/data` directory before inspecting the
    // destination: a leftover directory holding only that data used to look
    // like an installed plugin and block a fresh install.
    let data_root = plugins_dir.parent().unwrap_or(plugins_dir);
    let legacy_data = plugins_dir.join(&id).join("data");
    let new_data_dir = rex_explorer_plugin_runtime::plugin_data_dir(data_root, &id);
    if legacy_data.exists() && new_data_dir.exists() {
        eprintln!(
            "warning: leaving legacy plugin data at {} in place; {} already exists",
            legacy_data.display(),
            new_data_dir.display()
        );
    }
    rex_explorer_plugin_runtime::migrate_legacy_plugin_data(data_root, &id)?;

    std::fs::create_dir_all(plugins_dir)?;
    let canonical_plugins = std::fs::canonicalize(plugins_dir)?;
    let source_canon = std::fs::canonicalize(&source_dir)?;
    let destination = plugins_dir.join(&id);
    let canonical_destination = canonical_plugins.join(&id);

    if source_canon == canonical_destination || source_canon.starts_with(&canonical_destination) {
        anyhow::bail!("plugin already installed from the same path: {id}");
    }
    if canonical_destination.starts_with(&source_canon) {
        anyhow::bail!(
            "source directory must not contain the plugins directory: {}",
            source_dir.display()
        );
    }
    let destination_has_manifest = destination.join("plugin.toml").is_file();
    if !destination_has_manifest && destination_is_legacy_data_leftover(&destination) {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let plugin_data_root = rex_explorer_plugin_runtime::plugin_data_dir(data_root, &id)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_root.join("plugin-data"));
        std::fs::create_dir_all(&plugin_data_root)?;
        let mut backup = plugin_data_root.join(format!("{id}.legacy-{timestamp}"));
        let mut suffix = 1u32;
        while backup.exists() {
            backup = plugin_data_root.join(format!("{id}.legacy-{timestamp}-{suffix}"));
            suffix += 1;
        }
        std::fs::rename(destination.join("data"), &backup)?;
        eprintln!(
            "moved legacy plugin data from {} to {}",
            destination.join("data").display(),
            backup.display()
        );
    }
    if destination.exists() && !force {
        if destination_has_manifest {
            anyhow::bail!("plugin already installed: {id} (use --force to reinstall)");
        }
        // No manifest means this is not a plugin install. Only an empty
        // leftover (its legacy data was just migrated out) may be cleared;
        // anything else is the user's and must not be deleted silently.
        let empty =
            std::fs::read_dir(&destination).is_ok_and(|mut entries| entries.next().is_none());
        if !empty {
            anyhow::bail!(
                "destination exists without plugin.toml: {} (use --force to replace)",
                destination.display()
            );
        }
        std::fs::remove_dir_all(&destination)?;
    }

    let staging = canonical_plugins.join(unique_staging_name("installing", &id));
    let copy_result = copy_dir_recursive(&source_canon, &staging);
    if let Err(error) = copy_result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    if destination.exists()
        && let Err(error) = std::fs::remove_dir_all(&destination)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&staging, &destination) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    if destination_has_manifest {
        remove_upgrade_backups(&canonical_plugins, &id);
    }

    sync_plugins(db, scan_all_entries(plugins_dir))?;
    approve_env_passthrough(db, &id, &manifest.env_passthrough)?;

    let output = InstallOutput {
        id: id.clone(),
        name: manifest.plugin.name,
        version: manifest.plugin.version,
        path: destination.display().to_string(),
        api_version: manifest.plugin.api_version,
        capabilities: manifest.capabilities,
        permissions: manifest.permissions,
        views: manifest.plugin.views,
        env_passthrough: manifest.env_passthrough,
    };
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&output)?),
        Format::Table => {
            println!(
                "installed: {} {} ({})",
                output.id, output.version, output.path
            );
            println!("api_version: {}", output.api_version);
            println!(
                "capabilities: project_actions={} project_metadata={} ui_contributions={} lifecycle_hooks={} pane_launch={}",
                output.capabilities.project_actions,
                output.capabilities.project_metadata,
                output.capabilities.ui_contributions,
                output.capabilities.lifecycle_hooks,
                output.capabilities.pane_launch,
            );
            println!(
                "permissions:  filesystem=[{}] process_execution={} network={}",
                output.permissions.filesystem.join(", "),
                output.permissions.process_execution,
                output.permissions.network,
            );
            if !output.views.is_empty() {
                let views: Vec<String> = output
                    .views
                    .iter()
                    .map(|view| format!("{} ({}s)", view.id, view.refresh_secs))
                    .collect();
                println!("views:        {}", views.join(", "));
            }
            if !output.env_passthrough.is_empty() {
                println!("env_passthrough: {}", output.env_passthrough.join(", "));
            }
        }
    }
    Ok(())
}

/// A destination without `plugin.toml` whose only entry is a legacy `data/`
/// directory left in place because the new plugin data dir already exists.
fn destination_is_legacy_data_leftover(destination: &Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(destination) else {
        return false;
    };
    let Some(first) = entries.next() else {
        return false;
    };
    let Ok(first) = first else {
        return false;
    };
    first.file_name() == "data"
        && first.file_type().is_ok_and(|kind| kind.is_dir())
        && entries.next().is_none()
}

fn remove(db: &Database, plugins_dir: &Path, id: &str, format: Format) -> Result<()> {
    let user_plugins = scan_one_dir(plugins_dir, PluginOrigin::User);
    let Some(scanned) = user_plugins
        .into_iter()
        .find(|plugin| plugin.entry.id == id)
    else {
        let bundled = scan_catalog(plugins_dir, &bundled_plugins_dirs())
            .into_iter()
            .any(|plugin| plugin.entry.id == id && plugin.origin == PluginOrigin::Bundled);
        if bundled {
            anyhow::bail!("bundled plugin cannot be removed: {id}");
        }
        anyhow::bail!("plugin not found: {id}");
    };

    let canonical_plugins = std::fs::canonicalize(plugins_dir)?;
    let canonical_target = std::fs::canonicalize(&scanned.plugin_dir)?;
    if canonical_target.parent() != Some(canonical_plugins.as_path())
        || canonical_target == canonical_plugins
    {
        anyhow::bail!(
            "refusing to remove plugin path outside plugins directory: {}",
            scanned.plugin_dir.display()
        );
    }

    let data_root = plugins_dir.parent().unwrap_or(plugins_dir);
    rex_explorer_plugin_runtime::migrate_legacy_plugin_data(data_root, &scanned.entry.id)?;

    let bundled_fallback = bundled_plugins_dirs().iter().any(|dir| {
        scan_one_dir(dir, PluginOrigin::Bundled)
            .iter()
            .any(|plugin| plugin.entry.id == scanned.entry.id && plugin.entry.status == "valid")
    });
    let removed_path = scanned.plugin_dir.display().to_string();
    let trash = canonical_plugins.join(unique_staging_name("removing", &scanned.entry.id));
    std::fs::rename(&canonical_target, &trash)?;
    let db_result = (|| -> Result<()> {
        db.contribution_repo().remove_owner(&scanned.entry.id)?;
        if !bundled_fallback {
            db.plugin_repo().remove(&scanned.entry.id)?;
        }
        Ok(())
    })();
    if let Err(error) = db_result {
        let _ = std::fs::rename(&trash, &canonical_target);
        return Err(error);
    }
    std::fs::remove_dir_all(&trash)?;
    // Sync remaining plugins so a user-installed override that shadowed a
    // bundled plugin reveals the bundled entry again (if present).
    sync_plugins(db, scan_all_entries(plugins_dir))?;

    let output = RemoveOutput {
        id: scanned.entry.id,
        path: removed_path,
    };
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&output)?),
        Format::Table => println!("removed: {} ({})", output.id, output.path),
    }
    Ok(())
}

/// Run a plugin subcommand; returns the process exit code.
pub fn run(cmd: PluginCommands, plugins_dir: &Path, db: &Database, format: Format) -> Result<i32> {
    match cmd {
        PluginCommands::List { no_sync } => {
            list(db, plugins_dir, format, no_sync)?;
            Ok(0)
        }
        PluginCommands::Info { id } => {
            info(db, plugins_dir, &id, format)?;
            Ok(0)
        }
        PluginCommands::Validate { path } => validate(&path, format),
        PluginCommands::Enable { id } => {
            set_enabled(db, plugins_dir, &id, true, format)?;
            Ok(0)
        }
        PluginCommands::Disable { id } => {
            set_enabled(db, plugins_dir, &id, false, format)?;
            Ok(0)
        }
        PluginCommands::Install { path, force } => {
            install(db, plugins_dir, &path, force, format)?;
            Ok(0)
        }
        PluginCommands::Remove { id } => {
            remove(db, plugins_dir, &id, format)?;
            Ok(0)
        }
        PluginCommands::Actions => {
            actions(plugins_dir, db, format)?;
            Ok(0)
        }
        PluginCommands::Run {
            command_id,
            project,
            args,
        } => run_action(plugins_dir, db, &command_id, project.as_deref(), &args),
    }
}

/// `plugin actions`: the palette actions active plugins declare (V3 §8.1).
///
/// One bounded collection pass, same rules as `list --facts`: a plugin that
/// stalls or misbehaves contributes nothing and the command still exits 0.
fn actions(plugins_dir: &Path, _db: &Database, format: Format) -> Result<()> {
    let data_dir = plugins_dir.parent().unwrap_or(plugins_dir).to_path_buf();
    let db_path = data_dir.join("database.sqlite");
    let collected = block_on(crate::collect::collect_actions(&data_dir, &db_path));
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&collected)?),
        Format::Table => {
            if collected.is_empty() {
                println!("(no plugin actions)");
            }
            for action in &collected {
                println!("{}\t{}\t{}", action.id, action.title, action.plugin_id);
            }
        }
    }
    Ok(())
}

/// `plugin run`: dispatch one action to the plugin that declares it.
///
/// The action's own `command.execute` still passes the permission policy's
/// confirmation hook, exactly as any other call would.
fn run_action(
    plugins_dir: &Path,
    _db: &Database,
    command_id: &str,
    project: Option<&str>,
    args: &str,
) -> Result<i32> {
    let data_dir = plugins_dir.parent().unwrap_or(plugins_dir).to_path_buf();
    let db_path = data_dir.join("database.sqlite");
    let mut params: serde_json::Value = serde_json::from_str(args)
        .map_err(|e| anyhow::anyhow!("--args is not a JSON object: {e}"))?;
    if !params.is_object() {
        anyhow::bail!("--args must be a JSON object");
    }
    if let Some(project) = project {
        // Resolve first, so a typo is an error rather than a plugin call with
        // a path that does not exist.
        let registry = registry_at(&data_dir)?;
        let resolved = crate::commands::resolve(&registry, project)?;
        let object = params.as_object_mut().expect("checked object above");
        object.insert(
            "project_id".to_string(),
            serde_json::Value::String(resolved.id.to_string()),
        );
        let action_args = object
            .entry("args")
            .or_insert_with(|| serde_json::json!({}));
        if !action_args.is_object() {
            anyhow::bail!("--args.args must be a JSON object");
        }
        action_args
            .as_object_mut()
            .expect("checked object above")
            .insert(
                "root_path".to_string(),
                serde_json::Value::String(resolved.root_path.display().to_string()),
            );
    }
    match block_on(crate::collect::run_action(
        &data_dir, &db_path, command_id, params,
    )) {
        Ok(result) => {
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(0)
        }
        Err(error) => {
            eprintln!("Error: {error}");
            Ok(1)
        }
    }
}

/// A single-threaded runtime for one bounded plugin pass. Built per call so
/// `plugin actions` / `plugin run` keep the same shape as the other
/// collection commands.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime can always be built")
        .block_on(future)
}

/// A registry over the data directory's database, opened and migrated on the
/// spot (`plugin run --project` needs to resolve a name to a root path).
fn registry_at(data_dir: &Path) -> Result<rex_explorer_core::registry::Registry> {
    use rex_explorer_storage::store_impl::SqliteStore;
    let mut store_db = Database::open(&data_dir.join("database.sqlite"))?;
    store_db.migrate()?;
    Ok(rex_explorer_core::registry::Registry::new(Box::new(
        SqliteStore::new(store_db),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_dirs_find_plugins_beside_bin_and_next_to_the_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("rex-explorer");

        // install.sh layout: <dest>/bin/rex-explorer + <dest>/plugins/<id>/plugin.toml
        let top_level = tmp.path().join("plugins/github");
        std::fs::create_dir_all(&top_level).unwrap();
        std::fs::write(top_level.join("plugin.toml"), "[plugin]").unwrap();
        let dirs = bundled_dirs_for_exe(&exe);
        assert!(dirs.contains(&tmp.path().join("plugins")), "{dirs:?}");

        // Executable-sibling layout: <exe_dir>/plugins
        let sibling = bin.join("plugins/git");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("plugin.toml"), "[plugin]").unwrap();
        let dirs = bundled_dirs_for_exe(&exe);
        assert_eq!(dirs.first(), Some(&bin.join("plugins")), "{dirs:?}");
        assert!(dirs.contains(&tmp.path().join("plugins")), "{dirs:?}");
    }

    #[test]
    fn bundled_dirs_resolve_a_symlinked_installed_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let version = tmp.path().join("v0.19.0");
        std::fs::create_dir_all(version.join("bin")).unwrap();
        let plugin = version.join("plugins/github");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.toml"), "[plugin]").unwrap();
        let real = version.join("bin/rex-explorer");
        std::fs::write(&real, b"#!/bin/sh\n").unwrap();
        let link_dir = tmp.path().join("links");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("rex-explorer");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let dirs = bundled_dirs_for_exe(&link);
        let expected = std::fs::canonicalize(&version).unwrap().join("plugins");
        assert!(
            dirs.contains(&expected),
            "canonical target's plugins dir must be found through the link: {dirs:?}"
        );
    }

    #[test]
    fn semver_parse_orders_numeric_versions_and_rejects_non_semver() {
        assert_eq!(parse_semver("0.2.0"), Some((0, 2, 0)));
        assert!(parse_semver("0.10.0") > parse_semver("0.9.9"));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(parse_semver("1.2.x"), None);
        assert_eq!(parse_semver("1.2.3-beta"), None);
        assert_eq!(parse_semver("+1.2.3"), None);
    }

    #[test]
    fn upgrade_backup_names_are_hidden_from_plugin_scans() {
        assert!(is_upgrade_backup_name("github.upgraded-1735689600"));
        assert!(is_upgrade_backup_name("github.upgraded-1735689600-1"));
        assert!(!is_upgrade_backup_name("github"));
        assert!(!is_upgrade_backup_name(".upgraded-1"));
        assert!(!is_upgrade_backup_name("github.upgraded-"));
        assert!(!is_upgrade_backup_name("github.upgraded-abc"));
        assert!(!is_upgrade_backup_name("github.upgraded-1-x"));
    }

    #[test]
    fn staging_rename_failure_restores_the_old_plugin_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path();
        let user = plugins.join("github");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("plugin.toml"), "old 0.1.0").unwrap();
        std::fs::write(user.join("user-note.txt"), "keep me").unwrap();
        let staging = plugins.join(".upgrading-github");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("plugin.toml"), "new 0.2.0").unwrap();
        let backup = plugins.join("github.upgraded-1");

        let mut calls = 0;
        let mut rename = |from: &Path, to: &Path| -> std::io::Result<()> {
            calls += 1;
            if calls == 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected staging rename failure",
                ));
            }
            std::fs::rename(from, to)
        };
        let error = swap_staged_into_place_with(&staging, &user, &backup, &mut rename)
            .expect_err("staging rename must fail");
        assert_eq!(calls, 3, "the restore rename must be attempted");
        assert!(
            error
                .to_string()
                .contains("injected staging rename failure"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(user.join("plugin.toml")).unwrap(),
            "old 0.1.0",
            "the old copy must be restored in place"
        );
        assert_eq!(
            std::fs::read_to_string(user.join("user-note.txt")).unwrap(),
            "keep me"
        );
        assert!(!backup.exists(), "the backup is moved back on restore");
    }

    #[test]
    fn failed_restore_reports_the_backup_path_in_the_swap_error() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path();
        let user = plugins.join("github");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("plugin.toml"), "old 0.1.0").unwrap();
        let staging = plugins.join(".upgrading-github");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("plugin.toml"), "new 0.2.0").unwrap();
        let backup = plugins.join("github.upgraded-1");

        let mut calls = 0;
        let mut rename = |from: &Path, to: &Path| -> std::io::Result<()> {
            calls += 1;
            if calls >= 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("injected rename failure {calls}"),
                ));
            }
            std::fs::rename(from, to)
        };
        let error = swap_staged_into_place_with(&staging, &user, &backup, &mut rename)
            .expect_err("restore rename must fail");
        assert_eq!(calls, 3, "the restore rename must be attempted");
        assert!(
            error.to_string().contains(&backup.display().to_string()),
            "error must name the backup path: {error}"
        );
        assert!(
            !error.to_string().contains("left at old version"),
            "error must not claim the copy is still in place: {error}"
        );
        assert!(!user.exists(), "the old copy stays at the backup path");
        assert_eq!(
            std::fs::read_to_string(backup.join("plugin.toml")).unwrap(),
            "old 0.1.0"
        );
    }

    #[test]
    fn staging_rename_success_keeps_the_previous_copy_as_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path();
        let user = plugins.join("github");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("plugin.toml"), "old 0.1.0").unwrap();
        let staging = plugins.join(".upgrading-github");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("plugin.toml"), "new 0.2.0").unwrap();
        let backup = plugins.join("github.upgraded-1");

        swap_staged_into_place_with(&staging, &user, &backup, &mut |from, to| {
            std::fs::rename(from, to)
        })
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(user.join("plugin.toml")).unwrap(),
            "new 0.2.0"
        );
        assert_eq!(
            std::fs::read_to_string(backup.join("plugin.toml")).unwrap(),
            "old 0.1.0"
        );
        assert!(!staging.exists());
    }
}
