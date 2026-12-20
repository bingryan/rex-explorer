//! Tab3 Repository header data for the sidebar.
//!
//! Repository resolution follows the Files rule: the focused terminal's cwd
//! first, then the selected project root. Git probes run only when the
//! process-free [`RepoStamp`] changes, so an idle repository costs no `git`
//! processes per refresh tick.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rex_explorer_core::git::repo::{Head, RepoStamp, RepositoryContext, discover};
use rex_explorer_core::git::status::{ChangeKind, status};

use crate::mouse::PanelInput;

/// Which changes group a Tab3 CHANGES row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitChangeSide {
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

impl GitChangeSide {
    pub fn as_str(self) -> &'static str {
        match self {
            GitChangeSide::Staged => "staged",
            GitChangeSide::Unstaged => "unstaged",
            GitChangeSide::Untracked => "untracked",
            GitChangeSide::Conflicted => "conflicted",
        }
    }
}

/// One file row in Tab3's CHANGES section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitChangeRow {
    pub side: GitChangeSide,
    pub kind: char,
    /// Current path (the workspace's selected_file / open target).
    pub path: String,
    /// Previous path for a rename/copy.
    pub old_path: Option<String>,
}

impl GitChangeRow {
    pub fn display_path(&self) -> String {
        match &self.old_path {
            Some(old) if old != &self.path => format!("{old} → {}", self.path),
            _ => self.path.clone(),
        }
    }
}

/// Tab3 CHANGES counts and the first 10 files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitChangesSummary {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
    pub files: Vec<GitChangeRow>,
    /// Selected file from the workspace state file in this window.
    pub selected_file: Option<String>,
}

impl GitChangesSummary {
    pub fn total(&self) -> usize {
        self.staged + self.unstaged + self.untracked + self.conflicted
    }
}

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
    /// Tab3 CHANGES counts and up to 10 files.
    pub changes: GitChangesSummary,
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

/// How often the dirty marker re-runs a bounded `status` even when the
/// index/HEAD/refs stamp has not changed (work-tree edits are invisible to
/// the stamp).
pub const HEADER_STATUS_INTERVAL: Duration = Duration::from_secs(5);

fn status_summary(ctx: &RepositoryContext) -> (bool, GitChangesSummary) {
    let Some(status) = status(ctx).ok() else {
        return (false, GitChangesSummary::default());
    };
    let dirty = !(status.staged.is_empty()
        && status.unstaged.is_empty()
        && status.untracked.is_empty()
        && status.conflicted.is_empty());
    let mut summary = GitChangesSummary {
        staged: status.staged.len(),
        unstaged: status.unstaged.len(),
        untracked: status.untracked.len(),
        conflicted: status.conflicted.len(),
        files: Vec::new(),
        selected_file: None,
    };
    const MAX_FILES: usize = 10;
    let kind_letter = |kind: ChangeKind| match kind {
        ChangeKind::Added => 'A',
        ChangeKind::Modified => 'M',
        ChangeKind::Deleted => 'D',
        ChangeKind::Renamed => 'R',
        ChangeKind::Copied => 'C',
        ChangeKind::TypeChanged => 'T',
    };
    for change in &status.staged {
        if summary.files.len() >= MAX_FILES {
            break;
        }
        summary.files.push(GitChangeRow {
            side: GitChangeSide::Staged,
            kind: kind_letter(change.kind),
            path: change.path.display_lossy(),
            old_path: change.old_path.as_ref().map(|path| path.display_lossy()),
        });
    }
    for change in &status.unstaged {
        if summary.files.len() >= MAX_FILES {
            break;
        }
        summary.files.push(GitChangeRow {
            side: GitChangeSide::Unstaged,
            kind: kind_letter(change.kind),
            path: change.path.display_lossy(),
            old_path: change.old_path.as_ref().map(|path| path.display_lossy()),
        });
    }
    for path in &status.untracked {
        if summary.files.len() >= MAX_FILES {
            break;
        }
        summary.files.push(GitChangeRow {
            side: GitChangeSide::Untracked,
            kind: 'U',
            path: path.display_lossy(),
            old_path: None,
        });
    }
    for path in &status.conflicted {
        if summary.files.len() >= MAX_FILES {
            break;
        }
        summary.files.push(GitChangeRow {
            side: GitChangeSide::Conflicted,
            kind: 'U',
            path: path.display_lossy(),
            old_path: None,
        });
    }
    (dirty, summary)
}

fn header_info(ctx: &RepositoryContext, dirty: bool, changes: GitChangesSummary) -> GitHeaderInfo {
    let name = ctx
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ctx.root.display().to_string());
    let upstream = ctx.upstream.as_ref().map(|u| (u.ahead, u.behind));
    GitHeaderInfo {
        root: ctx.root.clone(),
        name,
        head: head_display(&ctx.head),
        upstream,
        dirty,
        changes,
    }
}

/// Build the header for `path` (any path inside a work tree, or a non-repo
/// directory). Runs `git`; call through [`GitHeaderCache`] on refresh ticks.
pub fn header_for(path: &Path) -> GitHeader {
    let Ok(ctx) = discover(path) else {
        return GitHeader::NotRepository;
    };
    let (dirty, changes) = status_summary(&ctx);
    GitHeader::Repository(header_info(&ctx, dirty, changes))
}

/// Process-free stamp gate around [`header_for`], plus a slower bounded
/// `status` refresh for the dirty marker so work-tree edits show up even
/// when the index/HEAD/refs stamp is unchanged.
#[derive(Debug, Default)]
pub struct GitHeaderCache {
    root: Option<PathBuf>,
    stamp: Option<RepoStamp>,
    ctx: Option<RepositoryContext>,
    header: GitHeader,
    last_status: Option<Instant>,
}

