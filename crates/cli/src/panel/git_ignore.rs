//! Git-ignored matching for the Files view (Tab2).
//!
//! Per repository root we cache matchers for every `.gitignore` from the
//! repository root down to the listed directories (deeper files override
//! shallower ones, `!` negates), `.git/info/exclude`, and the global
//! `core.excludesFile`. The cache is refreshed on the background thread:
//! files are only re-read when a tracked file's mtime (or existence) changes,
//! and the render loop merely applies the cached rules to the rows it shows.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::mouse::PanelInput;

/// Matchers for one repository root.
pub struct IgnoreRules {
    repo_root: PathBuf,
    /// Directory -> matcher for the `.gitignore` in that directory.
    matchers: HashMap<PathBuf, Gitignore>,
    info_exclude: Option<Gitignore>,
    global: Option<Gitignore>,
}

impl IgnoreRules {
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Whether `path` (absolute, under the repository) is ignored. Deeper
    /// `.gitignore` files win over shallower ones; info/exclude and the global
    /// excludes file sit below every `.gitignore`.
    pub fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        if !path.starts_with(&self.repo_root) {
            return false;
        }
        let mut dir = path.parent();
        while let Some(current) = dir {
            if !current.starts_with(&self.repo_root) {
                break;
            }
            if let Some(matcher) = self.matchers.get(current) {
                match matcher.matched_path_or_any_parents(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
            if current == self.repo_root {
                break;
            }
            dir = current.parent();
        }
        for matcher in [&self.info_exclude, &self.global].into_iter().flatten() {
            match matcher.matched_path_or_any_parents(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    exists: bool,
    modified: Option<std::time::SystemTime>,
    len: u64,
}

fn stamp(path: &Path) -> Stamp {
    match std::fs::metadata(path) {
        Ok(meta) => Stamp {
            exists: true,
            modified: meta.modified().ok(),
            len: meta.len(),
        },
        Err(_) => Stamp {
            exists: false,
            modified: None,
            len: 0,
        },
    }
}

struct CachedRepo {
    git_dir: PathBuf,
    files: Vec<(PathBuf, Stamp)>,
    rules: Arc<IgnoreRules>,
}

/// Bounded-by-use cache of repository matchers. One instance lives on the
/// background worker for the panel process; tests can drive it directly.
#[derive(Default)]
pub struct IgnoreCache {
    global_excludes: HashMap<PathBuf, Option<PathBuf>>,
    repos: HashMap<PathBuf, CachedRepo>,
    rebuilds: usize,
}

impl IgnoreCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times matchers were actually rebuilt (a test hook).
    pub fn rebuilds(&self) -> usize {
        self.rebuilds
    }

    /// Refresh the matchers for the repository containing `tree_root`, given
    /// the listed directory paths. Returns `None` outside a repository.
    pub fn refresh(&mut self, tree_root: &Path, dirs: &[PathBuf]) -> Option<Arc<IgnoreRules>> {
        let canonical_root =
            std::fs::canonicalize(tree_root).unwrap_or_else(|_| tree_root.to_path_buf());
        let (repo_root, git_dir) = find_repo(&canonical_root)?;
        if !self.global_excludes.contains_key(&repo_root) {
            let resolved = resolve_global_excludes(&repo_root);
            self.global_excludes.insert(repo_root.clone(), resolved);
        }
        let global = self.global_excludes.get(&repo_root).cloned().flatten();
        let common_dir = common_git_dir(&git_dir);
        let info_exclude_path = common_dir.join("info").join("exclude");

        let mut candidate_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        let mut add_ancestors = |dir: &Path| {
            let mut current = Some(dir);
            while let Some(current_dir) = current {
                if !current_dir.starts_with(&repo_root) {
                    break;
                }
                candidate_dirs.insert(current_dir.to_path_buf());
                if current_dir == repo_root {
                    break;
                }
                current = current_dir.parent();
            }
        };
        add_ancestors(&canonical_root);
        for dir in dirs {
            if dir.starts_with(&repo_root) {
                add_ancestors(dir);
            }
        }
        let mut files: Vec<PathBuf> = candidate_dirs
            .iter()
            .map(|dir| dir.join(".gitignore"))
            .collect();
        files.push(info_exclude_path.clone());
        if let Some(global) = &global {
            files.push(global.clone());
        }
        files.sort();
        files.dedup();
        let stamps: Vec<(PathBuf, Stamp)> = files
            .iter()
            .map(|path| (path.clone(), stamp(path)))
            .collect();

        if let Some(cached) = self.repos.get_mut(&repo_root)
            && cached.git_dir == git_dir
            && !requires_rebuild(cached, &stamps)
        {
            cached.files = stamps;
            return Some(Arc::clone(&cached.rules));
        }

        let mut matchers = HashMap::new();
        for dir in &candidate_dirs {
            let file = dir.join(".gitignore");
            if file_exists(&stamps, &file)
                && let Some(matcher) = build_matcher(dir, &file)
            {
                matchers.insert(dir.clone(), matcher);
            }
        }
        let info_exclude = if file_exists(&stamps, &info_exclude_path) {
            build_matcher(&repo_root, &info_exclude_path)
        } else {
            None
        };
        let global_matcher = global.as_ref().and_then(|path| {
            if file_exists(&stamps, path) {
                build_matcher(&repo_root, path)
            } else {
                None
            }
        });
        let rules = Arc::new(IgnoreRules {
            repo_root: repo_root.clone(),
            matchers,
            info_exclude,
            global: global_matcher,
        });
        self.repos.insert(
            repo_root,
            CachedRepo {
                git_dir,
                files: stamps,
                rules: Arc::clone(&rules),
            },
        );
        self.rebuilds += 1;
        Some(rules)
    }
}

fn file_exists(stamps: &[(PathBuf, Stamp)], path: &Path) -> bool {
    stamps
        .iter()
        .find(|(candidate, _)| candidate == path)
        .is_some_and(|(_, stamp)| stamp.exists)
}

fn requires_rebuild(cached: &CachedRepo, stamps: &[(PathBuf, Stamp)]) -> bool {
    for (path, new) in stamps {
        match cached.files.iter().find(|(old_path, _)| old_path == path) {
            Some((_, old)) => {
                if old != new {
                    return true;
                }
            }
            None => {
                // A newly listed directory only matters if its .gitignore
                // exists; adding a missing candidate changes no matcher.
                if new.exists {
                    return true;
                }
            }
        }
    }
    cached
        .files
        .iter()
        .any(|(path, old)| old.exists && !stamps.iter().any(|(candidate, _)| candidate == path))
}

fn build_matcher(root: &Path, file: &Path) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(root);
    // Partial errors still keep the valid patterns from the file.
    let _ = builder.add(file);
    builder.build().ok()
}

fn find_repo(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        let dot = current.join(".git");
        match std::fs::metadata(&dot) {
            Ok(meta) if meta.is_dir() => return Some((current.to_path_buf(), dot)),
            Ok(meta) if meta.is_file() => {
                let text = std::fs::read_to_string(&dot).ok()?;
                let rest = text.strip_prefix("gitdir:")?.trim();
                let git_dir = if Path::new(rest).is_absolute() {
                    PathBuf::from(rest)
                } else {
                    current.join(rest)
                };
                let git_dir = std::fs::canonicalize(&git_dir).unwrap_or(git_dir);
                return Some((current.to_path_buf(), git_dir));
            }
            _ => {}
        }
        dir = current.parent();
    }
    None
}

fn common_git_dir(git_dir: &Path) -> PathBuf {
    if let Ok(text) = std::fs::read_to_string(git_dir.join("commondir")) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let path = Path::new(trimmed);
            return if path.is_absolute() {
                path.to_path_buf()
            } else {
                git_dir.join(path)
            };
        }
    }
    git_dir.to_path_buf()
}

