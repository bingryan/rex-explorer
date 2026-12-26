//! Workspace pane state: repository context, active view, and the Back stack.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rex_explorer_core::git::blame::{Blame, BlameLine};
use rex_explorer_core::git::commit::{CommitDetail, CommitPage, GitCommit, SignatureStatus};
use rex_explorer_core::git::compare::{BranchCompare, CompareTarget};
use rex_explorer_core::git::conflict::{ConflictEntry, ConflictKind, SideLabels};
use rex_explorer_core::git::diff::{DiffPair, DiffSide, LoadedBlob};
use rex_explorer_core::git::exec::CancelToken;
use rex_explorer_core::git::graph::{GraphBuilder, GraphRow};
use rex_explorer_core::git::history::FileHistoryEntry;
use rex_explorer_core::git::in_progress::InProgressKind;
use rex_explorer_core::git::reflog::{ReflogEntry, ReflogHead};
use rex_explorer_core::git::refs::GitRef;
use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext};
use rex_explorer_core::git::stash::{StashDetail, StashPart};
use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus};
use rex_explorer_core::git::submodule::SubmoduleEntry;
use rex_explorer_core::git::write::AmendInfo;

use crate::diff::{FileDiff, PatchView};

use super::ops::OperationState;
use super::stash_action::StashAction;

/// Back stack depth cap. Internal jumps push; sidebar navigation replaces the
/// top instead of growing without bound.
pub const MAX_BACK: usize = 50;

/// Entries kept by the bounded blame and blob caches.
pub const CACHE_CAPACITY: usize = 32;

/// Small insertion-ordered cache that evicts the least recently used entry.
#[derive(Debug, Clone)]
pub struct LruCache<K, V> {
    capacity: usize,
    tick: u64,
    entries: HashMap<K, (V, u64)>,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(key)?;
        entry.1 = tick;
        Some(&entry.0)
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (value, tick));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChangesFilter {
    #[default]
    All,
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Staged,
    Unstaged,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::Staged => "staged",
            Side::Unstaged => "unstaged",
        }
    }
}

/// One view plus its selection and scroll position. Back restores these
/// exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewState {
    Changes {
        filter: ChangesFilter,
        selected: Option<(Side, RepoPath)>,
        scroll: usize,
    },
    Graph {
        selected: Option<Oid>,
        top: usize,
    },
    Commit {
        id: Oid,
        selected_file: Option<RepoPath>,
        scroll: usize,
    },
    FileDiff {
        pair: DiffPair,
        path: RepoPath,
        scroll: usize,
    },
    Compare {
        commit: Oid,
        target: CompareTarget,
        selected: Option<RepoPath>,
        scroll: usize,
    },
    Worktrees {
        selected: Option<PathBuf>,
        scroll: usize,
    },
    History {
        path: RepoPath,
        selected: Option<Oid>,
        scroll: usize,
    },
    Blob {
        rev: Oid,
        path: RepoPath,
        scroll: usize,
    },
    BranchCompare {
        base: String,
        target: String,
        tab: CompareTab,
        selected_file: Option<RepoPath>,
        selected_commit: Option<Oid>,
        scroll: usize,
    },
    Blame {
        path: RepoPath,
        rev: Option<Oid>,
        selected_line: Option<u32>,
        scroll: usize,
    },
    Stash {
        index: usize,
        sha: Oid,
        selected: Option<(StashPart, RepoPath)>,
        scroll: usize,
    },
    Reflog {
        ref_name: String,
        selected: Option<usize>,
        scroll: usize,
    },
    SessionChanges {
        session_id: String,
        agent: String,
        live: bool,
        base_oid: Option<Oid>,
        worktree_path: PathBuf,
        selected: Option<RepoPath>,
        scroll: usize,
    },
}

/// Which tab of the Branch Compare view is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareTab {
    #[default]
    MergeBase,
    Direct,
    Commits,
}

impl CompareTab {
    pub fn label(self) -> &'static str {
        match self {
            CompareTab::MergeBase => "Changes (merge base)",
            CompareTab::Direct => "Changes (direct)",
            CompareTab::Commits => "Commits",
        }
    }
}

/// One worktree row in the workspace Worktrees view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeRow {
    pub path: PathBuf,
    pub name: String,
    pub parent: Option<String>,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub is_main: bool,
    pub is_current: bool,
    pub dirty_count: u64,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub missing: bool,
    pub summary_error: bool,
    pub head_time: i64,
}

/// Worktrees query state (last good rows kept across errors).
#[derive(Debug, Clone, Default)]
pub struct WorktreesState {
    pub rows: Vec<WorktreeRow>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
}

impl ViewState {
    pub fn title(&self) -> &'static str {
        match self {
            ViewState::Changes { .. } => "Changes",
            ViewState::Graph { .. } => "Commit Graph",
            ViewState::Commit { .. } => "Commit Detail",
            ViewState::FileDiff { .. } => "File Diff",
            ViewState::Compare { .. } => "Compare",
            ViewState::Worktrees { .. } => "Worktrees",
            ViewState::History { .. } => "File History",
            ViewState::Blob { .. } => "File",
            ViewState::BranchCompare { .. } => "Branch Compare",
            ViewState::Blame { .. } => "Blame",
            ViewState::Stash { .. } => "Stash Detail",
            ViewState::Reflog { .. } => "Reflog",
            ViewState::SessionChanges { .. } => "Session Changes",
        }
    }

    /// What the placeholder line names as the view's target.
    pub fn placeholder_target(&self) -> String {
        match self {
            ViewState::Changes { selected, .. } => match selected {
                Some((side, path)) => format!("{} {}", side.label(), path.display_lossy()),
                None => "working tree".to_string(),
            },
            ViewState::Graph { selected, .. } => match selected {
                Some(oid) => oid.as_str().to_string(),
                None => "all commits".to_string(),
            },
            ViewState::Commit { id, .. } => id.as_str().to_string(),
            ViewState::FileDiff { path, .. } => path.display_lossy(),
            ViewState::Compare { commit, target, .. } => {
                format!("{}..{}", short_oid(commit), target.label())
            }
            ViewState::Worktrees { selected, .. } => match selected {
                Some(path) => path.display().to_string(),
                None => "all worktrees".to_string(),
            },
            ViewState::History { path, .. } => path.display_lossy(),
            ViewState::Blob { rev, path, .. } => {
                format!("{} @ {}", path.display_lossy(), short_oid(rev))
            }
            ViewState::BranchCompare { base, target, .. } => format!("{base} ← {target}"),
            ViewState::Blame { path, rev, .. } => match rev {
                Some(rev) => format!("{} @ {}", path.display_lossy(), short_oid(rev)),
                None => format!("{} (working tree)", path.display_lossy()),
            },
            ViewState::Stash { index, .. } => format!("stash@{{{index}}}"),
            ViewState::Reflog { ref_name, .. } => ref_name.clone(),
            ViewState::SessionChanges {
                agent,
                session_id,
                worktree_path,
                ..
            } => {
                if agent.is_empty() && session_id.is_empty() {
                    worktree_path.display().to_string()
                } else {
                    format!("{agent} · {session_id}")
                }
            }
        }
    }
}

fn default_view() -> ViewState {
    ViewState::Changes {
        filter: ChangesFilter::All,
        selected: None,
        scroll: 0,
    }
}

/// Which changes group a file row belongs to (design §10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangesSide {
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

impl ChangesSide {
    pub fn label(self) -> &'static str {
        match self {
            ChangesSide::Staged => "Staged",
            ChangesSide::Unstaged => "Unstaged",
            ChangesSide::Untracked => "Untracked",
            ChangesSide::Conflicted => "Conflicted",
        }
    }

    /// Wire name shared with the sidebar's `GitChangeSide`.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangesSide::Staged => "staged",
            ChangesSide::Unstaged => "unstaged",
            ChangesSide::Untracked => "untracked",
            ChangesSide::Conflicted => "conflicted",
        }
    }

    /// Selection side stored in `ViewState::Changes`.
    pub fn side(self) -> Side {
        match self {
            ChangesSide::Staged => Side::Staged,
            ChangesSide::Unstaged | ChangesSide::Untracked | ChangesSide::Conflicted => {
                Side::Unstaged
            }
        }
    }

    /// Revision pair for the preview/File Diff view (design §9).
    pub fn diff_pair(self, head: Option<&Oid>) -> DiffPair {
        match self {
            ChangesSide::Staged => DiffPair {
                old: match head {
                    Some(oid) => DiffSide::Rev(oid.clone()),
                    None => DiffSide::Empty,
                },
                new: DiffSide::Index,
            },
            ChangesSide::Unstaged | ChangesSide::Conflicted => DiffPair {
                old: DiffSide::Index,
                new: DiffSide::WorkTree,
            },
            ChangesSide::Untracked => DiffPair {
                old: DiffSide::Empty,
                new: DiffSide::WorkTree,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

impl RowKind {
    pub fn letter(self) -> char {
        match self {
            RowKind::Added => 'A',
            RowKind::Modified => 'M',
            RowKind::Deleted => 'D',
            RowKind::Renamed => 'R',
            RowKind::Copied => 'C',
            RowKind::TypeChanged => 'T',
            RowKind::Untracked | RowKind::Conflicted => 'U',
        }
    }

    pub fn from_change_kind(kind: ChangeKind) -> Self {
        match kind {
            ChangeKind::Added => RowKind::Added,
            ChangeKind::Modified => RowKind::Modified,
            ChangeKind::Deleted => RowKind::Deleted,
            ChangeKind::Renamed => RowKind::Renamed,
            ChangeKind::Copied => RowKind::Copied,
            ChangeKind::TypeChanged => RowKind::TypeChanged,
        }
    }
}

/// One file row in the Changes view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub side: ChangesSide,
    pub path: RepoPath,
    pub old_path: Option<RepoPath>,
    pub kind: RowKind,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub binary: bool,
    /// Gitlink (submodule) entry: rendered with a `submodule` marker and the
    /// recorded/checked-out SHAs instead of a text diff.
    pub submodule: bool,
    /// Commit recorded in the superproject gitlink, when known.
    pub recorded: Option<Oid>,
    /// Submodule work-tree HEAD, when initialized and checked.
    pub checked_out: Option<Oid>,
}

impl ChangeRow {
    pub fn display_path(&self) -> String {
        match &self.old_path {
            Some(old) if *old != self.path => {
                format!("{} → {}", old.display_lossy(), self.path.display_lossy())
            }
            _ => self.path.display_lossy(),
        }
    }

    pub fn stats_label(&self) -> String {
        if self.binary {
            "bin".to_string()
        } else {
            match (self.additions, self.deletions) {
                (Some(a), Some(d)) => format!("+{a} −{d}"),
                _ => String::new(),
            }
        }
    }

    pub fn selection(&self) -> (Side, RepoPath) {
        (self.side.side(), self.path.clone())
    }
}

/// One display row in the Changes list: a group heading or a file row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesDisplayRow {
    Group { side: ChangesSide, count: usize },
    File(ChangeRow),
}

/// Loaded diff preview for the selected Changes row.
#[derive(Debug, Clone, Default)]
pub struct DiffPreview {
    pub file: Option<FileDiff>,
    pub patch: Option<PatchView>,
    pub loading: bool,
    pub error: Option<String>,
    pub side: Option<ChangesSide>,
    pub path: Option<RepoPath>,
}

/// Separate async signature query state for the open Commit Detail commit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignatureState {
    pub oid: Option<Oid>,
    pub loading: bool,
    pub status: Option<SignatureStatus>,
    pub generation: Option<u64>,
}

/// Commit Detail query/preview state (last good detail kept across errors).
#[derive(Debug, Clone, Default)]
pub struct CommitViewState {
    pub detail: Option<CommitDetail>,
    pub refs: Vec<GitRef>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
    pub signature: SignatureState,
}

/// Loaded File Diff view state.
#[derive(Debug, Clone, Default)]
pub struct FileDiffView {
    pub file: Option<FileDiff>,
    pub patch: Option<PatchView>,
    pub loading: bool,
    pub error: Option<String>,
    pub pair: Option<DiffPair>,
    pub path: Option<RepoPath>,
    pub old_path: Option<RepoPath>,
}

/// In-progress operation banner state: detected kind and conflict count.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InProgressState {
    pub kind: Option<InProgressKind>,
    pub conflicts: Option<usize>,
    /// Cherry-pick/revert with no conflicts and nothing staged vs HEAD.
    pub empty: bool,
    pub generation: Option<u64>,
    pub loading: bool,
}

impl InProgressState {
    /// `Continue` is offered only when the operation is detected, no
    /// conflicted paths remain, and the result is not empty.
    pub fn continue_enabled(&self) -> bool {
        !self.empty
            && self.kind.is_some_and(|kind| kind.continue_available())
            && self.conflicts == Some(0)
    }
}

/// File History view query/preview state.
#[derive(Debug, Clone, Default)]
pub struct HistoryState {
    pub path: Option<RepoPath>,
    pub entries: Vec<FileHistoryEntry>,
    pub page: usize,
    pub has_more: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
}

/// Read-only blob viewer state (`cat-file blob`, capped at 64 KiB).
#[derive(Debug, Clone, Default)]
pub struct BlobState {
    pub rev: Option<Oid>,
    pub path: Option<RepoPath>,
    pub data: Option<LoadedBlob>,
    pub loading: bool,
    pub error: Option<String>,
}

/// Blame view query state.
#[derive(Debug, Clone, Default)]
pub struct BlameState {
    pub path: Option<RepoPath>,
    pub rev: Option<Oid>,
    pub data: Option<Blame>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
}

/// Stash Detail query/preview state.
#[derive(Debug, Clone, Default)]
pub struct StashState {
    pub index: Option<usize>,
    pub sha: Option<Oid>,
    pub detail: Option<StashDetail>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
}

