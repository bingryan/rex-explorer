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

use std::collections::{HashMap, HashSet};

use rex_explorer_core::git::commit::{LogQuery, log_page};
use rex_explorer_core::git::exec::{GitCommand, TIMEOUT_PROBE};
use rex_explorer_core::git::graph::{GraphBuilder, GraphRow};
use rex_explorer_core::git::in_progress::{InProgressKind, detect as detect_in_progress};
use rex_explorer_core::git::refs::{RefKind, stashes};
use rex_explorer_core::git::repo::{Head, RepoStamp, RepositoryContext, discover};
use rex_explorer_core::git::status::{ChangeKind, status};
use rex_explorer_core::git::submodule::{SubmoduleEntry, submodule_status};
use rex_explorer_core::git::worktree::{list_worktrees, worktree_summary};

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
    /// Line additions from `diff --numstat`; `None` when unknown/untracked.
    pub additions: Option<u32>,
    /// Line deletions from `diff --numstat`; `None` when unknown/untracked.
    pub deletions: Option<u32>,
    /// Binary file (`-` counts in numstat).
    pub binary: bool,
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
    /// Selected side from the workspace state file (matches `GitChangeSide`).
    pub selected_side: Option<GitChangeSide>,
}

impl GitChangesSummary {
    pub fn total(&self) -> usize {
        self.staged + self.unstaged + self.untracked + self.conflicted
    }
}

/// One row of the Tab3 COMMITS compact graph.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitCommitRow {
    pub oid: String,
    pub subject: String,
    pub author_time: i64,
    pub graph: String,
    /// Lane index per char of `graph`, parallel to its chars (`None` for
    /// spaces and the overflow ellipsis).
    pub graph_lanes: Vec<Option<u16>>,
}

/// One row of the Tab3 BRANCHES section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitBranchRow {
    pub name: String,
    pub oid: String,
    pub current: bool,
    /// True for `refs/remotes/*` rows (painted with the remote chip color).
    pub remote: bool,
    pub upstream: Option<(u32, u32)>,
    /// Tip commit committer date (unix seconds).
    pub commit_time: i64,
}

/// One row of the Tab3 WORKTREES section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitWorktreeRow {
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

/// One row of the Tab3 TAGS section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitTagRow {
    pub name: String,
    pub oid: String,
    /// Tagger date for annotated tags, else the commit's committer date.
    pub time: i64,
}

/// One row of the Tab3 STASHES section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitStashRow {
    pub name: String,
    pub index: usize,
    pub sha: String,
    pub subject: String,
    pub author_time: i64,
}

/// How a repository HEAD should be painted in Tab3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitHeadKind {
    #[default]
    Branch,
    Detached,
    Unborn,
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
    /// Whether `head` is a branch, detached SHA, or unborn branch.
    pub head_kind: GitHeadKind,
    /// `(ahead, behind)` when an upstream is configured.
    pub upstream: Option<(u32, u32)>,
    /// Working tree has staged, unstaged, untracked, or conflicted changes.
    pub dirty: bool,
    /// Tab3 CHANGES counts and up to 10 files.
    pub changes: GitChangesSummary,
    /// First 20 commits of HEAD with a compact graph prefix.
    pub commits: Vec<GitCommitRow>,
    /// Local branches (then remotes) with ahead/behind when known.
    pub branches: Vec<GitBranchRow>,
    /// Worktrees of the repository, main first.
    pub worktrees: Vec<GitWorktreeRow>,
    /// Tags with their target short SHA.
    pub tags: Vec<GitTagRow>,
    /// Stash entries (display only in the MVP).
    pub stashes: Vec<GitStashRow>,
    /// Submodule status rows, empty when the repository has no gitlinks.
    pub submodules: Vec<SubmoduleEntry>,
    /// Commit selected in the workspace's Graph or Commit Detail view.
    pub selected_sha: Option<String>,
    /// In-progress operation marker in the repository header.
    pub in_progress: Option<InProgressKind>,
}

/// Parse the workspace state file's `selected_side` wire name.
fn parse_change_side(value: &str) -> Option<GitChangeSide> {
    match value {
        "staged" => Some(GitChangeSide::Staged),
        "unstaged" => Some(GitChangeSide::Unstaged),
        "untracked" => Some(GitChangeSide::Untracked),
        "conflicted" => Some(GitChangeSide::Conflicted),
        _ => None,
    }
}

