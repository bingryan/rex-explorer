use super::*;

use std::io::Read;

use crate::render::sanitize_terminal_line;

/// Repository rows of one project: the directory basename, the git branch,
/// and a modified count — read-only git queries, failures degrade to a bare
/// row (same rule as `render::repo_line`).
pub(crate) fn repo_rows(
    registry: &Registry,
    project: &Project,
) -> rex_explorer_core::Result<Vec<PanelRepo>> {
    let mut rows = Vec::new();
    for repo in registry.repositories_for(project.id)? {
        rows.push(panel_repo(&repo));
    }
    Ok(rows)
}

/// Which sizes the Files view renders (`files_size` config): all files and
/// directories, files only (no directory walks), or no size column at all.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilesSize {
    #[default]
    All,
    Files,
    Off,
}

impl FilesSize {
    pub fn as_str(self) -> &'static str {
        match self {
            FilesSize::All => "all",
            FilesSize::Files => "files",
            FilesSize::Off => "off",
        }
    }
}

/// How deep the tree descends before it stops. A panel is ~40 columns wide,
/// so a deep tree is unreadable long before it is slow; the cap also bounds
/// a symlink loop that `read_dir` would otherwise follow forever.
pub const MAX_TREE_DEPTH: usize = 12;

/// Rows the tree lists per directory: enough for an ordinary folder, small
/// enough that one huge directory cannot dominate a narrow pane.
pub const MAX_ENTRIES: usize = 200;

/// The bytes of a file the content area reads: a panel shows a screenful
/// plus room to know it continues, not a whole file.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Rex's picker accepts at most 2,000 items. Quick-open lists at most this
/// many paths at a time; the Lua action narrows larger projects with a query.
pub const MAX_QUICK_OPEN_FILES: usize = 2000;

/// The relative file paths found under one project root, with the uncapped
/// match count so the caller can tell when it needs to narrow the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileListing {
    pub files: Vec<String>,
    pub total: usize,
    pub truncated: bool,
}

/// Lists a project's files for quick-open, capped at
/// [`MAX_QUICK_OPEN_FILES`]. Hidden entries stay out, directory symlinks are
/// followed only when they do not loop back to an ancestor, and the descent
/// stops at [`MAX_TREE_DEPTH`], matching the panel tree's rules.
pub fn list_project_files(root: &std::path::Path, query: Option<&str>) -> FileListing {
    list_project_files_limited(root, query, MAX_QUICK_OPEN_FILES)
}

pub(crate) fn list_project_files_limited(
    root: &std::path::Path,
    query: Option<&str>,
    limit: usize,
) -> FileListing {
    let query = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let mut files = Vec::new();
    let mut ancestors = Vec::new();
    collect_project_files(root, "", 0, query.as_deref(), &mut ancestors, &mut files);
    files.sort();
    let total = files.len();
    let truncated = total > limit;
    files.truncate(limit);
    FileListing {
        files,
        total,
        truncated,
    }
}

fn collect_project_files(
    root: &std::path::Path,
    rel: &str,
    depth: usize,
    query: Option<&str>,
    ancestors: &mut Vec<std::path::PathBuf>,
    out: &mut Vec<String>,
) {
    if depth >= MAX_TREE_DEPTH {
        return;
    }
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    if ancestors.iter().any(|seen| seen == &canonical) {
        return;
    }
    ancestors.push(canonical);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let target = if kind.is_symlink() {
            std::fs::metadata(entry.path()).ok()
        } else {
            entry.metadata().ok()
        };
        let Some(target) = target else {
            continue;
        };
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if target.is_dir() {
            collect_project_files(root, &child_rel, depth + 1, query, ancestors, out);
        } else if target.is_file() {
            if let Some(q) = query
                && !child_rel.to_lowercase().contains(q)
            {
                continue;
            }
            out.push(child_rel);
        }
    }
    ancestors.pop();
}