/// Reflog selection captured before a reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogSelection {
    pub index: usize,
    pub selector: String,
    pub sha: String,
    /// Newest entry identity when the selection was captured.
    pub newest: Option<ReflogHead>,
}

/// Reflog view query state (paginated newest-first entries).
#[derive(Debug, Clone, Default)]
pub struct ReflogState {
    pub ref_name: Option<String>,
    pub entries: Vec<ReflogEntry>,
    pub has_more: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub note: Option<String>,
    /// Retry the next page even when the viewport is not near the end.
    pub retry_load_more: bool,
    /// Selection to restore after a generation reload.
    pub pending_selection: Option<ReflogSelection>,
    pub generation: Option<u64>,
    /// Newest entry identity from the last loaded page, used to detect a
    /// reflog that changed between pages.
    pub newest: Option<ReflogHead>,
    /// Skip offsets that already returned a successful page in this load.
    pub answered_pages: HashSet<usize>,
}

/// A stash action routed from the sidebar, waiting for the pane's dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStashAction {
    pub index: usize,
    pub sha: Oid,
    pub action: StashAction,
}

/// A tag action routed from the sidebar, waiting for the pane's dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTagAction {
    pub name: String,
    pub target: Oid,
    pub action: super::tag_action::TagAction,
}

/// Branch Compare view query/preview state.
#[derive(Debug, Clone, Default)]
pub struct BranchCompareState {
    pub base: Option<String>,
    pub target: Option<String>,
    pub page: usize,
    pub data: Option<BranchCompare>,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
}

/// Compare view query/preview state (commit vs HEAD/working tree).
#[derive(Debug, Clone, Default)]
pub struct CompareState {
    pub files: Option<Vec<FileChange>>,
    pub pair: Option<DiffPair>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
}

/// Session Changes view query state: compare base against the worktree.
#[derive(Debug, Clone, Default)]
pub struct SessionChangesState {
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub live: bool,
    pub worktree_path: Option<PathBuf>,
    pub base: Option<Oid>,
    pub from_first_commit: bool,
    pub no_tracked: bool,
    pub files: Option<Vec<FileChange>>,
    pub pair: Option<DiffPair>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub preview: DiffPreview,
}

/// One commit's verified attribution enriched with pane metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitAgentLink {
    pub block_id: Option<String>,
    pub agent: String,
    pub session_id: String,
    pub live: bool,
    pub status: Option<String>,
    pub worktree_path: PathBuf,
}

/// The single live pane observed in one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeAgentLink {
    pub block_id: String,
    pub agent: String,
    pub session_id: Option<String>,
    pub status: Option<String>,
    pub worktree_path: PathBuf,
}

/// Agent attribution/observation cache for the workspace pane. Loaded on
/// the reader thread and refreshed with a 2 s TTL per generation.
#[derive(Debug, Clone, Default)]
pub struct AgentUiState {
    pub repo_root: Option<PathBuf>,
    pub generation: Option<u64>,
    pub loaded_at: Option<Instant>,
    pub commits: HashMap<Oid, CommitAgentLink>,
    pub worktrees: HashMap<PathBuf, WorktreeAgentLink>,
}

/// Active commit graph filter. Mirrors the core `LogQuery` filter fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphFilter {
    pub author: Option<String>,
    pub paths: Vec<RepoPath>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub pickaxe: Option<String>,
}

impl GraphFilter {
    pub fn is_active(&self) -> bool {
        self.author.is_some()
            || !self.paths.is_empty()
            || self.since.is_some()
            || self.until.is_some()
            || self.pickaxe.is_some()
    }

    /// Whether non-path filters are active. Author/date/`-S` filters can
    /// emit commits without rewriting parents, so parents outside the loaded
    /// set must be pruned even when a path filter is also active.
    pub fn prunes_unloaded_parents(&self) -> bool {
        self.author.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.pickaxe.is_some()
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(author) = &self.author {
            parts.push(format!("author: {author}"));
        }
        for path in &self.paths {
            parts.push(format!("path: {}", path.display_lossy()));
        }
        if let Some(since) = &self.since {
            parts.push(format!("since: {since}"));
        }
        if let Some(until) = &self.until {
            parts.push(format!("until: {until}"));
        }
        if let Some(pickaxe) = &self.pickaxe {
            parts.push(format!("contains: {pickaxe}"));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// Commit Graph query state: pages stitched incrementally with one carried
/// [`GraphBuilder`], plus refs/HEAD for decorations.
#[derive(Debug, Clone, Default)]
pub struct GraphState {
    pub commits: Vec<GitCommit>,
    pub refs: Vec<GitRef>,
    pub head: Option<Oid>,
    pub rows: Vec<GraphRow>,
    pub builder: GraphBuilder,
    pub has_more: bool,
    pub shallow: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
    pub generation: Option<u64>,
    pub max_cells: usize,
    pub overflow: bool,
    pub filter: GraphFilter,
    pub simplified: bool,
    pub cancelled: bool,
    /// Set when the user cancelled a filtered search; suppresses automatic
    /// retries until refresh, a filter change, or an explicit Load more.
    pub paused: bool,
    /// Generation at which the user cancelled. A first-page cancel leaves
    /// `generation` unset, so this pins the cancel latch until a generation
    /// bump moves past it.
    pub paused_at: Option<u64>,
    /// Explicit Load more requested after a cancellation.
    pub retry_load_more: bool,
    /// Parents as returned by Git for each commit in `commits`, kept so
    /// re-pruning against all loaded commits can reconnect a parent that
    /// arrived on a later page.
    raw_parents: Vec<Vec<Oid>>,
    /// Set when an in-flight filtered search was cancelled because the Graph
    /// view was hidden; that cancellation is silent.
    pub hidden_cancel: bool,
    pub cancel: Option<CancelToken>,
}

impl GraphState {
    /// Append one loaded page (skip 0 resets the accumulated history).
    pub fn apply_page(&mut self, generation: u64, skip: usize, page: CommitPage, shallow: bool) {
        let simplified = page.simplified;
        if skip == 0 {
            self.commits.clear();
            self.raw_parents.clear();
            self.rows.clear();
            self.max_cells = 0;
            self.overflow = false;
            self.builder = GraphBuilder::new().with_head(page.head.as_ref());
            self.refs = page.refs.clone();
            self.head = page.head.clone();
            self.shallow = shallow;
            self.generation = Some(generation);
            self.loading = false;
            self.loading_more = false;
            self.error = None;
            self.simplified = simplified;
        }
        self.simplified = simplified;
        self.cancelled = false;
        self.paused = false;
        self.paused_at = None;
        self.retry_load_more = false;
        self.hidden_cancel = false;
        self.cancel = None;
        self.has_more = page.has_more;
        if self.filter.prunes_unloaded_parents() {
            self.raw_parents
                .extend(page.commits.iter().map(|commit| commit.parents.clone()));
            self.commits.extend(page.commits);
            let loaded: HashSet<Oid> = self
                .commits
                .iter()
                .map(|commit| commit.id.clone())
                .collect();
            for (commit, raw) in self.commits.iter_mut().zip(&self.raw_parents) {
                commit.parents = raw
                    .iter()
                    .filter(|parent| loaded.contains(*parent))
                    .cloned()
                    .collect();
            }
            // A parent loaded on this page may reconnect an earlier commit,
            // so rebuild lanes from the whole loaded set.
            self.builder = GraphBuilder::new().with_head(self.head.as_ref());
            self.rows.clear();
            self.max_cells = 0;
            self.overflow = false;
            let new_rows = self.builder.rows(&self.commits);
            for row in &new_rows {
                let cells = row.cells.len();
                self.max_cells = self.max_cells.max(cells.min(10));
                if cells > 10 {
                    self.overflow = true;
                }
            }
            self.rows = new_rows;
        } else {
            let new_rows = self.builder.rows(&page.commits);
            for row in &new_rows {
                let cells = row.cells.len();
                self.max_cells = self.max_cells.max(cells.min(10));
                if cells > 10 {
                    self.overflow = true;
                }
            }
            self.rows.extend(new_rows);
            self.commits.extend(page.commits);
        }
        if skip > 0 {
            self.loading_more = false;
            self.error = None;
        }
    }

    pub fn commit(&self, oid: &Oid) -> Option<&GitCommit> {
        self.commits.iter().find(|commit| &commit.id == oid)
    }

    pub fn refs_for(&self, oid: &Oid) -> Vec<&GitRef> {
        self.refs
            .iter()
            .filter(|git_ref| &git_ref.target == oid)
            .collect()
    }

    /// Row index (including connector rows) of the commit with `oid`.
    pub fn row_index_for(&self, oid: &Oid) -> Option<usize> {
        let commit_index = self.commits.iter().position(|commit| &commit.id == oid)?;
        self.rows
            .iter()
            .position(|row| row.commit == Some(commit_index))
    }

    /// Commits matching a search query in the loaded pages: subject or
    /// author substring, or SHA prefix (case-insensitive).
    pub fn matching_commits(&self, query: &str) -> Vec<Oid> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.commits
            .iter()
            .filter(|commit| commit_matches(commit, &needle))
            .map(|commit| commit.id.clone())
            .collect()
    }

    /// First matching commit in the loaded pages.
    pub fn first_match(&self, query: &str) -> Option<Oid> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.commits
            .iter()
            .find(|commit| commit_matches(commit, &needle))
            .map(|commit| commit.id.clone())
    }

    /// First matching commit strictly after `after` (or from the start when
    /// `after` is `None` or no longer loaded).
    pub fn next_match_after(&self, query: &str, after: Option<&Oid>) -> Option<Oid> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        let start = after
            .and_then(|oid| self.commits.iter().position(|commit| &commit.id == oid))
            .map(|index| index + 1)
            .unwrap_or(0);
        self.commits
            .iter()
            .skip(start)
            .find(|commit| commit_matches(commit, &needle))
            .map(|commit| commit.id.clone())
    }
}

/// Active Commit Graph search (query, last match cursor, and whether more
/// pages must be loaded to finish the search).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSearch {
    pub query: String,
    pub pending: bool,
    pub cursor: Option<Oid>,
    pub needs_resolve: bool,
}

/// Case-insensitive commit search predicate; `needle` must be lowercase.
pub fn commit_matches(commit: &GitCommit, needle: &str) -> bool {
    commit.id.as_str().starts_with(needle)
        || commit.subject.to_ascii_lowercase().contains(needle)
        || commit.author_name.to_ascii_lowercase().contains(needle)
        || commit
            .author_email
            .as_ref()
            .is_some_and(|email| email.to_ascii_lowercase().contains(needle))
}

/// Changes-view query state (last good data kept across errors).
#[derive(Debug, Clone, Default)]
pub struct ChangesState {
    pub status: Option<GitStatus>,
    pub head_oid: Option<Oid>,
    /// Unmerged paths with their conflict kind, aligned with `status.conflicted`.
    pub conflicts: Vec<ConflictEntry>,
    /// Submodule status rows loaded with the Changes query, keyed by path.
    pub submodules: Vec<SubmoduleEntry>,
    /// Human labels for the conflict "ours"/"theirs" stages.
    pub side_labels: SideLabels,
    pub loading: bool,
    pub error: Option<String>,
    pub preview: DiffPreview,
    /// Generation of the last successfully loaded status.
    pub loaded_generation: Option<u64>,
}

/// Fresh amend availability for the current HEAD generation.
#[derive(Debug, Clone, Default)]
pub struct AmendState {
    pub generation: Option<u64>,
    pub info: Option<AmendInfo>,
}

/// A sidebar file click waiting for a fresh status to resolve its pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFileDiff {
    pub path: RepoPath,
    /// Status generation at or after which the request was issued.
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct GitWorkspaceState {
    pub repo: RepositoryContext,
    pub generation: u64,
    pub view: ViewState,
    pub back: Vec<ViewState>,
    /// Footer notice (e.g. the control socket could not be bound).
    pub notice: Option<String>,
    /// Rex window and block this workspace belongs to (one layer per window).
    pub window_id: Option<String>,
    pub block_id: Option<String>,
    /// Write/dialog operation state and the footer result notice.
    pub op: OperationState,
    /// Changes query/preview state.
    pub changes: ChangesState,
    /// Commit Graph pages, refs, and computed rows.
    pub graph: GraphState,
    /// Active Graph search (subject/author/SHA prefix).
    pub graph_search: Option<GraphSearch>,
    /// Commit Detail view data.
    pub commit: CommitViewState,
    /// Immutable commit detail cache keyed by `(repo_root, oid)`.
    pub commit_cache: HashMap<(PathBuf, Oid), CommitDetail>,
    /// File Diff view data (B4b).
    pub file_diff: FileDiffView,
    /// Compare view data (commit vs HEAD/working tree).
    pub compare: CompareState,
    /// In-progress operation banner state.
    pub in_progress: InProgressState,
    /// Amend availability for the last commit.
    pub amend: AmendState,
    /// A sidebar file click waiting for status to resolve its pair.
    pub pending_file_diff: Option<PendingFileDiff>,
    /// Pending branch checkout requested from the sidebar or a ref chip.
    pub pending_checkout: Option<String>,
    /// Pending branch-management action routed from the sidebar or a link.
    pub pending_branch_action: Option<super::branch_action::BranchAction>,
    /// Worktrees view data.
    pub worktrees: WorktreesState,
    /// File History view data.
    pub history: HistoryState,
    /// Read-only blob viewer data.
    pub blob: BlobState,
    /// Bounded LRU blob cache keyed by `(repo_root, rev, path)`.
    pub blob_cache: LruCache<(PathBuf, Oid, RepoPath), LoadedBlob>,
    /// Branch Compare view data.
    pub branch_compare: BranchCompareState,
    /// Blame view data.
    pub blame: BlameState,
    /// Bounded LRU blame cache keyed by `(repo_root, rev, path)` with the
    /// generation it was loaded under (immutable revisions are reused across
    /// generations).
    pub blame_cache: LruCache<(PathBuf, Option<Oid>, RepoPath), (u64, Blame)>,
    /// Stash Detail view data.
    pub stash: StashState,
    /// Reflog view data.
    pub reflog: ReflogState,
    /// Pending stash action routed from the sidebar.
    pub pending_stash_action: Option<PendingStashAction>,
    /// Pending tag action routed from the sidebar.
    pub pending_tag_action: Option<PendingTagAction>,
    /// Session Changes view data.
    pub session: SessionChangesState,
    /// Agent attribution and worktree pane cache.
    pub agent: AgentUiState,
    /// Block id passed by the palette/CLI to resolve a Session Changes view.
    pub pending_session_block: Option<String>,
}

