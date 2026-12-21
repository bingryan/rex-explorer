use super::*;

/// What a native project menu choice asks the panel loop to do.
///
/// The dialog thread already performed any registry write (favorite/rename/
/// remove); the panel loop only applies the local UI effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectMenuEffect {
    Open(String),
    OpenFiles(String),
    ToggleFavorite(String),
    Rename { project: String, to: String },
    Remove(String),
}

/// What a native worktree menu choice asks the panel loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeMenuEffect {
    OpenInNewTab {
        path: std::path::PathBuf,
        name: String,
    },
    Remove {
        repo_root: std::path::PathBuf,
        path: std::path::PathBuf,
    },
    CopyPath {
        path: std::path::PathBuf,
    },
}

/// Find the registered project a menu action names. The panel model carries
/// display rows, while writes use the authoritative registry row.
pub(crate) fn registered_project(registry: &Registry, name: &str) -> Option<Project> {
    registry
        .list()
        .ok()?
        .into_iter()
        .find(|project| project.name == name)
}
