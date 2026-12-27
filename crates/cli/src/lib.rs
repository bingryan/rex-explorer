pub mod agent_cmd;
pub mod agent_sync;
pub mod appearance;
pub mod collect;
pub mod commands;
pub mod diff;
pub mod doctor;
pub mod events;
pub mod git_cmd;
pub mod git_palette;
pub mod git_workspace;
pub mod history;
pub mod history_sources;
pub mod icons;
pub mod kitty;
pub mod lock;
pub mod mouse;
pub mod output;
pub mod panel;
pub mod plugin_cmd;
pub mod render;
pub mod rex_bridge;
pub(crate) mod rex_do;
pub(crate) mod rex_run;
pub mod setup;
pub(crate) mod spawn;
pub mod upgrade;
pub mod viewer;

use clap::{Subcommand, ValueEnum};

/// The app's data directory: per-user state (selection files, the persisted
/// history scan cache, panel side). Falls back to a relative path when the
/// platform has no data-dir answer — every consumer tolerates a missing
/// directory.
pub fn data_dir() -> std::path::PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("rex-explorer")
}

#[derive(ValueEnum, Clone, Copy)]
pub enum Format {
    Json,
    Table,
}

#[derive(Subcommand)]
pub enum PluginCommands {
    /// List discovered plugins
    List {
        /// Skip automatic upgrades of user copies from newer bundled plugins
        #[arg(long)]
        no_sync: bool,
    },
    /// Show details for one plugin
    Info { id: String },
    /// Validate a plugin manifest file or directory
    Validate { path: std::path::PathBuf },
    /// Enable a plugin
    Enable { id: String },
    /// Disable a plugin
    Disable { id: String },
    /// Install a plugin directory (containing plugin.toml) into the user plugin directory
    Install {
        path: std::path::PathBuf,
        /// Replace an existing installation of the same plugin id
        #[arg(long)]
        force: bool,
    },
    /// Remove a user-installed plugin and its persisted settings/contributions
    Remove { id: String },
    /// List the palette actions active plugins declare (V3 §8.1)
    Actions,
    /// Run a plugin's palette action through its `command.execute`
    Run {
        /// The action id, as listed by `plugin actions`
        command_id: String,
        /// Project name or id the action runs against (passed as
        /// `args.root_path` / `project_id`)
        #[arg(long)]
        project: Option<String>,
        /// Extra `command.execute` params, as a JSON object
        #[arg(long, value_name = "JSON", default_value = "{}")]
        args: String,
    },
}

#[derive(Subcommand)]
pub enum RepoCommands {
    /// Associate a repository directory with a project
    Add {
        name_or_id: String,
        path: std::path::PathBuf,
        #[arg(long)]
        remote_url: Option<String>,
        #[arg(long)]
        default_branch: Option<String>,
    },
    /// List repositories associated with a project
    List { name_or_id: String },
    /// Remove a repository association from a project
    Remove { name_or_id: String, repo_id: String },
}