impl GitWorkspaceState {
    pub fn new(repo: RepositoryContext) -> Self {
        Self::with_view(repo, default_view())
    }

    pub fn with_view(repo: RepositoryContext, view: ViewState) -> Self {
        Self {
            repo,
            generation: 0,
            view,
            back: Vec::new(),
            notice: None,
            window_id: None,
            block_id: None,
            op: OperationState::default(),
            changes: ChangesState::default(),
            graph: GraphState::default(),
            graph_search: None,
            commit: CommitViewState::default(),
            commit_cache: HashMap::new(),
            file_diff: FileDiffView::default(),
            compare: CompareState::default(),
            in_progress: InProgressState::default(),
            amend: AmendState::default(),
            pending_file_diff: None,
            pending_checkout: None,
            pending_branch_action: None,
            worktrees: WorktreesState::default(),
            history: HistoryState::default(),
            blob: BlobState::default(),
            blob_cache: LruCache::new(CACHE_CAPACITY),
            branch_compare: BranchCompareState::default(),
            blame: BlameState::default(),
            blame_cache: LruCache::new(CACHE_CAPACITY),
            stash: StashState::default(),
            reflog: ReflogState::default(),
            pending_stash_action: None,
            pending_tag_action: None,
            session: SessionChangesState::default(),
            agent: AgentUiState::default(),
            pending_session_block: None,
        }
    }

    /// Internal navigation: remember the current view, then show `next`.
    /// The stack is capped at [`MAX_BACK`] by dropping the oldest entry.
    pub fn push_view(&mut self, next: ViewState) {
        if self.back.len() >= MAX_BACK {
            self.back.remove(0);
        }
        self.back.push(self.view.clone());
        self.view = next;
        self.clear_pending_session_block_if_left();
    }

    /// Clear the palette/CLI block id once the Session Changes view is left
    /// so returning later cannot resolve against a stale pane.
    pub fn clear_pending_session_block_if_left(&mut self) {
        if !matches!(self.view, ViewState::SessionChanges { .. }) {
            self.pending_session_block = None;
        }
    }

    /// Sidebar navigation: replace the top of the Back stack with the current
    /// view instead of growing the stack. With an empty stack, remember the
    /// current view as the first entry.
    pub fn navigate(&mut self, next: ViewState) {
        if let Some(top) = self.back.last_mut() {
            *top = self.view.clone();
        } else {
            self.back.push(self.view.clone());
        }
        self.view = next;
        self.clear_pending_session_block_if_left();
    }

    /// Go back one view. Returns false when the stack is empty.
    pub fn back(&mut self) -> bool {
        match self.back.pop() {
            Some(previous) => {
                self.view = previous;
                self.clear_pending_session_block_if_left();
                true
            }
            None => false,
        }
    }

    /// Leave the Stash Detail view after its entry was popped, dropped, or
    /// used for a branch: return to the previous view, or Changes.
    pub fn leave_stash_view(&mut self) {
        if matches!(self.view, ViewState::Stash { .. }) && !self.back() {
            self.view = default_view();
        }
    }