/// The global excludes file: `git config --get core.excludesFile`, run in
/// the repository root so a repo-local setting is honoured, else
/// `$XDG_CONFIG_HOME/git/ignore` (or `~/.config/git/ignore`). Resolved once
/// per repository root, on the background thread.
fn resolve_global_excludes(repo_root: &Path) -> Option<PathBuf> {
    if let Ok(out) = std::process::Command::new("git")
        .current_dir(repo_root)
        .args(["config", "--path", "--get", "core.excludesFile"])
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !text.is_empty() {
            return Some(PathBuf::from(text));
        }
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))?;
    Some(config_dir.join("git").join("ignore"))
}

/// Marks each row ignored. An ignored directory makes every shown descendant
/// ignored without matching it again.
pub fn apply_ignored(rows: &mut [super::FileRow], rules: Option<&IgnoreRules>, root: &Path) {
    let mut ignored_dirs: HashMap<String, bool> = HashMap::new();
    for row in rows.iter_mut() {
        let parent_rel = row.rel.rsplit_once('/').map(|(parent, _)| parent);
        let parent_ignored = parent_rel
            .and_then(|parent| ignored_dirs.get(parent))
            .copied()
            .unwrap_or(false);
        let ignored = if parent_ignored {
            true
        } else if let Some(rules) = rules {
            rules.is_ignored(&root.join(&row.rel), row.is_dir)
        } else {
            false
        };
        row.ignored = ignored;
        if row.is_dir {
            ignored_dirs.insert(row.rel.clone(), ignored);
        }
    }
}

