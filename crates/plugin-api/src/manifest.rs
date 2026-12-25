use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::view::ViewDeclaration;

pub const HOST_API_VERSION: &str = "1";
pub const HOST_NAME: &str = "rex-explorer";
pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

/// API versions a manifest may declare. `"1"` is the original contract; `"2"`
/// opts into views, row actions, effects, and background refresh.
pub const SUPPORTED_API_VERSIONS: &[&str] = &["1", "2"];

pub const ALLOWED_FILESYSTEM_PERMISSIONS: &[&str] = &["project_root", "plugin_data"];

/// Environment variable names a plugin may never request through
/// `env_passthrough`: host paths, shell wiring, and loader hooks.
pub const ENV_PASSTHROUGH_DENYLIST: &[&str] = &[
    "PATH",
    "HOME",
    "SHELL",
    "TERM",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "PWD",
    "OLDPWD",
    "ENV",
    "IFS",
    "BASH_ENV",
    "ZDOTDIR",
    "NODE_OPTIONS",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "RUBYLIB",
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_EXEC_PATH",
];

/// `^[A-Z][A-Z0-9_]{0,63}$`, minus the denylist and dynamic-loader prefixes.
pub fn is_valid_env_passthrough_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let mut len = 1usize;
    for ch in chars {
        len += 1;
        if len > 64 || !(ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_') {
            return false;
        }
    }
    if ENV_PASSTHROUGH_DENYLIST.contains(&name) {
        return false;
    }
    if name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("GIT_CONFIG_")
        || name.starts_with("REX_EXPLORER_")
    {
        return false;
    }
    true
}

fn default_api_version() -> String {
    HOST_API_VERSION.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub plugin: PluginInfo,
    pub entrypoint: Entrypoint,
    #[serde(default)]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub permissions: Permissions,
    /// Extra environment variables copied from the host into this plugin's
    /// process only (`env_passthrough = ["GH_TOKEN"]`). Never logged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_passthrough: Vec<String>,
}

impl Manifest {
    /// Declared contribution ids (`[plugin.contributions]`, V3 spec §8.2).
    pub fn contributions(&self) -> &ManifestContributions {
        &self.plugin.contributions
    }
}

/// `[plugin.contributions]` manifest block (V3 spec §8.2): TOML arrays of
/// contribution-id strings. All keys optional; both old (`sections`,
/// `widgets`) and new (`facts`, `actions`) keys parse.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ManifestContributions {
    /// FactContribution ids (`facts = ["git.status_line"]`).
    #[serde(default)]
    pub facts: Vec<String>,
    /// SectionContribution ids (`sections = ["git.repositories"]`).
    #[serde(default)]
    pub sections: Vec<String>,
    /// Action ids (`actions = ["git.push"]`).
    #[serde(default)]
    pub actions: Vec<String>,
    /// Legacy V2 widget ids — kept loadable during migration (Task 2.2).
    #[serde(default)]
    pub widgets: Vec<String>,
}

impl ManifestContributions {
    fn is_empty(&self) -> bool {
        self.facts.is_empty()
            && self.sections.is_empty()
            && self.actions.is_empty()
            && self.widgets.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// `"1"` (default) or `"2"` (views and row actions).
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// `[plugin.contributions]` block: declared contribution ids (V3 §8.2).
    /// Optional; old manifests without it load with all-empty lists.
    #[serde(default, skip_serializing_if = "ManifestContributions::is_empty")]
    pub contributions: ManifestContributions,
    /// `[[plugin.views]]` declarations (API v2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ViewDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entrypoint {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Capabilities {
    #[serde(default)]
    pub project_actions: bool,
    #[serde(default)]
    pub project_metadata: bool,
    #[serde(default)]
    pub ui_contributions: bool,
    #[serde(default)]
    pub lifecycle_hooks: bool,
    /// Allows `run_in_pane` effects from this plugin's view actions.
    #[serde(default)]
    pub pane_launch: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Permissions {
    #[serde(default)]
    pub filesystem: Vec<String>,
    #[serde(default)]
    pub process_execution: bool,
    #[serde(default)]
    pub network: bool,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ValidationError {
    #[error("invalid TOML: {0}")]
    Toml(String),
    #[error("invalid plugin id: {0}")]
    InvalidId(String),
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("invalid version: {0}")]
    InvalidVersion(String),
    #[error("incompatible api_version: {found} (host supports {})", SUPPORTED_API_VERSIONS.join(", "))]
    IncompatibleApiVersion { found: String },
    #[error("invalid entrypoint: {0}")]
    InvalidEntrypoint(String),
    #[error("invalid permission: {0}")]
    InvalidPermission(String),
    #[error("invalid view: {0}")]
    InvalidView(String),
    #[error("invalid env_passthrough name: {0}")]
    InvalidEnvPassthrough(String),
}

impl ValidationError {
    /// Host-side manifest validation error code (`-32001`).
    pub fn code(&self) -> i64 {
        -32001
    }
}

impl Manifest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        // Checked first so an incompatible API version is never masked by other field errors.
        if !SUPPORTED_API_VERSIONS.contains(&self.plugin.api_version.as_str()) {
            return Err(ValidationError::IncompatibleApiVersion {
                found: self.plugin.api_version.clone(),
            });
        }

        if !is_valid_plugin_id(&self.plugin.id) {
            return Err(ValidationError::InvalidId(self.plugin.id.clone()));
        }

        if self.plugin.name.trim().is_empty() {
            return Err(ValidationError::InvalidManifest(
                "plugin.name must be non-empty".to_string(),
            ));
        }

        if !is_valid_version(&self.plugin.version) {
            return Err(ValidationError::InvalidVersion(self.plugin.version.clone()));
        }

        let command = &self.entrypoint.command;
        if command.is_empty()
            || command.contains('/')
            || command.contains('\\')
            || command.contains("..")
        {
            return Err(ValidationError::InvalidEntrypoint(command.clone()));
        }

        for perm in &self.permissions.filesystem {
            if !ALLOWED_FILESYSTEM_PERMISSIONS.contains(&perm.as_str()) {
                return Err(ValidationError::InvalidPermission(perm.clone()));
            }
        }

        let mut view_ids = std::collections::HashSet::new();
        for view in &self.plugin.views {
            view.validate().map_err(ValidationError::InvalidView)?;
            if !view_ids.insert(view.id.as_str()) {
                return Err(ValidationError::InvalidView(format!(
                    "duplicate view id: {}",
                    view.id
                )));
            }
        }

        for name in &self.env_passthrough {
            if !is_valid_env_passthrough_name(name) {
                return Err(ValidationError::InvalidEnvPassthrough(name.clone()));
            }
        }

        Ok(())
    }
}