    /// Switch to another repository: the Back stack no longer applies.
    pub fn switch_repo(&mut self, repo: RepositoryContext) {
        if let Some(token) = self.graph.cancel.take() {
            token.cancel();
        }
        self.repo = repo;
        self.generation = self.generation.wrapping_add(1);
        self.back.clear();
        self.view = default_view();
        self.changes = ChangesState::default();
        self.graph = GraphState::default();
        self.graph_search = None;
        self.commit = CommitViewState::default();
        self.file_diff = FileDiffView::default();
        self.compare = CompareState::default();
        self.in_progress = InProgressState::default();
        self.amend = AmendState::default();
        self.pending_file_diff = None;
        self.pending_checkout = None;
        self.pending_branch_action = None;
        self.worktrees = WorktreesState::default();
        self.history = HistoryState::default();
        self.blob = BlobState::default();
        self.branch_compare = BranchCompareState::default();
        self.blame = BlameState::default();
        self.stash = StashState::default();
        self.reflog = ReflogState::default();
        self.pending_stash_action = None;
        self.session = SessionChangesState::default();
        self.agent = AgentUiState::default();
        self.pending_session_block = None;
    }

    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        let _ = self.repo.refresh();
        self.generation
    }

    /// Replace the active commit graph filter, reset paging/selection, and
    /// bump the generation so stale pages are dropped.
    pub fn set_graph_filter(&mut self, filter: GraphFilter) -> bool {
        if self.graph.filter == filter {
            return false;
        }
        if let Some(token) = self.graph.cancel.take() {
            token.cancel();
        }
        self.graph = GraphState {
            filter,
            ..Default::default()
        };
        if let ViewState::Graph { selected, top, .. } = &mut self.view {
            *selected = None;
            *top = 0;
        }
        self.bump_generation();
        true
    }

    /// Amend facts for the current repository generation, if loaded.
    pub fn amend_info(&self) -> Option<&AmendInfo> {
        (self.amend.generation == Some(self.generation))
            .then_some(self.amend.info.as_ref())
            .flatten()
    }

    /// Whether the Commit Detail view is showing HEAD.
    pub fn viewing_head_commit(&self) -> bool {
        let ViewState::Commit { id, .. } = &self.view else {
            return false;
        };
        self.amend_info().is_some_and(|info| &info.head == id)
    }

    /// Whether an `Amend…` link belongs in the current view: HEAD exists, is
    /// not a merge, and no operation is in progress.
    pub fn amend_offered(&self) -> bool {
        self.in_progress.kind.is_none() && self.amend_info().is_some_and(|info| !info.merge)
    }

    /// Whether the amend action can run (offered and HEAD is not published).
    pub fn amend_enabled(&self) -> bool {
        self.amend_offered()
            && self
                .amend_info()
                .is_some_and(|info| info.published_reason().is_none())
    }

    /// Shown on the disabled amend link and in the hint line when HEAD is
    /// already published (reachable from a remote or tagged).
    pub fn amend_disabled_reason(&self) -> Option<String> {
        let visible = match &self.view {
            ViewState::Changes { .. } => self.amend_offered(),
            ViewState::Commit { .. } => self.amend_offered() && self.viewing_head_commit(),
            _ => false,
        };
        visible
            .then(|| self.amend_info().and_then(AmendInfo::published_reason))
            .flatten()
    }

    /// Move the active view's scroll offset by `delta` rows (negative = up).
    pub fn scroll_by(&mut self, delta: isize) {
        fn apply(value: &mut usize, delta: isize) {
            *value = if delta >= 0 {
                value.saturating_add(delta as usize)
            } else {
                value.saturating_sub(delta.unsigned_abs())
            };
        }
        match &mut self.view {
            ViewState::Changes { scroll, .. }
            | ViewState::Commit { scroll, .. }
            | ViewState::FileDiff { scroll, .. }
            | ViewState::Compare { scroll, .. }
            | ViewState::Worktrees { scroll, .. }
            | ViewState::History { scroll, .. }
            | ViewState::Blob { scroll, .. }
            | ViewState::BranchCompare { scroll, .. }
            | ViewState::Blame { scroll, .. }
            | ViewState::Stash { scroll, .. }
            | ViewState::Reflog { scroll, .. }
            | ViewState::SessionChanges { scroll, .. } => apply(scroll, delta),
            ViewState::Graph { top, .. } => apply(top, delta),
        }
    }

    /// Currently selected worktree row (falls back to the current worktree).
    pub fn selected_worktree(&self) -> Option<&WorktreeRow> {
        let ViewState::Worktrees { selected, .. } = &self.view else {
            return None;
        };
        if let Some(path) = selected
            && let Some(row) = self.worktrees.rows.iter().find(|row| &row.path == path)
        {
            return Some(row);
        }
        self.worktrees
            .rows
            .iter()
            .find(|row| row.is_current)
            .or_else(|| self.worktrees.rows.first())
    }

    /// Default the Worktrees selection to the current worktree (or the
    /// first row) when none is stored; an existing selection survives
    /// refreshes while it still exists.
    pub fn resolve_worktree_selection(&mut self) {
        let Some(default) = self
            .worktrees
            .rows
            .iter()
            .find(|row| row.is_current)
            .or_else(|| self.worktrees.rows.first())
            .map(|row| row.path.clone())
        else {
            return;
        };
        if let ViewState::Worktrees { selected, .. } = &mut self.view {
            let still_exists = selected
                .as_ref()
                .is_some_and(|path| self.worktrees.rows.iter().any(|row| &row.path == path));
            if !still_exists {
                *selected = Some(default);
            }
        }
    }

    /// Move the Worktrees selection by `delta` rows.
    pub fn move_worktree_selection(&mut self, delta: isize) -> bool {
        if self.worktrees.rows.is_empty() {
            return false;
        }
        let current = self
            .selected_worktree()
            .map(|row| row.path.clone())
            .and_then(|path| self.worktrees.rows.iter().position(|row| row.path == path));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(self.worktrees.rows.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let path = self.worktrees.rows[next].path.clone();
        if let ViewState::Worktrees { selected, .. } = &mut self.view {
            if selected.as_ref() == Some(&path) {
                return false;
            }
            *selected = Some(path);
            true
        } else {
            false
        }
    }

    /// Keep the selected worktree inside the visible list window.
    pub fn reveal_selected_worktree(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::Worktrees { selected, scroll } = &mut self.view else {
            return;
        };
        let Some(path) = selected.clone() else {
            return;
        };
        let Some(index) = self.worktrees.rows.iter().position(|row| row.path == path) else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// All visible change rows for the current filter, grouped in display
    /// order (Staged / Unstaged / Untracked / Conflicted).
    pub fn change_rows(&self) -> Vec<ChangeRow> {
        let Some(status) = &self.changes.status else {
            return Vec::new();
        };
        let filter = match &self.view {
            ViewState::Changes { filter, .. } => *filter,
            _ => ChangesFilter::All,
        };
        let submodule_for = |path: &RepoPath| {
            self.changes
                .submodules
                .iter()
                .find(|entry| entry.path == path.display_lossy())
        };
        let mut rows = Vec::new();
        if matches!(filter, ChangesFilter::All | ChangesFilter::Staged) {
            rows.extend(status.staged.iter().map(|change| {
                let entry = submodule_for(&change.path);
                ChangeRow {
                    side: ChangesSide::Staged,
                    path: change.path.clone(),
                    old_path: change.old_path.clone(),
                    kind: RowKind::from_change_kind(change.kind),
                    additions: change.additions,
                    deletions: change.deletions,
                    binary: change.binary,
                    submodule: change.submodule,
                    recorded: entry.map(|entry| entry.recorded.clone()),
                    checked_out: entry.and_then(|entry| entry.checked_out.clone()),
                }
            }));
        }
        if matches!(filter, ChangesFilter::All | ChangesFilter::Unstaged) {
            rows.extend(status.unstaged.iter().map(|change| {
                let entry = submodule_for(&change.path);
                ChangeRow {
                    side: ChangesSide::Unstaged,
                    path: change.path.clone(),
                    old_path: change.old_path.clone(),
                    kind: RowKind::from_change_kind(change.kind),
                    additions: change.additions,
                    deletions: change.deletions,
                    binary: change.binary,
                    submodule: change.submodule,
                    recorded: entry.map(|entry| entry.recorded.clone()),
                    checked_out: entry.and_then(|entry| entry.checked_out.clone()),
                }
            }));
        }
        if matches!(filter, ChangesFilter::All | ChangesFilter::Untracked) {
            rows.extend(status.untracked.iter().map(|path| ChangeRow {
                side: ChangesSide::Untracked,
                path: path.clone(),
                old_path: None,
                kind: RowKind::Untracked,
                additions: None,
                deletions: None,
                binary: false,
                submodule: false,
                recorded: None,
                checked_out: None,
            }));
        }
        if matches!(filter, ChangesFilter::All | ChangesFilter::Conflicted) {
            rows.extend(status.conflicted.iter().map(|path| {
                let entry = submodule_for(path);
                ChangeRow {
                    side: ChangesSide::Conflicted,
                    path: path.clone(),
                    old_path: None,
                    kind: RowKind::Conflicted,
                    additions: None,
                    deletions: None,
                    binary: false,
                    submodule: entry.is_some(),
                    recorded: entry.map(|entry| entry.recorded.clone()),
                    checked_out: entry.and_then(|entry| entry.checked_out.clone()),
                }
            }));
        }
        rows
    }

    /// Display rows with group headings and counts.
    pub fn changes_display_rows(&self) -> Vec<ChangesDisplayRow> {
        let rows = self.change_rows();
        let filter = match &self.view {
            ViewState::Changes { filter, .. } => *filter,
            _ => ChangesFilter::All,
        };
        let mut out = Vec::new();
        for side in [
            ChangesSide::Staged,
            ChangesSide::Unstaged,
            ChangesSide::Untracked,
            ChangesSide::Conflicted,
        ] {
            let matching: Vec<ChangeRow> = rows
                .iter()
                .filter(|row| row.side == side)
                .cloned()
                .collect();
            let wanted = match (filter, side) {
                (ChangesFilter::All, _) => !matching.is_empty(),
                (ChangesFilter::Staged, ChangesSide::Staged)
                | (ChangesFilter::Unstaged, ChangesSide::Unstaged)
                | (ChangesFilter::Untracked, ChangesSide::Untracked)
                | (ChangesFilter::Conflicted, ChangesSide::Conflicted) => true,
                _ => false,
            };
            if !wanted {
                continue;
            }
            out.push(ChangesDisplayRow::Group {
                side,
                count: matching.len(),
            });
            out.extend(matching.into_iter().map(ChangesDisplayRow::File));
        }
        out
    }

    /// Overall counts and line stats for the Changes header.
    pub fn changes_summary(&self) -> (usize, u32, u32) {
        let Some(status) = &self.changes.status else {
            return (0, 0, 0);
        };
        let count = status.staged.len()
            + status.unstaged.len()
            + status.untracked.len()
            + status.conflicted.len();
        let (mut additions, mut deletions) = (0u32, 0u32);
        for change in status.staged.iter().chain(status.unstaged.iter()) {
            additions = additions.saturating_add(change.additions.unwrap_or(0));
            deletions = deletions.saturating_add(change.deletions.unwrap_or(0));
        }
        (count, additions, deletions)
    }

    /// Resolve the selected Changes row, preferring the stored side and
    /// falling back to status membership.
    pub fn selected_change(&self) -> Option<ChangeRow> {
        let ViewState::Changes {
            selected: Some((side, path)),
            ..
        } = &self.view
        else {
            return None;
        };
        let rows = self.change_rows();
        if let Some(row) = rows
            .iter()
            .find(|row| row.side.side() == *side && row.path == *path)
        {
            return Some(row.clone());
        }
        // Untracked/conflicted selections are stored under Side::Unstaged.
        rows.into_iter().find(|row| row.path == *path)
    }

    pub fn change_row_for(&self, side: ChangesSide, path: &RepoPath) -> Option<ChangeRow> {
        self.change_rows()
            .into_iter()
            .find(|row| row.side == side && row.path == *path)
    }

    /// Conflict entry for a path, when the latest status loaded one.
    pub fn conflict_entry(&self, path: &RepoPath) -> Option<&ConflictEntry> {
        self.changes
            .conflicts
            .iter()
            .find(|entry| entry.path == *path)
    }

    /// Conflict kind for a path, when the latest status loaded one.
    pub fn conflict_kind(&self, path: &RepoPath) -> Option<ConflictKind> {
        self.conflict_entry(path).map(|entry| entry.kind)
    }

    /// Conflict entry for the selected Changes row or File Diff target.
    pub fn selected_conflict_entry(&self) -> Option<&ConflictEntry> {
        let path = match &self.view {
            ViewState::Changes { .. } => {
                let row = self.selected_change()?;
                (row.side == ChangesSide::Conflicted).then_some(row.path)?
            }
            ViewState::FileDiff { .. } => {
                let (side, path) = self.file_diff_target()?;
                (side == ChangesSide::Conflicted).then_some(path)?
            }
            _ => return None,
        };
        self.conflict_entry(&path)
    }

    pub fn pair_for(&self, side: ChangesSide) -> DiffPair {
        side.diff_pair(self.changes.head_oid.as_ref())
    }

    /// Store a freshly loaded detail, selecting the first file when the
    /// previous selection no longer exists.
    pub fn apply_commit_detail(
        &mut self,
        detail: CommitDetail,
        refs: Vec<GitRef>,
        generation: u64,
    ) {
        let oid = detail.commit.id.clone();
        if self
            .commit
            .signature
            .oid
            .as_ref()
            .is_some_and(|sig_oid| sig_oid != &oid)
        {
            self.commit.signature = SignatureState::default();
        }
        self.commit_cache
            .insert((self.repo.root.clone(), oid.clone()), detail.clone());
        let previous = match &self.view {
            ViewState::Commit { selected_file, .. } => selected_file.clone(),
            _ => None,
        };
        let selected = previous
            .filter(|path| detail.files.iter().any(|change| &change.path == path))
            .or_else(|| detail.files.first().map(|change| change.path.clone()));
        if let ViewState::Commit {
            id, selected_file, ..
        } = &mut self.view
        {
            *id = oid;
            *selected_file = selected;
        }
        self.commit.detail = Some(detail);
        self.commit.refs = refs;
        self.commit.loading = false;
        self.commit.error = None;
        self.commit.generation = Some(generation);
        self.commit.preview = DiffPreview::default();
    }

    pub fn selected_commit_file(&self) -> Option<&rex_explorer_core::git::status::FileChange> {
        let ViewState::Commit { selected_file, .. } = &self.view else {
            return None;
        };
        let detail = self.commit.detail.as_ref()?;
        match selected_file {
            Some(path) => detail.files.iter().find(|change| &change.path == path),
            None => detail.files.first(),
        }
    }

    /// Revision pair for the selected Commit Detail file: first parent vs
    /// commit (root commit has an empty old side).
    pub fn commit_diff_pair(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let change = self.selected_commit_file()?;
        let detail = self.commit.detail.as_ref()?;
        let old = match detail.commit.parents.first() {
            Some(parent) => DiffSide::Rev(parent.clone()),
            None => DiffSide::Empty,
        };
        Some((
            DiffPair {
                old,
                new: DiffSide::Rev(detail.commit.id.clone()),
            },
            change.path.clone(),
            change.old_path.clone(),
        ))
    }

    /// Files in the loaded stash detail grouped Staged / Unstaged /
    /// Untracked, in display order.
    pub fn stash_files(&self) -> Vec<(StashPart, &FileChange)> {
        let Some(detail) = &self.stash.detail else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        rows.extend(
            detail
                .staged
                .iter()
                .map(|change| (StashPart::Staged, change)),
        );
        rows.extend(
            detail
                .unstaged
                .iter()
                .map(|change| (StashPart::Unstaged, change)),
        );
        rows.extend(
            detail
                .untracked
                .iter()
                .map(|change| (StashPart::Untracked, change)),
        );
        rows
    }

    /// Selected stash file (falls back to the first file).
    pub fn selected_stash_file(&self) -> Option<(StashPart, &FileChange)> {
        let ViewState::Stash { selected, .. } = &self.view else {
            return None;
        };
        let files = self.stash_files();
        if let Some((part, path)) = selected
            && let Some((selected_part, change)) = files
                .iter()
                .find(|(candidate, change)| candidate == part && &change.path == path)
        {
            return Some((*selected_part, change));
        }
        files.into_iter().next()
    }

    /// Revision pair, path, and old path for the selected stash file.
    pub fn stash_diff_target(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let (part, change) = self.selected_stash_file()?;
        let detail = self.stash.detail.as_ref()?;
        let pair = detail.diff_pair(part)?;
        Some((pair, change.path.clone(), change.old_path.clone()))
    }

    /// Default the Stash selection to the first file when none is stored or
    /// the stored file disappeared.
    pub fn resolve_stash_selection(&mut self) {
        let first = self
            .stash_files()
            .first()
            .map(|(part, change)| (*part, change.path.clone()));
        let still_exists = match &self.view {
            ViewState::Stash {
                selected: Some((part, path)),
                ..
            } => self
                .stash_files()
                .iter()
                .any(|(candidate, change)| candidate == part && &change.path == path),
            _ => false,
        };
        if !still_exists && let ViewState::Stash { selected, .. } = &mut self.view {
            *selected = first;
        }
    }

    /// Move the Stash file selection by `delta` rows.
    pub fn move_stash_file_selection(&mut self, delta: isize) -> bool {
        let files: Vec<(StashPart, RepoPath)> = self
            .stash_files()
            .into_iter()
            .map(|(part, change)| (part, change.path.clone()))
            .collect();
        if files.is_empty() {
            return false;
        }
        let ViewState::Stash { selected, .. } = &self.view else {
            return false;
        };
        let current = selected.as_ref().and_then(|(part, path)| {
            files
                .iter()
                .position(|(candidate, file)| candidate == part && file == path)
        });
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(files.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let selection = files[next].clone();
        let ViewState::Stash { selected, .. } = &mut self.view else {
            return false;
        };
        if *selected == Some(selection.clone()) {
            return false;
        }
        *selected = Some(selection);
        self.stash.preview = DiffPreview::default();
        true
    }

    /// Selected File History entry (falls back to the first entry).
    pub fn selected_history_entry(&self) -> Option<&FileHistoryEntry> {
        let ViewState::History { selected, .. } = &self.view else {
            return None;
        };
        if let Some(oid) = selected
            && let Some(entry) = self
                .history
                .entries
                .iter()
                .find(|entry| &entry.commit.id == oid)
        {
            return Some(entry);
        }
        self.history.entries.first()
    }

    /// Default the History selection to the newest entry when none is stored;
    /// an existing selection survives refreshes while it still exists.
    pub fn resolve_history_selection(&mut self) {
        let first = self
            .history
            .entries
            .first()
            .map(|entry| entry.commit.id.clone());
        let still_exists = match &self.view {
            ViewState::History {
                selected: Some(oid),
                ..
            } => self
                .history
                .entries
                .iter()
                .any(|entry| &entry.commit.id == oid),
            _ => false,
        };
        if !still_exists && let ViewState::History { selected, .. } = &mut self.view {
            *selected = first;
        }
    }

    /// Move the History selection by `delta` entries.
    pub fn move_history_selection(&mut self, delta: isize) -> bool {
        if self.history.entries.is_empty() {
            return false;
        }
        let ViewState::History { selected, .. } = &self.view else {
            return false;
        };
        let current = selected.as_ref().and_then(|oid| {
            self.history
                .entries
                .iter()
                .position(|entry| &entry.commit.id == oid)
        });
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => {
                (index + delta as usize).min(self.history.entries.len() - 1)
            }
            Some(index) => index,
            None => 0,
        };
        let oid = self.history.entries[next].commit.id.clone();
        let ViewState::History { selected, .. } = &mut self.view else {
            return false;
        };
        if selected.as_ref() == Some(&oid) {
            return false;
        }
        *selected = Some(oid);
        self.history.preview = DiffPreview::default();
        true
    }

    /// Keep the selected History entry inside the visible list window.
    pub fn reveal_selected_history(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::History {
            selected: Some(oid),
            ..
        } = &self.view
        else {
            return;
        };
        let Some(index) = self
            .history
            .entries
            .iter()
            .position(|entry| &entry.commit.id == oid)
        else {
            return;
        };
        let ViewState::History { scroll, .. } = &mut self.view else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Revision pair, path at that commit, and old path for the selected
    /// File History entry.
    pub fn history_diff_target(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let entry = self.selected_history_entry()?;
        Some((
            entry.diff_pair(),
            entry.path.clone(),
            entry.old_path.clone(),
        ))
    }

    /// Files for the active Branch Compare changes tab.
    pub fn branch_compare_files(&self) -> Option<&[FileChange]> {
        let ViewState::BranchCompare { tab, .. } = &self.view else {
            return None;
        };
        let data = self.branch_compare.data.as_ref()?;
        match tab {
            CompareTab::MergeBase => data.merge_base_changes.as_deref(),
            CompareTab::Direct => Some(data.direct_changes.as_slice()),
            CompareTab::Commits => None,
        }
    }

    /// Summary counts and line stats for the active Branch Compare tab.
    pub fn branch_compare_summary(&self) -> (usize, u32, u32) {
        let Some(files) = self.branch_compare_files() else {
            return (0, 0, 0);
        };
        let (mut additions, mut deletions) = (0u32, 0u32);
        for change in files {
            additions = additions.saturating_add(change.additions.unwrap_or(0));
            deletions = deletions.saturating_add(change.deletions.unwrap_or(0));
        }
        (files.len(), additions, deletions)
    }

    pub fn selected_branch_compare_file(&self) -> Option<&FileChange> {
        let ViewState::BranchCompare { selected_file, .. } = &self.view else {
            return None;
        };
        let files = self.branch_compare_files()?;
        match selected_file {
            Some(path) => files.iter().find(|change| &change.path == path),
            None => files.first(),
        }
    }

    /// Default the selected file to the first entry of the active tab; keep
    /// an existing selection while it still exists.
    pub fn resolve_branch_compare_selection(&mut self) {
        let files = self.branch_compare_files().map(|files| {
            files
                .iter()
                .map(|change| change.path.clone())
                .collect::<Vec<_>>()
        });
        let commits: Vec<Oid> = self
            .branch_compare
            .data
            .as_ref()
            .map(|data| {
                data.target_only
                    .iter()
                    .chain(data.base_only.iter())
                    .map(|commit| commit.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let ViewState::BranchCompare {
            tab,
            selected_file,
            selected_commit,
            ..
        } = &mut self.view
        else {
            return;
        };
        if matches!(tab, CompareTab::Commits) {
            let still = selected_commit
                .as_ref()
                .is_some_and(|oid| commits.iter().any(|candidate| candidate == oid));
            if !still {
                *selected_commit = commits.first().cloned();
            }
        } else {
            let paths = files.unwrap_or_default();
            let still = selected_file
                .as_ref()
                .is_some_and(|path| paths.iter().any(|candidate| candidate == path));
            if !still {
                *selected_file = paths.first().cloned();
            }
        }
    }

    /// Move the Branch Compare file selection by `delta` rows.
    pub fn move_branch_compare_file_selection(&mut self, delta: isize) -> bool {
        let Some(files) = self.branch_compare_files() else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        let ViewState::BranchCompare { selected_file, .. } = &self.view else {
            return false;
        };
        let current = selected_file
            .as_ref()
            .and_then(|path| files.iter().position(|change| &change.path == path));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(files.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let next_path = files[next].path.clone();
        let ViewState::BranchCompare { selected_file, .. } = &mut self.view else {
            return false;
        };
        if selected_file.as_ref() == Some(&next_path) {
            return false;
        }
        *selected_file = Some(next_path);
        self.branch_compare.preview = DiffPreview::default();
        true
    }

    /// Keep the selected Branch Compare file inside the visible list window.
    pub fn reveal_selected_branch_compare_file(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::BranchCompare {
            selected_file: Some(path),
            ..
        } = &self.view
        else {
            return;
        };
        let Some(index) = self
            .branch_compare_files()
            .and_then(|files| files.iter().position(|change| &change.path == path))
        else {
            return;
        };
        let ViewState::BranchCompare { scroll, .. } = &mut self.view else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Revision pair and selected file for the active Branch Compare tab.
    pub fn branch_compare_diff_target(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let ViewState::BranchCompare { tab, .. } = &self.view else {
            return None;
        };
        let data = self.branch_compare.data.as_ref()?;
        let change = self.selected_branch_compare_file()?;
        let old = match tab {
            CompareTab::MergeBase => DiffSide::Rev(data.merge_base.clone()?),
            CompareTab::Direct => DiffSide::Rev(data.base.clone()),
            CompareTab::Commits => return None,
        };
        Some((
            DiffPair {
                old,
                new: DiffSide::Rev(data.target.clone()),
            },
            change.path.clone(),
            change.old_path.clone(),
        ))
    }

    pub fn branch_compare_commits(&self) -> Vec<&GitCommit> {
        let Some(data) = self.branch_compare.data.as_ref() else {
            return Vec::new();
        };
        data.target_only
            .iter()
            .chain(data.base_only.iter())
            .collect()
    }

    pub fn selected_branch_compare_commit(&self) -> Option<&GitCommit> {
        let ViewState::BranchCompare {
            selected_commit: Some(oid),
            ..
        } = &self.view
        else {
            return None;
        };
        self.branch_compare_commits()
            .into_iter()
            .find(|commit| &commit.id == oid)
    }

    /// Move the Branch Compare commit selection by `delta` commits.
    pub fn move_branch_compare_commit_selection(&mut self, delta: isize) -> bool {
        let commits: Vec<Oid> = self
            .branch_compare_commits()
            .into_iter()
            .map(|commit| commit.id.clone())
            .collect();
        if commits.is_empty() {
            return false;
        }
        let ViewState::BranchCompare {
            selected_commit, ..
        } = &self.view
        else {
            return false;
        };
        let current = selected_commit
            .as_ref()
            .and_then(|oid| commits.iter().position(|candidate| candidate == oid));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(commits.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let oid = commits[next].clone();
        let ViewState::BranchCompare {
            selected_commit, ..
        } = &mut self.view
        else {
            return false;
        };
        if selected_commit.as_ref() == Some(&oid) {
            return false;
        }
        *selected_commit = Some(oid);
        true
    }

    /// Keep the selected Branch Compare commit inside the visible list
    /// window (the list includes the two section headings).
    pub fn reveal_selected_branch_compare_commit(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::BranchCompare {
            selected_commit: Some(oid),
            ..
        } = &self.view
        else {
            return;
        };
        let Some(data) = self.branch_compare.data.as_ref() else {
            return;
        };
        let target_empty = data.target_only.is_empty();
        let base_empty = data.base_only.is_empty();
        let target_commits_start = 1 + usize::from(target_empty);
        let base_heading = target_commits_start + data.target_only.len();
        let base_commits_start = base_heading + 1 + usize::from(base_empty);
        let index = if let Some(position) = data.target_only.iter().position(|c| &c.id == oid) {
            target_commits_start + position
        } else if let Some(position) = data.base_only.iter().position(|c| &c.id == oid) {
            base_commits_start + position
        } else {
            return;
        };
        let ViewState::BranchCompare { scroll, .. } = &mut self.view else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Selected blame line (falls back to the first line).
    pub fn selected_blame_line(&self) -> Option<&BlameLine> {
        let ViewState::Blame { selected_line, .. } = &self.view else {
            return None;
        };
        let lines = &self.blame.data.as_ref()?.lines;
        if let Some(number) = selected_line
            && let Some(line) = lines.iter().find(|line| line.final_line == *number)
        {
            return Some(line);
        }
        lines.first()
    }

    /// Default the blame selection to the first line; keep an existing
    /// selection while that line still exists.
    pub fn resolve_blame_selection(&mut self) {
        let Some(first) = self
            .blame
            .data
            .as_ref()
            .and_then(|blame| blame.lines.first())
            .map(|line| line.final_line)
        else {
            return;
        };
        let still_exists = match &self.view {
            ViewState::Blame {
                selected_line: Some(number),
                ..
            } => self
                .blame
                .data
                .as_ref()
                .is_some_and(|blame| blame.lines.iter().any(|line| line.final_line == *number)),
            _ => false,
        };
        if !still_exists && let ViewState::Blame { selected_line, .. } = &mut self.view {
            *selected_line = Some(first);
        }
    }

    /// Move the blame line selection by `delta` lines.
    pub fn move_blame_selection(&mut self, delta: isize) -> bool {
        let Some(lines) = self.blame.data.as_ref().map(|blame| &blame.lines) else {
            return false;
        };
        if lines.is_empty() {
            return false;
        }
        let ViewState::Blame { selected_line, .. } = &self.view else {
            return false;
        };
        let current = selected_line
            .as_ref()
            .and_then(|number| lines.iter().position(|line| line.final_line == *number));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(lines.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let number = lines[next].final_line;
        let ViewState::Blame { selected_line, .. } = &mut self.view else {
            return false;
        };
        if *selected_line == Some(number) {
            return false;
        }
        *selected_line = Some(number);
        true
    }

    /// Keep the selected blame line inside the visible window.
    pub fn reveal_selected_blame(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        let ViewState::Blame {
            selected_line: Some(number),
            ..
        } = &self.view
        else {
            return;
        };
        let Some(index) = self.blame.data.as_ref().and_then(|blame| {
            blame
                .lines
                .iter()
                .position(|line| line.final_line == *number)
        }) else {
            return;
        };
        let ViewState::Blame { scroll, .. } = &mut self.view else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + height {
            *scroll = index + 1 - height;
        }
    }

    /// Summary counts and line stats for the Compare view.
    pub fn compare_summary(&self) -> (usize, u32, u32) {
        let Some(files) = &self.compare.files else {
            return (0, 0, 0);
        };
        let (mut additions, mut deletions) = (0u32, 0u32);
        for change in files {
            additions = additions.saturating_add(change.additions.unwrap_or(0));
            deletions = deletions.saturating_add(change.deletions.unwrap_or(0));
        }
        (files.len(), additions, deletions)
    }

    pub fn selected_compare_file(&self) -> Option<&FileChange> {
        let ViewState::Compare { selected, .. } = &self.view else {
            return None;
        };
        let files = self.compare.files.as_ref()?;
        match selected {
            Some(path) => files.iter().find(|change| &change.path == path),
            None => files.first(),
        }
    }

    /// Revision pair and file for the selected Compare row.
    pub fn compare_diff_target(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let pair = self.compare.pair.clone()?;
        let change = self.selected_compare_file()?;
        Some((pair, change.path.clone(), change.old_path.clone()))
    }

    /// Default the Compare selection to the first file; an existing
    /// selection survives refreshes while it still exists.
    pub fn resolve_compare_selection(&mut self) {
        let Some(files) = &self.compare.files else {
            return;
        };
        let first = files.first().map(|change| change.path.clone());
        if let ViewState::Compare { selected, .. } = &mut self.view {
            let still_exists = selected
                .as_ref()
                .is_some_and(|path| files.iter().any(|change| &change.path == path));
            if !still_exists {
                *selected = first;
            }
        }
    }

    /// Move the Compare view file selection by `delta` rows.
    pub fn move_compare_selection(&mut self, delta: isize) -> bool {
        let Some(files) = &self.compare.files else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        let ViewState::Compare { selected, .. } = &self.view else {
            return false;
        };
        let current = selected
            .as_ref()
            .and_then(|path| files.iter().position(|change| &change.path == path));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(files.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let next_path = files[next].path.clone();
        let ViewState::Compare { selected, .. } = &mut self.view else {
            return false;
        };
        if selected.as_ref() == Some(&next_path) {
            return false;
        }
        *selected = Some(next_path);
        true
    }

    /// Keep the selected Compare row inside the visible list window.
    pub fn reveal_selected_compare(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::Compare {
            selected, scroll, ..
        } = &mut self.view
        else {
            return;
        };
        let Some(path) = selected.clone() else {
            return;
        };
        let Some(index) = self
            .compare
            .files
            .as_ref()
            .and_then(|files| files.iter().position(|change| change.path == path))
        else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Look up a rename's old path for a revision pair from the commit cache
    /// or the loaded Compare view.
    pub fn revision_old_path(&self, pair: &DiffPair, path: &RepoPath) -> Option<RepoPath> {
        if self.compare.pair.as_ref() == Some(pair)
            && let Some(files) = &self.compare.files
            && let Some(change) = files.iter().find(|change| &change.path == path)
        {
            return change.old_path.clone();
        }
        if let Some(data) = &self.branch_compare.data {
            let merge_base_pair = data.merge_base.as_ref().map(|merge_base| DiffPair {
                old: DiffSide::Rev(merge_base.clone()),
                new: DiffSide::Rev(data.target.clone()),
            });
            let direct_pair = DiffPair {
                old: DiffSide::Rev(data.base.clone()),
                new: DiffSide::Rev(data.target.clone()),
            };
            let files = if merge_base_pair.as_ref() == Some(pair) {
                data.merge_base_changes.as_deref()
            } else if direct_pair == *pair {
                Some(data.direct_changes.as_slice())
            } else {
                None
            };
            if let Some(files) = files
                && let Some(change) = files.iter().find(|change| &change.path == path)
            {
                return change.old_path.clone();
            }
        }
        if let Some(blame) = &self.blame.data
            && let DiffSide::Rev(new_oid) = &pair.new
        {
            let old_oid = match &pair.old {
                DiffSide::Rev(oid) => Some(oid),
                _ => None,
            };
            if let Some(line) = blame.lines.iter().find(|line| {
                &line.commit == new_oid
                    && &line.path == path
                    && line.previous.as_ref().is_some_and(|previous| {
                        Some(&previous.commit) == old_oid && previous.path != line.path
                    })
            }) {
                return line.previous.as_ref().map(|previous| previous.path.clone());
            }
        }
        let DiffSide::Rev(oid) = &pair.new else {
            return None;
        };
        if let Some(detail) = &self.commit.detail
            && &detail.commit.id == oid
        {
            return detail
                .files
                .iter()
                .find(|change| &change.path == path)
                .and_then(|change| change.old_path.clone());
        }
        if let Some(detail) = &self.stash.detail {
            for (part, change) in [
                (StashPart::Staged, &detail.staged),
                (StashPart::Unstaged, &detail.unstaged),
                (StashPart::Untracked, &detail.untracked),
            ] {
                if let Some(change) = change.iter().find(|change| &change.path == path)
                    && detail.diff_pair(part).as_ref() == Some(pair)
                {
                    return change.old_path.clone();
                }
            }
        }
        self.commit_cache
            .get(&(self.repo.root.clone(), oid.clone()))
            .and_then(|detail| {
                detail
                    .files
                    .iter()
                    .find(|change| &change.path == path)
                    .and_then(|change| change.old_path.clone())
            })
    }

    /// Commit attribution enriched with pane metadata, when loaded.
    pub fn commit_agent(&self, oid: &Oid) -> Option<&CommitAgentLink> {
        self.agent.commits.get(oid)
    }

    /// The single live pane in a worktree, when loaded.
    pub fn worktree_agent(&self, path: &Path) -> Option<&WorktreeAgentLink> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.agent
            .worktrees
            .get(&canonical)
            .or_else(|| self.agent.worktrees.get(path))
    }

    /// Summary counts and line stats for the Session Changes view.
    pub fn session_summary(&self) -> (usize, u32, u32) {
        let Some(files) = &self.session.files else {
            return (0, 0, 0);
        };
        let (mut additions, mut deletions) = (0u32, 0u32);
        for change in files {
            additions = additions.saturating_add(change.additions.unwrap_or(0));
            deletions = deletions.saturating_add(change.deletions.unwrap_or(0));
        }
        (files.len(), additions, deletions)
    }

    pub fn selected_session_file(&self) -> Option<&FileChange> {
        let ViewState::SessionChanges { selected, .. } = &self.view else {
            return None;
        };
        let files = self.session.files.as_ref()?;
        match selected {
            Some(path) => files.iter().find(|change| &change.path == path),
            None => files.first(),
        }
    }

    /// Revision pair and selected file for the Session Changes view.
    pub fn session_diff_target(&self) -> Option<(DiffPair, RepoPath, Option<RepoPath>)> {
        let pair = self.session.pair.clone()?;
        let change = self.selected_session_file()?;
        Some((pair, change.path.clone(), change.old_path.clone()))
    }

    /// Default the Session Changes selection to the first file.
    pub fn resolve_session_selection(&mut self) {
        let Some(files) = &self.session.files else {
            return;
        };
        let first = files.first().map(|change| change.path.clone());
        if let ViewState::SessionChanges { selected, .. } = &mut self.view {
            let still_exists = selected
                .as_ref()
                .is_some_and(|path| files.iter().any(|change| &change.path == path));
            if !still_exists {
                *selected = first;
            }
        }
    }

    /// Move the Session Changes file selection by `delta` rows.
    pub fn move_session_selection(&mut self, delta: isize) -> bool {
        let Some(files) = &self.session.files else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        let ViewState::SessionChanges { selected, .. } = &self.view else {
            return false;
        };
        let current = selected
            .as_ref()
            .and_then(|path| files.iter().position(|change| &change.path == path));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(files.len() - 1),
            Some(index) => index,
            None => 0,
        };
        let next_path = files[next].path.clone();
        let ViewState::SessionChanges { selected, .. } = &mut self.view else {
            return false;
        };
        if selected.as_ref() == Some(&next_path) {
            return false;
        }
        *selected = Some(next_path);
        true
    }

    /// Keep the selected Session Changes row inside the visible list.
    pub fn reveal_selected_session(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::SessionChanges {
            selected, scroll, ..
        } = &mut self.view
        else {
            return;
        };
        let Some(path) = selected.clone() else {
            return;
        };
        let Some(index) = self
            .session
            .files
            .as_ref()
            .and_then(|files| files.iter().position(|change| change.path == path))
        else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Move the Commit Detail file selection by `delta` rows.
    pub fn move_commit_file_selection(&mut self, delta: isize) -> bool {
        let Some(detail) = &self.commit.detail else {
            return false;
        };
        if detail.files.is_empty() {
            return false;
        }
        let ViewState::Commit { selected_file, .. } = &self.view else {
            return false;
        };
        let current = selected_file
            .as_ref()
            .and_then(|path| detail.files.iter().position(|change| &change.path == path));
        let next = match current {
            Some(i) if delta < 0 => i.saturating_sub(delta.unsigned_abs()),
            Some(i) if delta > 0 => (i + delta as usize).min(detail.files.len() - 1),
            Some(i) => i,
            None => 0,
        };
        let next_path = detail.files[next].path.clone();
        let ViewState::Commit { selected_file, .. } = &mut self.view else {
            return false;
        };
        if selected_file.as_ref() == Some(&next_path) {
            return false;
        }
        *selected_file = Some(next_path);
        true
    }

    /// Map a work-tree [`DiffPair`] back to its changes group (None for
    /// commit/revision pairs that are not work-tree actions).
    pub fn side_for_pair(pair: &DiffPair) -> Option<ChangesSide> {
        match (&pair.old, &pair.new) {
            (DiffSide::Rev(_) | DiffSide::Empty, DiffSide::Index) => Some(ChangesSide::Staged),
            (DiffSide::Empty, DiffSide::WorkTree) => Some(ChangesSide::Untracked),
            (DiffSide::Index, DiffSide::WorkTree) => Some(ChangesSide::Unstaged),
            _ => None,
        }
    }

    /// The file a File Diff view is showing, with its changes side when it is
    /// a work-tree pair. Conflicted files share the index→work-tree pair with
    /// unstaged files, so the loaded status disambiguates them.
    pub fn file_diff_target(&self) -> Option<(ChangesSide, RepoPath)> {
        let ViewState::FileDiff { pair, path, .. } = &self.view else {
            return None;
        };
        let side = Self::side_for_pair(pair)?;
        let side = if side == ChangesSide::Unstaged
            && self
                .changes
                .status
                .as_ref()
                .is_some_and(|status| status.conflicted.iter().any(|p| p == path))
        {
            ChangesSide::Conflicted
        } else {
            side
        };
        Some((side, path.clone()))
    }

    /// If a sidebar file click is pending and the current status resolves
    /// its row, open its File Diff view with the right pair. Drop the request
    /// only after a status from its generation (or later) loaded and still
    /// lacks the file, leaving a recoverable footer notice.
    pub fn resolve_pending_file_diff(&mut self, now: Instant) -> bool {
        let Some(pending) = self.pending_file_diff.clone() else {
            return false;
        };
        if !matches!(
            &self.view,
            ViewState::Changes { selected: Some((_, path)), .. } if *path == pending.path
        ) {
            self.pending_file_diff = None;
            return false;
        }
        if let Some(row) = self.selected_change() {
            let pair = self.pair_for(row.side);
            self.pending_file_diff = None;
            self.push_view(ViewState::FileDiff {
                pair,
                path: row.path,
                scroll: 0,
            });
            return true;
        }
        if self
            .changes
            .loaded_generation
            .is_some_and(|loaded| loaded >= pending.generation)
        {
            self.pending_file_diff = None;
            super::ops::show_notice(
                self,
                false,
                format!("{} has no changes", pending.path.display_lossy()),
                now,
            );
            return true;
        }
        false
    }

    /// Default the Graph selection to HEAD (or the newest commit) when none
    /// is stored; an existing oid selection survives refreshes.
    pub fn resolve_graph_selection(&mut self) {
        let Some(first) = self.graph.commits.first().map(|commit| commit.id.clone()) else {
            return;
        };
        let default = self.graph.head.clone().unwrap_or(first);
        if let ViewState::Graph { selected, .. } = &mut self.view
            && selected.is_none()
        {
            *selected = Some(default);
        }
    }

    pub fn selected_graph_commit(&self) -> Option<&GitCommit> {
        let ViewState::Graph { selected, .. } = &self.view else {
            return None;
        };
        selected.as_ref().and_then(|oid| self.graph.commit(oid))
    }

    /// Move the Graph selection by `delta` commits. Returns whether the
    /// selection changed.
    pub fn move_graph_selection(&mut self, delta: isize) -> bool {
        if self.graph.commits.is_empty() {
            return false;
        }
        let current = self.selected_graph_commit().map(|commit| commit.id.clone());
        let index = current
            .as_ref()
            .and_then(|oid| self.graph.commits.iter().position(|c| &c.id == oid));
        let next = match index {
            Some(i) if delta < 0 => i.saturating_sub(delta.unsigned_abs()),
            Some(i) if delta > 0 => (i + delta as usize).min(self.graph.commits.len() - 1),
            Some(i) => i,
            None => 0,
        };
        let oid = self.graph.commits[next].id.clone();
        if current.as_ref() == Some(&oid) {
            return false;
        }
        if let ViewState::Graph { selected, .. } = &mut self.view {
            *selected = Some(oid);
            true
        } else {
            false
        }
    }

    /// Keep the selected Graph commit inside the visible row window.
    pub fn reveal_selected_graph(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::Graph { selected, top } = &mut self.view else {
            return;
        };
        let Some(oid) = selected.clone() else {
            return;
        };
        let Some(row) = self.graph.row_index_for(&oid) else {
            return;
        };
        if row < *top {
            *top = row;
        } else if row >= *top + list_height {
            *top = row + 1 - list_height;
        }
    }

    /// Selected Reflog entry, when the Reflog view has a selection.
    pub fn selected_reflog_entry(&self) -> Option<&ReflogEntry> {
        let ViewState::Reflog { selected, .. } = &self.view else {
            return None;
        };
        selected.and_then(|index| self.reflog.entries.get(index))
    }

    /// Capture the selected Reflog entry's selector, identity, and index
    /// before a reload clears the entry list.
    pub fn capture_reflog_selection(&self) -> Option<ReflogSelection> {
        let ViewState::Reflog {
            selected: Some(index),
            ..
        } = &self.view
        else {
            return None;
        };
        let entry = self.reflog.entries.get(*index)?;
        let newest = self
            .reflog
            .newest
            .clone()
            .or_else(|| self.reflog.entries.first().map(ReflogHead::from_entry));
        Some(ReflogSelection {
            index: *index,
            selector: entry.selector.clone(),
            sha: entry.sha.as_str().to_string(),
            newest,
        })
    }

    /// Restore the Reflog selection after a reload. When the reflog grew,
    /// keep the selection's offset relative to the newest unchanged entry;
    /// otherwise match by `(selector, sha)` and fall back to the old index.
    pub fn restore_reflog_selection(&mut self, pending: Option<ReflogSelection>) {
        if let Some(pending) = pending
            && !self.reflog.entries.is_empty()
        {
            let len = self.reflog.entries.len();
            let new_newest = self
                .reflog
                .newest
                .clone()
                .or_else(|| self.reflog.entries.first().map(ReflogHead::from_entry));
            let grew = matches!(
                (&pending.newest, &new_newest),
                (Some(old), Some(new)) if old != new
            );
            let found = if grew {
                pending.newest.as_ref().and_then(|old| {
                    self.reflog
                        .entries
                        .iter()
                        .position(|entry| ReflogHead::from_entry(entry) == *old)
                        .map(|anchor| anchor + pending.index)
                })
            } else {
                self.reflog.entries.iter().position(|entry| {
                    entry.selector == pending.selector && entry.sha.as_str() == pending.sha
                })
            };
            let index = found.unwrap_or(pending.index).min(len - 1);
            if let ViewState::Reflog { selected, .. } = &mut self.view {
                *selected = Some(index);
            }
        }
        self.resolve_reflog_selection();
    }

    /// Append one reflog page, keeping the selectors core returned.
    pub fn append_reflog_entries(&mut self, entries: Vec<ReflogEntry>) {
        self.reflog.entries.extend(entries);
    }

    /// Default/repair the Reflog selection after entries load or change.
    pub fn resolve_reflog_selection(&mut self) {
        let len = self.reflog.entries.len();
        let ViewState::Reflog {
            selected, scroll, ..
        } = &mut self.view
        else {
            return;
        };
        if len == 0 {
            *selected = None;
            *scroll = 0;
            return;
        }
        let index = match *selected {
            Some(index) if index < len => index,
            Some(_) => len - 1,
            None => 0,
        };
        *selected = Some(index);
        if *scroll >= len {
            *scroll = len - 1;
        }
    }

    /// Clear a load-more error and request the next page without reloading
    /// page 0.
    pub fn retry_reflog_load_more(&mut self) {
        self.reflog.error = None;
        self.reflog.loading_more = false;
        self.reflog.retry_load_more = true;
    }

    /// Move the Reflog selection by `delta` entries. Returns whether the
    /// selection changed.
    pub fn move_reflog_selection(&mut self, delta: isize) -> bool {
        let len = self.reflog.entries.len();
        if len == 0 {
            return false;
        }
        let current = match &self.view {
            ViewState::Reflog { selected, .. } => *selected,
            _ => return false,
        };
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(len - 1),
            Some(index) => index,
            None => 0,
        };
        if let ViewState::Reflog { selected, .. } = &mut self.view {
            let changed = *selected != Some(next);
            *selected = Some(next);
            changed
        } else {
            false
        }
    }

    /// Keep the selected Reflog entry inside the visible list window.
    pub fn reveal_selected_reflog(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let ViewState::Reflog {
            selected, scroll, ..
        } = &mut self.view
        else {
            return;
        };
        let Some(index) = *selected else {
            return;
        };
        if index < *scroll {
            *scroll = index;
        } else if index >= *scroll + list_height {
            *scroll = index + 1 - list_height;
        }
    }

    /// Move the Changes selection by `delta` file rows. Returns whether the
    /// selection changed.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let rows = self.change_rows();
        if rows.is_empty() {
            return false;
        }
        let current = self
            .selected_change()
            .and_then(|selected| rows.iter().position(|row| row == &selected));
        let next = match current {
            Some(index) if delta < 0 => index.saturating_sub(delta.unsigned_abs()),
            Some(index) if delta > 0 => (index + delta as usize).min(rows.len() - 1),
            Some(index) => index,
            None if delta < 0 => 0,
            None => 0,
        };
        let row = &rows[next];
        if let ViewState::Changes { selected, .. } = &mut self.view {
            let new_selection = Some(row.selection());
            if *selected == new_selection {
                return false;
            }
            *selected = new_selection;
            true
        } else {
            false
        }
    }

    /// Keep the selected file row inside the visible list window.
    pub fn reveal_selected_change(&mut self, list_height: usize) {
        if list_height == 0 {
            return;
        }
        let display = self.changes_display_rows();
        let Some(selected) = self.selected_change() else {
            return;
        };
        let Some(index) = display
            .iter()
            .position(|row| matches!(row, ChangesDisplayRow::File(file) if *file == selected))
        else {
            return;
        };
        if let ViewState::Changes { scroll, .. } = &mut self.view {
            if index < *scroll {
                *scroll = index;
            } else if index >= *scroll + list_height {
                *scroll = index + 1 - list_height;
            }
        }
    }

    pub fn branch_label(&self) -> String {
        head_label(&self.repo.head)
    }

    pub fn repo_name(&self) -> String {
        self.repo
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.repo.root.display().to_string())
    }
}

pub fn head_label(head: &Head) -> String {
    match head {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => short_oid(oid),
        Head::Unborn(name) => format!("unborn {name}"),
    }
}

pub fn short_oid(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo(name: &str, branch: &str) -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp").join(name),
            git_dir: PathBuf::from("/tmp").join(name).join(".git"),
            head: Head::Branch(branch.to_string()),
            upstream: None,
        }
    }

    fn oid(n: u32) -> Oid {
        Oid::new(&format!("{n:040x}")).unwrap()
    }

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s).unwrap()
    }

    #[test]
    fn lru_cache_evicts_least_recently_used() {
        let mut cache = LruCache::new(2);
        cache.insert(1, "one");
        cache.insert(2, "two");
        assert_eq!(cache.get(&1), Some(&"one"));
        cache.insert(3, "three");
        assert_eq!(cache.get(&2), None, "least recently used entry is evicted");
        assert_eq!(cache.get(&1), Some(&"one"));
        assert_eq!(cache.get(&3), Some(&"three"));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn blob_and_blame_caches_are_bounded() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        let root = state.repo.root.clone();
        let file = path("a.rs");
        for n in 0..(CACHE_CAPACITY as u32 + 8) {
            state.blob_cache.insert(
                (root.clone(), oid(n), file.clone()),
                LoadedBlob {
                    bytes: vec![],
                    truncated: false,
                },
            );
            state.blame_cache.insert(
                (root.clone(), Some(oid(n)), file.clone()),
                (
                    0,
                    Blame {
                        path: file.clone(),
                        rev: None,
                        lines: vec![],
                    },
                ),
            );
        }
        assert_eq!(state.blob_cache.len(), CACHE_CAPACITY);
        assert_eq!(state.blame_cache.len(), CACHE_CAPACITY);
    }

    #[test]
    fn back_restores_view_selection_and_scroll() {
        let mut state = GitWorkspaceState::with_view(
            repo("r", "main"),
            ViewState::Changes {
                filter: ChangesFilter::Staged,
                selected: Some((Side::Staged, path("src/a.rs"))),
                scroll: 7,
            },
        );
        let graph = ViewState::Graph {
            selected: Some(oid(2)),
            top: 12,
        };
        let commit = ViewState::Commit {
            id: oid(2),
            selected_file: Some(path("src/a.rs")),
            scroll: 3,
        };
        state.push_view(graph.clone());
        state.push_view(commit.clone());
        assert_eq!(state.view, commit);
        assert_eq!(
            state.back,
            vec![
                ViewState::Changes {
                    filter: ChangesFilter::Staged,
                    selected: Some((Side::Staged, path("src/a.rs"))),
                    scroll: 7,
                },
                graph.clone(),
            ]
        );

        assert!(state.back());
        assert_eq!(state.view, graph);
        assert!(state.back());
        assert_eq!(
            state.view,
            ViewState::Changes {
                filter: ChangesFilter::Staged,
                selected: Some((Side::Staged, path("src/a.rs"))),
                scroll: 7,
            }
        );
        assert!(!state.back());
    }

    #[test]
    fn back_stack_is_capped_at_fifty() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        for n in 0..(MAX_BACK as u32 + 10) {
            state.push_view(ViewState::Graph {
                selected: Some(oid(n + 1)),
                top: n as usize,
            });
        }
        assert_eq!(state.back.len(), MAX_BACK);
        assert_eq!(
            state.back[0],
            ViewState::Graph {
                selected: Some(oid(10)),
                top: 9,
            },
            "oldest entries are dropped"
        );
        let mut pops = 0;
        while state.back() {
            pops += 1;
        }
        assert_eq!(pops, MAX_BACK);
    }

    #[test]
    fn navigate_replaces_the_top_of_the_back_stack() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        let first = ViewState::Graph {
            selected: Some(oid(1)),
            top: 1,
        };
        let second = ViewState::Commit {
            id: oid(1),
            selected_file: None,
            scroll: 0,
        };
        let third = ViewState::FileDiff {
            pair: DiffPair {
                old: rex_explorer_core::git::diff::DiffSide::Index,
                new: rex_explorer_core::git::diff::DiffSide::WorkTree,
            },
            path: path("a.txt"),
            scroll: 4,
        };

        // Empty stack: remember the current view.
        state.navigate(first.clone());
        assert_eq!(state.view, first);
        assert_eq!(state.back.len(), 1);
        assert!(matches!(state.back[0], ViewState::Changes { .. }));

        // Non-empty stack: replace the top with the current view.
        state.push_view(second.clone());
        assert_eq!(state.back.len(), 2);
        state.navigate(third.clone());
        assert_eq!(state.view, third);
        assert_eq!(state.back.len(), 2, "navigate does not grow the stack");
        assert_eq!(state.back.last(), Some(&second));
    }

    #[test]
    fn navigate_does_not_grow_a_full_stack() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        for n in 0..MAX_BACK {
            state.push_view(ViewState::Graph {
                selected: Some(oid(n as u32 + 1)),
                top: 0,
            });
        }
        let len = state.back.len();
        state.navigate(ViewState::Graph {
            selected: Some(oid(999)),
            top: 0,
        });
        assert_eq!(state.back.len(), len);
    }

    #[test]
    fn switching_repository_clears_the_stack() {
        let mut state = GitWorkspaceState::new(repo("one", "main"));
        state.push_view(ViewState::Graph {
            selected: Some(oid(1)),
            top: 2,
        });
        state.push_view(ViewState::Commit {
            id: oid(1),
            selected_file: None,
            scroll: 0,
        });
        let generation = state.generation;
        state.switch_repo(repo("two", "topic"));
        assert_eq!(state.repo.root, PathBuf::from("/tmp/two"));
        assert_eq!(state.branch_label(), "topic");
        assert!(state.back.is_empty());
        assert!(matches!(state.view, ViewState::Changes { .. }));
        assert_ne!(state.generation, generation);
    }

    #[test]
    fn scroll_moves_the_active_view_offset() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.scroll_by(3);
        assert!(matches!(state.view, ViewState::Changes { scroll: 3, .. }));
        state.scroll_by(-10);
        assert!(matches!(state.view, ViewState::Changes { scroll: 0, .. }));

        state.push_view(ViewState::Graph {
            selected: None,
            top: 0,
        });
        state.scroll_by(5);
        assert!(matches!(state.view, ViewState::Graph { top: 5, .. }));
    }

    fn graph_commit(id: char, parents: &[char], subject: &str) -> GitCommit {
        GitCommit {
            id: oid(id as u32),
            parents: parents.iter().map(|c| oid(*c as u32)).collect(),
            author_name: "Ada".into(),
            author_email: Some("ada@example.com".into()),
            author_time: 1_704_067_200,
            subject: subject.into(),
            body: None,
        }
    }

    #[test]
    fn graph_pages_stitch_identically_to_one_run() {
        let commits = vec![
            graph_commit('c', &['b'], "C"),
            graph_commit('b', &['a'], "B"),
            graph_commit('a', &[], "A"),
        ];
        let mut stitched = GraphState::default();
        stitched.apply_page(
            1,
            0,
            CommitPage {
                commits: commits[..2].to_vec(),
                refs: vec![],
                head: Some(oid('c' as u32)),
                has_more: true,
                simplified: false,
            },
            false,
        );
        stitched.apply_page(
            1,
            2,
            CommitPage {
                commits: commits[2..].to_vec(),
                refs: vec![],
                head: Some(oid('c' as u32)),
                has_more: false,
                simplified: false,
            },
            false,
        );
        let mut one_run = GraphState::default();
        one_run.apply_page(
            1,
            0,
            CommitPage {
                commits,
                refs: vec![],
                head: Some(oid('c' as u32)),
                has_more: false,
                simplified: false,
            },
            false,
        );
        assert_eq!(stitched.rows, one_run.rows);
        assert_eq!(stitched.commits.len(), 3);
        assert!(!stitched.has_more);
    }

    #[test]
    fn filtered_pages_reprune_parents_against_all_loaded_commits() {
        let mut state = GraphState {
            filter: GraphFilter {
                author: Some("Bob".into()),
                paths: vec![path("f1.txt")],
                ..Default::default()
            },
            ..Default::default()
        };
        let page0 = CommitPage {
            commits: vec![graph_commit('c', &['b'], "C")],
            refs: vec![],
            head: Some(oid('c' as u32)),
            has_more: true,
            simplified: true,
        };
        state.apply_page(1, 0, page0, false);
        assert!(
            state.commits[0].parents.is_empty(),
            "a parent not loaded yet is pruned until it arrives"
        );

        let page1 = CommitPage {
            commits: vec![graph_commit('b', &['a'], "B"), graph_commit('a', &[], "A")],
            refs: vec![],
            head: None,
            has_more: false,
            simplified: true,
        };
        state.apply_page(1, 1, page1, false);
        assert_eq!(
            state.commits[0].parents,
            vec![oid('b' as u32)],
            "a parent loaded on a later page reconnects"
        );
        assert_eq!(state.commits[1].parents, vec![oid('a' as u32)]);
        assert!(state.commits[2].parents.is_empty());
        assert_eq!(state.rows.len(), 3, "stays a connected chain");
        assert!(state.rows.iter().all(|row| row.cells.len() <= 1));
        assert!(state.builder.lane_count() <= 1);
    }

    #[test]
    fn graph_selection_survives_refresh_that_prepends_a_commit() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        let page = CommitPage {
            commits: vec![graph_commit('b', &['a'], "B"), graph_commit('a', &[], "A")],
            refs: vec![],
            head: Some(oid('b' as u32)),
            has_more: false,
            simplified: false,
        };
        state.graph.apply_page(1, 0, page, false);
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.resolve_graph_selection();
        assert_eq!(
            state.selected_graph_commit().map(|c| c.subject.as_str()),
            Some("B")
        );
        if let ViewState::Graph { selected, .. } = &mut state.view {
            *selected = Some(oid('a' as u32));
        }
        let refresh = CommitPage {
            commits: vec![
                graph_commit('c', &['b'], "C"),
                graph_commit('b', &['a'], "B"),
                graph_commit('a', &[], "A"),
            ],
            refs: vec![],
            head: Some(oid('c' as u32)),
            has_more: false,
            simplified: false,
        };
        state.graph.apply_page(2, 0, refresh, false);
        state.resolve_graph_selection();
        assert_eq!(
            state.selected_graph_commit().map(|c| c.subject.as_str()),
            Some("A"),
            "selection is by oid, not row index"
        );
    }

    #[test]
    fn graph_selection_moves_and_reveals() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        let page = CommitPage {
            commits: vec![
                graph_commit('d', &['c'], "D"),
                graph_commit('c', &['b'], "C"),
                graph_commit('b', &['a'], "B"),
                graph_commit('a', &[], "A"),
            ],
            refs: vec![],
            head: Some(oid('d' as u32)),
            has_more: false,
            simplified: false,
        };
        state.graph.apply_page(1, 0, page, false);
        state.view = ViewState::Graph {
            selected: Some(oid('d' as u32)),
            top: 0,
        };
        assert!(state.move_graph_selection(1));
        assert_eq!(
            state.selected_graph_commit().map(|c| c.subject.as_str()),
            Some("C")
        );
        assert!(state.move_graph_selection(10));
        assert_eq!(
            state.selected_graph_commit().map(|c| c.subject.as_str()),
            Some("A")
        );
        state.reveal_selected_graph(2);
        if let ViewState::Graph { top, .. } = &state.view {
            assert_eq!(*top, 2, "selected row 3 is revealed with height 2");
        }
    }

    #[test]
    fn graph_search_matches_subject_author_email_and_sha_prefix() {
        let a = Oid::new(&"a".repeat(40)).unwrap();
        let b = Oid::new(&"b".repeat(40)).unwrap();
        let c = Oid::new(&"c".repeat(40)).unwrap();
        let mut first = graph_commit('a', &[], "fix parser latency");
        first.id = a.clone();
        let mut second = graph_commit('b', &['a'], "add graph view");
        second.id = b.clone();
        second.parents = vec![a.clone()];
        second.author_name = "Grace Hopper".into();
        second.author_email = Some("grace@hopper.dev".into());
        let mut third = graph_commit('c', &['b'], "unrelated");
        third.id = c.clone();
        third.parents = vec![b.clone()];
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.graph.apply_page(
            1,
            0,
            CommitPage {
                commits: vec![first, second, third],
                refs: vec![],
                head: None,
                has_more: false,
                simplified: false,
            },
            false,
        );
        assert_eq!(state.graph.matching_commits("PARSER"), vec![a.clone()]);
        assert_eq!(state.graph.matching_commits("grace"), vec![b.clone()]);
        assert_eq!(state.graph.matching_commits("hopper.dev"), vec![b.clone()]);
        let sha_prefix = &c.as_str()[..6];
        assert_eq!(state.graph.matching_commits(sha_prefix), vec![c]);
        assert_eq!(state.graph.first_match("graph"), Some(b.clone()));
        assert_eq!(state.graph.next_match_after("a", Some(&a)), Some(b.clone()));
        assert_eq!(state.graph.next_match_after("graph", Some(&b)), None);
        assert!(state.graph.matching_commits("   ").is_empty());
    }

    #[test]
    fn commit_diff_pair_handles_merge_root_and_rename_and_caches() {
        let oid = |c: char| Oid::new(&c.to_string().repeat(40)).unwrap();
        let mut commit = graph_commit('c', &['a', 'b'], "Merge");
        commit.id = oid('c');
        commit.parents = vec![oid('a'), oid('b')];
        let rename = rex_explorer_core::git::status::FileChange {
            path: RepoPath::new("new.txt").unwrap(),
            old_path: Some(RepoPath::new("old.txt").unwrap()),
            kind: ChangeKind::Renamed,
            additions: Some(1),
            deletions: Some(1),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        };
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: None,
            scroll: 0,
        };
        state.apply_commit_detail(
            CommitDetail {
                commit: commit.clone(),
                files: vec![rename.clone()],
            },
            vec![],
            7,
        );
        let (pair, path, old_path) = state.commit_diff_pair().unwrap();
        assert_eq!(
            pair,
            DiffPair {
                old: DiffSide::Rev(oid('a')),
                new: DiffSide::Rev(oid('c')),
            }
        );
        assert_eq!(path, RepoPath::new("new.txt").unwrap());
        assert_eq!(old_path, Some(RepoPath::new("old.txt").unwrap()));
        assert!(
            state
                .commit_cache
                .contains_key(&(state.repo.root.clone(), oid('c')))
        );

        // Root commit: empty old side.
        commit.parents.clear();
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: None,
            scroll: 0,
        };
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![rename],
            },
            vec![],
            7,
        );
        let (pair, _, _) = state.commit_diff_pair().unwrap();
        assert_eq!(pair.old, DiffSide::Empty);
        assert_eq!(pair.new, DiffSide::Rev(oid('c')));
    }

    #[test]
    fn commit_detail_rewrites_view_id_to_the_peeled_commit() {
        let oid = |c: char| Oid::new(&c.to_string().repeat(40)).unwrap();
        let tag_id = oid('d');
        let commit_id = oid('c');
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.view = ViewState::Commit {
            id: tag_id.clone(),
            selected_file: None,
            scroll: 0,
        };
        let mut commit = graph_commit('c', &[], "Peeled commit");
        commit.id = commit_id.clone();
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![],
            },
            vec![],
            3,
        );
        assert!(
            matches!(&state.view, ViewState::Commit { id, .. } if id == &commit_id),
            "view id must key on the commit the detail resolved to: {:?}",
            state.view
        );
        assert!(
            state
                .commit_cache
                .contains_key(&(state.repo.root.clone(), commit_id.clone()))
        );
        assert!(
            !state
                .commit_cache
                .contains_key(&(state.repo.root.clone(), tag_id))
        );
        assert_eq!(state.commit.detail.as_ref().unwrap().commit.id, commit_id);
    }

    #[test]
    fn head_label_formats_branch_detached_and_unborn() {
        assert_eq!(head_label(&Head::Branch("main".into())), "main");
        assert_eq!(head_label(&Head::Detached(oid(0xabcdef))), "0000000");
        assert_eq!(head_label(&Head::Unborn("main".into())), "unborn main");
    }

    fn status_with_unstaged_file(name: &str) -> GitStatus {
        GitStatus {
            staged: vec![],
            unstaged: vec![rex_explorer_core::git::status::FileChange {
                path: path(name),
                old_path: None,
                kind: ChangeKind::Modified,
                additions: Some(1),
                deletions: Some(0),
                binary: false,
                submodule: false,
                submodule_commit_changed: false,
            }],
            untracked: vec![],
            conflicted: vec![],
        }
    }

    fn changes_selected(name: &str) -> ViewState {
        ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, path(name))),
            scroll: 0,
        }
    }

    #[test]
    fn pending_file_diff_waits_for_a_status_from_its_generation() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        // Cached status predates the work-tree edit: it only knows a.rs.
        state.changes.status = Some(status_with_unstaged_file("a.rs"));
        state.changes.loaded_generation = Some(state.generation);
        state.navigate(changes_selected("f1"));
        let generation = state.bump_generation();
        state.pending_file_diff = Some(PendingFileDiff {
            path: path("f1"),
            generation,
        });
        let now = Instant::now();
        assert!(!state.resolve_pending_file_diff(now));
        assert!(
            state.pending_file_diff.is_some(),
            "a stale status must not drop the request"
        );
        assert!(matches!(state.view, ViewState::Changes { .. }));

        // Fresh status from the requested generation lists f1.
        state.changes.status = Some(status_with_unstaged_file("f1"));
        state.changes.loaded_generation = Some(generation);
        assert!(state.resolve_pending_file_diff(now));
        assert!(state.pending_file_diff.is_none());
        match &state.view {
            ViewState::FileDiff { pair, path: p, .. } => {
                assert_eq!(p, &path("f1"));
                assert_eq!(
                    pair,
                    &DiffPair {
                        old: DiffSide::Index,
                        new: DiffSide::WorkTree,
                    }
                );
            }
            other => panic!("expected FileDiff, got {other:?}"),
        }
    }

    #[test]
    fn pending_file_diff_missing_after_fresh_status_shows_notice() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.navigate(changes_selected("missing"));
        let generation = state.bump_generation();
        state.pending_file_diff = Some(PendingFileDiff {
            path: path("missing"),
            generation,
        });
        state.changes.status = Some(status_with_unstaged_file("a.rs"));
        state.changes.loaded_generation = Some(generation);
        assert!(state.resolve_pending_file_diff(Instant::now()));
        assert!(state.pending_file_diff.is_none());
        assert!(matches!(state.view, ViewState::Changes { .. }));
        let notice = state.op.last_result.as_ref().expect("missing file notice");
        assert!(!notice.ok);
        assert_eq!(notice.message, "missing has no changes");
    }

    #[test]
    fn pending_file_diff_resolves_immediately_from_cached_status() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.changes.status = Some(status_with_unstaged_file("f1"));
        state.changes.loaded_generation = Some(state.generation);
        state.navigate(changes_selected("f1"));
        state.pending_file_diff = Some(PendingFileDiff {
            path: path("f1"),
            generation: state.generation,
        });
        assert!(state.resolve_pending_file_diff(Instant::now()));
        assert!(matches!(state.view, ViewState::FileDiff { .. }));
    }
}