enum IgnoreCommand {
    Refresh {
        tree_root: PathBuf,
        dirs: Vec<PathBuf>,
    },
}

pub struct IgnoreResult {
    pub rules: Option<Arc<IgnoreRules>>,
}

/// Background matcher refresher. The render loop sends the current tree root
/// and listed directories; the worker stats the tracked files and rebuilds
/// only when something changed, waking the panel when the rules differ.
pub struct IgnoreWorker {
    commands: mpsc::Sender<IgnoreCommand>,
    results: mpsc::Receiver<IgnoreResult>,
}

impl IgnoreWorker {
    pub fn spawn(wake: mpsc::Sender<PanelInput>, stop: Arc<AtomicBool>) -> Self {
        let (command_tx, command_rx) = mpsc::channel::<IgnoreCommand>();
        let (result_tx, result_rx) = mpsc::channel::<IgnoreResult>();
        std::thread::spawn(move || {
            let mut cache = IgnoreCache::new();
            let mut last_sent: Option<Option<Arc<IgnoreRules>>> = None;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let command = match command_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                };
                // Coalesce a burst of refresh requests into the latest one.
                let IgnoreCommand::Refresh {
                    mut tree_root,
                    mut dirs,
                } = command;
                while let Ok(command) = command_rx.try_recv() {
                    let IgnoreCommand::Refresh {
                        tree_root: next_root,
                        dirs: next_dirs,
                    } = command;
                    tree_root = next_root;
                    dirs = next_dirs;
                }
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let rules = cache.refresh(&tree_root, &dirs);
                let changed = match &last_sent {
                    None => true,
                    Some(previous) => match (previous, &rules) {
                        (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
                        (None, None) => false,
                        _ => true,
                    },
                };
                if changed {
                    last_sent = Some(rules.clone());
                    if result_tx.send(IgnoreResult { rules }).is_err() {
                        return;
                    }
                    let _ = wake.send(PanelInput::Wake);
                }
            }
        });
        Self {
            commands: command_tx,
            results: result_rx,
        }
    }

    pub fn refresh(&self, tree_root: PathBuf, dirs: Vec<PathBuf>) {
        let _ = self
            .commands
            .send(IgnoreCommand::Refresh { tree_root, dirs });
    }

    pub fn try_recv(&self) -> Option<IgnoreResult> {
        self.results.try_recv().ok()
    }
}