/// Resolves a quick-open path against a project root. Only plain relative
/// components are accepted, so `.`/`..`/absolute paths cannot escape the
/// root; the target must be an existing regular file. Symlinks inside the
/// root are allowed, matching the panel tree's own listings.
pub fn resolve_project_file(
    root: &std::path::Path,
    rel: &str,
) -> anyhow::Result<std::path::PathBuf> {
    use std::path::{Component, Path};

    let path = Path::new(rel);
    if rel.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        anyhow::bail!(
            "path must be relative to the project root with no '.' or '..' components: {rel}"
        );
    }
    let joined = root.join(path);
    let metadata = std::fs::metadata(&joined)
        .map_err(|error| anyhow::anyhow!("file not found: {rel} ({error})"))?;
    if !metadata.is_file() {
        anyhow::bail!("not a regular file: {rel}");
    }
    Ok(joined)
}

/// Builds the tree for `root`, honouring `expanded`. Directories first, then
/// files, each alphabetically — the order a file browser uses, and the one
/// that keeps a folder's children next to its own row. Unreadable
/// directories are skipped rather than failing the tree: a permission-denied
/// subfolder must not cost the rows the person can see.
pub fn build_file_tree(
    root: std::path::PathBuf,
    expanded: &std::collections::HashSet<String>,
) -> FileTree {
    let mut tree = FileTree {
        root: Some(root.clone()),
        expanded: expanded.clone(),
        ..Default::default()
    };
    if !root.is_dir() {
        tree.error = Some(format!("{} is not a directory", root.display()));
        return tree;
    }
    tree.rows = walk(&root, "", 0, expanded, &mut Vec::new());
    tree
}

/// Rebuilds the tree for `root`, keeping the previous good listing when the
/// refresh fails (for example, the directory was removed and recreated
/// between ticks). nvim.dir's rule: a failed reload leaves the rows the
/// person was looking at in place and reports the failure, rather than
/// blanking the sidebar to an error.
pub fn refresh_file_tree(
    previous: Option<&FileTree>,
    root: std::path::PathBuf,
    expanded: &std::collections::HashSet<String>,
) -> FileTree {
    let mut tree = build_file_tree(root.clone(), expanded);
    if let (Some(error), Some(prev)) = (tree.error.as_deref(), previous)
        && prev.root.as_ref() == Some(&root)
        && !prev.rows.is_empty()
    {
        tree.rows = prev.rows.clone();
        tree.error = Some(format!("showing last tree (refresh failed: {error})"));
    }
    tree
}

pub(crate) fn walk(
    root: &std::path::Path,
    rel: &str,
    depth: usize,
    expanded: &std::collections::HashSet<String>,
    ancestors: &mut Vec<std::path::PathBuf>,
) -> Vec<FileRow> {
    if depth >= MAX_TREE_DEPTH {
        return Vec::new();
    }
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    // A symlink may point back at one of the directories we are already
    // descending through. Checking the canonical path of each directory on
    // the current chain stops that loop at the link while still letting a
    // symlink to an ordinary directory open and show its children.
    let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    if ancestors.iter().any(|seen| seen == &canonical) {
        return Vec::new();
    }
    ancestors.push(canonical);
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // Hidden entries stay out: a tree is for the project's own files,
        // and `.git` alone would swamp it.
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let is_symlink = kind.is_symlink();
        // Follow a symlink to decide whether it points at a directory, like
        // nvim.dir does. A broken link has no target metadata and stays a
        // (marked) file row.
        let target = if is_symlink {
            std::fs::metadata(entry.path()).ok()
        } else {
            entry.metadata().ok()
        };
        let is_dir = target.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let executable = !is_dir && target.as_ref().map(is_executable).unwrap_or(false);
        let size = if is_dir {
            None
        } else {
            target.as_ref().map(|meta| meta.len())
        };
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let row = FileRow {
            rel: child_rel.clone(),
            path: entry.path(),
            is_dir,
            depth,
            open: is_dir && expanded.contains(&child_rel),
            is_symlink,
            executable,
            size,
            dir_size: None,
            ignored: false,
        };
        if is_dir {
            dirs.push(row);
        } else {
            files.push(row);
        }
    }
    dirs.sort_by(|a, b| a.rel.cmp(&b.rel));
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    dirs.truncate(MAX_ENTRIES);
    files.truncate(MAX_ENTRIES);
    let mut out = Vec::new();
    for row in dirs.into_iter().chain(files) {
        let open = row.open;
        let child_rel = row.rel.clone();
        out.push(row);
        if open {
            out.extend(walk(root, &child_rel, depth + 1, expanded, ancestors));
        }
    }
    ancestors.pop();
    out
}