#[cfg(test)]
mod history_navigation_tests {
    use super::*;

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        }
    }

    #[test]
    fn history_and_blob_back_restore_view_selection_and_scroll() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::History {
                path: RepoPath::new("a.rs").unwrap(),
                selected: Some(Oid::new(&"b".repeat(40)).unwrap()),
                scroll: 4,
            },
        );
        state.push_view(ViewState::Blob {
            rev: Oid::new(&"b".repeat(40)).unwrap(),
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 9,
        });
        state.push_view(ViewState::Commit {
            id: Oid::new(&"b".repeat(40)).unwrap(),
            selected_file: None,
            scroll: 2,
        });
        assert!(state.back());
        assert!(matches!(&state.view, ViewState::Blob { scroll: 9, .. }));
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::History { selected: Some(oid), scroll: 4, .. }
                if oid.as_str() == "b".repeat(40)
        ));
    }

    #[test]
    fn history_selection_moves_and_survives_resolution() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::History {
                path: RepoPath::new("a.rs").unwrap(),
                selected: None,
                scroll: 0,
            },
        );
        let entry = |c: char| FileHistoryEntry {
            commit: GitCommit {
                id: Oid::new(&c.to_string().repeat(40)).unwrap(),
                parents: vec![],
                author_name: "Ada".into(),
                author_email: None,
                author_time: 0,
                subject: "s".into(),
                body: None,
            },
            path: RepoPath::new("a.rs").unwrap(),
            old_path: None,
            kind: ChangeKind::Modified,
        };
        state.history.entries = vec![entry('c'), entry('b'), entry('a')];
        state.resolve_history_selection();
        assert!(matches!(
            &state.view,
            ViewState::History { selected: Some(oid), .. } if oid.as_str() == "c".repeat(40)
        ));
        assert!(state.move_history_selection(1));
        assert!(matches!(
            &state.view,
            ViewState::History { selected: Some(oid), .. } if oid.as_str() == "b".repeat(40)
        ));
        state.resolve_history_selection();
        assert!(matches!(
            &state.view,
            ViewState::History { selected: Some(oid), .. } if oid.as_str() == "b".repeat(40)
        ));
    }
}