/// Apply the sidebar highlight fields from a workspace state file. Only a
/// state for this repository counts; a Commit Detail `selected_file` must
/// not highlight a working-tree row, and a Graph/Commit `selected_sha`
/// highlights the matching COMMITS row.
pub(crate) fn apply_workspace_state(info: &mut GitHeaderInfo, state: &serde_json::Value) {
    info.changes.selected_file = None;
    info.changes.selected_side = None;
    info.selected_sha = None;
    let repo_matches = state
        .get("repo_root")
        .and_then(|value| value.as_str())
        .is_some_and(|root| Path::new(root) == info.root);
    if !repo_matches {
        return;
    }
    match state.get("view").and_then(|value| value.as_str()) {
        Some("changes" | "file_diff") => {
            info.changes.selected_file = state
                .get("selected_file")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            info.changes.selected_side = state
                .get("selected_side")
                .and_then(|value| value.as_str())
                .and_then(parse_change_side);
        }
        Some("graph" | "commit") => {
            info.selected_sha = state
                .get("selected_sha")
                .and_then(|value| value.as_str())
                .map(str::to_string);
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(clippy::large_enum_variant)]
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
        selected_side: None,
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
            additions: change.additions,
            deletions: change.deletions,
            binary: change.binary,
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
            additions: change.additions,
            deletions: change.deletions,
            binary: change.binary,
        });
    }
    for path in &status.untracked {
        if summary.files.len() >= MAX_FILES {
            break;
        }
        summary.files.push(GitChangeRow {
            side: GitChangeSide::Untracked,
            kind: '?',
            path: path.display_lossy(),
            old_path: None,
            additions: None,
            deletions: None,
            binary: false,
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
            additions: None,
            deletions: None,
            binary: false,
        });
    }
    (dirty, summary)
}

fn header_info(
    ctx: &RepositoryContext,
    dirty: bool,
    changes: GitChangesSummary,
    sections: GitSections,
) -> GitHeaderInfo {
    let name = ctx
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ctx.root.display().to_string());
    let upstream = ctx.upstream.as_ref().map(|u| (u.ahead, u.behind));
    let head_kind = match &ctx.head {
        Head::Branch(_) => GitHeadKind::Branch,
        Head::Detached(_) => GitHeadKind::Detached,
        Head::Unborn(_) => GitHeadKind::Unborn,
    };
    GitHeaderInfo {
        root: ctx.root.clone(),
        name,
        head: head_display(&ctx.head),
        head_kind,
        upstream,
        dirty,
        changes,
        commits: sections.commits,
        branches: sections.branches,
        worktrees: sections.worktrees,
        tags: sections.tags,
        stashes: sections.stashes,
        submodules: sections.submodules,
        selected_sha: None,
        in_progress: detect_in_progress(ctx).map(|op| op.kind),
    }
}

#[derive(Default)]
struct GitSections {
    commits: Vec<GitCommitRow>,
    branches: Vec<GitBranchRow>,
    worktrees: Vec<GitWorktreeRow>,
    tags: Vec<GitTagRow>,
    stashes: Vec<GitStashRow>,
    submodules: Vec<SubmoduleEntry>,
}

fn worktree_head_time(path: &Path, oid: Option<&str>) -> i64 {
    let Some(oid) = oid else { return 0 };
    if !path.is_dir() {
        return 0;
    }
    GitCommand::read(path, ["log", "-1", "--format=%ct", oid])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()
        .filter(|out| !out.truncated)
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<i64>()
                .ok()
        })
        .unwrap_or(0)
}

/// Whether the WORKTREES list has only the main worktree (and no prunable
/// entries). The section stays visible, but starts folded in this common
/// case so the first `+ New worktree…` entry is still reachable.
pub(crate) fn worktrees_single_main(worktrees: &[GitWorktreeRow]) -> bool {
    worktrees.len() <= 1 && !worktrees.iter().any(|worktree| worktree.prunable.is_some())
}

const WORKTREES_OPEN: &str = "git:worktrees:open";
const WORKTREES_FOLDED: &str = "git:worktrees:folded";

