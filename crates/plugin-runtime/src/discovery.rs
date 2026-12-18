use std::path::{Path, PathBuf};

use rex_explorer_plugin_api::manifest::{Manifest, ValidationError, validate_manifest_file};

#[derive(Debug)]
pub struct DiscoveredEntry {
    pub plugin_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub outcome: std::result::Result<Manifest, ValidationError>,
}

/// Scans immediate subdirectories of `plugins_dir` for `plugin.toml`.
/// Missing dir -> empty vec; unreadable subdir skipped with a warning; sorted by dir name.
pub fn discover_plugins(plugins_dir: &Path) -> Vec<DiscoveredEntry> {
    let entries = match std::fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(path = %plugins_dir.display(), %error, "failed to read plugins directory");
            return Vec::new();
        }
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(path = %plugins_dir.display(), %error, "skipping unreadable plugins directory entry");
                continue;
            }
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => dirs.push(path),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "skipping plugins directory entry with unknown type");
            }
        }
    }
    dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    let mut discovered = Vec::new();
    for plugin_dir in dirs {
        let manifest_path = plugin_dir.join("plugin.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let outcome = validate_manifest_file(&manifest_path);
        discovered.push(DiscoveredEntry {
            plugin_dir,
            manifest_path,
            outcome,
        });
    }
    discovered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_directory_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(discover_plugins(&missing).is_empty());
    }
}