#[cfg(test)]
mod branch_compare_state_tests {
    use super::*;
    use rex_explorer_core::git::compare::BranchCompare;
    use rex_explorer_core::git::status::ChangeKind;

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        }
    }

    fn change(path: &str) -> FileChange {
        FileChange {
            path: RepoPath::new(path).unwrap(),
            old_path: None,
            kind: ChangeKind::Modified,
            additions: Some(1),
            deletions: Some(0),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        }
    }

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn data() -> BranchCompare {
        BranchCompare {
            base: oid('a'),
            target: oid('b'),
            base_label: "main".into(),
            target_label: "feature".into(),
            ahead: 1,
            behind: 1,
            merge_base: Some(oid('c')),
            merge_base_changes: Some(vec![change("main.txt")]),
            direct_changes: vec![change("feature.txt"), change("main.txt")],
            target_only: vec![GitCommit {
                id: oid('d'),
                parents: vec![],
                author_name: "Ada".into(),
                author_email: None,
                author_time: 0,
                subject: "feature".into(),
                body: None,
            }],
            base_only: vec![GitCommit {
                id: oid('e'),
                parents: vec![],
                author_name: "Ada".into(),
                author_email: None,
                author_time: 0,
                subject: "main".into(),
                body: None,
            }],
            target_only_has_more: false,
            base_only_has_more: false,
        }
    }

    #[test]
    fn branch_compare_diff_pairs_follow_the_active_tab() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::BranchCompare {
                base: "main".into(),
                target: "feature".into(),
                tab: CompareTab::MergeBase,
                selected_file: Some(RepoPath::new("main.txt").unwrap()),
                selected_commit: None,
                scroll: 0,
            },
        );
        state.branch_compare.data = Some(data());
        let (pair, path, _) = state.branch_compare_diff_target().unwrap();
        assert_eq!(pair.old, DiffSide::Rev(oid('c')));
        assert_eq!(pair.new, DiffSide::Rev(oid('b')));
        assert_eq!(path, RepoPath::new("main.txt").unwrap());

        if let ViewState::BranchCompare { tab, .. } = &mut state.view {
            *tab = CompareTab::Direct;
        }
        let (pair, _, _) = state.branch_compare_diff_target().unwrap();
        assert_eq!(pair.old, DiffSide::Rev(oid('a')));
        assert_eq!(pair.new, DiffSide::Rev(oid('b')));
    }

    #[test]
    fn branch_compare_selection_and_back_restore_state() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::BranchCompare {
                base: "main".into(),
                target: "feature".into(),
                tab: CompareTab::Direct,
                selected_file: None,
                selected_commit: None,
                scroll: 3,
            },
        );
        state.branch_compare.data = Some(data());
        state.resolve_branch_compare_selection();
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare { selected_file: Some(path), .. }
                if path == &RepoPath::new("feature.txt").unwrap()
        ));
        assert!(state.move_branch_compare_file_selection(1));
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare { selected_file: Some(path), .. }
                if path == &RepoPath::new("main.txt").unwrap()
        ));
        let (pair, path, _) = state.branch_compare_diff_target().unwrap();
        state.push_view(ViewState::FileDiff {
            pair,
            path,
            scroll: 0,
        });
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare {
                selected_file: Some(path),
                scroll: 3,
                ..
            } if path == &RepoPath::new("main.txt").unwrap()
        ));
    }

    #[test]
    fn branch_compare_commit_selection_moves_across_both_lists() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::BranchCompare {
                base: "main".into(),
                target: "feature".into(),
                tab: CompareTab::Commits,
                selected_file: None,
                selected_commit: None,
                scroll: 0,
            },
        );
        state.branch_compare.data = Some(data());
        state.resolve_branch_compare_selection();
        assert_eq!(
            state.selected_branch_compare_commit().map(|c| c.id.clone()),
            Some(oid('d'))
        );
        assert!(state.move_branch_compare_commit_selection(1));
        assert_eq!(
            state.selected_branch_compare_commit().map(|c| c.id.clone()),
            Some(oid('e'))
        );
    }
}