/// `^[a-z0-9][a-z0-9._-]{0,63}$`
fn is_valid_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    if rest.len() > 63 {
        return false;
    }
    rest.iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Exactly three dot-separated non-empty ASCII numeric components.
fn is_valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

pub fn parse_manifest(toml_str: &str) -> Result<Manifest, ValidationError> {
    let manifest: Manifest =
        toml::from_str(toml_str).map_err(|e| ValidationError::Toml(e.to_string()))?;
    manifest.validate()?;
    Ok(manifest)
}

pub fn validate_manifest_file(path: &Path) -> Result<Manifest, ValidationError> {
    let contents = std::fs::read_to_string(path)
        .map_err(|e| ValidationError::Toml(format!("{}: {e}", path.display())))?;
    parse_manifest(&contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_id_boundary_cases() {
        assert!(is_valid_plugin_id("a"));
        assert!(is_valid_plugin_id("docker"));
        assert!(is_valid_plugin_id("a.b_c-d"));
        assert!(!is_valid_plugin_id(""));
        assert!(!is_valid_plugin_id("A"));
        assert!(!is_valid_plugin_id("-a"));
        assert!(is_valid_plugin_id(&"a".repeat(64)));
        assert!(!is_valid_plugin_id(&"a".repeat(65)));
    }

    #[test]
    fn version_requires_three_numeric_parts() {
        assert!(is_valid_version("1.2.3"));
        assert!(is_valid_version("0.0.0"));
        assert!(!is_valid_version("1.2"));
        assert!(!is_valid_version("1.2.3.4"));
        assert!(!is_valid_version("1.2.x"));
        assert!(!is_valid_version("1..3"));
        assert!(!is_valid_version(""));
    }

    #[test]
    fn manifest_with_v3_contribution_keys_parses_and_roundtrips() {
        let toml = r#"
[plugin]
id = "rex-explorer.git"
name = "Git Integration"
version = "0.2.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-git"

[plugin.contributions]
facts    = ["git.status_line"]
sections = ["git.repositories", "git.worktrees"]
actions  = ["git.push", "git.pull"]
"#;
        let manifest = parse_manifest(toml).expect("v3 contributions manifest must parse");
        assert_eq!(manifest.plugin.contributions.facts, ["git.status_line"]);
        assert_eq!(
            manifest.plugin.contributions.sections,
            ["git.repositories", "git.worktrees"]
        );
        assert_eq!(
            manifest.plugin.contributions.actions,
            ["git.push", "git.pull"]
        );
        assert!(manifest.plugin.contributions.widgets.is_empty());

        // TOML round-trip keeps the same block (serde re-serializes it).
        let out = toml::to_string(&manifest).unwrap();
        let reparsed: Manifest = toml::from_str(&out).unwrap();
        assert_eq!(reparsed.plugin.contributions, manifest.plugin.contributions);
    }

    #[test]
    fn old_v2_manifest_with_widgets_and_sections_still_parses() {
        let toml = r#"
[plugin]
id = "docker"
name = "Docker Integration"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "rex-explorer-plugin-docker"

[plugin.contributions]
sections = ["git.status", "git.commits"]
widgets = ["git.branch", "git.dirty"]
actions = ["git.open"]
"#;
        let manifest = parse_manifest(toml).expect("old v2 manifest must stay loadable");
        assert_eq!(
            manifest.plugin.contributions.sections,
            ["git.status", "git.commits"]
        );
        assert_eq!(
            manifest.plugin.contributions.widgets,
            ["git.branch", "git.dirty"]
        );
        assert_eq!(manifest.plugin.contributions.actions, ["git.open"]);
        assert!(manifest.plugin.contributions.facts.is_empty());
    }

    #[test]
    fn manifest_without_contributions_block_defaults_empty() {
        let toml = r#"
[plugin]
id = "bare"
name = "Bare"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "bare-bin"
"#;
        let manifest = parse_manifest(toml).unwrap();
        assert_eq!(
            manifest.plugin.contributions,
            ManifestContributions::default()
        );
    }
}