/// Human-readable file size: raw bytes below 1024, then 1024-based `K`, `M`,
/// `G`, `T` with one decimal under 10 (`812`, `4.2K`, `1.3M`, `2.0G`). Kept
/// within six display cells so the Tab2 size column never needs more.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["", "K", "M", "G", "T", "P", "E"];
    if bytes < 1024 {
        return bytes.to_string();
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value < 9.95 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        let rounded = value.round();
        if rounded >= 1024.0 && unit + 1 < UNITS.len() {
            format!("{:.1}{}", rounded / 1024.0, UNITS[unit + 1])
        } else {
            format!("{rounded:.0}{}", UNITS[unit])
        }
    }
}

/// Whether a file's mode has any execute bit set. On non-Unix platforms the
/// marker is simply off.
pub(crate) fn is_executable(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// Reads a file for the content area. Binary content says so rather than
/// spraying control bytes into the pane; an unreadable file carries its
/// reason and still names itself, so the person sees what they clicked.
pub fn read_shown_file(root: &std::path::Path, rel: &str) -> ShownFile {
    let path = root.join(rel);
    let shown = |lines: Vec<String>, error: Option<String>| ShownFile {
        rel: rel.to_string(),
        lines,
        error,
    };
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(e) => return shown(Vec::new(), Some(e.to_string())),
    };
    if !meta.is_file() {
        return shown(Vec::new(), Some("not a regular file".to_string()));
    }
    // Precheck the size from metadata, then never read more than the cap:
    // only the displayed prefix is needed, so a huge file must not be pulled
    // into memory whole.
    let total_len = meta.len();
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) => return shown(Vec::new(), Some(e.to_string())),
    };
    let mut bytes = Vec::with_capacity(total_len.min(MAX_FILE_BYTES) as usize);
    if let Err(e) = file.take(MAX_FILE_BYTES).read_to_end(&mut bytes) {
        return shown(Vec::new(), Some(e.to_string()));
    }
    let cut = bytes.len();
    let slice = &bytes[..cut];
    // A NUL in the first block is the same test `git diff` and every editor
    // use to call a file binary.
    if slice.iter().take(8192).any(|b| *b == 0) {
        return shown(Vec::new(), Some("binary file".to_string()));
    }
    let text = String::from_utf8_lossy(slice);
    let mut lines: Vec<String> = text
        .lines()
        // Tabs become four columns and control characters are stripped: an
        // unsized tab would push the line's end off the pane and control
        // bytes would move the cursor and break the frame.
        .map(sanitize_terminal_line)
        .collect();
    if total_len > cut as u64 {
        lines.push(String::new());
        lines.push(format!(
            "… the file continues ({} bytes shown of {})",
            cut, total_len
        ));
    }
    shown(lines, None)
}

pub(crate) fn panel_repo(repo: &Repository) -> PanelRepo {
    let root = &repo.root_path;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string());
    if !root.is_dir() {
        return PanelRepo {
            name,
            branch: None,
            dirty: None,
            exists: false,
        };
    }
    let status = git::repo_status(root);
    PanelRepo {
        name,
        branch: status.branch,
        dirty: status.dirty,
        exists: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_size_uses_binary_units_with_one_decimal_under_ten() {
        assert_eq!(format_size(0), "0");
        assert_eq!(format_size(812), "812");
        assert_eq!(format_size(1023), "1023");
        assert_eq!(format_size(1024), "1.0K");
        assert_eq!(format_size(4_300), "4.2K");
        assert_eq!(format_size(10 * 1024), "10K");
        assert_eq!(format_size(1_363_149), "1.3M");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0G");
        for bytes in [
            0,
            812,
            1023,
            1024,
            4_300,
            10 * 1024,
            1_363_149,
            2 * 1024 * 1024 * 1024,
            u64::MAX,
        ] {
            assert!(
                format_size(bytes).chars().count() <= 6,
                "size stays in six cells: {}",
                format_size(bytes)
            );
        }
    }
}