#[cfg(test)]
mod blame_state_tests {
    use super::*;
    use rex_explorer_core::git::blame::{Blame, BlameLine};

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        }
    }

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn data() -> Blame {
        Blame {
            path: RepoPath::new("a.rs").unwrap(),
            rev: None,
            lines: (1..=3)
                .map(|line| BlameLine {
                    commit: oid('a'),
                    original_line: line,
                    final_line: line,
                    author: "Ada".into(),
                    author_time: 0,
                    summary: "s".into(),
                    path: RepoPath::new("a.rs").unwrap(),
                    previous: None,
                    uncommitted: false,
                    content: format!("line {line}"),
                })
                .collect(),
        }
    }

    #[test]
    fn blame_selection_moves_and_back_restores_scroll() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::Blame {
                path: RepoPath::new("a.rs").unwrap(),
                rev: None,
                selected_line: None,
                scroll: 2,
            },
        );
        state.blame.data = Some(data());
        state.resolve_blame_selection();
        assert_eq!(
            state.selected_blame_line().map(|line| line.final_line),
            Some(1)
        );
        assert!(state.move_blame_selection(2));
        assert_eq!(
            state.selected_blame_line().map(|line| line.final_line),
            Some(3)
        );
        state.push_view(ViewState::Commit {
            id: oid('a'),
            selected_file: None,
            scroll: 0,
        });
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Blame {
                selected_line: Some(3),
                scroll: 2,
                ..
            }
        ));
    }
}