/// Whether Tab3's WORKTREES section is folded. User toggles store an explicit
/// `git:worktrees:open` or `git:worktrees:folded` key; with no stored choice,
/// single-main repositories start folded and repositories with multiple or
/// prunable worktrees start expanded.
pub(crate) fn worktrees_folded(worktrees: &[GitWorktreeRow], collapsed: &HashSet<String>) -> bool {
    if collapsed.contains(WORKTREES_OPEN) {
        false
    } else if collapsed.contains(WORKTREES_FOLDED) {
        true
    } else {
        worktrees_single_main(worktrees)
    }
}

/// Record the user's explicit WORKTREES fold toggle: opening stores
/// `git:worktrees:open`, folding stores `git:worktrees:folded`.
pub(crate) fn toggle_worktrees_folded(
    worktrees: &[GitWorktreeRow],
    collapsed: &mut HashSet<String>,
) {
    let folded = worktrees_folded(worktrees, collapsed);
    collapsed.remove(WORKTREES_OPEN);
    collapsed.remove(WORKTREES_FOLDED);
    collapsed.insert(
        if folded {
            WORKTREES_OPEN
        } else {
            WORKTREES_FOLDED
        }
        .to_string(),
    );
}

/// Whether the panel should probe per-worktree summaries: Tab3 is showing a
/// repository and the WORKTREES section is expanded.
pub(crate) fn worktrees_active(header: &GitHeader, collapsed: &HashSet<String>) -> bool {
    match header {
        GitHeader::Repository(info) => !worktrees_folded(&info.worktrees, collapsed),
        GitHeader::NotRepository => false,
    }
}

fn load_worktrees(ctx: &RepositoryContext, summaries: bool) -> Vec<GitWorktreeRow> {
    let list = list_worktrees(ctx).unwrap_or_default();
    let probe = summaries;
    let mut rows = Vec::with_capacity(list.len());
    for worktree in list {
        let name = worktree
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| worktree.path.display().to_string());
        let parent = worktree
            .path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let head = worktree.head.as_ref().map(|oid| oid.as_str().to_string());
        let (summary, summary_error, head_time) = if probe {
            match worktree_summary(&worktree.path) {
                Ok(summary) => {
                    let head_time = if summary.missing {
                        0
                    } else {
                        worktree_head_time(&worktree.path, head.as_deref())
                    };
                    (summary, false, head_time)
                }
                Err(_) => (
                    rex_explorer_core::git::worktree::WorktreeSummary {
                        missing: !worktree.path.is_dir(),
                        ..Default::default()
                    },
                    true,
                    0,
                ),
            }
        } else {
            (Default::default(), false, 0)
        };
        rows.push(GitWorktreeRow {
            path: worktree.path,
            name,
            parent,
            head,
            branch: worktree.branch,
            detached: worktree.detached,
            bare: worktree.bare,
            locked: worktree.locked,
            prunable: worktree.prunable,
            is_main: worktree.is_main,
            is_current: worktree.is_current,
            dirty_count: summary.dirty_count,
            ahead: summary.ahead,
            behind: summary.behind,
            missing: summary.missing,
            summary_error,
            head_time,
        });
    }
    rows
}

/// Refresh per-worktree dirty/upstream counts on the bounded 5 s status
/// probe. The current worktree reuses the already-loaded changes summary so
/// the probe stays at most one extra git process per other worktree.
fn refresh_worktree_summaries(info: &mut GitHeaderInfo) {
    let current_dirty = info.changes.total() as u64;
    let current_upstream = info.upstream;
    for worktree in &mut info.worktrees {
        if worktree.is_current {
            worktree.dirty_count = current_dirty;
            worktree.summary_error = false;
            if worktree.head_time == 0 && !worktree.missing {
                worktree.head_time = worktree_head_time(&worktree.path, worktree.head.as_deref());
            }
            if let Some((ahead, behind)) = current_upstream {
                worktree.ahead = Some(ahead);
                worktree.behind = Some(behind);
            }
        } else {
            match worktree_summary(&worktree.path) {
                Ok(summary) => {
                    worktree.dirty_count = summary.dirty_count;
                    worktree.ahead = summary.ahead;
                    worktree.behind = summary.behind;
                    worktree.missing = summary.missing;
                    worktree.summary_error = false;
                    if worktree.head_time == 0 && !summary.missing {
                        worktree.head_time =
                            worktree_head_time(&worktree.path, worktree.head.as_deref());
                    }
                }
                Err(_) => {
                    worktree.dirty_count = 0;
                    worktree.ahead = None;
                    worktree.behind = None;
                    worktree.missing = !worktree.path.is_dir();
                    worktree.summary_error = true;
                }
            }
        }
    }
}

