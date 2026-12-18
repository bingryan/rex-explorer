use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::config::DiscoveryConfig;
use crate::error::Result;

/// A candidate project found by scanning. Discovery NEVER auto-registers
/// (spec §6.2) — callers must confirm before registering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredProject {
    pub path: PathBuf,
    pub name: String,
    pub is_git: bool,
    pub already_registered: bool,
}

/// Scan and mark which candidates are already registered.
/// This is the production path; `scan`'s `already_registered` is set only here.
pub fn scan_registered(
    config: &DiscoveryConfig,
    registry: &crate::registry::Registry,
) -> Result<Vec<DiscoveredProject>> {
    let registered: std::collections::HashSet<std::path::PathBuf> =
        registry.list()?.into_iter().map(|p| p.root_path).collect();
    Ok(scan(config)?
        .into_iter()
        .map(|mut d| {
            d.already_registered = registered.contains(&d.path);
            d
        })
        .collect())
}

/// Scan configured roots up to max_depth. Errors on individual entries are
/// skipped (permission problems, broken symlinks); only fatal errors
/// (config root unreadable at top level) fail the whole scan.
pub fn scan(config: &DiscoveryConfig) -> Result<Vec<DiscoveredProject>> {
    let mut found = Vec::new();
    if !config.enabled {
        return Ok(found);
    }
    let mut visited: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut state = ScanState {
        max_depth: config.max_depth,
        follow: config.follow_symlinks,
        hidden_directories: config.hidden_directories,
        ignore: &config.ignore,
        found: &mut found,
        visited: &mut visited,
    };
    for root in &config.roots {
        if !root.enabled {
            continue;
        }
        let root_path = crate::config::expand_tilde(&root.path)?;
        if let Ok(canonical) = std::fs::canonicalize(&root_path) {
            state.visited.insert(canonical);
        }
        state.dir(&root_path, std::path::Path::new(""), 0);
    }
    // Dedup: nested roots or symlinked overlaps may yield the same path twice.
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    Ok(found)
}

struct ScanState<'a> {
    max_depth: u32,
    follow: bool,
    hidden_directories: bool,
    ignore: &'a [String],
    found: &'a mut Vec<DiscoveredProject>,
    visited: &'a mut std::collections::HashSet<PathBuf>,
}

impl ScanState<'_> {
    fn dir(&mut self, dir: &std::path::Path, relative: &std::path::Path, depth: u32) {
        if depth >= self.max_depth {
            return;
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return, // unreadable dir: skip, don't fail the scan
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_symlink = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
            if is_symlink && !self.follow {
                continue;
            }
            // Determine real type (follows symlink entry metadata when needed).
            let is_dir = path.is_dir();
            if !is_dir {
                continue;
            }
            // Cycle guard: an identity already visited blocks recursion, but the
            // entry itself is still reported once as a candidate.
            let mut skip_recurse = false;
            if self.follow
                && let Ok(canonical) = std::fs::canonicalize(&path)
                && !self.visited.insert(canonical)
            {
                skip_recurse = true;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" {
                continue;
            }
            if name.starts_with('.') && !self.hidden_directories {
                continue;
            }
            let child_relative = relative.join(&name);
            let rel_string = child_relative.to_string_lossy().replace('\\', "/");
            if is_ignored(&rel_string, &name, self.ignore) {
                continue;
            }
            let is_git = path.join(".git").exists();
            self.found.push(DiscoveredProject {
                path: path.clone(),
                name,
                is_git,
                already_registered: false,
            });
            if !skip_recurse {
                self.dir(&path, &child_relative, depth + 1);
            }
        }
    }
}

fn is_ignored(relative: &str, name: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pattern| glob_matches(pattern, name) || glob_matches(pattern, relative))
}

/// Small glob matcher: `*` matches any run of non-`/` characters, `?` matches
/// one non-`/` character.
fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=t.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || (t[j - 1] != '/' && dp[i][j - 1]),
                '?' => t[j - 1] != '/' && dp[i - 1][j - 1],
                c => c == t[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[p.len()][t.len()]
}