#[cfg(test)]
mod worktree_agent_canonical_tests {
    use super::*;

    fn repo_ctx() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        }
    }

    #[test]
    fn worktree_lookup_canonicalizes_case_variant_paths() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let Some(name) = canonical.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let Some(first_ascii) = name.chars().find(|ch| ch.is_ascii_alphabetic()) else {
            return;
        };
        let flipped = if first_ascii.is_ascii_lowercase() {
            first_ascii.to_ascii_uppercase()
        } else {
            first_ascii.to_ascii_lowercase()
        };
        let mut variant_name = name.to_string();
        variant_name = variant_name.replacen(first_ascii, &flipped.to_string(), 1);
        let variant = canonical.with_file_name(variant_name);
        if std::fs::canonicalize(&variant).ok() != Some(canonical.clone()) {
            // Case-sensitive filesystem: the variant is a different path, so
            // there is nothing to test.
            return;
        }
        let mut state = GitWorkspaceState::new(repo_ctx());
        let link = WorktreeAgentLink {
            block_id: "block:01a2".to_string(),
            agent: "claude".to_string(),
            session_id: Some("session-01a2".to_string()),
            status: Some("working".to_string()),
            worktree_path: canonical.clone(),
        };
        state
            .agent
            .worktrees
            .insert(canonical.clone(), link.clone());
        assert_eq!(state.worktree_agent(&variant), Some(&link));
        assert_eq!(state.worktree_agent(&canonical), Some(&link));
    }
}

#[cfg(test)]
mod cancel_tests {
    use super::*;

    fn repo(name: &str) -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp").join(name),
            git_dir: PathBuf::from("/tmp").join(name).join(".git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        }
    }

    #[test]
    fn switching_repo_cancels_an_in_flight_graph_search() {
        let mut state = GitWorkspaceState::with_view(
            repo("first"),
            ViewState::Graph {
                selected: None,
                top: 0,
            },
        );
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        state.switch_repo(repo("second"));
        assert!(token.is_cancelled());
        assert!(state.graph.cancel.is_none());
    }
}