/// Compact graph prefix for one row, capped at 4 lanes then `…`. Returns the
/// plain string plus the lane index per character for coloring.
fn compact_graph(
    rows: &[GraphRow],
    max_cells: usize,
    overflow: bool,
) -> Vec<(usize, String, Vec<Option<u16>>)> {
    let width = max_cells * 2 + usize::from(overflow);
    rows.iter()
        .filter_map(|row| {
            let index = row.commit?;
            let mut text = String::new();
            let mut lanes = Vec::new();
            for cell in row.cells.iter().take(4) {
                text.push(cell.glyph);
                lanes.push(Some(cell.lane));
                if let Some(right) = cell.right {
                    text.push('─');
                    lanes.push(Some(right));
                } else {
                    text.push(' ');
                    lanes.push(None);
                }
            }
            if row.cells.len() > 4 {
                text.push('…');
                lanes.push(None);
            }
            let len = text.chars().count();
            if len < width {
                text.push_str(&" ".repeat(width - len));
                lanes.extend(std::iter::repeat_n(None, width - len));
            }
            Some((index, text, lanes))
        })
        .collect()
}

#[derive(Debug, Default, Clone, Copy)]
struct RefTimes {
    committer: Option<i64>,
    tagger: Option<i64>,
    peeled_committer: Option<i64>,
}

