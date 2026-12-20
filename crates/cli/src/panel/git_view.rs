//! Tab3 Repository header data for the sidebar.
//!
//! Repository resolution follows the Files rule: the focused terminal's cwd
//! first, then the selected project root. Git probes run only when the
//! process-free [`RepoStamp`] changes, so an idle repository costs no `git`
//! processes per refresh tick.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rex_explorer_core::git::repo::{Head, RepoStamp, discover};
use rex_explorer_core::git::status::status;

use crate::mouse::PanelInput;

/// One repository header in Tab3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHeaderInfo {
    /// Canonical work-tree root (the open path's `--repo`).
    pub root: PathBuf,
    /// Repository directory name.
    pub name: String,
    /// Branch name, detached short SHA, or `unborn <branch>`.
    pub head: String,
    /// `(ahead, behind)` when an upstream is configured.
    pub upstream: Option<(u32, u32)>,
    /// Working tree has staged, unstaged, untracked, or conflicted changes.
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GitHeader {
    #[default]
    NotRepository,
    Repository(GitHeaderInfo),
}

/// Display text for a repository HEAD in the sidebar.
pub fn head_display(head: &Head) -> String {
    match head {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => oid.as_str().chars().take(7).collect(),
        Head::Unborn(name) => format!("unborn {name}"),
    }
}

/// Build the header for `path` (any path inside a work tree, or a non-repo
/// directory). Runs `git`; call through [`GitHeaderCache`] on refresh ticks.
pub fn header_for(path: &Path) -> GitHeader {
    let Ok(ctx) = discover(path) else {
        return GitHeader::NotRepository;
    };
    let dirty = status(&ctx)
        .map(|st| {
            !(st.staged.is_empty()
                && st.unstaged.is_empty()
                && st.untracked.is_empty()
                && st.conflicted.is_empty())
        })
        .unwrap_or(false);
    let name = ctx
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ctx.root.display().to_string());
    let upstream = ctx.upstream.as_ref().map(|u| (u.ahead, u.behind));
    GitHeader::Repository(GitHeaderInfo {
        root: ctx.root.clone(),
        name,
        head: head_display(&ctx.head),
        upstream,
        dirty,
    })
}

/// Process-free stamp gate around [`header_for`].
#[derive(Debug, Default)]
pub struct GitHeaderCache {
    root: Option<PathBuf>,
    stamp: Option<RepoStamp>,
    header: GitHeader,
}

impl GitHeaderCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refresh for the current candidate root. When the root and its
    /// [`RepoStamp`] are unchanged, the previous header is returned without
    /// spawning `git`.
    pub fn refresh(&mut self, root: Option<PathBuf>) -> GitHeader {
        let Some(root) = root else {
            self.root = None;
            self.stamp = None;
            self.header = GitHeader::NotRepository;
            return self.header.clone();
        };
        let stamp = RepoStamp::compute(&root);
        if self.root.as_ref() == Some(&root) && self.stamp.as_ref() == Some(&stamp) {
            return self.header.clone();
        }
        let header = header_for(&root);
        self.root = Some(root);
        self.stamp = Some(stamp);
        self.header = header.clone();
        header
    }
}

/// Shared state between the panel render loop and its background Git
/// worker. The render loop never spawns `rex` or `git` for the Git header.
#[derive(Debug, Default)]
pub struct PanelGitShared {
    /// Currently selected project name (updated by the render loop).
    pub project_ref: Option<String>,
    /// Registered root of that project, the fallback when no live terminal
    /// cwd is known.
    pub fallback_root: Option<PathBuf>,
    /// Cached `live_terminal_dir` result; `None` until first resolved.
    pub live_root: Option<Option<PathBuf>>,
    /// Effective workspace root for this frame.
    pub root: Option<PathBuf>,
    /// Latest repository header.
    pub header: GitHeader,
}

/// Background refresher for Tab3: resolves the focused terminal's cwd only
/// when triggered (Rex events, focus, project/view changes) and runs the
/// stamp-gated Git header probe off the render loop. Fresh results wake the
/// panel through the input channel.
pub struct PanelGitWorker {
    trigger: mpsc::Sender<()>,
    shared: Arc<Mutex<PanelGitShared>>,
}

impl PanelGitWorker {
    pub fn spawn(
        session_id: Option<String>,
        shared: Arc<Mutex<PanelGitShared>>,
        wake: mpsc::Sender<PanelInput>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let (trigger, trigger_rx) = mpsc::channel::<()>();
        let thread_shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut cache = GitHeaderCache::new();
            let mut first = true;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let triggered = if first {
                    true
                } else {
                    match trigger_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(()) => {
                            while trigger_rx.try_recv().is_ok() {}
                            true
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => false,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                };
                let (project_ref, fallback_root, cached_live) = {
                    let Ok(guard) = thread_shared.lock() else {
                        return;
                    };
                    (
                        guard.project_ref.clone(),
                        guard.fallback_root.clone(),
                        guard.live_root.clone(),
                    )
                };
                let _ = project_ref;
                let live_root = if first || triggered {
                    Some(crate::panel::viewer_bridge::live_terminal_dir(
                        session_id.as_deref(),
                    ))
                } else {
                    cached_live
                };
                let root = live_root
                    .clone()
                    .flatten()
                    .or(fallback_root)
                    .or_else(|| std::env::current_dir().ok());
                let header = cache.refresh(root.clone());
                let changed = {
                    let Ok(mut guard) = thread_shared.lock() else {
                        return;
                    };
                    let changed = guard.root != root || guard.header != header;
                    guard.live_root = live_root;
                    guard.root = root;
                    guard.header = header;
                    changed
                };
                if changed && wake.send(PanelInput::Wake).is_err() {
                    return;
                }
                first = false;
            }
        });
        Self { trigger, shared }
    }

    /// Ask the worker to re-resolve the focused terminal's cwd now.
    pub fn trigger(&self) {
        let _ = self.trigger.send(());
    }

    pub fn shared(&self) -> Arc<Mutex<PanelGitShared>> {
        Arc::clone(&self.shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_core::git::repo::Oid;

    #[test]
    fn head_display_formats_branch_detached_and_unborn() {
        assert_eq!(head_display(&Head::Branch("main".into())), "main");
        let oid = Oid::new("0123456789abcdef0123456789abcdef01234567").unwrap();
        assert_eq!(head_display(&Head::Detached(oid)), "0123456");
        assert_eq!(head_display(&Head::Unborn("main".into())), "unborn main");
    }

    #[test]
    fn cache_without_root_is_not_a_repository() {
        let mut cache = GitHeaderCache::new();
        assert_eq!(cache.refresh(None), GitHeader::NotRepository);
    }
}