impl GitHeaderCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refresh for the current candidate root. When the root and its
    /// [`RepoStamp`] are unchanged and the 5 s status interval has not
    /// elapsed, the previous header is returned without spawning `git`.
    pub fn refresh(&mut self, root: Option<PathBuf>) -> GitHeader {
        self.refresh_at(root, Instant::now(), false)
    }

    /// Refresh and force the bounded dirty `status` probe now (used when
    /// focus returns to the panel).
    pub fn refresh_status_now(&mut self, root: Option<PathBuf>) -> GitHeader {
        self.refresh_at(root, Instant::now(), true)
    }

    fn refresh_at(&mut self, root: Option<PathBuf>, now: Instant, force_status: bool) -> GitHeader {
        let Some(root) = root else {
            self.root = None;
            self.stamp = None;
            self.ctx = None;
            self.last_status = None;
            self.header = GitHeader::NotRepository;
            return self.header.clone();
        };
        let stamp = RepoStamp::compute(&root);
        let root_changed = self.root.as_ref() != Some(&root);
        let stamp_changed = self.stamp.as_ref() != Some(&stamp);
        let status_due = force_status
            || self
                .last_status
                .is_none_or(|at| now.saturating_duration_since(at) >= HEADER_STATUS_INTERVAL);
        if !root_changed && !stamp_changed && !status_due {
            return self.header.clone();
        }
        if !root_changed && !stamp_changed && self.ctx.is_some() {
            if let Some(ctx) = &self.ctx
                && let GitHeader::Repository(info) = &mut self.header
            {
                let (dirty, changes) = status_summary(ctx);
                info.dirty = dirty;
                let selected = info.changes.selected_file.take();
                info.changes = changes;
                info.changes.selected_file = selected;
            }
            self.last_status = Some(now);
            return self.header.clone();
        }
        let (header, ctx) = match discover(&root) {
            Ok(ctx) => {
                let (dirty, changes) = status_summary(&ctx);
                (
                    GitHeader::Repository(header_info(&ctx, dirty, changes)),
                    Some(ctx),
                )
            }
            Err(_) => (GitHeader::NotRepository, None),
        };
        self.root = Some(root);
        self.stamp = Some(stamp);
        self.ctx = ctx;
        self.last_status = Some(now);
        self.header = header;
        self.header.clone()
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
enum GitTrigger {
    RefreshRoot,
    StatusNow,
}

pub struct PanelGitWorker {
    trigger: mpsc::Sender<GitTrigger>,
    shared: Arc<Mutex<PanelGitShared>>,
}

impl PanelGitWorker {
    pub fn spawn(
        session_id: Option<String>,
        shared: Arc<Mutex<PanelGitShared>>,
        wake: mpsc::Sender<PanelInput>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let (trigger, trigger_rx) = mpsc::channel::<GitTrigger>();
        let thread_shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut cache = GitHeaderCache::new();
            let mut first = true;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut refresh_root = first;
                let mut force_status = false;
                if !first {
                    match trigger_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(trigger) => {
                            let mut handle = |trigger: GitTrigger| match trigger {
                                GitTrigger::RefreshRoot => refresh_root = true,
                                GitTrigger::StatusNow => force_status = true,
                            };
                            handle(trigger);
                            while let Ok(trigger) = trigger_rx.try_recv() {
                                handle(trigger);
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                let (fallback_root, cached_live) = {
                    let Ok(guard) = thread_shared.lock() else {
                        return;
                    };
                    (guard.fallback_root.clone(), guard.live_root.clone())
                };
                let live_root = if refresh_root {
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
                let header = if force_status {
                    cache.refresh_status_now(root.clone())
                } else {
                    cache.refresh(root.clone())
                };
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
        let _ = self.trigger.send(GitTrigger::RefreshRoot);
    }

    /// Force the bounded dirty `status` probe now (focus returned).
    pub fn status_now(&self) {
        let _ = self.trigger.send(GitTrigger::StatusNow);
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

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn dirty_of(header: &GitHeader) -> bool {
        match header {
            GitHeader::Repository(info) => info.dirty,
            GitHeader::NotRepository => panic!("expected repository header"),
        }
    }

    #[test]
    fn dirty_marker_refreshes_on_the_five_second_interval_and_on_focus() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git_ok(&root, &["add", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "init"]);
        let t0 = Instant::now();

        let mut cache = GitHeaderCache::new();
        assert!(!dirty_of(&cache.refresh_at(Some(root.clone()), t0, false)));

        // Worktree edit only: the repository stamp does not change.
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        assert!(
            !dirty_of(&cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(1), false)),
            "status is not re-run before the 5 s interval"
        );
        assert!(
            dirty_of(&cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(2), true)),
            "focus-in forces an immediate status refresh"
        );

        // Same gating with a fresh cache: due exactly at 5 s.
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let mut cache = GitHeaderCache::new();
        assert!(!dirty_of(&cache.refresh_at(Some(root.clone()), t0, false)));
        std::fs::write(root.join("a.txt"), "changed again\n").unwrap();
        assert!(!dirty_of(&cache.refresh_at(
            Some(root.clone()),
            t0 + Duration::from_secs(4),
            false
        )));
        assert!(
            dirty_of(&cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(5), false)),
            "5 s interval triggers the bounded status probe"
        );
    }
}