/// Committer/tagger timestamps keyed by full ref name.
fn ref_times(ctx: &RepositoryContext) -> HashMap<String, RefTimes> {
    let mut map = HashMap::new();
    let Ok(out) = GitCommand::read(
        &ctx.root,
        [
            "for-each-ref",
            "--format=%(refname)%1f%(committerdate:unix)%1f%(taggerdate:unix)%1f%(*committerdate:unix)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .run()
    else {
        return map;
    };
    if out.truncated {
        return map;
    }
    let parse = |value: Option<&str>| value.and_then(|text| text.trim().parse::<i64>().ok());
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\x1f');
        let Some(name) = parts.next() else { continue };
        map.insert(
            name.to_string(),
            RefTimes {
                committer: parse(parts.next()),
                tagger: parse(parts.next()),
                peeled_committer: parse(parts.next()),
            },
        );
    }
    map
}

fn branch_upstreams(ctx: &RepositoryContext) -> HashMap<String, (u32, u32)> {
    let mut map = HashMap::new();
    let Ok(out) = GitCommand::read(
        &ctx.root,
        [
            "for-each-ref",
            "--format=%(refname:short)%1f%(upstream:short)%1f%(upstream:track)",
            "refs/heads",
        ],
    )
    .run() else {
        return map;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split('\x1f');
        let Some(name) = parts.next() else { continue };
        let upstream = parts.next().unwrap_or("");
        let track = parts.next().unwrap_or("");
        if name.is_empty() || upstream.is_empty() || track.contains("gone") {
            continue;
        }
        let mut ahead = 0u32;
        let mut behind = 0u32;
        for part in track.trim_matches(|c| c == '[' || c == ']').split(',') {
            let mut words = part.split_whitespace();
            let Some(kind) = words.next() else { continue };
            let Some(value) = words.next().and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            match kind {
                "ahead" => ahead = value,
                "behind" => behind = value,
                _ => {}
            }
        }
        map.insert(name.to_string(), (ahead, behind));
    }
    map
}

fn load_sections(ctx: &RepositoryContext, worktrees_active: bool) -> GitSections {
    let mut sections = GitSections {
        stashes: stashes(ctx)
            .unwrap_or_default()
            .into_iter()
            .map(|stash| {
                let index = stash
                    .name
                    .strip_prefix("stash@{")
                    .and_then(|rest| rest.strip_suffix('}'))
                    .and_then(|raw| raw.parse::<usize>().ok())
                    .unwrap_or(0);
                GitStashRow {
                    name: stash.name,
                    index,
                    sha: stash.sha.as_str().to_string(),
                    subject: stash.subject,
                    author_time: stash.author_time,
                }
            })
            .collect(),
        worktrees: load_worktrees(ctx, worktrees_active),
        submodules: submodule_status(ctx).unwrap_or_default(),
        ..Default::default()
    };
    let page = log_page(
        ctx,
        LogQuery {
            all: false,
            limit: 20,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .ok();
    let refs = match &page {
        Some(page) => page.refs.clone(),
        None => rex_explorer_core::git::refs::refs(ctx).unwrap_or_default(),
    };
    if let Some(page) = page {
        let rows = GraphBuilder::new()
            .with_head(page.head.as_ref())
            .rows(&page.commits);
        let max_cells = rows
            .iter()
            .map(|row| row.cells.len().min(4))
            .max()
            .unwrap_or(0);
        let overflow = rows.iter().any(|row| row.cells.len() > 4);
        let graph_rows = compact_graph(&rows, max_cells, overflow);
        for (index, graph, graph_lanes) in graph_rows {
            if let Some(commit) = page.commits.get(index) {
                sections.commits.push(GitCommitRow {
                    oid: commit.id.as_str().to_string(),
                    subject: commit.subject.clone(),
                    author_time: commit.author_time,
                    graph,
                    graph_lanes,
                });
            }
        }
    }
    let current_branch = match &ctx.head {
        Head::Branch(name) => Some(name.as_str()),
        _ => None,
    };
    let upstreams = branch_upstreams(ctx);
    let times = ref_times(ctx);
    for kind in [RefKind::LocalBranch, RefKind::RemoteBranch] {
        for git_ref in refs.iter().filter(|git_ref| git_ref.kind == kind) {
            let current =
                kind == RefKind::LocalBranch && current_branch == Some(git_ref.name.as_str());
            let upstream = if kind == RefKind::LocalBranch {
                upstreams.get(&git_ref.name).copied().or_else(|| {
                    current.then(|| {
                        ctx.upstream
                            .as_ref()
                            .map(|upstream| (upstream.ahead, upstream.behind))
                    })?
                })
            } else {
                None
            };
            let full_name = match kind {
                RefKind::LocalBranch => format!("refs/heads/{}", git_ref.name),
                _ => format!("refs/remotes/{}", git_ref.name),
            };
            let commit_time = times
                .get(&full_name)
                .and_then(|time| time.committer.or(time.peeled_committer))
                .unwrap_or(0);
            sections.branches.push(GitBranchRow {
                name: git_ref.name.clone(),
                oid: git_ref.target.as_str().to_string(),
                current,
                remote: kind == RefKind::RemoteBranch,
                upstream,
                commit_time,
            });
        }
    }
    for git_ref in refs.iter().filter(|git_ref| git_ref.kind == RefKind::Tag) {
        let time = times
            .get(&format!("refs/tags/{}", git_ref.name))
            .and_then(|time| time.tagger.or(time.committer).or(time.peeled_committer))
            .unwrap_or(0);
        sections.tags.push(GitTagRow {
            name: git_ref.name.clone(),
            oid: git_ref.target.as_str().to_string(),
            time,
        });
    }
    sections
}

/// Build the header for `path` (any path inside a work tree, or a non-repo
/// directory). Runs `git`; call through [`GitHeaderCache`] on refresh ticks.
pub fn header_for(path: &Path) -> GitHeader {
    let Ok(ctx) = discover(path) else {
        return GitHeader::NotRepository;
    };
    let (dirty, changes) = status_summary(&ctx);
    let sections = load_sections(&ctx, true);
    GitHeader::Repository(header_info(&ctx, dirty, changes, sections))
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
    worktrees_active: bool,
}

impl GitHeaderCache {
    pub fn new() -> Self {
        Self {
            worktrees_active: true,
            ..Self::default()
        }
    }

    /// Whether the WORKTREES section is currently visible and expanded; when
    /// false the 5 s status probe skips per-worktree `git` processes.
    pub fn set_worktrees_active(&mut self, active: bool) {
        if active && !self.worktrees_active {
            self.last_status = None;
        }
        self.worktrees_active = active;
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
                let selected_side = info.changes.selected_side;
                info.changes = changes;
                info.changes.selected_file = selected;
                info.changes.selected_side = selected_side;
                info.in_progress = detect_in_progress(ctx).map(|op| op.kind);
                if self.worktrees_active {
                    refresh_worktree_summaries(info);
                }
            }
            self.last_status = Some(now);
            return self.header.clone();
        }
        let (header, ctx) = match discover(&root) {
            Ok(ctx) => {
                let (dirty, changes) = status_summary(&ctx);
                let sections = load_sections(&ctx, self.worktrees_active);
                (
                    GitHeader::Repository(header_info(&ctx, dirty, changes, sections)),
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
    /// Tab3's WORKTREES section is visible and expanded.
    pub worktrees_active: bool,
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
                let (fallback_root, cached_live, worktrees_active) = {
                    let Ok(guard) = thread_shared.lock() else {
                        return;
                    };
                    (
                        guard.fallback_root.clone(),
                        guard.live_root.clone(),
                        guard.worktrees_active,
                    )
                };
                cache.set_worktrees_active(worktrees_active);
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

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn dirty_of(header: &GitHeader) -> bool {
        match header {
            GitHeader::Repository(info) => info.dirty,
            GitHeader::NotRepository => panic!("expected repository header"),
        }
    }

    #[test]
    fn compact_graph_caps_four_lanes_with_ellipsis() {
        use rex_explorer_core::git::graph::GraphCell;
        let row = GraphRow {
            cells: (0..6)
                .map(|lane| GraphCell {
                    glyph: '│',
                    lane,
                    right: None,
                })
                .collect(),
            commit: Some(0),
        };
        let short = GraphRow {
            cells: vec![GraphCell {
                glyph: '●',
                lane: 0,
                right: None,
            }],
            commit: Some(1),
        };
        let rendered = compact_graph(&[row, short], 4, true);
        assert_eq!(rendered.len(), 2);
        let (_, first, first_lanes) = &rendered[0];
        assert_eq!(first.matches('│').count(), 4, "{first:?}");
        assert!(first.contains('…'), "{first:?}");
        assert_eq!(first_lanes.len(), first.chars().count());
        assert_eq!(first_lanes[0], Some(0));
        assert_eq!(first_lanes[2], Some(1));
        let (_, second, _) = &rendered[1];
        assert_eq!(second.chars().count(), first.chars().count(), "{second:?}");
    }

    #[test]
    fn load_sections_caps_twenty_commits_and_reads_branches_tags_stashes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        for index in 0..22 {
            git_ok(
                &root,
                &[
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    &format!("commit {index}"),
                ],
            );
        }
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        git_ok(
            &root,
            &["commit", "-q", "--allow-empty", "-m", "feature tip"],
        );
        git_ok(&root, &["tag", "v1.0"]);
        let feature_oid = git_stdout(&root, &["rev-parse", "HEAD"]).trim().to_string();
        git_ok(&root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
        git_ok(&root, &["add", "tracked.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "with file"]);
        std::fs::write(root.join("tracked.txt"), "two\n").unwrap();
        git_ok(&root, &["stash", "push", "-q", "-m", "wip stash"]);

        let ctx = discover(&root).unwrap();
        let sections = load_sections(&ctx, true);
        assert_eq!(sections.commits.len(), 20, "first 20 commits of HEAD");
        assert_eq!(sections.commits[0].subject, "with file");
        let main = sections
            .branches
            .iter()
            .find(|branch| branch.name == "main")
            .expect("main branch");
        assert!(main.current);
        assert!(!main.upstream.is_some_and(|_| false));
        let feature = sections
            .branches
            .iter()
            .find(|branch| branch.name == "feature")
            .expect("feature branch");
        assert!(!feature.current);
        assert_eq!(feature.oid, feature_oid);
        assert!(main.commit_time > 0, "branch committer date");
        assert!(feature.commit_time > 0);
        assert_eq!(sections.tags.len(), 1);
        assert_eq!(sections.tags[0].name, "v1.0");
        assert_eq!(sections.tags[0].oid, feature_oid);
        assert!(sections.tags[0].time > 0, "tag date");
        assert_eq!(sections.stashes.len(), 1);
        assert_eq!(sections.stashes[0].index, 0);
        assert_eq!(sections.stashes[0].sha.len(), 40);
        assert!(
            sections.stashes[0].subject.contains("wip stash"),
            "{:?}",
            sections.stashes[0].subject
        );
        // Local branches come before any remote branches.
        let first_remote = sections
            .branches
            .iter()
            .position(|branch| branch.name.contains('/'));
        let last_local = sections
            .branches
            .iter()
            .rposition(|branch| !branch.name.contains('/'));
        if let (Some(remote), Some(local)) = (first_remote, last_local) {
            assert!(local < remote, "local branches precede remotes");
        }
    }

    #[test]
    fn load_sections_reads_branch_committer_and_tag_tagger_dates() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        let run = |args: &[&str], date: &str| {
            let out = std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .args(args)
                .output()
                .expect("git spawns");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(
            &["commit", "-q", "--allow-empty", "-m", "one"],
            "2020-01-01T00:00:00Z",
        );
        run(&["tag", "-a", "v-old", "-m", "old"], "2020-01-02T00:00:00Z");
        run(
            &["commit", "-q", "--allow-empty", "-m", "two"],
            "2021-01-01T00:00:00Z",
        );
        run(&["tag", "-a", "v-new", "-m", "new"], "2022-01-01T00:00:00Z");
        run(&["tag", "light"], "2021-01-01T00:00:00Z");

        let ctx = discover(&root).unwrap();
        let sections = load_sections(&ctx, true);
        let tag_time = |name: &str| {
            sections
                .tags
                .iter()
                .find(|tag| tag.name == name)
                .unwrap()
                .time
        };
        let old = tag_time("v-old");
        let new = tag_time("v-new");
        let light = tag_time("light");
        assert!(new > old, "annotated tagger date: {new} > {old}");
        assert!(
            light > old,
            "lightweight tag uses commit committer date: {light} > {old}"
        );
        assert_eq!(new, 1_640_995_200, "2022-01-01 tagger date");
        let main = sections
            .branches
            .iter()
            .find(|branch| branch.name == "main")
            .unwrap();
        assert_eq!(main.commit_time, 1_609_459_200, "2021-01-01 commit date");
    }

    #[test]
    fn load_sections_reports_current_branch_ahead_and_behind() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_ok(&origin, &["init", "-q", "-b", "main"]);
        git_ok(&origin, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let clone = tmp.path().join("clone");
        let origin_s = origin.to_str().unwrap();
        let clone_s = clone.to_str().unwrap();
        git_ok(tmp.path(), &["clone", "-q", origin_s, clone_s]);
        git_ok(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
        let ctx = discover(&clone).unwrap();
        let sections = load_sections(&ctx, true);
        let main = sections
            .branches
            .iter()
            .find(|branch| branch.name == "main")
            .expect("main branch");
        assert!(main.current);
        assert_eq!(main.upstream, Some((1, 0)));
    }

    #[test]
    fn cache_refreshes_sections_on_stamp_change_and_status_only_within_tick() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        git_ok(&root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let t0 = Instant::now();
        let mut cache = GitHeaderCache::new();
        let GitHeader::Repository(first) = cache.refresh_at(Some(root.clone()), t0, false) else {
            panic!("expected repository");
        };
        let initial_commits = first.commits.len();
        assert_eq!(initial_commits, 1);

        // Status-only refresh (worktree edit, stamp unchanged): dirty updates
        // and the stamp-gated sections stay as loaded.
        std::fs::write(root.join("new.txt"), "x\n").unwrap();
        let GitHeader::Repository(status) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(5), false)
        else {
            panic!("expected repository");
        };
        assert!(status.dirty);
        assert_eq!(status.commits, first.commits);

        // New commit changes the stamp: refs/log sections reload.
        std::fs::remove_file(root.join("new.txt")).unwrap();
        git_ok(&root, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let GitHeader::Repository(updated) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(6), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(updated.commits.len(), 2);
        assert_eq!(updated.commits[0].subject, "two");
    }

    #[test]
    fn worktree_rows_load_and_status_probe_gates_on_active() {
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
        let wt = tmp.path().join("wt");
        git_ok(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );
        let t0 = Instant::now();
        let mut cache = GitHeaderCache::new();
        let GitHeader::Repository(first) = cache.refresh_at(Some(root.clone()), t0, false) else {
            panic!("expected repository");
        };
        assert_eq!(first.worktrees.len(), 2, "{:?}", first.worktrees);
        let linked = first
            .worktrees
            .iter()
            .find(|worktree| worktree.branch.as_deref() == Some("feature"))
            .expect("linked worktree row");
        assert_eq!(linked.dirty_count, 0);
        assert!(!linked.is_main);

        // Work-tree edits only show on the 5 s probe, and only while the
        // section is active.
        std::fs::write(wt.join("new.txt"), "x\n").unwrap();
        cache.set_worktrees_active(false);
        let GitHeader::Repository(inactive) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(5), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(
            inactive
                .worktrees
                .iter()
                .find(|worktree| worktree.branch.as_deref() == Some("feature"))
                .unwrap()
                .dirty_count,
            0,
            "folded/inactive section skips worktree probes"
        );

        cache.set_worktrees_active(true);
        let GitHeader::Repository(active) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(5), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(
            active
                .worktrees
                .iter()
                .find(|worktree| worktree.branch.as_deref() == Some("feature"))
                .unwrap()
                .dirty_count,
            1,
            "active section probes worktree dirty counts"
        );

        // A stamp change (worktree admin dir) reloads the list immediately.
        let second = tmp.path().join("wt2");
        git_ok(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "second",
                second.to_str().unwrap(),
            ],
        );
        let GitHeader::Repository(updated) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(6), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(updated.worktrees.len(), 3, "{:?}", updated.worktrees);
    }

    #[test]
    fn worktree_rows_skip_summaries_when_inactive_initially() {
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
        let wt = tmp.path().join("wt");
        git_ok(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::write(wt.join("dirty.txt"), "x\n").unwrap();

        let mut cache = GitHeaderCache::new();
        cache.set_worktrees_active(false);
        let t0 = Instant::now();
        let GitHeader::Repository(inactive) = cache.refresh_at(Some(root.clone()), t0, false)
        else {
            panic!("expected repository");
        };
        let row = inactive
            .worktrees
            .iter()
            .find(|worktree| worktree.branch.as_deref() == Some("feature"))
            .expect("linked worktree row");
        assert_eq!(
            row.dirty_count, 0,
            "hidden/collapsed section only lists worktrees"
        );

        cache.set_worktrees_active(true);
        let GitHeader::Repository(active) =
            cache.refresh_at(Some(root), t0 + Duration::from_secs(5), false)
        else {
            panic!("expected repository");
        };
        let row = active
            .worktrees
            .iter()
            .find(|worktree| worktree.branch.as_deref() == Some("feature"))
            .expect("linked worktree row");
        assert_eq!(row.dirty_count, 1, "active section probes summaries");
    }

    #[test]
    fn worktree_summary_error_marks_row_unknown() {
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
        let wt = tmp.path().join("wt");
        git_ok(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "broken",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::remove_file(wt.join(".git")).unwrap();

        let mut cache = GitHeaderCache::new();
        let GitHeader::Repository(info) = cache.refresh(Some(root)) else {
            panic!("expected repository");
        };
        let row = info
            .worktrees
            .iter()
            .find(|worktree| worktree.branch.as_deref() == Some("broken"))
            .expect("linked worktree row");
        assert!(row.summary_error, "broken worktree must not look clean");
        assert_eq!(row.dirty_count, 0);
    }

    #[test]
    fn header_cache_reports_in_progress_operation_from_state_files() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        git_ok(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let t0 = Instant::now();
        let mut cache = GitHeaderCache::new();
        let GitHeader::Repository(info) = cache.refresh_at(Some(root.clone()), t0, false) else {
            panic!("expected repository");
        };
        assert_eq!(info.in_progress, None);
        std::fs::write(root.join(".git/CHERRY_PICK_HEAD"), "deadbeef\n").unwrap();
        let GitHeader::Repository(info) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(1), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(info.in_progress, Some(InProgressKind::CherryPick));
        std::fs::remove_file(root.join(".git/CHERRY_PICK_HEAD")).unwrap();
        let GitHeader::Repository(info) =
            cache.refresh_at(Some(root.clone()), t0 + Duration::from_secs(2), false)
        else {
            panic!("expected repository");
        };
        assert_eq!(info.in_progress, None);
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
