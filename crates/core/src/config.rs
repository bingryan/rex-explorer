use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GlobalConfig {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub discovery: DiscoveryConfig,
    #[serde(default)]
    pub tui: TuiConfig,
    /// Workspace sidebar section configuration.
    #[serde(default)]
    pub sidebar: SidebarConfig,
    /// Action name -> key spec overrides (spec §7.5).
    #[serde(default)]
    pub keybindings: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub theme: String,
    pub default_view: String,
    pub confirm_destructive_actions: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            theme: "auto".into(),
            default_view: "projects".into(),
            confirm_destructive_actions: true,
        }
    }
}

/// Workspace sidebar (Tab1) configuration. `sections` is the ordered list of
/// section ids to show; an omitted or empty list means all five sections in
/// the default order (`spaces`, `agents`, `history`, `projects`, `usage`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarConfig {
    pub sections: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    pub show_hidden_projects: bool,
    pub show_project_path: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            show_hidden_projects: false,
            show_project_path: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveryConfig {
    pub enabled: bool,
    pub max_depth: u32,
    pub follow_symlinks: bool,
    /// Include dot-directories in discovery. `.git` is always skipped.
    pub hidden_directories: bool,
    /// Directory-name or relative-path glob patterns (`*`, `?`) to skip.
    pub ignore: Vec<String>,
    pub roots: Vec<RootConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RootConfig {
    pub path: String,
    pub enabled: bool,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_depth: 3,
            follow_symlinks: false,
            hidden_directories: false,
            ignore: Vec::new(),
            roots: Vec::new(),
        }
    }
}

impl GlobalConfig {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| Error::Config(e.to_string()))
    }
}

/// Expand a leading `~` to the user's home directory.
pub fn expand_tilde(path: &str) -> Result<PathBuf> {
    if path == "~" {
        return dirs::home_dir().ok_or_else(|| Error::Config("no home directory".into()));
    }
    if let Some(rest) = path.strip_prefix("~/") {
        let home = dirs::home_dir().ok_or_else(|| Error::Config("no home directory".into()))?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(path))
}
